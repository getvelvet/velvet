@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.os.Looper
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.Player
import androidx.media3.common.text.Cue
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.util.concurrent.TimeUnit

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class SpeechTickSchedulerTest {

    private fun playingFixture(): VolumeLevelingControllerTest.PlaybackFixture =
        VolumeLevelingControllerTest.PlaybackFixture().apply {
            durationMs = 300_000L
            load()
            events(Player.STATE_READY)
            playWhenReady = true
        }

    private fun idle(ms: Long) {
        shadowOf(Looper.getMainLooper()).idleFor(ms, TimeUnit.MILLISECONDS)
    }

    private fun sampleCaptions() = SpeechCaptions.parse(
        "WEBVTT\nNOTE velvet from=0.000 until=600.000 complete=1\n\n" +
            "00:00:01.000 --> 00:00:30.000\nFirst line\n\n" +
            "00:00:35.000 --> 00:00:45.000\nSecond line\n",
    )

    @Test
    fun zero30msPollingBetweenCuesAndExactWakeAtCueEndAndNextStart() {
        val f = playingFixture()
        f.positionMs = 5_000L
        f.controller.useTimedCaptions({ _, done -> done(Result.success(sampleCaptions())) }) {}
        idle(0)
        assertEquals(listOf("First line"), f.visibleCueTexts())

        // Reset read counter and advance 24.9 seconds (still inside [1s, 30s) cue): ZERO polling ticks!
        f.positionReads = 0
        f.positionMs = 29_900L
        idle(24_900L)
        assertEquals("Must not poll at 30 ms while idle inside a cue", 0, f.positionReads)
        assertEquals(listOf("First line"), f.visibleCueTexts())

        // Advance the final 100 ms to exact cue end (30_000 ms): exactly 1 wakeup clears the cue.
        f.positionMs = 30_000L
        idle(100L)
        assertEquals(1, f.positionReads)
        assertEquals(emptyList<String>(), f.visibleCueTexts())

        // Advance 4.9 seconds in the gap [30s, 35s): ZERO polling ticks!
        f.positionReads = 0
        f.positionMs = 34_900L
        idle(4_900L)
        assertEquals("Must not poll in gap between cues", 0, f.positionReads)

        // Advance final 100 ms to 35_000 ms: wakes once and paints Second line.
        f.positionMs = 35_000L
        idle(100L)
        assertEquals(1, f.positionReads)
        assertEquals(listOf("Second line"), f.visibleCueTexts())

        // Advance to 45_000 ms: clears Second line, and since complete=1 with no more cues, ZERO future ticks!
        f.positionReads = 0
        f.positionMs = 45_000L
        idle(10_000L)
        assertEquals(1, f.positionReads)
        assertEquals(emptyList<String>(), f.visibleCueTexts())

        f.positionReads = 0
        f.positionMs = 120_000L
        idle(75_000L)
        assertEquals("No wakeups after final cue of a complete window", 0, f.positionReads)
    }

    @Test
    fun delayScalesWithPlaybackSpeedAndReArmsOnSpeedChange() {
        val f = playingFixture()
        f.positionMs = 10_000L
        f.playbackParameters = PlaybackParameters(2.0f)
        f.controller.useTimedCaptions({ _, done -> done(Result.success(sampleCaptions())) }) {}
        idle(0)
        assertEquals(listOf("First line"), f.visibleCueTexts())

        // 20 s of media left at 2x speed -> 10_000 ms wall time.
        f.positionReads = 0
        f.positionMs = 29_800L
        idle(9_900L)
        assertEquals(0, f.positionReads)

        f.positionMs = 30_000L
        idle(100L)
        assertEquals(1, f.positionReads)
        assertEquals(emptyList<String>(), f.visibleCueTexts())

        // Now in 5 s gap [30s, 35s) at 2x speed (2500 ms wall time); slow down to 0.5x mid-gap -> 10_000 ms wall time.
        f.setSpeed(0.5f)
        idle(0)
        f.positionReads = 0
        f.positionMs = 34_950L
        idle(9_900L)
        assertEquals("Slowing speed must reschedule further out", 0, f.positionReads)

        f.positionMs = 35_000L
        idle(100L)
        assertEquals(1, f.positionReads)
        assertEquals(listOf("Second line"), f.visibleCueTexts())
    }

    @Test
    fun seekIntoBufferingPaintsNewCueBeforeStateReady() {
        val f = playingFixture()
        f.positionMs = 5_000L
        f.controller.useTimedCaptions({ _, done -> done(Result.success(sampleCaptions())) }) {}
        idle(0)
        assertEquals(listOf("First line"), f.visibleCueTexts())

        // Media3 fires onPositionDiscontinuity(SEEK) then synchronously onIsPlayingChanged(false)
        // when a seek enters STATE_BUFFERING in the same turn, before the looper drains.
        f.state = Player.STATE_BUFFERING
        f.seekToPosition(36_000L)
        f.callbacks.onIsPlayingChanged(false)

        idle(0)
        assertEquals("New cue at seek target must paint before STATE_READY", listOf("Second line"), f.visibleCueTexts())

        // While buffering, no playing timer runs.
        f.positionReads = 0
        idle(30_000L)
        assertEquals(0, f.positionReads)
    }

    @Test
    fun internalPositionDiscontinuityReArmsSpeechTick() {
        val f = playingFixture()
        f.positionMs = 5_000L
        f.controller.useTimedCaptions({ _, done -> done(Result.success(sampleCaptions())) }) {}
        idle(0)
        assertEquals(listOf("First line"), f.visibleCueTexts())

        // Internal discontinuity (e.g. track reselection) jumps to 36 s and must repaint & re-arm for 45 s.
        f.seekToPosition(36_000L, reason = Player.DISCONTINUITY_REASON_INTERNAL)
        idle(0)
        assertEquals(listOf("Second line"), f.visibleCueTexts())

        f.positionReads = 0
        f.positionMs = 44_900L
        idle(8_900L)
        assertEquals(0, f.positionReads)

        f.positionMs = 45_000L
        idle(100L)
        assertEquals(1, f.positionReads)
        assertEquals(emptyList<String>(), f.visibleCueTexts())
    }

    @Test
    fun reArmsOnSeekPauseResumeRecoveryHoldAndCancelsOnTrackSwitchAndRelease() {
        val f = playingFixture()
        f.positionMs = 5_000L
        f.controller.useTimedCaptions({ _, done -> done(Result.success(sampleCaptions())) }) {}
        idle(0)
        assertEquals(listOf("First line"), f.visibleCueTexts())

        // Pause cancels the 25 s cue timer: zero wakeups even after 60 s paused.
        f.setPlaying(false)
        idle(0)
        f.positionReads = 0
        idle(60_000L)
        assertEquals("Paused playback must have zero polling wakeups", 0, f.positionReads)

        // Seeking while paused immediately updates cues.
        f.seekToPosition(36_000L)
        idle(0)
        assertEquals(listOf("Second line"), f.visibleCueTexts())

        // Still paused -> still zero ticks over the next 30 s.
        f.positionReads = 0
        idle(30_000L)
        assertEquals(0, f.positionReads)

        // Resuming immediately re-arms for the remaining 9 s until 45_000 ms.
        f.setPlaying(true)
        idle(0)
        f.positionReads = 0
        f.positionMs = 44_900L
        idle(8_900L)
        assertEquals(0, f.positionReads)
        f.positionMs = 45_000L
        idle(100L)
        assertEquals(1, f.positionReads)
        assertEquals(emptyList<String>(), f.visibleCueTexts())

        // Recovery hold cancels active timer; resumeHeldMedia re-arms.
        f.seekToPosition(5_000L)
        idle(0)
        assertEquals(listOf("First line"), f.visibleCueTexts())
        assertTrue(f.controller.holdMediaForRecovery())
        idle(0)
        f.positionReads = 0
        idle(60_000L)
        assertEquals("Recovery hold must not run cue timers", 0, f.positionReads)
        assertTrue(f.controller.resumeHeldMedia())
        idle(0)

        // Switching subtitles off cancels speechTick cleanly.
        f.controller.selectSubtitle("off")
        f.positionReads = 0
        idle(60_000L)
        assertEquals("Track switch must cancel speechTick", 0, f.positionReads)

        // Re-enable timed captions, then release() -> cancels cleanly.
        f.controller.useTimedCaptions({ _, done -> done(Result.success(sampleCaptions())) }) {}
        idle(0)
        assertEquals(listOf("First line"), f.visibleCueTexts())
        f.controller.release()
        f.positionReads = 0
        idle(60_000L)
        assertEquals("release() must cancel speechTick", 0, f.positionReads)
    }

    @Test
    fun asyncWindowArrivalAndCompanionUpdatesWakeImmediatelyWithoutPolling() {
        val f = playingFixture()
        f.positionMs = 5_000L
        var callback: ((Result<SpeechCaptions>) -> Unit)? = null
        f.controller.useTimedCaptions({ _, done -> callback = done }) {}
        idle(0)
        assertEquals(emptyList<String>(), f.visibleCueTexts())

        // While the network fetch is in flight, zero polling occurs.
        f.positionReads = 0
        idle(5_000L)
        assertEquals("No polling while async window load is in flight", 0, f.positionReads)

        // The moment the async window completes, captions paint immediately.
        callback!!.invoke(Result.success(sampleCaptions()))
        idle(0)
        assertEquals(listOf("First line"), f.visibleCueTexts())

        // Companion forced cue arrival in a dialogue gap wakes and paints immediately while paused,
        // and toggling Translate off while paused clears it immediately.
        f.seekToPosition(32_000L)
        idle(0)
        assertEquals(emptyList<String>(), f.visibleCueTexts())
        f.setPlaying(false)
        idle(0)
        val sign = Cue.Builder().setText("EXIT").build()
        f.paint(DualCueSnapshot(emptyList(), listOf(sign), null, null, 32_000_000L))
        idle(0)
        assertEquals(listOf("EXIT"), f.visibleCueTexts())

        f.controller.setForcedOverlayEnabled(false)
        idle(0)
        assertEquals(emptyList<String>(), f.visibleCueTexts())
    }
}
