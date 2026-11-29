@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import androidx.media3.common.text.Cue
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class VelvetSubtitleViewTest {

    private fun render(
        style: CaptionStyle,
        safeRect: CaptionSafeRect = CaptionSafeRect.RESTING,
        cues: List<Cue> = listOf(Cue.Builder().setText("Test caption line").build()),
    ): Bitmap {
        val ctx = RuntimeEnvironment.getApplication()
        val view = VelvetSubtitleView(ctx)
        view.layout(0, 0, 1920, 1080)
        view.setSettings(CaptionSettings(style = style, reducedMotion = true))
        view.setSafeRect(safeRect, animate = false)
        view.setCues(cues)

        val out = Bitmap.createBitmap(1920, 1080, Bitmap.Config.ARGB_8888)
        out.eraseColor(Color.TRANSPARENT)
        val canvas = Canvas(out)
        view.draw(canvas)
        return out
    }

    @Test
    fun glassAndHighContrastDrawPlatesAndScrimsWhileOffHasZeroBackground() {
        val glass = render(CaptionStyle.GLASS)
        val cinema = render(CaptionStyle.CINEMA)
        val highContrast = render(CaptionStyle.HIGH_CONTRAST)
        val off = render(CaptionStyle.OFF)

        // Bottom edge outside caption area (x=100, y=1060): GLASS & CINEMA have scrim alpha > 0; OFF has alpha == 0.
        assertTrue("GLASS should draw bottom scrim", Color.alpha(glass.getPixel(100, 1060)) > 0)
        assertTrue(
            "CINEMA scrim should be stronger than GLASS",
            Color.alpha(cinema.getPixel(100, 1060)) > Color.alpha(glass.getPixel(100, 1060)),
        )
        assertEquals("OFF must draw zero scrim", 0, Color.alpha(off.getPixel(100, 1060)))

        // Just beside text at plate padding area (near center-bottom resting y=945):
        // GLASS & HIGH_CONTRAST draw a plate; OFF has no plate at margin edge.
        assertTrue("GLASS plate has non-zero alpha", Color.alpha(glass.getPixel(960, 976)) > 0)
        assertTrue(
            "HIGH_CONTRAST plate should be denser than GLASS",
            Color.alpha(highContrast.getPixel(960, 976)) > Color.alpha(glass.getPixel(960, 976)),
        )
        assertEquals("OFF must draw no plate above/below text", 0, Color.alpha(off.getPixel(100, 945)))
    }

    @Test
    fun osdVisibleSuppressesBottomScrimAndHiddenDrawsNothing() {
        val osdOpen = render(CaptionStyle.GLASS, safeRect = CaptionSafeRect.OSD_OPEN)
        assertEquals("OSD open suppresses subtitle scrim", 0, Color.alpha(osdOpen.getPixel(100, 1060)))
        assertTrue("OSD open lifts cue above y=868", Color.alpha(osdOpen.getPixel(960, 845)) > 0)

        val hidden = render(
            CaptionStyle.GLASS,
            safeRect = CaptionSafeRect(0f, 196f, 1920f, 868f, osdVisible = true, hidden = true),
        )
        assertEquals("Hidden modal draws nothing", 0, Color.alpha(hidden.getPixel(960, 845)))
        assertEquals(0, Color.alpha(hidden.getPixel(100, 1060)))
    }

    @Test
    fun bitmapCueRendersAndRespectsSafeRectLift() {
        val subBmp = Bitmap.createBitmap(200, 40, Bitmap.Config.ARGB_8888).apply {
            eraseColor(Color.WHITE)
        }
        val cue = Cue.Builder()
            .setBitmap(subBmp)
            .setLine(0.90f, Cue.LINE_TYPE_FRACTION)
            .setLineAnchor(Cue.ANCHOR_TYPE_END)
            .setPosition(0.5f)
            .setPositionAnchor(Cue.ANCHOR_TYPE_MIDDLE)
            .setSize(0.2f)
            .setBitmapHeight(0.05f)
            .build()

        val lifted = render(CaptionStyle.GLASS, safeRect = CaptionSafeRect.OSD_OPEN, cues = listOf(cue))
        // At lifted OSD rect (bottom=868), cue shouldn't spill below y=868
        assertEquals(0, Color.alpha(lifted.getPixel(960, 960)))
        // Near lifted position (~y=830), warm-dimmed ivory pixel should be present (R > B, < 255)
        val px = lifted.getPixel(960, 830)
        assertTrue("Bitmap cue should render in lifted zone", Color.alpha(px) > 0)
        assertTrue("Warm ivory dimming keeps R >= B", Color.red(px) >= Color.blue(px))
    }

    @Test
    fun glassOpacityScalesPlateDensityAndPositionShiftsRestingBaseline() {
        fun renderWith(settings: CaptionSettings): Bitmap {
            val ctx = RuntimeEnvironment.getApplication()
            val view = VelvetSubtitleView(ctx)
            view.layout(0, 0, 1920, 1080)
            view.setSettings(settings.copy(reducedMotion = true))
            view.setCues(listOf(Cue.Builder().setText("Test caption line").build()))
            val out = Bitmap.createBitmap(1920, 1080, Bitmap.Config.ARGB_8888)
            out.eraseColor(Color.TRANSPARENT)
            view.draw(Canvas(out))
            return out
        }

        val subtle = renderWith(CaptionSettings(style = CaptionStyle.GLASS, opacity = CaptionOpacity.SUBTLE))
        val solid = renderWith(CaptionSettings(style = CaptionStyle.GLASS, opacity = CaptionOpacity.SOLID))
        assertTrue(
            "SOLID Glass plate should be denser than SUBTLE",
            Color.alpha(solid.getPixel(960, 976)) > Color.alpha(subtle.getPixel(960, 976)),
        )

        val raised = renderWith(CaptionSettings(style = CaptionStyle.GLASS, position = CaptionPosition.RAISED))
        assertTrue("RAISED caption sits above y=936", Color.alpha(raised.getPixel(960, 920)) > 0)
    }
}
