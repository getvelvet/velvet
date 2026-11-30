package dev.bread.velvet

import android.hardware.display.DisplayManager
import android.view.Display
import org.junit.Assert.assertEquals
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
}
