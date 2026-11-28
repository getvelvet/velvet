package dev.bread.velvet

import android.graphics.Bitmap
import android.graphics.Color
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer

/**
 * Real Skia bitmaps (Robolectric's native graphics), not its Java stand-ins. This host build
 * of Skia need not lay pixels out as Android does, so these pin the output, whichever path
 * produces it. The layout on a TV is checked by the app itself and logged.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class ArtworkPixelsTest {
    private fun bitmap(vararg colors: Int, opaque: Boolean) =
        Bitmap.createBitmap(colors.size, 1, Bitmap.Config.ARGB_8888).apply {
            colors.forEachIndexed { x, color -> setPixel(x, 0, color) }
            setHasAlpha(!opaque)
        }

    private fun bytes(vararg values: Int) = ByteArray(values.size) { values[it].toByte() }

    @Test
    fun theNativeCopyIsTheBitmapsMemoryForOpaqueArtOnly() {
        fun memory(of: Bitmap) = ByteArray(of.byteCount).also { of.copyPixelsToBuffer(ByteBuffer.wrap(it)) }
        val opaque = bitmap(Color.rgb(1, 2, 3), Color.rgb(250, 128, 7), opaque = true)
        assertArrayEquals(memory(opaque), rgbaBytes(opaque, memoryIsRgba = true))
        // With alpha the memory is premultiplied, so it must never be passed through.
        val translucent = bitmap(Color.argb(128, 255, 128, 0), opaque = false)
        assertArrayEquals(rgbaBytes(translucent, memoryIsRgba = false), rgbaBytes(translucent, memoryIsRgba = true))
        assertFalse(memory(translucent).contentEquals(rgbaBytes(translucent, memoryIsRgba = true)))
    }

    @Test
    fun opaqueArtComesOutInRgbaByteOrder() {
        val art = bitmap(Color.RED, Color.GREEN, Color.BLUE, Color.rgb(1, 2, 3), opaque = true)
        assertFalse(art.hasAlpha())
        assertArrayEquals(
            bytes(255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 1, 2, 3, 255),
            rgbaBytes(art),
        )
    }

    @Test
    fun translucentArtComesOutUnpremultiplied() {
        // Premultiplied in memory this is about (128, 64, 0, 128).
        val art = bitmap(Color.argb(128, 255, 128, 0), Color.TRANSPARENT, opaque = false)
        val rgba = rgbaBytes(art).map { it.toInt() and 0xFF }
        assertEquals(255, rgba[0])
        assertTrue("green $rgba", rgba[1] in 126..130)
        assertEquals(listOf(0, 128, 0, 0, 0, 0), rgba.drop(2))
    }

    @Test
    fun aDecodedJpegMatchesWhatGetPixelsSaysAndIsScaledToTheVariant() {
        val source = Bitmap.createBitmap(1600, 900, Bitmap.Config.ARGB_8888)
        source.eraseColor(Color.rgb(200, 100, 40))
        val encoded = ByteArrayOutputStream().also { source.compress(Bitmap.CompressFormat.JPEG, 95, it) }.toByteArray()

        val art = decodeArt(encoded, ArtVariant.BACKDROP.maxWidth)!!
        assertEquals(1280 to 720, art.width to art.height)
        assertEquals(1280 * 720 * 4, art.rgba.size)
        val (r, g, b, a) = art.rgba.take(4).map { it.toInt() and 0xFF }
        assertTrue("$r $g $b $a", r in 197..203 && g in 97..103 && b in 37..43 && a == 255)
    }
}
