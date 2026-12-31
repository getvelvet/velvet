package tv.getvelvet

import android.opengl.GLSurfaceView
import android.os.Build
import android.os.Looper
import android.view.View
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.time.Duration

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30])
class SurfaceControlHidingTest {

    private class Harness(
        sdkInt: Int? = null,
        attached: Boolean = true,
        applierResult: ((Boolean) -> Boolean)? = { true },
    ) {
        val commands = mutableListOf<String>()
        val failedReasons = mutableListOf<String>()
        val visibilityEvents = mutableListOf<Boolean>()
        val dpadEvents = mutableListOf<Pair<Int, Boolean>>()
        var renderRequests = 0
        var nextFrameStatus = 0
        var attachedState = attached
        var applier: ((Boolean) -> Boolean)? = applierResult

        val view = VelvetEngineView(
            RuntimeEnvironment.getApplication(),
            object : VelvetEngineView.Listener {
                override fun onEngineCommand(json: String) { commands += json }
                override fun onEngineRecreated() = Unit
                override fun onEngineFailed(reason: String) { failedReasons += reason }
            },
        ).apply {
            renderRequester = { renderRequests++ }
            if (sdkInt != null) sdkIntProvider = { sdkInt }
            surfaceAttachedProvider = { attachedState }
            if (applierResult != null) {
                surfaceVisibilityApplier = { visible ->
                    visibilityEvents += visible
                    applier!!.invoke(visible)
                }
            }
            shaderCacheDirSetter = {}
            nativeInitializer = { _, _ -> 0 }
            compressedArtFormatsQuerier = { 0 }
            frameRunner = {}
            navSoundPoller = { 0 }
            frameStatusPoller = { nextFrameStatus }
            commandPoller = { null }
            dpadSender = { code, repeat -> dpadEvents += code to repeat }
            playbackSetter = {}
            playbackQueueSetter = {}
            discoverySetter = {}
            historyActionSetter = {}
        }

        fun initAndCreateSurface() {
            view.surfaceCreated(view.holder)
            view.onSurfaceCreated(null, null)
            view.onSurfaceChanged(null, 1920, 1080)
            idle(0)
            assertTrue("Unexpected engine failure: $failedReasons", failedReasons.isEmpty())
        }

        fun drawFrame(status: Int) {
            nextFrameStatus = status
            view.onDrawFrame(null)
            assertTrue("Unexpected engine failure during frame: $failedReasons", failedReasons.isEmpty())
        }

        fun idle(ms: Long) {
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(ms))
        }
    }

    @Test
    fun api29HidesSurfaceAfterTransparentIdleSettlesAndNeverUsesViewGoneOrInvisible() {
        val h = Harness()
        h.initAndCreateSurface()
        assertEquals(GLSurfaceView.RENDERMODE_WHEN_DIRTY, h.view.renderMode)
        assertEquals(View.VISIBLE, h.view.visibility)
        assertFalse(h.view.surfaceHidden)

        // Active OSD frame keeps surface visible.
        h.drawFrame(EngineRenderPolicy.STATUS_NEEDS_NEXT_FRAME)
        h.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS * 2)
        assertTrue(h.visibilityEvents.isEmpty())
        assertFalse(h.view.surfaceHidden)

        // OSD fade finishes -> transparentIdle settles.
        h.drawFrame(EngineRenderPolicy.STATUS_TRANSPARENT_IDLE)
        // Before settle delay completes, surface is still visible (lets eglSwapBuffers latch).
        h.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS / 2)
        assertTrue(h.visibilityEvents.isEmpty())
        assertFalse(h.view.surfaceHidden)

        // Once settle elapses, SurfaceControl is hidden while View stays View.VISIBLE.
        h.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS)
        assertEquals(listOf(false), h.visibilityEvents)
        assertTrue(h.view.surfaceHidden)
        assertEquals("GLSurfaceView must NEVER become GONE or INVISIBLE", View.VISIBLE, h.view.visibility)
    }

    @Test
    fun aDeferredGpuReleaseRunsAfterTheHideStateResetsAndLeavesItAlone() {
        val h = Harness(sdkInt = 34)
        h.initAndCreateSurface()
        h.drawFrame(EngineRenderPolicy.STATUS_TRANSPARENT_IDLE)
        h.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS * 2)
        assertTrue(h.view.surfaceHidden)

        h.view.onPause()
        assertEquals(listOf(false, true), h.visibilityEvents)
        val pauseCycle = h.view.contextBouncer
        var cycles = 0
        h.view.contextBouncer = {
            cycles++
            pauseCycle()
        }
        var released = 0
        h.view.releaseGpu { released++ }
        assertEquals("waits for the surface", 0, cycles)

        val renders = h.renderRequests
        h.view.surfaceDestroyed(h.view.holder)
        h.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS * 2)

        assertEquals(1, cycles)
        assertEquals(1, released)
        assertFalse(h.view.surfaceHidden)
        assertEquals("the cycle is GLSurfaceView's own: no show or hide", listOf(false, true), h.visibilityEvents)
        assertEquals("and no render request", renders, h.renderRequests)
    }

    @Test
    @Config(sdk = [25, 28])
    fun apiBelow29NeverHidesSurfaceControlAndLoadsCleanlyWithoutSurfaceControlClasses() {
        assertTrue(Build.VERSION.SDK_INT < Build.VERSION_CODES.Q)
        // Uses real Build.VERSION.SDK_INT and real default SurfaceControl applier wiring.
        val h = Harness(sdkInt = null, applierResult = null)
        h.initAndCreateSurface()

        h.drawFrame(EngineRenderPolicy.STATUS_TRANSPARENT_IDLE)
        h.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS * 4)

        assertFalse("API ${Build.VERSION.SDK_INT} must never mark surfaceHidden", h.view.surfaceHidden)
        assertEquals(View.VISIBLE, h.view.visibility)
        assertEquals(GLSurfaceView.RENDERMODE_WHEN_DIRTY, h.view.renderMode)

        // Wakeup and lifecycle transitions run cleanly without touching Q-only classes.
        h.view.sendDpad(DpadAction.UP)
        h.view.onPause()
        h.view.onResume()
        assertFalse(h.view.surfaceHidden)
        assertTrue(h.failedReasons.isEmpty())
    }

    @Test
    fun dpadOsdPlaybackStateAndLifecycleWakeupsUnhideSynchronously() {
        val h = Harness()
        h.initAndCreateSurface()

        fun settleHidden() {
            h.visibilityEvents.clear()
            h.drawFrame(EngineRenderPolicy.STATUS_TRANSPARENT_IDLE)
            h.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS + 10)
            assertTrue(h.view.surfaceHidden)
            assertEquals(listOf(false), h.visibilityEvents)
            h.visibilityEvents.clear()
        }

        // 1. D-pad key unhides synchronously (before looper drains!).
        settleHidden()
        h.view.sendDpad(DpadAction.UP)
        assertFalse("D-pad must unhide synchronously", h.view.surfaceHidden)
        assertEquals(listOf(true), h.visibilityEvents)
        assertEquals(View.VISIBLE, h.view.visibility)

        // Drain queued D-pad op in a frame, then hide again.
        h.drawFrame(0)
        assertEquals(listOf(DpadAction.UP.code to false), h.dpadEvents)

        // 2. Playback state transition (e.g. pause / stop / credits) unhides synchronously.
        settleHidden()
        h.view.setPlaybackState(VelvetEngineView.PlaybackState(true, true, 12f, 100f, "Film", "4K"))
        assertFalse("Playback state transition must unhide synchronously", h.view.surfaceHidden)
        assertEquals(listOf(true), h.visibilityEvents)

        h.drawFrame(0)
        // 3. Direct OSD wakeup hook (MainActivity.touchOsd) unhides synchronously.
        settleHidden()
        h.view.ensureSurfaceVisible()
        assertFalse("ensureSurfaceVisible must unhide synchronously", h.view.surfaceHidden)
        assertEquals(listOf(true), h.visibilityEvents)

        // 4. onPause unhides synchronously so paused/resumed activity never leaves surface hidden.
        settleHidden()
        h.view.onPause()
        assertFalse("onPause must unhide synchronously", h.view.surfaceHidden)
        assertEquals(listOf(true), h.visibilityEvents)

        // 5. onResume keeps surface visible and requests a frame.
        val rendersBeforeResume = h.renderRequests
        h.view.onResume()
        assertFalse(h.view.surfaceHidden)
        assertTrue(h.renderRequests > rendersBeforeResume)

        // 6. destroyEngine unhides synchronously if hidden.
        settleHidden()
        h.view.destroyEngine()
        assertFalse("destroyEngine must unhide synchronously", h.view.surfaceHidden)
        assertEquals(listOf(true), h.visibilityEvents)
    }

    @Test
    fun failedShowTransactionKeepsSurfaceHiddenSoNextWakeupRetriesAndSucceeds() {
        var allowShow = false
        val h = Harness(applierResult = { visible -> if (visible) allowShow else true })
        h.initAndCreateSurface()

        h.drawFrame(EngineRenderPolicy.STATUS_TRANSPARENT_IDLE)
        h.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS + 10)
        assertTrue(h.view.surfaceHidden)
        assertEquals(listOf(false), h.visibilityEvents)

        // First wakeup fails to show (e.g. transient binder/surface failure): surfaceHidden stays true.
        h.view.sendDpad(DpadAction.UP)
        assertEquals(listOf(false, true), h.visibilityEvents)
        assertTrue("Failed show must keep surfaceHidden=true so future wakeups retry", h.view.surfaceHidden)

        // Next wakeup retries show and succeeds, clearing surfaceHidden to false.
        allowShow = true
        h.view.sendDpad(DpadAction.DOWN)
        assertEquals(listOf(false, true, true), h.visibilityEvents)
        assertFalse("Successful retry must clear surfaceHidden", h.view.surfaceHidden)
    }

    @Test
    fun rapidToggleDuringSettleCancelsHideWithoutSurfaceControlChurn() {
        val h = Harness()
        h.initAndCreateSurface()

        // Enter transparentIdle, then press D-pad before settle completes.
        h.drawFrame(EngineRenderPolicy.STATUS_TRANSPARENT_IDLE)
        h.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS / 2)
        h.view.sendDpad(DpadAction.SELECT)
        h.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS * 3)

        assertTrue("Pending hide must be cancelled before issuing any SurfaceControl transaction", h.visibilityEvents.isEmpty())
        assertFalse(h.view.surfaceHidden)

        // Repeated rapid hide/wake cycles settle cleanly without getting stuck hidden.
        repeat(4) {
            h.drawFrame(EngineRenderPolicy.STATUS_TRANSPARENT_IDLE)
            h.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS + 10)
            assertTrue(h.view.surfaceHidden)
            h.view.ensureSurfaceVisible()
            assertFalse(h.view.surfaceHidden)
        }
        assertEquals(listOf(false, true, false, true, false, true, false, true), h.visibilityEvents)
    }

    @Test
    fun lowRateTickStaysHiddenWhileTransparentAndUnhidesWhenOverlayWakes() {
        val h = Harness()
        h.initAndCreateSurface()

        val transparentLowRate = EngineRenderPolicy.STATUS_TRANSPARENT_IDLE or EngineRenderPolicy.STATUS_LOW_RATE
        h.drawFrame(transparentLowRate)
        h.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS + 10)
        assertTrue(h.view.surfaceHidden)
        assertEquals(listOf(false), h.visibilityEvents)

        // Low-rate tick fires at 250 ms and requests a render WITHOUT unhiding upfront.
        val rendersBefore = h.renderRequests
        h.idle(EngineRenderPolicy.LOW_RATE_FRAME_MS)
        assertTrue("lowRateTick must still request a render", h.renderRequests > rendersBefore)
        assertTrue("lowRateTick must not unhide while still transparentIdle", h.view.surfaceHidden)
        assertEquals(listOf(false), h.visibilityEvents)

        // If a low-rate frame stays transparentIdle while already hidden, no redundant main-looper hide posts occur.
        h.drawFrame(transparentLowRate)
        assertTrue(h.view.surfaceHidden)
        assertEquals(listOf(false), h.visibilityEvents)

        // If the low-rate frame transitions out of transparentIdle (e.g. House Lights veil starts),
        // the view must unhide immediately.
        h.drawFrame(EngineRenderPolicy.STATUS_NEEDS_NEXT_FRAME)
        h.idle(0)
        assertFalse("Leaving transparentIdle on low-rate frame must unhide", h.view.surfaceHidden)
        assertEquals(listOf(false, true), h.visibilityEvents)
    }

    @Test
    fun invalidSurfaceControlDestroyedSurfaceAndDetachedViewAreSafelyGuarded() {
        // 1. Applier returning false (null/invalid SurfaceControl or runtime failure) never sets surfaceHidden.
        val invalid = Harness(applierResult = { false })
        invalid.initAndCreateSurface()
        invalid.drawFrame(EngineRenderPolicy.STATUS_TRANSPARENT_IDLE)
        invalid.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS + 10)
        assertEquals(listOf(false), invalid.visibilityEvents)
        assertFalse("Failed SurfaceControl transaction must leave surfaceHidden=false", invalid.view.surfaceHidden)

        // 2. surfaceDestroyed cancels pending hide and resets hidden state without touching dead SurfaceControl.
        val destroyed = Harness()
        destroyed.initAndCreateSurface()
        destroyed.drawFrame(EngineRenderPolicy.STATUS_TRANSPARENT_IDLE)
        destroyed.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS / 2)
        destroyed.view.surfaceDestroyed(destroyed.view.holder)
        destroyed.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS * 2)
        assertTrue("surfaceDestroyed must cancel pending hide", destroyed.visibilityEvents.isEmpty())
        assertFalse(destroyed.view.surfaceHidden)

        // Recreating surface restores eligibility.
        destroyed.view.surfaceCreated(destroyed.view.holder)
        destroyed.drawFrame(EngineRenderPolicy.STATUS_TRANSPARENT_IDLE)
        destroyed.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS + 10)
        assertEquals(listOf(false), destroyed.visibilityEvents)
        assertTrue(destroyed.view.surfaceHidden)

        // Destroying while hidden resets state without issuing a transaction on the dead surface.
        destroyed.view.surfaceDestroyed(destroyed.view.holder)
        assertFalse(destroyed.view.surfaceHidden)
        assertEquals(listOf(false), destroyed.visibilityEvents)

        // 3. Detached view never hides SurfaceControl.
        val detached = Harness(attached = false)
        detached.initAndCreateSurface()
        detached.drawFrame(EngineRenderPolicy.STATUS_TRANSPARENT_IDLE)
        detached.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS * 2)
        assertTrue("Detached view must not touch SurfaceControl", detached.visibilityEvents.isEmpty())
        assertFalse(detached.view.surfaceHidden)
    }

    @Test
    fun realApi29SurfaceControlHelperHandlesNullSurfaceControlSafely() {
        // Without a real SurfaceFlinger window, SurfaceView.getSurfaceControl() is null in Robolectric.
        val h = Harness(sdkInt = null, applierResult = null)
        h.initAndCreateSurface()
        h.drawFrame(EngineRenderPolicy.STATUS_TRANSPARENT_IDLE)
        h.idle(EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS + 50)
        assertFalse("Null SurfaceControl must safely keep surfaceHidden=false", h.view.surfaceHidden)
        assertEquals(View.VISIBLE, h.view.visibility)
    }
}
