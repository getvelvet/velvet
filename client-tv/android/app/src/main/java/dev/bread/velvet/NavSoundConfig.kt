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
    VELVET_FELT(1, "velvet_felt", "Velvet Felt", "Soft brushed-felt cushion with warm, quiet upholstery resonance."),
    PROJECTION_CLICK(2, "projection_click", "Projection Click", "Gentle damped analog cinema tick, smoothed for late-night viewing."),
    SMOKED_GLASS(3, "smoked_glass", "Smoked Glass", "Soft smoked-glass harmonic bloom with a rounded edge."),
    WARM_MARIMBA(4, "warm_marimba", "Warm Marimba", "Cozy hollow rosewood bar kissed with a soft yarn mallet."),
    LINEN_BRUSH(5, "linen_brush", "Linen Brush", "Airy swept-nap brush across warm woven linen."),
    OXBLOOD_KALIMBA(6, "oxblood_kalimba", "Oxblood Kalimba", "Muted felt-kalimba note stepping gently across tiles."),
    SUEDE_TAP(7, "suede_tap", "Suede Tap", "Ultra-quiet leather-and-suede fingertip rest with zero sharp edge."),
    WALNUT_DETENT(8, "walnut_detent", "Walnut Detent", "Refined rotary-knob notch in oiled walnut, smooth and unhurried."),
    FELT_PIANO(9, "felt_piano", "Felt Piano", "Intimate felt-rail upright piano note, warm and misty like a quiet room."),
    AMBER_CHIME(10, "amber_chime", "Amber Chime", "Delicate muted celesta shimmer tuned for dark-room browsing.");

    companion object {
        val DEFAULT: NavSound = VELVET_FELT

        fun fromWire(value: String?): NavSound? = when (value) {
            "curtain_whisper" -> LINEN_BRUSH
            "champagne_pluck" -> OXBLOOD_KALIMBA
            else -> entries.firstOrNull { it.wire == value }
        }

        fun fromCode(code: Int): NavSound? = entries.firstOrNull { it.code == code }
    }
}

/**
 * Per-step playback rate and gain modulation.
 * Keeps rapid D-pad scrolling organic instead of machine-gunning, and gives melodic cues
 * ([NavSound.OXBLOOD_KALIMBA], [NavSound.FELT_PIANO], [NavSound.AMBER_CHIME]) soft pentatonic contours.
 */
object NavSoundPitchContour {
    data class Step(val rate: Float, val gain: Float)

    // Subtle ±0.9% pitch / ±3% gain variation for tactile ticks and wood/glass hits
    private val ORGANIC_RATES = floatArrayOf(1.000f, 0.992f, 1.008f, 0.995f, 1.006f, 0.991f)
    private val ORGANIC_GAINS = floatArrayOf(1.00f, 0.97f, 1.02f, 0.98f, 0.96f, 1.01f)

    // Gentle D-minor / F-major pentatonic contour over base D4 (293.66 Hz): D4 · F4 · G4 · A4 · G4 · F4
    private val KALIMBA_RATES = floatArrayOf(1.0000f, 1.1892f, 1.3348f, 1.4983f, 1.3348f, 1.1892f)
    // Gentle C-major pentatonic contour over base C4 (261.63 Hz): C4 · D4 · E4 · G4 · E4 · D4
    private val PIANO_RATES = floatArrayOf(1.0000f, 1.1225f, 1.2599f, 1.4983f, 1.2599f, 1.1225f)
    // Gentle E-minor pentatonic contour over base E4 (329.63 Hz): E4 · G4 · A4 · B4 · A4 · G4
    private val CHIME_RATES = floatArrayOf(1.0000f, 1.1892f, 1.3348f, 1.4983f, 1.3348f, 1.1892f)
    private val MELODIC_GAINS = floatArrayOf(1.00f, 0.98f, 1.00f, 0.97f, 0.99f, 0.98f)

    fun stepFor(sound: NavSound, stepIndex: Int): Step {
        return when (sound) {
            NavSound.OXBLOOD_KALIMBA -> {
                val p = Math.floorMod(stepIndex, KALIMBA_RATES.size)
                Step(rate = KALIMBA_RATES[p], gain = MELODIC_GAINS[p])
            }
            NavSound.FELT_PIANO -> {
                val p = Math.floorMod(stepIndex, PIANO_RATES.size)
                Step(rate = PIANO_RATES[p], gain = MELODIC_GAINS[p])
            }
            NavSound.AMBER_CHIME -> {
                val p = Math.floorMod(stepIndex, CHIME_RATES.size)
                Step(rate = CHIME_RATES[p], gain = MELODIC_GAINS[p])
            }
            else -> {
                val i = Math.floorMod(stepIndex, ORGANIC_RATES.size)
                Step(rate = ORGANIC_RATES[i], gain = ORGANIC_GAINS[i])
            }
        }
    }
}
