package dev.bread.velvet

/**
 * Gates positive (`ok`) playback outcome reports on sustained active watching so
 * quick exits on wrong-language or broken streams never boost `plays_ok` in Brain.
 * Mirrors `http::is_sustained_ok_play` in `velvet-brain`.
 */
object PlaybackOutcomePolicy {
    const val MAX_TICK_DELTA_MS: Long = 5_000L
    const val STANDARD_MIN_WATCH_SECS: Double = 90.0
    private const val SHORT_CLIP_FRACTION: Double = 0.25
    private const val SHORT_CLIP_FLOOR_SECS: Double = 15.0
    private const val TINY_CLIP_FRACTION: Double = 0.50

    fun requiredWatchSecs(durationSecs: Double): Double {
        if (!durationSecs.isFinite() || durationSecs <= 0.0) return STANDARD_MIN_WATCH_SECS
        val quarter = minOf(durationSecs * SHORT_CLIP_FRACTION, STANDARD_MIN_WATCH_SECS)
        val floor = minOf(durationSecs * TINY_CLIP_FRACTION, SHORT_CLIP_FLOOR_SECS)
        return maxOf(quarter, floor)
    }

    fun isSustainedOkPlay(watchedSecs: Double, durationSecs: Double): Boolean {
        if (!watchedSecs.isFinite() || watchedSecs < 0.0) return false
        return watchedSecs >= requiredWatchSecs(durationSecs)
    }

    fun clampTickDeltaMs(deltaMs: Long): Long = deltaMs.coerceIn(0L, MAX_TICK_DELTA_MS)
}
