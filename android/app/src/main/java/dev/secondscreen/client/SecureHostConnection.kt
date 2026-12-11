package dev.secondscreen.client

import android.annotation.SuppressLint
import android.content.Context
import android.security.keystore.KeyGenParameterSpec
import android.security.keystore.KeyProperties
import android.util.Base64
import java.net.InetSocketAddress
import java.nio.charset.StandardCharsets
import java.security.KeyStore
import java.security.MessageDigest
import java.security.SecureRandom
import java.security.cert.X509Certificate
import javax.crypto.Cipher
import javax.crypto.KeyGenerator
import javax.crypto.SecretKey
import javax.crypto.Mac
import javax.crypto.spec.SecretKeySpec
import javax.crypto.spec.GCMParameterSpec
import javax.net.ssl.SSLContext
import javax.net.ssl.SSLSocket
import javax.net.ssl.X509TrustManager

internal class PairingRequiredException(
    val fingerprint: String,
    val identityChanged: Boolean,
) : Exception("Verify this host fingerprint and enter its pairing code")

internal class HostBusyException : Exception("The host is connected to another tablet")

internal object SecureHostConnection {
    private const val PREFERENCES = "paired-host"
    private const val FINGERPRINT_KEY = "fingerprint"
    private const val LEGACY_PAIRING_CODE_KEY = "pairing-code"
    private const val PAIRING_CIPHERTEXT_KEY = "pairing-code-ciphertext"
    private const val PAIRING_IV_KEY = "pairing-code-iv"
    private const val KEYSTORE_ALIAS = "dev.secondscreen.client.pairing"
    private const val AUTH_DOMAIN = "SecondScreen authenticated stream v1"
    private const val MAX_AUTH_PAYLOAD_SIZE = 32
    private val pairingKeyLock = Any()

    fun isValidPairingCode(value: String): Boolean =
        value.length == 12 && value.all { it in '0'..'9' }

    fun trust(context: Context, fingerprint: String, pairingCode: String) {
        require(isValidPairingCode(pairingCode))
        val preferences = context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)
        val (ciphertext, iv) = encryptPairingCode(pairingCode)
        preferences
            .edit()
            .putString(FINGERPRINT_KEY, fingerprint)
            .putString(PAIRING_CIPHERTEXT_KEY, Base64.encodeToString(ciphertext, Base64.NO_WRAP))
            .putString(PAIRING_IV_KEY, Base64.encodeToString(iv, Base64.NO_WRAP))
            .remove(LEGACY_PAIRING_CODE_KEY)
            .apply()
    }

    fun connect(context: Context, host: String, port: Int): SSLSocket {
        val trustManager = PinnedSelfSignedTrustManager()
        val sslContext = SSLContext.getInstance("TLS")
        sslContext.init(null, arrayOf(trustManager), SecureRandom())
        val socket = sslContext.socketFactory.createSocket() as SSLSocket
        try {
            socket.tcpNoDelay = true
            socket.enabledProtocols = socket.enabledProtocols.filter { it == "TLSv1.3" || it == "TLSv1.2" }.toTypedArray()
            socket.connect(InetSocketAddress(host, port), 5_000)
            socket.soTimeout = 10_000
            socket.startHandshake()

            val certificate = socket.session.peerCertificates.firstOrNull() as? X509Certificate
                ?: throw SecurityException("The host did not present an X.509 certificate")
            val fingerprint = certificateFingerprint(certificate)
            val preferences = context.getSharedPreferences(PREFERENCES, Context.MODE_PRIVATE)
            val trustedFingerprint = preferences.getString(FINGERPRINT_KEY, null)
            val pairingCode = loadPairingCode(preferences)
            if (trustedFingerprint != fingerprint || pairingCode == null) {
                throw PairingRequiredException(fingerprint, trustedFingerprint != null && trustedFingerprint != fingerprint)
            }
            if (!isValidPairingCode(pairingCode)) {
                throw SecurityException("Saved pairing information is invalid; pair this tablet again")
            }

            val challenge = Protocol.readPacket(socket.inputStream, maxPayloadSize = MAX_AUTH_PAYLOAD_SIZE)
            if (challenge.type != Protocol.AUTH_CHALLENGE || challenge.payload.size != 32) {
                throw SecurityException("Host sent an invalid authentication challenge")
            }
            val mac = Mac.getInstance("HmacSHA256")
            mac.init(SecretKeySpec(pairingCode.toByteArray(Charsets.US_ASCII), "HmacSHA256"))
            mac.update(AUTH_DOMAIN.toByteArray(Charsets.US_ASCII))
            val proof = mac.doFinal(challenge.payload)
            Protocol.writePacket(socket.outputStream, Protocol.AUTH_PROOF, 0, System.nanoTime(), proof)
            val result = Protocol.readPacket(socket.inputStream, maxPayloadSize = MAX_AUTH_PAYLOAD_SIZE)
            if (result.type != Protocol.AUTH_RESULT || result.payload.size != 1) {
                throw SecurityException("Host sent an invalid authentication result")
            }
            when (result.payload[0].toInt() and 0xff) {
                1 -> Unit
                2 -> throw HostBusyException()
                0 -> throw PairingRequiredException(fingerprint, false)
                else -> throw SecurityException("Host sent an unsupported authentication result")
            }
            socket.soTimeout = 0
            return socket
        } catch (error: Exception) {
            try { socket.close() } catch (_: Exception) {}
            throw error
        }
    }

    private fun certificateFingerprint(certificate: X509Certificate): String =
        MessageDigest.getInstance("SHA-256")
            .digest(certificate.encoded)
            .joinToString(":") { byte -> "%02X".format(byte.toInt() and 0xff) }

    @SuppressLint("ApplySharedPref")
    private fun loadPairingCode(preferences: android.content.SharedPreferences): String? {
        val encodedCiphertext = preferences.getString(PAIRING_CIPHERTEXT_KEY, null)
        val encodedIv = preferences.getString(PAIRING_IV_KEY, null)
        if (encodedCiphertext == null && encodedIv == null) {
            val legacyCode = preferences.getString(LEGACY_PAIRING_CODE_KEY, null)
            if (legacyCode == null) return null
            if (!isValidPairingCode(legacyCode)) {
                clearStoredPairingCode(preferences)
                return null
            }
            return try {
                val (ciphertext, iv) = encryptPairingCode(legacyCode)
                // Persist the encrypted copy before deleting the legacy plaintext preference.
                val saved = preferences.edit()
                    .putString(PAIRING_CIPHERTEXT_KEY, Base64.encodeToString(ciphertext, Base64.NO_WRAP))
                    .putString(PAIRING_IV_KEY, Base64.encodeToString(iv, Base64.NO_WRAP))
                    .remove(LEGACY_PAIRING_CODE_KEY)
                    .commit()
                if (saved) legacyCode else {
                    clearStoredPairingCode(preferences)
                    null
                }
            } catch (_: Exception) {
                clearStoredPairingCode(preferences)
                null
            }
        }
        if (encodedCiphertext == null || encodedIv == null) {
            clearStoredPairingCode(preferences)
            return null
        }
        preferences.edit().remove(LEGACY_PAIRING_CODE_KEY).apply()
        return try {
            val cipher = Cipher.getInstance("AES/GCM/NoPadding")
            cipher.init(
                Cipher.DECRYPT_MODE,
                pairingKey(),
                GCMParameterSpec(128, Base64.decode(encodedIv, Base64.NO_WRAP)),
            )
            val plaintext = cipher.doFinal(Base64.decode(encodedCiphertext, Base64.NO_WRAP))
            String(plaintext, StandardCharsets.US_ASCII).takeIf(::isValidPairingCode)
                ?: run {
                    clearStoredPairingCode(preferences)
                    null
                }
        } catch (_: Exception) {
            clearStoredPairingCode(preferences)
            null
        }
    }

    private fun encryptPairingCode(pairingCode: String): Pair<ByteArray, ByteArray> {
        val cipher = Cipher.getInstance("AES/GCM/NoPadding")
        cipher.init(Cipher.ENCRYPT_MODE, pairingKey())
        return cipher.doFinal(pairingCode.toByteArray(StandardCharsets.US_ASCII)) to cipher.iv
    }

    private fun pairingKey(): SecretKey {
        return synchronized(pairingKeyLock) {
            val keyStore = KeyStore.getInstance("AndroidKeyStore").apply { load(null) }
            (keyStore.getKey(KEYSTORE_ALIAS, null) as? SecretKey)?.let { return@synchronized it }

            val generator = KeyGenerator.getInstance(KeyProperties.KEY_ALGORITHM_AES, "AndroidKeyStore")
            generator.init(
                KeyGenParameterSpec.Builder(
                    KEYSTORE_ALIAS,
                    KeyProperties.PURPOSE_ENCRYPT or KeyProperties.PURPOSE_DECRYPT,
                )
                    .setBlockModes(KeyProperties.BLOCK_MODE_GCM)
                    .setEncryptionPaddings(KeyProperties.ENCRYPTION_PADDING_NONE)
                    .setRandomizedEncryptionRequired(true)
                    .build(),
            )
            generator.generateKey()
        }
    }

    @SuppressLint("ApplySharedPref")
    private fun clearStoredPairingCode(preferences: android.content.SharedPreferences) {
        preferences.edit()
            .remove(LEGACY_PAIRING_CODE_KEY)
            .remove(PAIRING_CIPHERTEXT_KEY)
            .remove(PAIRING_IV_KEY)
            .commit()
    }

    // The host is self-signed. Verify that signature here; connect() checks the user-approved
    // SHA-256 pin before sending any protocol data.
    @SuppressLint("CustomX509TrustManager")
    private class PinnedSelfSignedTrustManager : X509TrustManager {
        override fun getAcceptedIssuers(): Array<X509Certificate> = emptyArray()

        override fun checkClientTrusted(chain: Array<out X509Certificate>?, authType: String?) {
            throw SecurityException("Client certificates are not used by the tablet")
        }

        override fun checkServerTrusted(chain: Array<out X509Certificate>?, authType: String?) {
            val certificate = chain?.firstOrNull()
                ?: throw SecurityException("The host certificate chain is empty")
            certificate.checkValidity()
            if (certificate.basicConstraints >= 0) {
                throw SecurityException("The host certificate must not be a certificate authority")
            }
            val keyUsage = certificate.keyUsage
            if (keyUsage != null && (keyUsage.isEmpty() || !keyUsage[0])) {
                throw SecurityException("The host certificate cannot sign TLS handshakes")
            }
            certificate.verify(certificate.publicKey)
        }
    }
}
