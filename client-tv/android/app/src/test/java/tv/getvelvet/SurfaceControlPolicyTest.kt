package tv.getvelvet

import android.os.Build
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Pure-JVM policy tests for API 29+ SurfaceControl hiding (auto-discovered by `--lane android`). */
class SurfaceControlPolicyTest {

    @Test
    fun surfaceControlHidingIsStrictlyGatedToApi29AndAbove() {
        assertFalse(EngineRenderPolicy.supportsSurfaceControlHiding(25))
        assertFalse(EngineRenderPolicy.supportsSurfaceControlHiding(28))
        assertTrue(EngineRenderPolicy.supportsSurfaceControlHiding(29))
        assertTrue(EngineRenderPolicy.supportsSurfaceControlHiding(30))
        assertTrue(EngineRenderPolicy.supportsSurfaceControlHiding(35))
        assertEquals(Build.VERSION_CODES.Q, EngineRenderPolicy.SURFACE_CONTROL_MIN_SDK)
        assertTrue(
            "Settle delay must cover >= 2 frames at 23.976 Hz (~83 ms)",
            EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS >= 85L,
        )
    }

    @Test
    fun shouldScheduleSurfaceHideRequiresApi29SettledTransparentIdleWithoutPendingWork() {
        val transparent = EngineRenderPolicy.STATUS_TRANSPARENT_IDLE
        val transparentLowRate = transparent or EngineRenderPolicy.STATUS_LOW_RATE
        val transparentWithCmd = transparent or EngineRenderPolicy.STATUS_HAS_COMMANDS
        val transparentNeedsFrame = transparent or EngineRenderPolicy.STATUS_NEEDS_NEXT_FRAME

        // API < 29 never hides via SurfaceControl.
        assertFalse(EngineRenderPolicy.shouldScheduleSurfaceHide(25, transparent, false, false))
        assertFalse(EngineRenderPolicy.shouldScheduleSurfaceHide(28, transparent, false, false))

        // API 29+ hides once transparentIdle settles with no pending ops/state.
        assertTrue(EngineRenderPolicy.shouldScheduleSurfaceHide(29, transparent, false, false))
        assertTrue(EngineRenderPolicy.shouldScheduleSurfaceHide(29, transparentLowRate, false, false))
        assertTrue(EngineRenderPolicy.shouldScheduleSurfaceHide(29, transparentWithCmd, false, false))
        // Pending textures alone do not prevent transparentIdle settle (uploads pause in transparent playback).
        assertTrue(EngineRenderPolicy.shouldScheduleSurfaceHide(29, transparent, false, true))

        // Never hide if there is pending ops/state or engine is not transparentIdle.
        assertFalse(EngineRenderPolicy.shouldScheduleSurfaceHide(29, transparent, true, false))
        assertFalse(EngineRenderPolicy.shouldScheduleSurfaceHide(29, 0, false, false))
        assertFalse(EngineRenderPolicy.shouldScheduleSurfaceHide(29, EngineRenderPolicy.STATUS_NEEDS_NEXT_FRAME, false, false))
        assertFalse(EngineRenderPolicy.shouldScheduleSurfaceHide(29, EngineRenderPolicy.LEGACY_STATUS, false, false))
        // transparentIdle takes precedence over NEEDS_NEXT_FRAME in shouldRequestNextFrame.
        assertTrue(EngineRenderPolicy.shouldScheduleSurfaceHide(29, transparentNeedsFrame, false, false))
    }
}
