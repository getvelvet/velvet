package tv.getvelvet

import android.content.Context
import android.os.Build
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class EngineHardeningTest {

    private class RecordingListener : VelvetEngineView.Listener {
        val failedReasons = mutableListOf<String>()
        var recreatedCount = 0

        override fun onEngineCommand(json: String) {}
        override fun onEngineRecreated() { recreatedCount++ }
        override fun onEngineFailed(reason: String) { failedReasons += reason }
    }

    @Test
    fun rapidViewerSwitchEndsTheOldPlayerBeforeTheNewPlayheadAndQueueReachZig() {
        val view = VelvetEngineView(RuntimeEnvironment.getApplication(), RecordingListener())
        val calls = mutableListOf<String>()
        view.renderRequester = {}
        view.historyActionSetter = { calls += it }
        view.playbackSetter = { calls += if (it.playing) "play ${it.title}" else "stopped" }
        view.playbackQueueSetter = { calls += it }
        fun playing(title: String) = VelvetEngineView.PlaybackState(true, false, 0f, 100f, title, "")
        view.setHistoryActionJson("Ada", viewerChanged = true)
        view.setPlaybackState(playing("first"))
        view.applyViewerAndPlayback()
        assertEquals(listOf("Ada", "play first"), calls)
        calls.clear()

        view.setHistoryActionJson("Ada saved")
        view.setPlaybackState(VelvetEngineView.PlaybackState(false, false, 0f, 0f, "", ""))
        view.setHistoryActionJson("Bo", viewerChanged = true)
        view.setPlaybackQueueJson("Bo queue")
        view.setPlaybackState(playing("second"))
        view.applyViewerAndPlayback()
        assertEquals(listOf("Ada saved", "stopped", "Bo", "play second", "Bo queue"), calls)
        assertFalse(view.hasPendingOpsOrState())
    }

    @Test
    fun discoveryAppliesAfterViewerSwitchAndDropsStaleViewerDiscovery() {
        val view = VelvetEngineView(RuntimeEnvironment.getApplication(), RecordingListener())
        val calls = mutableListOf<String>()
        view.renderRequester = {}
        view.historyActionSetter = { calls += "viewer:$it" }
        view.discoverySetter = { calls += "disc:$it" }

        // Stale discovery queued before a viewer switch in the same frame must be dropped.
        view.setDiscoveryJson("stale-ada")
        view.setHistoryActionJson("Bo", viewerChanged = true)
        view.applyViewerAndPlayback()
        assertEquals(listOf("viewer:Bo"), calls)
        calls.clear()

        // Discovery queued after a viewer switch in the same frame must run AFTER the viewer reset.
        view.setHistoryActionJson("Cam", viewerChanged = true)
        view.setDiscoveryJson("cam-lib")
        view.applyViewerAndPlayback()
        assertEquals(listOf("viewer:Cam", "disc:cam-lib"), calls)
        assertFalse(view.hasPendingOpsOrState())
    }

    @Test
    fun theEngineIsToldWhichHomeIsASavedOne() {
        val view = VelvetEngineView(RuntimeEnvironment.getApplication(), RecordingListener())
        val calls = mutableListOf<Pair<String, Boolean>>()
        view.renderRequester = {}
        view.historyActionSetter = {}
        view.homeSetter = { json, cached -> calls += json to cached }
        fun runQueued() { // everything queued ahead of a viewer change runs with it
            view.setHistoryActionJson("next", viewerChanged = true)
            view.applyViewerAndPlayback()
        }

        view.setCachedHomeJson("saved")
        runQueued()
        view.setHomeJson("live")
        runQueued()
        assertEquals(listOf("saved" to true, "live" to false), calls)
        calls.clear()

        // Both before the same frame: only the live one reaches the engine.
        view.setCachedHomeJson("saved")
        view.setHomeJson("live")
        runQueued()
        assertEquals(listOf("live" to false), calls)
    }

    @Test
    fun aCatalogReadAfterWatchingNeverHidesOneTheEngineHasNotSeen() {
        val view = VelvetEngineView(RuntimeEnvironment.getApplication(), RecordingListener())
        val calls = mutableListOf<String>()
        view.renderRequester = {}
        view.discoverySetter = { calls += it }
        val quiet = """{"after_watching":true,"n":"""

        view.setDiscoveryJson("""{"n":1}""")
        view.applyViewerAndPlayback()
        view.setDiscoveryAfterWatching("""{"n":2}""")
        view.applyViewerAndPlayback()
        assertEquals(listOf("""{"n":1}""", quiet + "2}"), calls)
        calls.clear()

        // Read for another reason and not applied yet: the newer one has to say all of it.
        view.setDiscoveryJson("""{"n":3}""")
        view.setDiscoveryAfterWatching("""{"n":4}""")
        view.setDiscoveryAfterWatching("""{"n":5}""")
        view.applyViewerAndPlayback()
        assertEquals(listOf("""{"n":5}"""), calls)
    }

    @Test
    fun nativeInitFailureTriggersFallbackOnInitialInitAndDoesNotRender() {
        val listener = RecordingListener()
        val view = VelvetEngineView(RuntimeEnvironment.getApplication(), listener)
        view.renderRequester = {}
        view.shaderCacheDirSetter = {}
        view.nativeInitializer = { _, _ -> -1 }
        view.compressedArtFormatsQuerier = { error("must not query GL after failed nativeInit") }

        view.onSurfaceCreated(null, null)
        view.onSurfaceChanged(null, 1920, 1080)
        shadowOf(android.os.Looper.getMainLooper()).idle()

        assertEquals(1, listener.failedReasons.size)
        assertTrue(listener.failedReasons[0].contains("code=-1"))
        assertEquals(0, listener.recreatedCount)
    }

    @Test
    fun nativeInitFailureOnEglRecreateTriggersFallbackWithoutRecreatedCallback() {
        val listener = RecordingListener()
        val view = VelvetEngineView(RuntimeEnvironment.getApplication(), listener)
        view.renderRequester = {}
        view.shaderCacheDirSetter = {}
        view.compressedArtFormatsQuerier = { 0 }

        var nextInitCode = 0
        view.nativeInitializer = { _, _ -> nextInitCode }

        // First surface init succeeds.
        view.onSurfaceCreated(null, null)
        view.onSurfaceChanged(null, 1920, 1080)
        shadowOf(android.os.Looper.getMainLooper()).idle()
        assertTrue(listener.failedReasons.isEmpty())
        assertEquals(0, listener.recreatedCount)

        // EGL context lost and recreated, but nativeInit fails with error code 2.
        nextInitCode = 2
        view.onSurfaceCreated(null, null)
        view.onSurfaceChanged(null, 1920, 1080)
        shadowOf(android.os.Looper.getMainLooper()).idle()

        assertEquals(1, listener.failedReasons.size)
        assertTrue(listener.failedReasons[0].contains("EGL recreate"))
        assertTrue(listener.failedReasons[0].contains("code=2"))
        assertEquals(0, listener.recreatedCount)
    }

    @Test
    fun hasPendingOpsOrStateIncludesBrainUpdateDirtyAndVideoGeometryDirty() {
        val listener = RecordingListener()
        val view = VelvetEngineView(RuntimeEnvironment.getApplication(), listener)
        view.renderRequester = {}
        assertFalse(view.hasPendingOpsOrState())

        view.setBrainUpdateJson("""{"current_version":"0.2.0","update_available":false}""")
        assertTrue("brainUpdateDirty must mark pending state", view.hasPendingOpsOrState())

        val view2 = VelvetEngineView(RuntimeEnvironment.getApplication(), listener)
        view2.renderRequester = {}
        assertFalse(view2.hasPendingOpsOrState())

        view2.setVideoGeometryJson("""{"aspect":2.39,"fit":"fit"}""")
        assertTrue("videoGeometryDirty must mark pending state", view2.hasPendingOpsOrState())
    }

    @Test
    fun resetAllSettingsClearsCachedCodecFingerprintAndMask() {
        val app = RuntimeEnvironment.getApplication()
        val prefs = app.getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE)
        prefs.edit()
            .putString("codec_cache_fingerprint", Build.FINGERPRINT)
            .putInt("codec_cache_mask", 1)
            .commit()

        val controller = Robolectric.buildActivity(MainActivity::class.java).create()
        try {
            val activity = controller.get()
            // Invoke reset_settings via the engine command handler.
            activity.onEngineCommand("""{"cmd":"reset_settings"}""")
            // Because reset_settings clears the cache before rebuilding the profile, a fresh probe ran.
            // Verify stale mask was cleared if Build.FINGERPRINT was blank or re-probed cleanly.
            val method = MainActivity::class.java.getDeclaredMethod("resetAllSettings")
            method.isAccessible = true
            // Clear fingerprint cache check: seed an unmistakable sentinel mask (bit 16 hi10pHw = true on API 28,
            // impossible from a real API 28 probe) and verify resetAllSettings wipes & replaces it.
            prefs.edit()
                .putString("codec_cache_fingerprint", Build.FINGERPRINT)
                .putInt("codec_cache_mask", 16)
                .commit()
            method.invoke(activity)
            val maskAfter = prefs.getInt("codec_cache_mask", -1)
            assertTrue(
                "resetAllSettings must clear stale codec cache so hi10pHw sentinel is gone",
                maskAfter == -1 || (maskAfter and 16) == 0,
            )
        } finally {
            controller.destroy()
        }
    }

    @Test
    fun playbackControllerShutdownDoesNotInstantiateLazyMkvIgnitionWhenIdle() {
        val app = RuntimeEnvironment.getApplication()
        val videoSurface = android.view.SurfaceView(app)
        val videoFrame = androidx.media3.ui.AspectRatioFrameLayout(app)
        val subtitles = VelvetSubtitleView(app)
        val controller = VelvetPlaybackController(
            context = app,
            brainUrl = { "http://127.0.0.1:7420" },
            audioOutput = AudioOutput.STEREO_PCM,
            videoSurface = videoSurface,
            videoFrame = videoFrame,
            subtitles = subtitles,
            listener = object : VelvetPlaybackController.Listener {
                override fun onPlaybackChanged() {}
                override fun onMediaClosing(
                    session: VelvetPlaybackController.Session,
                    positionSecs: Double,
                    durationSecs: Double,
                    ended: Boolean,
                    firstFrameRendered: Boolean,
                    continuing: Boolean,
                ) {}
                override fun onPlaybackError(mode: VelvetPlaybackController.Mode, message: String) {}
                override fun onTrailerFinished() {}
            },
        )
        assertFalse(controller.isMkvIgnitionInitialized())
        controller.shutdown()
        assertFalse("shutdown() on an idle controller must not trigger lazy mkvIgnition init", controller.isMkvIgnitionInitialized())
    }
}
