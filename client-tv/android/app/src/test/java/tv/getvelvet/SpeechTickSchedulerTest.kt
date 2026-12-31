@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.os.Looper
import android.view.SurfaceView
import androidx.media3.common.C
import androidx.media3.common.FlagSet
import androidx.media3.common.MediaItem
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.Player
import androidx.media3.common.TrackSelectionParameters
import androidx.media3.common.Tracks
import androidx.media3.common.text.Cue
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.ui.AspectRatioFrameLayout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.lang.reflect.Proxy
import java.util.concurrent.TimeUnit

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class VelvetPlaybackControllerSpeechTickTest {

    private class SpeechFixture {
        var item: MediaItem? = null
        var positionMs = 0L
        var durationMs = 300_000L
        var state = Player.STATE_READY
        var playWhenReady = true
        var playbackParameters = PlaybackParameters.DEFAULT
        var positionReads = 0
        var parameters = TrackSelectionParameters.DEFAULT
        private var tracks = Tracks.EMPTY

        private val player = Proxy.newProxyInstance(ExoPlayer::class.java.classLoader, arrayOf(ExoPlayer::class.java)) { _, method, args ->
            when (method.name) {
                "getCurrentMediaItem" -> item
                "getCurrentPosition" -> {
                    positionReads++
                    positionMs
                }
                "getCurrentTracks" -> tracks
                "getDuration" -> durationMs
                "getPlaybackState" -> state
                "getBufferedPosition" -> positionMs
                "isPlaying" -> state == Player.STATE_READY && playWhenReady
                "isLoading" -> state == Player.STATE_BUFFERING
                "isCurrentMediaItemSeekable" -> true
                "getPlaybackSuppressionReason" -> Player.PLAYBACK_SUPPRESSION_REASON_NONE
                "getPlayWhenReady" -> playWhenReady
                "getPlaybackParameters" -> playbackParameters
                "getVideoDecoderCounters" -> null
                "getTrackSelectionParameters" -> parameters
                "getRendererCount" -> 2
                "getRendererType" -> if (args[0] == 0) C.TRACK_TYPE_VIDEO else C.TRACK_TYPE_AUDIO
                "setTrackSelectionParameters" -> { parameters = args[0] as TrackSelectionParameters }
                "setPlayWhenReady" -> { playWhenReady = args[0] as Boolean }
                "setVideoFrameMetadataListener", "clearVideoFrameMetadataListener",
                "stop", "setAudioAttributes", "setVolume", "setSeekParameters", "prepare" -> Unit
                "seekTo" -> { positionMs = args[0] as Long }
                "setMediaItem" -> {
                    item = args[0] as MediaItem
                    positionMs = args[1] as Long
                    tracks = Tracks.EMPTY
                }
                "clearMediaItems" -> { item = null }
                "release", "removeListener", "removeAnalyticsListener" -> Unit
                else -> error("Unexpected ExoPlayer call: ${method.name}")
            }
        } as ExoPlayer

        val controller = RuntimeEnvironment.getApplication().let { context ->
            VelvetPlaybackController(
                context = context,
                brainUrl = { "http://127.0.0.1:7420" },
                audioOutput = AudioOutput.STEREO_PCM,
                videoSurface = SurfaceView(context),
                videoFrame = AspectRatioFrameLayout(context),
                subtitles = VelvetSubtitleView(context),
                listener = object : VelvetPlaybackController.Listener {
                    override fun onPlaybackChanged() = Unit
                    override fun onMediaClosing(
                        session: VelvetPlaybackController.Session,
                        positionSecs: Double,
                        durationSecs: Double,
                        ended: Boolean,
                        firstFrameRendered: Boolean,
                    ) = Unit
                    override fun onPlaybackError(mode: VelvetPlaybackController.Mode, message: String) = Unit
                    override fun onTrailerFinished() = Unit
                },
            )
        }.also {
            field("player").set(it, player)
        }

        val callbacks = field("playerListener").get(controller) as Player.Listener

        fun load() {
            assertTrue(
                controller.playMedia(
                    VelvetPlaybackController.Session("http://127.0.0.1:7420/movie.mkv", "Movie", "", context = null),
                    startPositionSecs = 0.0,
                ),
            )
            callbacks.onEvents(player, Player.Events(FlagSet.Builder().add(Player.EVENT_PLAYBACK_STATE_CHANGED).build()))
        }

        fun seekTo(newPositionMs: Long) {
            val oldPos = positionMs
            positionMs = newPositionMs
            val oldInfo = Player.PositionInfo(null, 0, item, null, 0, oldPos, oldPos, -1, -1)
            val newInfo = Player.PositionInfo(null, 0, item, null, 0, newPositionMs, newPositionMs, -1, -1)
            callbacks.onPositionDiscontinuity(oldInfo, newInfo, Player.DISCONTINUITY_REASON_SEEK)
        }

        fun setPlaying(playing: Boolean) {
            playWhenReady = playing
            callbacks.onIsPlayingChanged(playing)
        }

        fun setSpeed(speed: Float) {
            playbackParameters = PlaybackParameters(speed)
            callbacks.onPlaybackParametersChanged(playbackParameters)
        }

        fun paint(snapshot: DualCueSnapshot) {
            VelvetPlaybackController::class.java.getDeclaredMethod("handleDualCueSnapshot", DualCueSnapshot::class.java)
                .apply { isAccessible = true }
                .invoke(controller, snapshot)
        }

        fun idle(ms: Long) {
            shadowOf(Looper.getMainLooper()).idleFor(ms, TimeUnit.MILLISECONDS)
        }

        @Suppress("UNCHECKED_CAST")
        fun visibleCueTexts(): List<String> {
            val view = field("subtitles").get(controller) as VelvetSubtitleView
            val raw = VelvetSubtitleView::class.java.getDeclaredField("rawCues").apply { isAccessible = true }
                .get(view) as List<Cue>
            return raw.mapNotNull { it.text?.toString() }
        }

        private fun field(name: String) =
            VelvetPlaybackController::class.java.getDeclaredField(name).apply { isAccessible = true }
    }

    private fun sampleCaptions() = SpeechCaptions.parse(
        "WEBVTT\nNOTE velvet from=0.000 until=600.000 complete=1\n\n" +
            "00:00:01.000 --> 00:00:30.000\nFirst line\n\n" +
            "00:00:35.000 --> 00:00:45.000\nSecond line\n",
    )

    @Test
    fun parsedWebvttNextTransitionMatchesCueBoundaries() {
        val parsed = sampleCaptions()
        assertEquals(1_000L, parsed.nextTransitionMs(0L))
        assertEquals(30_000L, parsed.nextTransitionMs(1_000L))
        assertEquals(35_000L, parsed.nextTransitionMs(30_000L))
        assertEquals(45_000L, parsed.nextTransitionMs(35_000L))
        assertNull(parsed.nextTransitionMs(45_000L))
    }

    @Test
    fun zero30msPollingBetweenCuesAndExactWakeAtCueEndAndNextStart() {
        val f = SpeechFixture()
        f.load()
        f.positionMs = 5_000L
        f.controller.useTimedCaptions({ _, done -> done(Result.success(sampleCaptions())) }) {}
        f.idle(0)
        assertEquals(listOf("First line"), f.visibleCueTexts())

        // Reset read counter and advance 24.9 seconds (still inside [1s, 30s) cue): ZERO polling ticks!
        f.positionReads = 0
        f.positionMs = 29_900L
        f.idle(24_900L)
        assertEquals("Must not poll at 30 ms while idle inside a cue", 0, f.positionReads)
        assertEquals(listOf("First line"), f.visibleCueTexts())

        // Advance the final 100 ms to exact cue end (30_000 ms): exactly 1 wakeup clears the cue.
        f.positionMs = 30_000L
        f.idle(100L)
        assertEquals(1, f.positionReads)
        assertEquals(emptyList<String>(), f.visibleCueTexts())

        // Advance 4.9 seconds in the gap [30s, 35s): ZERO polling ticks!
        f.positionReads = 0
        f.positionMs = 34_900L
        f.idle(4_900L)
        assertEquals("Must not poll in gap between cues", 0, f.positionReads)

        // Advance final 100 ms to 35_000 ms: wakes once and paints Second line.
        f.positionMs = 35_000L
        f.idle(100L)
        assertEquals(1, f.positionReads)
        assertEquals(listOf("Second line"), f.visibleCueTexts())

        // Advance to 45_000 ms: clears Second line, and since complete=1 with no more cues, ZERO future ticks!
        f.positionReads = 0
        f.positionMs = 45_000L
        f.idle(10_000L)
        assertEquals(1, f.positionReads)
        assertEquals(emptyList<String>(), f.visibleCueTexts())

        f.positionReads = 0
        f.positionMs = 120_000L
        f.idle(75_000L)
        assertEquals("No wakeups after final cue of a complete window", 0, f.positionReads)
    }

    @Test
    fun delayScalesWithPlaybackSpeedAndReArmsOnSpeedChange() {
        val f = SpeechFixture()
        f.load()
        f.positionMs = 10_000L
        f.playbackParameters = PlaybackParameters(2.0f)
        f.controller.useTimedCaptions({ _, done -> done(Result.success(sampleCaptions())) }) {}
        f.idle(0)
        assertEquals(listOf("First line"), f.visibleCueTexts())

        // 20 s of media left at 2x speed -> 10_000 ms wall time.
        f.positionReads = 0
        f.positionMs = 29_800L
        f.idle(9_900L)
        assertEquals(0, f.positionReads)

        f.positionMs = 30_000L
        f.idle(100L)
        assertEquals(1, f.positionReads)
        assertEquals(emptyList<String>(), f.visibleCueTexts())

        // Now in 5 s gap [30s, 35s) at 2x speed (2500 ms wall time); slow down to 0.5x mid-gap -> 10_000 ms wall time.
        f.setSpeed(0.5f)
        f.idle(0)
        f.positionReads = 0
        f.positionMs = 34_950L
        f.idle(9_900L)
        assertEquals("Slowing speed must reschedule further out", 0, f.positionReads)

        f.positionMs = 35_000L
        f.idle(100L)
        assertEquals(1, f.positionReads)
        assertEquals(listOf("Second line"), f.visibleCueTexts())
    }

    @Test
    fun reArmsOnSeekPauseResumeRecoveryHoldAndCancelsOnTrackSwitchAndRelease() {
        val f = SpeechFixture()
        f.load()
        f.positionMs = 5_000L
        f.controller.useTimedCaptions({ _, done -> done(Result.success(sampleCaptions())) }) {}
        f.idle(0)
        assertEquals(listOf("First line"), f.visibleCueTexts())

        // Pause cancels the 25 s cue timer: zero wakeups even after 60 s paused.
        f.setPlaying(false)
        f.idle(0)
        f.positionReads = 0
        f.idle(60_000L)
        assertEquals("Paused playback must have zero polling wakeups", 0, f.positionReads)

        // Seeking while paused immediately updates cues.
        f.seekTo(36_000L)
        f.idle(0)
        assertEquals(listOf("Second line"), f.visibleCueTexts())

        // Still paused -> still zero ticks over the next 30 s.
        f.positionReads = 0
        f.idle(30_000L)
        assertEquals(0, f.positionReads)

        // Resuming immediately re-arms for the remaining 9 s until 45_000 ms.
        f.setPlaying(true)
        f.idle(0)
        f.positionReads = 0
        f.positionMs = 44_900L
        f.idle(8_900L)
        assertEquals(0, f.positionReads)
        f.positionMs = 45_000L
        f.idle(100L)
        assertEquals(1, f.positionReads)
        assertEquals(emptyList<String>(), f.visibleCueTexts())

        // Recovery hold cancels active timer; resumeHeldMedia re-arms.
        f.seekTo(5_000L)
        f.idle(0)
        assertEquals(listOf("First line"), f.visibleCueTexts())
        assertTrue(f.controller.holdMediaForRecovery())
        f.positionReads = 0
        f.idle(60_000L)
        assertEquals("Recovery hold must not run cue timers", 0, f.positionReads)
        assertTrue(f.controller.resumeHeldMedia())
        f.idle(0)

        // Switching subtitles off cancels speechTick cleanly.
        f.controller.selectSubtitle("off")
        f.positionReads = 0
        f.idle(60_000L)
        assertEquals("Track switch must cancel speechTick", 0, f.positionReads)

        // Re-enable timed captions, then release() -> cancels cleanly.
        f.controller.useTimedCaptions({ _, done -> done(Result.success(sampleCaptions())) }) {}
        f.idle(0)
        assertEquals(listOf("First line"), f.visibleCueTexts())
        f.controller.release()
        f.positionReads = 0
        f.idle(60_000L)
        assertEquals("release() must cancel speechTick", 0, f.positionReads)
    }

    @Test
    fun asyncWindowArrivalAndCompanionUpdatesWakeImmediatelyWithoutPolling() {
        val f = SpeechFixture()
        f.load()
        f.positionMs = 5_000L
        var callback: ((Result<SpeechCaptions>) -> Unit)? = null
        f.controller.useTimedCaptions({ _, done -> callback = done }) {}
        f.idle(0)
        assertEquals(emptyList<String>(), f.visibleCueTexts())

        // While the network fetch is in flight, zero polling occurs.
        f.positionReads = 0
        f.idle(5_000L)
        assertEquals("No polling while async window load is in flight", 0, f.positionReads)

        // The moment the async window completes, captions paint immediately.
        callback!!.invoke(Result.success(sampleCaptions()))
        f.idle(0)
        assertEquals(listOf("First line"), f.visibleCueTexts())

        // Companion forced cue arrival in a dialogue gap wakes and paints immediately while paused,
        // and toggling Translate off while paused clears it immediately.
        f.seekTo(32_000L)
        f.idle(0)
        assertEquals(emptyList<String>(), f.visibleCueTexts())
        f.setPlaying(false)
        f.idle(0)
        val sign = Cue.Builder().setText("EXIT").build()
        f.paint(DualCueSnapshot(emptyList(), listOf(sign), null, null, 32_000_000L))
        f.idle(0)
        assertEquals(listOf("EXIT"), f.visibleCueTexts())

        f.controller.setForcedOverlayEnabled(false)
        f.idle(0)
        assertEquals(emptyList<String>(), f.visibleCueTexts())
    }
}
