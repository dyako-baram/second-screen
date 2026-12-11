package dev.secondscreen.client

import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.EOFException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Test

class ProtocolTest {
    @Test
    fun packetRoundTripPreservesHeaderAndPayload() {
        val payload = byteArrayOf(0, 1, 2, -1)
        val output = ByteArrayOutputStream()

        Protocol.writePacket(output, Protocol.VIDEO_FRAME, 17, 123456789L, payload)
        val packet = Protocol.readPacket(ByteArrayInputStream(output.toByteArray()))

        assertEquals(Protocol.CURRENT_VERSION, packet.version)
        assertEquals(Protocol.VIDEO_FRAME, packet.type)
        assertEquals(17L, packet.sequence)
        assertEquals(123456789L, packet.timestampNs)
        assertArrayEquals(payload, packet.payload)
    }

    @Test(expected = IllegalStateException::class)
    fun rejectsIncorrectMagic() {
        val bytes = packetBytes().apply { this[0] = 0 }
        Protocol.readPacket(ByteArrayInputStream(bytes))
    }

    @Test(expected = IllegalStateException::class)
    fun rejectsUnsupportedVersion() {
        val bytes = packetBytes()
        ByteBuffer.wrap(bytes).order(ByteOrder.BIG_ENDIAN).putShort(4, (Protocol.CURRENT_VERSION + 1).toShort())
        Protocol.readPacket(ByteArrayInputStream(bytes))
    }

    @Test(expected = IllegalStateException::class)
    fun rejectsUnsupportedStreamGeneration() {
        val bytes = packetBytes()
        ByteBuffer.wrap(bytes).order(ByteOrder.BIG_ENDIAN).putInt(28, 2)
        Protocol.readPacket(ByteArrayInputStream(bytes))
    }

    @Test(expected = IllegalStateException::class)
    fun enforcesChannelPayloadLimitBeforeReadingPayload() {
        val bytes = packetBytes()
        ByteBuffer.wrap(bytes).order(ByteOrder.BIG_ENDIAN).putInt(8, 11)
        Protocol.readPacket(ByteArrayInputStream(bytes), maxPayloadSize = 10)
    }

    @Test(expected = EOFException::class)
    fun rejectsTruncatedPayload() {
        val output = ByteArrayOutputStream()
        Protocol.writePacket(output, Protocol.VIDEO_FRAME, 1, 2, byteArrayOf(1, 2))
        val truncated = output.toByteArray().dropLast(1).toByteArray()
        Protocol.readPacket(ByteArrayInputStream(truncated))
    }

    private fun packetBytes(): ByteArray {
        val output = ByteArrayOutputStream()
        Protocol.writePacket(output, Protocol.PING, 0, 0)
        return output.toByteArray()
    }
}
