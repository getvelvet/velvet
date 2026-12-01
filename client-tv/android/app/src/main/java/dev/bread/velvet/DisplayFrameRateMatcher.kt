package dev.bread.velvet

import kotlin.math.abs
import kotlin.math.roundToInt

internal object DisplayFrameRateMatcher {
    data class Mode(val id: Int, val width: Int, val height: Int, val hz: Float)

    private data class Match(val mode: Mode, val priority: Int, val errorHz: Float)

    fun match(active: Mode, supported: List<Mode>, fps: Float): Mode? {
        if (!fps.isFinite() || fps <= 0f) return null

        // 23.976 and 24 (and their multiples) can both pass a 0.05 Hz test.
        // Identify the rate family before considering a close cinema fallback.
        val nominal = fps.roundToInt()
        val distinguishFamilies = (nominal == 24 || nominal == 30 || nominal == 60) &&
            abs(fps - nominal) <= 0.1f
        val fractional = nominal * (1000f / 1001f)
        fun isFractional(rate: Float): Boolean = abs(rate - fractional) < abs(rate - nominal)

        return supported.asSequence()
            .filter { it.width == active.width && it.height == active.height && it.hz.isFinite() && it.hz > 0f }
            .mapNotNull { mode ->
                val multiple = (mode.hz / fps).roundToInt()
                if (multiple !in 1..5) return@mapNotNull null
                val perFrameHz = mode.hz / multiple
                val errorHz = abs(mode.hz - fps * multiple)
                val otherFamily = distinguishFamilies && isFractional(perFrameHz) != isFractional(fps)
                when {
                    !otherFamily && errorHz <= 0.05f -> {
                        val priority = when {
                            mode.id == active.id -> 0
                            multiple == 1 -> 1
                            else -> 2
                        }
                        Match(mode, priority, errorHz)
                    }
                    otherFamily && nominal == 24 && abs(perFrameHz - fps) <= 0.05f ->
                        Match(mode, 3, errorHz)
                    else -> null
                }
            }
            .minWithOrNull(compareBy<Match>({ it.priority }, { it.mode.id != active.id }, { it.errorHz }, { it.mode.id }))
            ?.mode
    }
}
