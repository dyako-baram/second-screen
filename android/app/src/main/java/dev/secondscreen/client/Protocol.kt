package dev.secondscreen.client

import java.io.EOFException
import java.io.InputStream
import java.io.OutputStream
import java.nio.ByteBuffer
import java.nio.ByteOrder

internal object Protocol {
    const val CURRENT_VERSION = 6
    const val HEADER_SIZE = 32
    const val MAX_PAYLOAD_SIZE = 8 * 1024 * 1024

    const val TIMESTAMP_BASIS_PACKET_SEND = 0
    const val TIMESTAMP_BASIS_CAPTURE_CALLBACK = 1

    const val SESSION_CONFIG: Short = 1
    const val CODEC_CONFIG: Short = 2
    const val VIDEO_FRAME: Short = 3
    const val PING: Short = 4
    const val PONG: Short = 5
    const val INPUT_EVENT: Short = 6
    const val AUTH_CHALLENGE: Short = 7
    const val AUTH_PROOF: Short = 8
    const val AUTH_RESULT: Short = 9
    const val REQUEST_KEYFRAME: Short = 10

    data class Packet(
        val version: Int,
        val type: Short,
        val sequence: Long,
        val timestampNs: Long,
        val payload: ByteArray,
    )

    fun readPacket(input: InputStream, maxPayloadSize: Int = MAX_PAYLOAD_SIZE): Packet {
        require(maxPayloadSize in 0..MAX_PAYLOAD_SIZE)
        val header = ByteArray(HEADER_SIZE)
        readFully(input, header)
        val buffer = ByteBuffer.wrap(header).order(ByteOrder.BIG_ENDIAN)
        val magic = ByteArray(4)
        buffer.get(magic)
        if (!magic.contentEquals(byteArrayOf('S'.code.toByte(), 'D'.code.toByte(), 'S'.code.toByte(), 'P'.code.toByte()))) {
            throw IllegalStateException("Bad packet magic")
        }

        val version = buffer.short.toInt()
        val type = buffer.short
        val payloadSize = buffer.int
        val sequence = buffer.long
        val timestampNs = buffer.long
        val generation = buffer.int

        if (version != CURRENT_VERSION) throw IllegalStateException("Unsupported protocol version $version")
        if (generation != 1) throw IllegalStateException("Unsupported stream generation $generation")
        if (type !in SESSION_CONFIG..REQUEST_KEYFRAME) throw IllegalStateException("Unsupported packet type $type")
        if (payloadSize !in 0..maxPayloadSize) {
            throw IllegalStateException("Packet size $payloadSize exceeds the $maxPayloadSize-byte channel limit")
        }

        val payload = ByteArray(payloadSize)
        readFully(input, payload)
        return Packet(version, type, sequence, timestampNs, payload)
    }

    fun writePacket(
        output: OutputStream,
        type: Short,
        sequence: Long,
        timestampNs: Long,
        payload: ByteArray = ByteArray(0),
    ) {
        require(payload.size <= MAX_PAYLOAD_SIZE)
        val header = ByteBuffer.allocate(HEADER_SIZE).order(ByteOrder.BIG_ENDIAN)
        header.put(byteArrayOf('S'.code.toByte(), 'D'.code.toByte(), 'S'.code.toByte(), 'P'.code.toByte()))
        header.putShort(CURRENT_VERSION.toShort())
        header.putShort(type)
        header.putInt(payload.size)
        header.putLong(sequence)
        header.putLong(timestampNs)
        header.putInt(1)
        val packet = ByteBuffer.allocate(HEADER_SIZE + payload.size)
            .put(header.array())
            .put(payload)
        output.write(packet.array())
        output.flush()
    }

    private fun readFully(input: InputStream, buffer: ByteArray) {
        var offset = 0
        while (offset < buffer.size) {
            val count = input.read(buffer, offset, buffer.size - offset)
            if (count < 0) throw EOFException("Connection closed mid-packet")
            offset += count
        }
    }
}

