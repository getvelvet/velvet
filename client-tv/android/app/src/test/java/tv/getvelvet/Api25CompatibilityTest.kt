@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Path
import android.graphics.Region
import android.media.AudioDeviceInfo
import android.media.AudioFormat
import androidx.media3.common.text.Cue
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [25], qualifiers = "xhdpi")
class Api25CompatibilityTest {
    private val context: Context
        get() = RuntimeEnvironment.getApplication()

    @Test
    fun bitmapFactorySamplesArtworkWithoutImageDecoder() {
        val png = context.resources.openRawResource(R.mipmap.ic_launcher).use { it.readBytes() }
        val art = checkNotNull(decodeArt(png, maxWidth = 24))
        assertEquals(24 to 24, art.width to art.height)
        assertEquals(24 * 24 * 4, art.buffer.remaining())
    }

    @Test
    fun glassAndHighContrastClipShadowsOutsideThePlate() {
        for (style in listOf(CaptionStyle.GLASS, CaptionStyle.HIGH_CONTRAST)) {
            val view = VelvetSubtitleView(context)
            view.layout(0, 0, 960, 540)
            view.setSettings(CaptionSettings(style = style, reducedMotion = true))
            view.setCues(listOf(Cue.Builder().setText("Caption").build()))

            // API 25 uses Robolectric's legacy graphics. Observe the actual Canvas operation.
            val canvas = object : Canvas(Bitmap.createBitmap(960, 540, Bitmap.Config.ARGB_8888)) {
                var clipped = false

                @Suppress("DEPRECATION", "OVERRIDE_DEPRECATION")
                override fun clipPath(path: Path, op: Region.Op): Boolean {
                    if (op == Region.Op.DIFFERENCE) clipped = true
                    return super.clipPath(path, op)
                }
            }
            view.draw(canvas)
            assertTrue("$style must exclude the plate from its shadow", canvas.clipped)
        }
    }

    @Test
    fun fireStickUsesGenericCodecAndAudioProbes() {
        val route = checkNotNull(AudioRouteProbe.probe(context))
        assertEquals(null, route.routedSinks)
        assertTrue(route.directEncodings.isEmpty())
        assertEquals(AudioSinkKind.HDMI, AudioRouteProbe.mapDeviceType(AudioDeviceInfo.TYPE_HDMI))
        assertEquals(AudioPassthroughEncoding.AC3, AudioRouteProbe.mapEncoding(AudioFormat.ENCODING_AC3))
        assertTrue(DeviceProfiles.usesAutoAudioProbe("AFTMM", null))
        val profile = DeviceProfiles.resolve(
            model = "AFTMM", device = "mantis", deviceId = "stick",
            probe = { CodecSupport(hevc = true, av1 = false, dolbyVision = false, hdr10 = true) },
            audioCapabilities = { route },
        )
        assertEquals("AFTMM", profile.model)
        assertTrue(profile.supportsHevc)
        assertFalse(profile.supportsAv1)
        assertEquals(AudioOutput.STEREO_PCM, profile.audioOutput)
    }
}
