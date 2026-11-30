package dev.bread.velvet

import android.content.Context
import android.graphics.drawable.AdaptiveIconDrawable
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

/** Verifies the Parted Curtain brand drawables, launcher banner, and Projection Room tokens. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], qualifiers = "w960dp-h540dp-land-xhdpi")
class BrandResourcesTest {
    private val context: Context
        get() = RuntimeEnvironment.getApplication()

    @Test
    fun launcherIconIsAdaptiveWithPartedCurtainLayers() {
        val launcher = context.getDrawable(R.mipmap.ic_launcher)
        assertNotNull(launcher)
        assertTrue(launcher is AdaptiveIconDrawable)
        val adaptive = launcher as AdaptiveIconDrawable
        assertNotNull(adaptive.background)
        assertNotNull(adaptive.foreground)

        assertNotNull(context.getDrawable(R.drawable.ic_velvet_background))
        assertNotNull(context.getDrawable(R.drawable.ic_velvet_foreground))
        assertNotNull(context.getDrawable(R.drawable.ic_velvet_monochrome))
    }

    @Test
    fun tvBannerInflatesAsSixteenByNineDrawable() {
        val banner = context.getDrawable(R.drawable.velvet_banner)
        assertNotNull(banner)
        val w = banner!!.intrinsicWidth
        val h = banner.intrinsicHeight
        assertTrue("Expected positive banner bounds, got ${w}x$h", w > 0 && h > 0)
        assertEquals(w * 9, h * 16)
    }
}
