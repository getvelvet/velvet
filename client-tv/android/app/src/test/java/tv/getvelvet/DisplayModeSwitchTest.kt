@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.content.Intent
import android.media.AudioManager
import android.os.Handler
import android.os.Looper
import android.view.SurfaceView
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.ui.AspectRatioFrameLayout
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.SocketPolicy
import org.junit.After
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowSystemClock
import java.time.Duration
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
            ) = Unit
            override fun onPlaybackError(mode: VelvetPlaybackController.Mode, message: String) = Unit
            override fun onTrailerFinished() = Unit
        },
    )

    @Before
    fun start() {
        controller.prewarmPlayer()
        // Registration runs asynchronously on Media3's playback looper.
        val player = VelvetPlaybackController::class.java.getDeclaredField("player")
            .apply { isAccessible = true }.get(controller) as ExoPlayer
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

    private fun noisy() {
        context.sendBroadcast(Intent(AudioManager.ACTION_AUDIO_BECOMING_NOISY))
        shadowOf(Looper.getMainLooper()).idle()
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
