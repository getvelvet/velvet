package tv.getvelvet

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class SteadyDropRateTrackerTest {
    private val counterA = Any()
    private val counterB = Any()

    @Test
    fun startupDropsAreExcludedAndZeroSteadyDropsEmitsZeroAfterFloor() {
        val tracker = SteadyDropRateTracker()
        tracker.onFirstFrame(0L, cumulativeDrops = 0L, counterToken = counterA)

        // Heavy startup warm-up drops inside the 5s grace window.
        tracker.sample(1_000L, playing = true, expected = true, cumulativeDrops = 18L, counterToken = counterA)
        tracker.sample(4_999L, playing = true, expected = true, cumulativeDrops = 48L, counterToken = counterA)

        // Entering steady state at 5_000ms snaps the baseline to 48.
        tracker.sample(5_000L, playing = true, expected = true, cumulativeDrops = 48L, counterToken = counterA)
        assertEquals(0L, tracker.steadyPlayingMs)
        assertEquals(0L, tracker.steadyDroppedFrames)
        assertNull(tracker.dropsPerMinute())

        // 29.999s of steady playback is still below the 30s floor.
        var t = 5_000L
        repeat(29) {
            t += 1_000L
            tracker.sample(t, playing = true, expected = true, cumulativeDrops = 48L, counterToken = counterA)
        }
        tracker.sample(34_999L, playing = true, expected = true, cumulativeDrops = 48L, counterToken = counterA)
        assertEquals(29_999L, tracker.steadyPlayingMs)
        assertNull(tracker.dropsPerMinute())

        // Crossing 30s steady playback with zero steady drops emits 0.0 (never null).
        tracker.sample(35_000L, playing = true, expected = true, cumulativeDrops = 48L, counterToken = counterA)
        assertEquals(30_000L, tracker.steadyPlayingMs)
        assertEquals(0L, tracker.steadyDroppedFrames)
        assertEquals(0.0, tracker.dropsPerMinute()!!, 0.0)
    }

    @Test
    fun seekAndPostSeekSettleDropsAreExcludedWhileCumulativeTelemetryKeepsTotal() {
        val tracker = SteadyDropRateTracker()
        val telemetry = PlaybackTelemetryTracker("hdmi_earc")
        telemetry.startItem()

        var drops = 0L
        tracker.onFirstFrame(0L, cumulativeDrops = drops, counterToken = counterA)

        // 20 drops during startup grace.
        drops += 20L
        telemetry.onDroppedFrames(20)
        tracker.sample(3_000L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)
        tracker.sample(5_000L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)

        // 20s of clean steady playback.
        for (sec in 6L..25L) {
            tracker.sample(sec * 1_000L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)
        }
        assertEquals(20_000L, tracker.steadyPlayingMs)

        // Seek #1 at 26s: 40 drops during seek buffering + 30 drops during 5s post-seek settle.
        tracker.onSeek(26_000L, cumulativeDrops = drops, counterToken = counterA)
        drops += 40L
        telemetry.onDroppedFrames(40)
        tracker.sample(28_000L, playing = false, expected = true, cumulativeDrops = drops, counterToken = counterA)

        // Playback resumes at 29s -> post-seek 5s settle runs until 34s.
        tracker.sample(29_000L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)
        drops += 30L
        telemetry.onDroppedFrames(30)
        tracker.sample(33_999L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)
        assertEquals(20_000L, tracker.steadyPlayingMs)
        assertEquals(0L, tracker.steadyDroppedFrames)

        // Steady resumes at 34s; another seek at 40s adds 46 drops (total 136 like issue #145).
        for (sec in 34L..39L) {
            tracker.sample(sec * 1_000L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)
        }
        tracker.onSeek(40_000L, cumulativeDrops = drops, counterToken = counterA)
        drops += 46L
        telemetry.onDroppedFrames(46)
        tracker.sample(41_000L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)
        tracker.sample(45_999L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)

        // Steady resumes at 46s for 15 more seconds -> total steady = 20 + 5 + 15 = 40s.
        for (sec in 46L..61L) {
            tracker.sample(sec * 1_000L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)
        }
        assertEquals(40_000L, tracker.steadyPlayingMs)
        assertEquals(0L, tracker.steadyDroppedFrames)
        assertEquals(0.0, tracker.dropsPerMinute()!!, 0.0)
        assertEquals(136L, telemetry.current().droppedFrames)
    }

    @Test
    fun pausedSeekStartsPostSeekSettleWhenPlaybackResumes() {
        val tracker = SteadyDropRateTracker()
        tracker.onFirstFrame(0L, cumulativeDrops = 0L, counterToken = counterA)
        tracker.sample(5_000L, playing = true, expected = true, cumulativeDrops = 0L, counterToken = counterA)
        for (sec in 6L..20L) {
            tracker.sample(sec * 1_000L, playing = true, expected = true, cumulativeDrops = 0L, counterToken = counterA)
        }

        // Pause at 20s, seek at 21s, stay paused for 10s, then resume at 31s.
        tracker.sample(20_500L, playing = false, expected = true, cumulativeDrops = 0L, counterToken = counterA)
        tracker.onSeek(21_000L, cumulativeDrops = 0L, counterToken = counterA)
        tracker.sample(31_000L, playing = true, expected = true, cumulativeDrops = 10L, counterToken = counterA)
        // Drops at 34s (within 5s of resuming at 31s) must be excluded.
        tracker.sample(34_000L, playing = true, expected = true, cumulativeDrops = 35L, counterToken = counterA)
        // Steady starts again at 36s.
        for (sec in 36L..56L) {
            tracker.sample(sec * 1_000L, playing = true, expected = true, cumulativeDrops = 35L, counterToken = counterA)
        }
        assertEquals(35_000L, tracker.steadyPlayingMs)
        assertEquals(0L, tracker.steadyDroppedFrames)
        assertEquals(0.0, tracker.dropsPerMinute()!!, 0.0)
    }

    @Test
    fun pauseBufferingAndDiscontinuitiesExcludeDropsAndTime() {
        val tracker = SteadyDropRateTracker()
        tracker.onFirstFrame(0L, cumulativeDrops = 0L, counterToken = counterA)
        tracker.sample(5_000L, playing = true, expected = true, cumulativeDrops = 0L, counterToken = counterA)

        // 15s steady with 10 drops.
        var drops = 0L
        for (sec in 6L..20L) {
            if (sec <= 15L) drops += 1L
            tracker.sample(sec * 1_000L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)
        }
        assertEquals(15_000L, tracker.steadyPlayingMs)
        assertEquals(10L, tracker.steadyDroppedFrames)

        // Brief buffering blip + drops during buffer and resume settle.
        drops += 25L
        tracker.sample(20_500L, playing = false, expected = true, cumulativeDrops = drops, counterToken = counterA)
        tracker.sample(21_000L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)
        drops += 15L
        tracker.sample(25_500L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)

        // Display mode switch at 26s extends settle to 31s.
        tracker.onDiscontinuity(26_000L, cumulativeDrops = drops, counterToken = counterA)
        drops += 12L
        tracker.sample(30_000L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)

        // Wrong/unexpected item does not accumulate time or drops.
        drops += 50L
        tracker.sample(32_000L, playing = true, expected = false, cumulativeDrops = drops, counterToken = counterA)

        // Steady resumes at 33s for 15s with 10 more drops (total 20 drops in 30s = 40.0/min).
        tracker.sample(33_000L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)
        for (sec in 34L..48L) {
            if (sec <= 43L) drops += 1L
            tracker.sample(sec * 1_000L, playing = true, expected = true, cumulativeDrops = drops, counterToken = counterA)
        }
        assertEquals(30_000L, tracker.steadyPlayingMs)
        assertEquals(20L, tracker.steadyDroppedFrames)
        assertEquals(40.0, tracker.dropsPerMinute()!!, 0.0)
    }

    @Test
    fun steadyDropsRateComputesAccurateRoundedDropsPerMin() {
        val tracker = SteadyDropRateTracker()
        tracker.onFirstFrame(0L, cumulativeDrops = 0L, counterToken = counterA)
        tracker.sample(5_000L, playing = true, expected = true, cumulativeDrops = 0L, counterToken = counterA)

        // 45s of steady playback with 35 drops => 35 * 60 / 45 = 46.6666... => 46.67 drops/min.
        for (sec in 6L..50L) {
            val cumulative = if (sec <= 40L) (sec - 5L) else 35L
            tracker.sample(sec * 1_000L, playing = true, expected = true, cumulativeDrops = cumulative, counterToken = counterA)
        }
        assertEquals(45_000L, tracker.steadyPlayingMs)
        assertEquals(35L, tracker.steadyDroppedFrames)
        assertEquals(46.67, tracker.dropsPerMinute()!!, 0.0)
    }

    @Test
    fun decoderCounterReplacementDoesNotProduceNegativeOrSpuriousDrops() {
        val tracker = SteadyDropRateTracker()
        tracker.onFirstFrame(0L, cumulativeDrops = 100L, counterToken = counterA)
        tracker.sample(5_000L, playing = true, expected = true, cumulativeDrops = 100L, counterToken = counterA)

        for (sec in 6L..20L) {
            tracker.sample(sec * 1_000L, playing = true, expected = true, cumulativeDrops = 105L, counterToken = counterA)
        }
        assertEquals(5L, tracker.steadyDroppedFrames)

        // New DecoderCounters object starts at 0 (or lower count); baseline snaps cleanly.
        tracker.sample(21_000L, playing = true, expected = true, cumulativeDrops = 0L, counterToken = counterB)
        for (sec in 22L..36L) {
            tracker.sample(sec * 1_000L, playing = true, expected = true, cumulativeDrops = 10L, counterToken = counterB)
        }
        assertEquals(31_000L, tracker.steadyPlayingMs)
        assertEquals(15L, tracker.steadyDroppedFrames)
        assertEquals(29.03, tracker.dropsPerMinute()!!, 0.0)
    }

    @Test
    fun clockJumpsAreClampedToMaxTickDelta() {
        val tracker = SteadyDropRateTracker()
        tracker.onFirstFrame(0L, cumulativeDrops = 0L, counterToken = counterA)
        tracker.sample(5_000L, playing = true, expected = true, cumulativeDrops = 0L, counterToken = counterA)

        // A single 60-second jump counts at most MAX_TICK_DELTA_MS (5s), never reaching the 30s floor.
        tracker.sample(65_000L, playing = true, expected = true, cumulativeDrops = 10L, counterToken = counterA)
        assertEquals(PlaybackOutcomePolicy.MAX_TICK_DELTA_MS, tracker.steadyPlayingMs)
        assertNull(tracker.dropsPerMinute())
    }

    @Test
    fun eventFallbackCountsSteadyBatchesOnlyAndNeverDoubleCountsCounterMode() {
        val eventTracker = SteadyDropRateTracker()
        eventTracker.onFirstFrame(0L)
        eventTracker.onDroppedFrames(nowMs = 3_000L, count = 25, elapsedMs = 1_000L) // startup grace
        eventTracker.sample(5_000L, playing = true, expected = true)
        // Batch started at 4_000ms (inside startup grace) -> excluded.
        eventTracker.onDroppedFrames(nowMs = 6_000L, count = 40, elapsedMs = 2_000L)
        // Pure steady batch: [10_000, 12_000] >= 5_000 -> counted.
        eventTracker.sample(10_000L, playing = true, expected = true)
        eventTracker.sample(12_000L, playing = true, expected = true)
        eventTracker.onDroppedFrames(nowMs = 12_000L, count = 20, elapsedMs = 2_000L)
        for (t in 15_000L..40_000L step 5_000L) {
            eventTracker.sample(t, playing = true, expected = true)
        }
        assertEquals(35_000L, eventTracker.steadyPlayingMs)
        assertEquals(20L, eventTracker.steadyDroppedFrames)
        assertEquals(34.29, eventTracker.dropsPerMinute()!!, 0.0)

        // Counter mode ignores onDroppedFrames so frames are never double-counted.
        val counterTracker = SteadyDropRateTracker()
        counterTracker.onFirstFrame(0L, cumulativeDrops = 0L, counterToken = counterA)
        counterTracker.sample(5_000L, playing = true, expected = true, cumulativeDrops = 0L, counterToken = counterA)
        for (sec in 6L..35L) {
            counterTracker.sample(sec * 1_000L, playing = true, expected = true, cumulativeDrops = 15L, counterToken = counterA)
        }
        counterTracker.onDroppedFrames(nowMs = 20_000L, count = 15, elapsedMs = 1_000L)
        assertEquals(15L, counterTracker.steadyDroppedFrames)
        assertEquals(30.0, counterTracker.dropsPerMinute()!!, 0.0)
    }

    @Test
    fun resetClearsStateForNewSession() {
        val tracker = SteadyDropRateTracker()
        tracker.onFirstFrame(0L, cumulativeDrops = 0L, counterToken = counterA)
        tracker.sample(5_000L, playing = true, expected = true, cumulativeDrops = 0L, counterToken = counterA)
        for (sec in 6L..35L) {
            tracker.sample(sec * 1_000L, playing = true, expected = true, cumulativeDrops = 30L, counterToken = counterA)
        }
        assertEquals(60.0, tracker.dropsPerMinute()!!, 0.0)

        tracker.reset()
        assertEquals(0L, tracker.steadyPlayingMs)
        assertEquals(0L, tracker.steadyDroppedFrames)
        assertNull(tracker.dropsPerMinute())

        // Fresh session has its own 5s startup grace and 30s floor.
        tracker.onFirstFrame(100_000L, cumulativeDrops = 0L, counterToken = counterB)
        tracker.sample(104_000L, playing = true, expected = true, cumulativeDrops = 50L, counterToken = counterB)
        tracker.sample(105_000L, playing = true, expected = true, cumulativeDrops = 50L, counterToken = counterB)
        for (sec in 106L..135L) {
            tracker.sample(sec * 1_000L, playing = true, expected = true, cumulativeDrops = 50L, counterToken = counterB)
        }
        assertEquals(0.0, tracker.dropsPerMinute()!!, 0.0)
    }
}
