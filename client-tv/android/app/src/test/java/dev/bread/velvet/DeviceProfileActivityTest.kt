package dev.bread.velvet

import android.content.Context
import android.hardware.display.DisplayManager
import android.os.Build
import android.view.Display
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowDisplayManager

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28, 34, 35], qualifiers = "w960dp-h540dp-land-xhdpi")
class DeviceProfileActivityTest {
    @Test
    fun startupProfileReportsSupported4kWhileTheDisplayRunsAt1080p() {
        val displayManager = RuntimeEnvironment.getApplication().getSystemService(DisplayManager::class.java)
        val display = displayManager.getDisplay(Display.DEFAULT_DISPLAY)
        val activeMode = display.mode
        assertEquals(1920, activeMode.physicalWidth)
        assertEquals(1080, activeMode.physicalHeight)

        // Android hides the constructor for Display.Mode, including on the two SDKs tested here.
        val uhdMode = Display.Mode::class.java.getConstructor(
            Integer.TYPE, Integer.TYPE, Integer.TYPE, java.lang.Float.TYPE,
        ).newInstance(activeMode.modeId + 1, 3840, 2160, activeMode.refreshRate)
        ShadowDisplayManager.setSupportedModes(display.displayId, activeMode, uhdMode)
        assertEquals(activeMode, display.mode)

        // onCreate builds the Brain's registration profile. No network connection is needed.
        val controller = Robolectric.buildActivity(MainActivity::class.java).create()
        try {
            val profile = controller.get().currentProfile.toJson()
            assertEquals(3840, profile.getInt("max_width"))
            assertEquals(2160, profile.getInt("max_height"))
            assertEquals(65, profile.getInt("max_bitrate_mbps"))
            assertEquals("stereo_pcm", profile.getString("audio_output"))
        } finally {
            controller.destroy()
        }
    }

    @Test
    fun startupProbesHdr10LiveEvenWhenCodecCacheMatchesBuildFingerprint() {
        val app = RuntimeEnvironment.getApplication()
        val prefs = app.getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE)
        // Seed a stale cached mask with hdr10 = true under the current Build.FINGERPRINT.
        // Robolectric's default display has no HDR10 capability, so live probe must override it to false!
        val staleMask = DeviceProfiles.encodeCodecSupport(
            CodecSupport(hevc = true, av1 = false, dolbyVision = false, hdr10 = true),
        )
        prefs.edit()
            .putString("codec_cache_fingerprint", Build.FINGERPRINT)
            .putInt("codec_cache_mask", staleMask)
            .commit()

        val controller = Robolectric.buildActivity(MainActivity::class.java).create()
        try {
            val profile = controller.get().currentProfile
            assertTrue("cached static decoder flag (hevc) should still be used", profile.supportsHevc)
            assertFalse("hdr10 must be probed live instead of served stale from fingerprint cache", profile.supportsHdr10)
        } finally {
            controller.destroy()
        }
    }
}
