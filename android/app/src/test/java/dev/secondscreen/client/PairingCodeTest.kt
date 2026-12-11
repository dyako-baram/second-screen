package dev.secondscreen.client

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PairingCodeTest {
    @Test
    fun acceptsExactlyTwelveAsciiDigits() {
        assertTrue(SecureHostConnection.isValidPairingCode("000000000001"))
        assertTrue(SecureHostConnection.isValidPairingCode("123456789012"))
    }

    @Test
    fun rejectsWrongLengthAndNonAsciiDigits() {
        assertFalse(SecureHostConnection.isValidPairingCode("12345678901"))
        assertFalse(SecureHostConnection.isValidPairingCode("1234567890123"))
        assertFalse(SecureHostConnection.isValidPairingCode("１２３４５６７８９０１２"))
        assertFalse(SecureHostConnection.isValidPairingCode("12345678a012"))
    }
}
