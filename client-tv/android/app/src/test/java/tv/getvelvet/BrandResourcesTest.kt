package tv.getvelvet

import android.content.Context
import android.graphics.drawable.AdaptiveIconDrawable
import android.graphics.drawable.BitmapDrawable
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

/** Verifies the Velvet v3 Notched Swatch drawables, launcher banner, and lockup resources. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], qualifiers = "w960dp-h540dp-land-xhdpi")
class BrandResourcesTest {
    private val context: Context
        get() = RuntimeEnvironment.getApplication()

    @Test
    @Config(sdk = [25], qualifiers = "w960dp-h540dp-land-xhdpi")
    fun launcherIconResolvesToLegacyBitmap() {
        val launcher = context.getDrawable(context.applicationInfo.icon) as BitmapDrawable
        assertEquals(96, launcher.bitmap.width)
        assertEquals(96, launcher.bitmap.height)
    }

    @Test
    fun launcherIconIsAdaptiveWithNotchedSwatchLayers() {
        val launcher = context.getDrawable(R.mipmap.ic_launcher)
        assertNotNull(launcher)
        assertTrue(launcher is AdaptiveIconDrawable)
        val adaptive = launcher as AdaptiveIconDrawable
        assertNotNull(adaptive.background)
        assertNotNull(adaptive.foreground)

        assertNotNull(context.getDrawable(R.drawable.ic_velvet_background))
        assertNotNull(context.getDrawable(R.drawable.ic_velvet_foreground))
        assertNotNull(context.getDrawable(R.drawable.ic_velvet_monochrome))
        assertNotNull(context.getDrawable(R.drawable.velvet_lockup))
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
