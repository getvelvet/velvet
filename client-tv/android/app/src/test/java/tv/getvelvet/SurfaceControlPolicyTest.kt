package tv.getvelvet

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
    }

    @Test
    fun shouldScheduleSurfaceHideRequiresApi29SettledTransparentIdleWithoutPendingWork() {
        val transparent = EngineRenderPolicy.STATUS_TRANSPARENT_IDLE
        val transparentLowRate = transparent or EngineRenderPolicy.STATUS_LOW_RATE
        val transparentWithCmd = transparent or EngineRenderPolicy.STATUS_HAS_COMMANDS

        // API < 29 never hides via SurfaceControl.
        assertFalse(EngineRenderPolicy.shouldScheduleSurfaceHide(25, transparent, false))
        assertFalse(EngineRenderPolicy.shouldScheduleSurfaceHide(28, transparent, false))

        // API 29+ hides once transparentIdle settles with no pending ops/state.
        assertTrue(EngineRenderPolicy.shouldScheduleSurfaceHide(29, transparent, false))
        assertTrue(EngineRenderPolicy.shouldScheduleSurfaceHide(29, transparentLowRate, false))
        assertTrue(EngineRenderPolicy.shouldScheduleSurfaceHide(29, transparentWithCmd, false))

        // Never hide if there is pending ops/state or engine is not transparentIdle.
        assertFalse(EngineRenderPolicy.shouldScheduleSurfaceHide(29, transparent, true))
        assertFalse(EngineRenderPolicy.shouldScheduleSurfaceHide(29, 0, false))
        assertFalse(EngineRenderPolicy.shouldScheduleSurfaceHide(29, EngineRenderPolicy.STATUS_NEEDS_NEXT_FRAME, false))
        assertFalse(EngineRenderPolicy.shouldScheduleSurfaceHide(29, EngineRenderPolicy.LEGACY_STATUS, false))
    }
}
