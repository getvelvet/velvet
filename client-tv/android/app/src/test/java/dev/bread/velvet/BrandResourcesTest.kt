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

    @Test
    fun paletteColorsMatchProjectionRoomAndTheatricalOxbloodTokens() {
        assertEquals(0xFF0A0908.toInt(), context.getColor(R.color.velvet_canvas))
        assertEquals(0xFF12100E.toInt(), context.getColor(R.color.velvet_surface))
        assertEquals(0xFFE9DABB.toInt(), context.getColor(R.color.velvet_accent))
        assertEquals(0xFFF2EFEA.toInt(), context.getColor(R.color.velvet_ivory))
        assertEquals(0xFF5C1420.toInt(), context.getColor(R.color.velvet_oxblood))
        assertEquals(0xFF4E121D.toInt(), context.getColor(R.color.velvet_oxblood_deep))
        assertEquals(0xFF22080D.toInt(), context.getColor(R.color.velvet_oxblood_shadow))
    }
}
