@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import androidx.media3.common.text.Cue
import androidx.media3.extractor.text.CuesWithTiming
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test
import java.io.IOException

/** Pure-JVM tests for event-driven speech-tick scheduling (auto-discovered by `--lane android`). */
class SpeechTickPolicyTest {

    private fun cue(startMs: Long, endMs: Long): CuesWithTiming =
        CuesWithTiming(emptyList<Cue>(), startMs * 1_000L, (endMs - startMs) * 1_000L)

    @Test
    fun nextTransitionMsReturnsExactCueStartEndAndWindowBoundaries() {
        val partial = SpeechCaptions(
            from = 4_000L,
            until = 60_000L,
            cues = listOf(cue(5_000L, 7_500L), cue(12_000L, 15_000L)),
        )
        assertEquals(4_000L, partial.nextTransitionMs(0))
        assertEquals(4_000L, partial.nextTransitionMs(3_999))
        assertEquals(5_000L, partial.nextTransitionMs(4_000))
        assertEquals(5_000L, partial.nextTransitionMs(4_999))
        assertEquals(7_500L, partial.nextTransitionMs(5_000))
        assertEquals(7_500L, partial.nextTransitionMs(7_499))
        assertEquals(12_000L, partial.nextTransitionMs(7_500))
        assertEquals(12_000L, partial.nextTransitionMs(11_999))
        assertEquals(15_000L, partial.nextTransitionMs(12_000))
        assertEquals(60_000L, partial.nextTransitionMs(15_000))
        assertEquals(60_000L, partial.nextTransitionMs(59_999))
        assertNull(partial.nextTransitionMs(60_000))
        assertNull(partial.nextTransitionMs(65_000))

        // Fractional microseconds round up to the exact millisecond where SpeechCaptions.at() flips.
        val fractional = SpeechCaptions(
            from = 0L,
            until = Long.MAX_VALUE,
            cues = listOf(CuesWithTiming(emptyList(), 5_000_100L, 2_000_400L)),
        )
        assertEquals(5_001L, fractional.nextTransitionMs(5_000L))
        assertEquals(7_001L, fractional.nextTransitionMs(5_001L))
        assertNull(fractional.nextTransitionMs(7_001L))
    }

    @Test
    fun mediaDeltaToWallDelayScalesWithSpeedAndClampsBounds() {
        assertEquals(10_000L, TimedCaptionWindows.mediaDeltaToWallDelayMs(10_000L, 1.0f))
        assertEquals(5_000L, TimedCaptionWindows.mediaDeltaToWallDelayMs(10_000L, 2.0f))
        assertEquals(20_000L, TimedCaptionWindows.mediaDeltaToWallDelayMs(10_000L, 0.5f))
        assertEquals(667L, TimedCaptionWindows.mediaDeltaToWallDelayMs(1_000L, 1.5f))
        // Defensive handling of invalid/non-positive speeds falls back to 1.0x.
        assertEquals(1_000L, TimedCaptionWindows.mediaDeltaToWallDelayMs(1_000L, 0f))
        assertEquals(1_000L, TimedCaptionWindows.mediaDeltaToWallDelayMs(1_000L, -1f))
        assertEquals(1_000L, TimedCaptionWindows.mediaDeltaToWallDelayMs(1_000L, Float.NaN))
        // Lower and upper bounds prevent hot-spinning or unbounded drift.
        assertEquals(TimedCaptionWindows.MIN_WAKE_DELAY_MS, TimedCaptionWindows.mediaDeltaToWallDelayMs(1L, 2.0f))
        assertEquals(TimedCaptionWindows.MIN_WAKE_DELAY_MS, TimedCaptionWindows.mediaDeltaToWallDelayMs(0L, 1.0f))
        assertEquals(TimedCaptionWindows.MAX_WAKE_DELAY_MS, TimedCaptionWindows.mediaDeltaToWallDelayMs(300_000L, 1.0f))
    }

    @Test
    fun nextWakeDelayHandlesPrefetchRetryPauseAndAsyncUpdates() {
        var now = 1_000L
        var updatedCount = 0
        val pending = ArrayList<(Result<SpeechCaptions>) -> Unit>()
        val windows = TimedCaptionWindows(
            clock = { now },
            onUpdated = { updatedCount++ },
            load = { _, done -> pending += done },
        )

        // Initial fetch in flight: no polling delay needed until async callback lands.
        windows.update(5_000L, 120_000L)
        assertEquals(1, pending.size)
        assertNull(windows.nextWakeDelayMs(5_000L, 120_000L, isPlaying = true))
        assertNull(windows.nextWakeDelayMs(5_000L, 120_000L, isPlaying = false))

        // Failure schedules a single 5 s retry backoff (both playing and paused).
        pending.removeAt(0)(Result.failure(IOException("502")))
        assertEquals(1, updatedCount)
        assertEquals(5_000L, windows.nextWakeDelayMs(5_000L, 120_000L, isPlaying = true))
        assertEquals(5_000L, windows.nextWakeDelayMs(5_000L, 120_000L, isPlaying = false))

        // After retry succeeds with a partial [0, 90s) window whose last cue ends at 20s:
        now += 5_000L
        windows.update(5_000L, 120_000L)
        val partial = SpeechCaptions(from = 0L, until = 90_000L, cues = listOf(cue(10_000L, 20_000L)))
        pending.removeAt(0)(Result.success(partial))
        assertEquals(2, updatedCount)

        // Playing at 5s -> exact 5s delay to cue start at 10s (2.5s at 2x).
        assertEquals(5_000L, windows.nextWakeDelayMs(5_000L, 120_000L, isPlaying = true, playbackSpeed = 1.0f))
        assertEquals(2_500L, windows.nextWakeDelayMs(5_000L, 120_000L, isPlaying = true, playbackSpeed = 2.0f))
        // Paused with covering window -> null (zero timers while paused!).
        assertNull(windows.nextWakeDelayMs(5_000L, 120_000L, isPlaying = false))
        // At 20s (after last cue in [0, 90s)): wakes at prefetch boundary 90s - 12s = 78s (58s away).
        assertEquals(58_000L, windows.nextWakeDelayMs(20_000L, 120_000L, isPlaying = true))
    }
}
