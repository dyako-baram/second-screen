package dev.secondscreen.client

import org.junit.Assert.assertEquals
import org.junit.Test
import kotlin.math.PI
import kotlin.math.sqrt

class StylusTiltTest {
    private val output = StylusTiltComponents()
    private val tilt = (PI / 4).toFloat()
    private val expectedMagnitude = sqrt(0.5f)

    @Test
    fun orientationZeroMapsTiltTowardTop() {
        mapAndroidStylusTilt(tilt, 0f, output)

        assertEquals(0f, output.x, 0.0001f)
        assertEquals(-expectedMagnitude, output.y, 0.0001f)
    }

    @Test
    fun positiveQuarterTurnMapsTiltRight() {
        mapAndroidStylusTilt(tilt, (PI / 2).toFloat(), output)

        assertEquals(expectedMagnitude, output.x, 0.0001f)
        assertEquals(0f, output.y, 0.0001f)
    }

    @Test
    fun negativeQuarterTurnMapsTiltLeft() {
        mapAndroidStylusTilt(tilt, (-PI / 2).toFloat(), output)

        assertEquals(-expectedMagnitude, output.x, 0.0001f)
        assertEquals(0f, output.y, 0.0001f)
    }

    @Test
    fun halfTurnMapsTiltDown() {
        mapAndroidStylusTilt(tilt, PI.toFloat(), output)

        assertEquals(0f, output.x, 0.0001f)
        assertEquals(expectedMagnitude, output.y, 0.0001f)
    }

    @Test
    fun perpendicularStylusHasNoTilt() {
        mapAndroidStylusTilt(0f, 1.234f, output)

        assertEquals(0f, output.x, 0.0001f)
        assertEquals(0f, output.y, 0.0001f)
    }
}
