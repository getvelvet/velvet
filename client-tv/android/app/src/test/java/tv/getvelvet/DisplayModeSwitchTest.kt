@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.app.UiModeManager
import android.content.Intent
import android.content.res.Configuration
import android.media.AudioFormat
import android.media.AudioManager
import android.os.Handler
import android.os.Looper
import android.view.SurfaceView
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.decoder.DecoderInputBuffer
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.FormatHolder
import androidx.media3.exoplayer.source.SampleStream
import androidx.media3.exoplayer.audio.AudioOutputProvider
import androidx.media3.ui.AspectRatioFrameLayout
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.SocketPolicy
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowAudioTrack
import org.robolectric.shadows.ShadowSystemClock
import java.time.Duration
import java.util.concurrent.CompletableFuture
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/** Exercise the real ExoPlayer and Media3 receiver before READY, on Shield's Android version. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30])
class DisplayModeSwitchTest {
    private val context = RuntimeEnvironment.getApplication()
    private val server = MockWebServer()
    private val controller = VelvetPlaybackController(
        context, { server.url("/").toString() }, AudioOutput.STEREO_PCM,
        SurfaceView(context), AspectRatioFrameLayout(context), VelvetSubtitleView(context),
        object : VelvetPlaybackController.Listener {
            override fun onPlaybackChanged() = Unit
            override fun onMediaClosing(
                session: VelvetPlaybackController.Session,
                positionSecs: Double,
                durationSecs: Double,
                ended: Boolean,
                firstFrameRendered: Boolean,
                continuing: Boolean,
            ) = Unit
            override fun onPlaybackError(mode: VelvetPlaybackController.Mode, message: String) = Unit
            override fun onTrailerFinished() = Unit
        },
    )

    @Before
    fun start() {
        controller.prewarmPlayer()
        // Registration runs asynchronously on Media3's playback looper.
        val player = controllerField<ExoPlayer>("player")
        val registered = CountDownLatch(1)
        Handler(player.playbackLooper).post { registered.countDown() }
        assertTrue(registered.await(5, TimeUnit.SECONDS))
        openFeature()
    }

    private fun openFeature() {
        server.enqueue(MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE))
        val session = VelvetPlaybackController.Session(server.url("/movie.mp4").toString(), "Movie", "", null)
        assertTrue(controller.playMedia(session, 0.0))
        assertFalse(controller.snapshot().paused)
    }

    @After
    fun close() {
        controller.shutdown()
        server.shutdown()
    }

    @Test
    fun displayPauseIgnoresHdmiNoiseAndResumesAtTheConfiguredDeadline() {
        controller.onDisplayModeSwitchRequested(8)
        assertTrue(controller.snapshot().paused)
        val main = shadowOf(Looper.getMainLooper())
        main.idleFor(Duration.ofMillis(7_999))
        noisy()
        assertTrue(controller.snapshot().paused)
        main.idleFor(Duration.ofMillis(1))
        assertFalse(controller.snapshot().paused)
    }

    @Test
    fun switchPauseNeverOverridesTheViewerOrCrossesItems() {
        val main = shadowOf(Looper.getMainLooper())
        controller.pause()
        controller.onDisplayModeSwitchRequested(2)
        main.idleFor(Duration.ofSeconds(3))
        assertTrue(controller.snapshot().paused)
        controller.play()
        controller.onDisplayModeSwitchRequested(5)
        controller.play()
        assertFalse(controller.snapshot().paused)
        controller.pause()
        main.idleFor(Duration.ofSeconds(6))
        assertTrue(controller.snapshot().paused)
        controller.play()
        controller.onDisplayModeSwitchRequested(5)
        controller.pause()
        main.idleFor(Duration.ofSeconds(6))
        assertTrue(controller.snapshot().paused)
        controller.play()
        controller.onDisplayModeSwitchRequested(5)
        controller.stop()
        openFeature()
        controller.pause()
        main.idleFor(Duration.ofSeconds(6))
        assertTrue(controller.snapshot().paused)
    }

    @Test
    fun videoReleaseClockShiftsAgainstUnmodifiedAudio() {
        assertEquals(2_000_000L, videoReleasePositionUs(2_000_000L, 0))
        assertEquals(2_125_000L, videoReleasePositionUs(2_000_000L, 125))
        assertEquals(1_925_000L, videoReleasePositionUs(2_000_000L, -75))
        assertEquals(2_500_000L, videoReleasePositionUs(2_000_000L, Int.MAX_VALUE))
        assertEquals(1_500_000L, videoReleasePositionUs(2_000_000L, Int.MIN_VALUE))
    }

    @Test
    fun firstFrameCanOpenTheClockAndConfiguredLeadCannotTriggerAKeyframeFlush() {
        val streamStart = 3_000_000L
        assertEquals(streamStart, videoReleasePositionUs(streamStart, -500, ready = false))
        assertEquals(2_500_000L, videoReleasePositionUs(streamStart, -500, ready = true))
        assertEquals(-16_000L, keyframeEarlyUs(-516_000L, 500))
        assertTrue(keyframeEarlyUs(-1_001_000L, 500) < -500_000L)
        assertEquals(-516_000L, keyframeEarlyUs(-516_000L, -250))
    }

    @Test
    fun timedAndEmbeddedCaptionsFollowTheFrameOnBothSidesOfZero() {
        val raw = object : SampleStream {
            override fun isReady() = true
            override fun maybeThrowError() = Unit
            override fun skipData(positionUs: Long) = 0
            override fun readData(holder: FormatHolder, buffer: DecoderInputBuffer, flags: Int): Int {
                buffer.timeUs = 3_000_000L
                return C.RESULT_BUFFER_READ
            }
        }
        var delay = 0
        val stream = CaptionStream(raw) { delay }
        for (setting in listOf(0, -500, 125, 500, 0)) {
            delay = setting
            val buffer = DecoderInputBuffer(DecoderInputBuffer.BUFFER_REPLACEMENT_MODE_NORMAL)
            stream.readData(FormatHolder(), buffer, 0)
            assertEquals(3_000_000L, videoReleasePositionUs(buffer.timeUs, delay))
            assertEquals(3_000L, captionPositionMs(buffer.timeUs / 1_000, delay))
        }
    }

    @Test
    fun seekOrRemovingTheSwitchDelayTakesOverThePause() {
        controller.onDisplayModeSwitchRequested(8)
        controller.seekBy(10.0)
        assertFalse(controller.snapshot().paused)
        controller.onDisplayModeSwitchRequested(5)
        controller.onDisplayModeSwitchRequested(0)
        assertFalse(controller.snapshot().paused)
        controller.pause()
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(9))
        assertTrue(controller.snapshot().paused)
    }

    @Test
    fun togglingPlayEarlyStillIgnoresLateHdmiNoise() {
        controller.onDisplayModeSwitchRequested(8)
        controller.toggle()
        noisy()
        assertFalse(controller.snapshot().paused)
    }

    private fun noisy() {
        context.sendBroadcast(Intent(AudioManager.ACTION_AUDIO_BECOMING_NOISY))
        shadowOf(Looper.getMainLooper()).idle()
    }

    private fun <T> controllerField(name: String): T {
        @Suppress("UNCHECKED_CAST")
        return VelvetPlaybackController::class.java.getDeclaredField(name)
            .apply { isAccessible = true }.get(controller) as T
    }

    private val route: RouteHoldingOutputProvider
        get() = PcmPreferringAudioSink::class.java.getDeclaredField("route").apply { isAccessible = true }
            .get(controllerField<PcmPreferringAudioSink>("audioSinkWrapper")) as RouteHoldingOutputProvider

    @Test
    fun dtsHdMaOpensWithVelvetsAudioTrackBuffer() {
        shadowOf(context.getSystemService(UiModeManager::class.java)).currentModeType =
            Configuration.UI_MODE_TYPE_TELEVISION
        ShadowAudioTrack.addAllowedNonPcmEncoding(C.ENCODING_DTS_HD)
        ShadowAudioTrack.addDirectPlaybackSupport(
            AudioFormat.Builder().setEncoding(C.ENCODING_DTS_HD).setSampleRate(48_000)
                .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).build(),
            VelvetPlaybackController.movieAudio.platformAudioAttributes,
        )
        val dtsHdMa = Format.Builder()
            .setSampleMimeType(MimeTypes.AUDIO_DTS_HD).setChannelCount(6).setSampleRate(48_000).build()
        // A fresh player, whose audio route nothing has read yet.
        controller.release()
        controller.prewarmPlayer()
        val config = CompletableFuture<AudioOutputProvider.OutputConfig>()
        Handler(controllerField<ExoPlayer>("player").playbackLooper).post {
            runCatching {
                route.getOutputConfig(
                    AudioOutputProvider.FormatConfig.Builder(dtsHdMa)
                        .setAudioAttributes(VelvetPlaybackController.movieAudio).build(),
                )
            }.fold(config::complete, config::completeExceptionally)
        }
        assertEquals(562_500, config.get(5, TimeUnit.SECONDS).bufferSize)
    }

    /** [DisplayModeSwitchAudioTest] covers what the hold does. */
    @Test
    fun aSwitchHoldsTheAudioRouteWhetherOrNotAFeatureIsPlaying() {
        assertFalse(route.isHeld)
        // Back to the UI mode, with the next item possibly about to start.
        controller.stop()
        controller.onDisplayModeSwitchRequested()
        assertTrue(route.isHeld)
    }

    @Test
    fun repeatedHdmiDropsAreIgnoredOnlyUntilTheOriginalDeadline() {
        controller.onDisplayModeSwitchRequested()
        noisy()
        assertFalse(controller.snapshot().paused)
        ShadowSystemClock.advanceBy(Duration.ofMillis(4_999))
        noisy()
        assertFalse(controller.snapshot().paused)
        ShadowSystemClock.advanceBy(Duration.ofMillis(1))
        noisy()
        assertTrue(controller.snapshot().paused)
    }

    @Test
    fun pauseAndToggleCancelGraceEvenIfTheViewerImmediatelyPlaysAgain() {
        for (pause in listOf(controller::pause, controller::toggle)) {
            controller.onDisplayModeSwitchRequested()
            pause()
            noisy()
            assertTrue(controller.snapshot().paused)
            controller.play()
            assertFalse(controller.snapshot().paused)
            noisy()
            assertTrue(controller.snapshot().paused)
            controller.play()
        }
    }

    @Test
    fun noGraceWithoutARequestOrAfterClosingTheFeature() {
        noisy()
        assertTrue(controller.snapshot().paused)
        controller.play()
        controller.onDisplayModeSwitchRequested()
        controller.stop()
        openFeature()
        noisy()
        assertTrue(controller.snapshot().paused)
    }
}
