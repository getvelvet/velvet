package tv.getvelvet

import kotlin.math.round

/**
 * Measures steady-state video frame drop rate (`drops_per_min`) for `POST /api/v1/playback/outcome`.
 *
 * Excludes drops and playing time during startup warm-up, seeks + post-seek settle, pause/buffering
 * interruptions, and display-mode / video-format / track discontinuities so transient bursts (like
 * rapid seeking) never poison Brain's `release_outcome.avg_drops_pmin` EWMA.
 *
 * Prefers exact per-frame deltas from Media3's `DecoderCounters.droppedBufferCount` when supplied
 * via [sample] (avoiding 50-frame batch lag and spillover across grace windows), and falls back to
 * [onDroppedFrames] callbacks when no cumulative counter is present.
 *
 * Main looper only. All timestamps are monotonic milliseconds (`SystemClock.elapsedRealtime()`).
 */
internal class SteadyDropRateTracker(
    private val startupGraceMs: Long = STARTUP_GRACE_MS,
    private val settleGraceMs: Long = SETTLE_GRACE_MS,
    private val minSteadyMs: Long = MIN_STEADY_MS,
    private val maxTickDeltaMs: Long = PlaybackOutcomePolicy.MAX_TICK_DELTA_MS,
) {
    private var firstFrameAtMs: Long? = null
    private var settleUntilMs: Long = 0L
    private var steadyEnteredAtMs: Long? = null
    private var seeking: Boolean = false
    private var needsResumeSettle: Boolean = false
    private var wasSteadyPlaying: Boolean = false
    private var lastSampleNowMs: Long? = null

    private var usingCumulativeCounter: Boolean = false
    private var lastCounterToken: Any? = null
    private var lastCumulativeDrops: Long? = null

    var steadyPlayingMs: Long = 0L
        private set

    var steadyDroppedFrames: Long = 0L
        private set

    fun reset() {
        firstFrameAtMs = null
        settleUntilMs = 0L
        steadyEnteredAtMs = null
        seeking = false
        needsResumeSettle = false
        wasSteadyPlaying = false
        lastSampleNowMs = null
        usingCumulativeCounter = false
        lastCounterToken = null
        lastCumulativeDrops = null
        steadyPlayingMs = 0L
        steadyDroppedFrames = 0L
    }

    /** Marks the first rendered frame of the item and starts the startup grace window. */
    fun onFirstFrame(nowMs: Long, cumulativeDrops: Long? = null, counterToken: Any? = null) {
        if (firstFrameAtMs == null) {
            firstFrameAtMs = nowMs
            extendSettle(nowMs + startupGraceMs)
            wasSteadyPlaying = false
            lastSampleNowMs = null
            steadyEnteredAtMs = null
        }
        snapCounter(cumulativeDrops, counterToken)
    }

    /** Marks an active seek; post-seek settle grace begins once active playback resumes. */
    fun onSeek(nowMs: Long, cumulativeDrops: Long? = null, counterToken: Any? = null) {
        seeking = true
        wasSteadyPlaying = false
        lastSampleNowMs = null
        steadyEnteredAtMs = null
        extendSettle(nowMs + settleGraceMs)
        snapCounter(cumulativeDrops, counterToken)
    }

    /** Marks a mid-stream transition (display-mode switch, track/format/size change, reprepare). */
    fun onDiscontinuity(nowMs: Long, cumulativeDrops: Long? = null, counterToken: Any? = null) {
        wasSteadyPlaying = false
        lastSampleNowMs = null
        steadyEnteredAtMs = null
        extendSettle(nowMs + settleGraceMs)
        snapCounter(cumulativeDrops, counterToken)
    }

    /**
     * Observes current playback state. Call on player state/event callbacks and on periodic outcome
     * ticks so brief buffering/pause blips immediately break steady state.
     */
    fun sample(
        nowMs: Long,
        playing: Boolean,
        expected: Boolean,
        cumulativeDrops: Long? = null,
        counterToken: Any? = null,
    ) {
        if (!expected) {
            wasSteadyPlaying = false
            lastSampleNowMs = null
            steadyEnteredAtMs = null
            return
        }
        if (!playing) {
            if (firstFrameAtMs != null) needsResumeSettle = true
            wasSteadyPlaying = false
            lastSampleNowMs = null
            steadyEnteredAtMs = null
            snapCounter(cumulativeDrops, counterToken)
            return
        }
        if (firstFrameAtMs == null) {
            firstFrameAtMs = nowMs
            extendSettle(nowMs + startupGraceMs)
        }
        if (seeking || needsResumeSettle) {
            seeking = false
            needsResumeSettle = false
            extendSettle(nowMs + settleGraceMs)
        }
        if (nowMs < settleUntilMs) {
            wasSteadyPlaying = false
            lastSampleNowMs = null
            steadyEnteredAtMs = null
            snapCounter(cumulativeDrops, counterToken)
            return
        }
        if (!wasSteadyPlaying) {
            wasSteadyPlaying = true
            steadyEnteredAtMs = nowMs
            lastSampleNowMs = nowMs
            snapCounter(cumulativeDrops, counterToken)
            return
        }
        val prevNow = lastSampleNowMs
        if (prevNow != null) {
            steadyPlayingMs += (nowMs - prevNow).coerceIn(0L, maxTickDeltaMs)
        }
        lastSampleNowMs = nowMs
        if (cumulativeDrops != null && cumulativeDrops >= 0L) {
            usingCumulativeCounter = true
            val prevDrops = lastCumulativeDrops
            if (counterToken === lastCounterToken && prevDrops != null && cumulativeDrops >= prevDrops) {
                steadyDroppedFrames += (cumulativeDrops - prevDrops)
            }
            lastCounterToken = counterToken
            lastCumulativeDrops = cumulativeDrops
        }
    }

    /**
     * Event-based fallback for Media3's `onDroppedVideoFrames` when no live `DecoderCounters`
     * snapshot has been observed via [sample].
     */
    fun onDroppedFrames(nowMs: Long, count: Int, elapsedMs: Long = 0L) {
        if (usingCumulativeCounter || count <= 0) return
        val enteredAt = steadyEnteredAtMs ?: return
        if (!wasSteadyPlaying || seeking || nowMs < settleUntilMs) return
        if (elapsedMs > 0L && nowMs - elapsedMs < enteredAt) return
        steadyDroppedFrames += count
    }

    /**
     * Returns steady-state drops per minute (rounded to 2 decimal places) once at least
     * [minSteadyMs] of steady-state playback has accumulated, or null below that floor.
     */
    fun dropsPerMinute(): Double? {
        if (steadyPlayingMs < minSteadyMs) return null
        val raw = steadyDroppedFrames.toDouble() * 60_000.0 / steadyPlayingMs.toDouble()
        if (!raw.isFinite() || raw < 0.0) return null
        val rounded = round(raw * 100.0) / 100.0
        return if (rounded == 0.0) 0.0 else rounded
    }

    private fun extendSettle(untilMs: Long) {
        if (untilMs > settleUntilMs) settleUntilMs = untilMs
    }

    private fun snapCounter(cumulativeDrops: Long?, counterToken: Any?) {
        if (cumulativeDrops != null && cumulativeDrops >= 0L) {
            usingCumulativeCounter = true
            lastCounterToken = counterToken
            lastCumulativeDrops = cumulativeDrops
        }
    }

    companion object {
        const val STARTUP_GRACE_MS: Long = 5_000L
        const val SETTLE_GRACE_MS: Long = 5_000L
        const val MIN_STEADY_MS: Long = 30_000L
    }
}
