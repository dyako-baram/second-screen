package dev.secondscreen.client

import kotlin.math.cos
import kotlin.math.sin

internal class StylusTiltComponents {
    var x = 0f
    var y = 0f
}

/** Maps Android's stylus polar angles to AppKit's signed screen-axis tilt values. */
internal fun mapAndroidStylusTilt(
    tiltRadians: Float,
    orientationRadians: Float,
    output: StylusTiltComponents,
) {
    val magnitude = sin(tiltRadians)
    // Android orientation is 0=up and +PI/2=right; AppKit tilt is +x=right, +y=down.
    output.x = (magnitude * sin(orientationRadians)).coerceIn(-1f, 1f)
    output.y = (-magnitude * cos(orientationRadians)).coerceIn(-1f, 1f)
}
