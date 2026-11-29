package dev.bread.velvet

/**
 * Subtle UI tile-navigation sound theme.
 * Integer [code] and [wire] values match `client-tv/engine/src/core/types.zig::NavSound`.
 */
enum class NavSound(
    val code: Int,
    val wire: String,
    val label: String,
    val description: String,
) {
    OFF(0, "off", "Off", "Silent tile navigation with zero UI sound cues."),
    VELVET_FELT(1, "velvet_felt", "Velvet Felt", "Soft muted wood-and-felt detent with warm low body."),
    PROJECTION_CLICK(2, "projection_click", "Projection Click", "Crisp analog cinema tick with a tight mechanical latch."),
    SMOKED_GLASS(3, "smoked_glass", "Smoked Glass", "Clean dark glass-tap note with a gentle sub-octave anchor."),
    WARM_MARIMBA(4, "warm_marimba", "Warm Marimba", "Cozy hollow rosewood bar note struck with a soft mallet."),
    CURTAIN_WHISPER(5, "curtain_whisper", "Curtain Whisper", "Feather-light cushioned pulse and soft brushed texture."),
    CHAMPAGNE_PLUCK(6, "champagne_pluck", "Champagne Pluck", "Muted felt-kalimba note stepping gently across tiles.");

    companion object {
        val DEFAULT: NavSound = VELVET_FELT

        fun fromWire(value: String?): NavSound? = entries.firstOrNull { it.wire == value }

        fun fromCode(code: Int): NavSound? = entries.firstOrNull { it.code == code }
    }
}

/**
 * Per-step playback rate and gain modulation.
 * Keeps rapid D-pad scrolling organic instead of machine-gunning, and gives
 * [NavSound.CHAMPAGNE_PLUCK] its gentle D4-F4-G4-A4-G4-F4 pentatonic contour.
 */
object NavSoundPitchContour {
    data class Step(val rate: Float, val gain: Float)

    // Subtle ±0.9% pitch / ±3% gain variation for fixed-timbre ticks and notes
    private val ORGANIC_RATES = floatArrayOf(1.000f, 0.992f, 1.008f, 0.995f, 1.006f, 0.991f)
    private val ORGANIC_GAINS = floatArrayOf(1.00f, 0.97f, 1.02f, 0.98f, 0.96f, 1.01f)

    // Gentle D-minor / F-major pentatonic contour over base D4 (293.66 Hz): D4 · F4 · G4 · A4 · G4 · F4
    private val PLUCK_RATES = floatArrayOf(1.0000f, 1.1892f, 1.3348f, 1.4983f, 1.3348f, 1.1892f)
    private val PLUCK_GAINS = floatArrayOf(1.00f, 0.98f, 1.00f, 0.97f, 0.99f, 0.98f)

    fun stepFor(sound: NavSound, stepIndex: Int): Step {
        val i = Math.floorMod(stepIndex, ORGANIC_RATES.size)
        return if (sound == NavSound.CHAMPAGNE_PLUCK) {
            val p = Math.floorMod(stepIndex, PLUCK_RATES.size)
            Step(rate = PLUCK_RATES[p], gain = PLUCK_GAINS[p])
        } else {
            Step(rate = ORGANIC_RATES[i], gain = ORGANIC_GAINS[i])
        }
    }
}
