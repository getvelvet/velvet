package dev.bread.velvet

import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class SelectPressTrackerTest {
    private val events = mutableListOf<String>()
    private var pending: Runnable? = null
    private val tracker = SelectPressTracker(
        schedule = { task, _ -> pending = task },
        cancel = { if (pending === it) pending = null },
        onSelect = { events += "select" },
        onLongSelect = { events += "long" },
    )

    private fun elapse() = pending?.also { pending = null }?.run()

    @Test
    fun shortPressSelects() {
        tracker.down(0)
        tracker.up()
        elapse()
        assertEquals(listOf("select"), events)
    }

    @Test
    fun holdFiresLongSelectOnceAndSwallowsTheRelease() {
        tracker.down(0)
        tracker.down(1)
        elapse()
        tracker.down(2)
        tracker.up()
        assertEquals(listOf("long"), events)
    }

    @Test
    fun strayCanceledAndResetReleasesDoNothing() {
        tracker.up()
        tracker.down(0)
        tracker.up(canceled = true)
        tracker.down(0)
        tracker.reset()
        tracker.up()
        elapse()
        assertEquals(emptyList<String>(), events)
    }
}

class DeviceProfilesTest {
    private val codecs = CodecSupport(hevc = true, av1 = false, dolbyVision = true, hdr10 = true)
    private val unexpectedProbe: () -> Nothing = { error("A preset should skip hardware probes") }

    private fun unknownProfile(vararg modes: DisplayResolution, audioOverride: String? = null) =
        DeviceProfiles.resolve("Mystery", "box", "id", { codecs }, audioOverride) { modes.toList() }

    private fun assertDisplay(profile: VelvetDeviceProfile, width: Int, height: Int, bitrate: Int) {
        assertEquals(width, profile.maxWidth)
        assertEquals(height, profile.maxHeight)
        assertEquals(bitrate, profile.maxBitrateMbps)
    }

    @Test
    fun insigniaFireTvKeepsItsPresetWithoutProbing() {
        val profile = DeviceProfiles.resolve("AFTDCT31", "croma", "id", unexpectedProbe, displayModes = unexpectedProbe)
        assertEquals(
            VelvetDeviceProfile(
                "id", "Living Room Fire TV", "AFTDCT31", 3840, 2160,
                supportsHevc = true, supportsAv1 = true, supportsDolbyVision = true,
                supportsHdr10 = true, audioOutput = AudioOutput.OPTICAL_SPDIF, maxBitrateMbps = 65,
            ),
            profile,
        )
    }

    @Test
    fun androidDolbyVisionDoesNotAdvertiseFelSupport() {
        val preset = DeviceProfiles.resolve("Chromecast", "sabrina", "id", unexpectedProbe, displayModes = unexpectedProbe).toJson()
        assertTrue(preset.getBoolean("supports_dolby_vision"))
        assertEquals(false, preset.has("supports_dv_fel"))

        val unknown4k = unknownProfile(DisplayResolution(3840, 2160)).toJson()
        assertTrue(unknown4k.getBoolean("supports_dolby_vision"))
        assertEquals(false, unknown4k.has("supports_dv_fel"))
    }

    @Test
    fun chromecastKeepsItsPresetWhenRecognizedByDeviceCodename() {
        val profile = DeviceProfiles.resolve("Chromecast", "sabrina", "id", unexpectedProbe, displayModes = unexpectedProbe)
        assertEquals(
            VelvetDeviceProfile(
                "id", "Chromecast (sabrina)", "sabrina", 3840, 2160,
                supportsHevc = true, supportsAv1 = false, supportsDolbyVision = true,
                supportsHdr10 = true, audioOutput = AudioOutput.OPTICAL_SPDIF, maxBitrateMbps = 65,
            ),
            profile,
        )
    }

    @Test
    fun unknownBoxUsesSupported4kModeEvenAt1080p() {
        val profile = unknownProfile(DisplayResolution(1920, 1080), DisplayResolution(3840, 2160))
        assertDisplay(profile, 3840, 2160, 65)
        assertEquals(codecs.hevc, profile.supportsHevc)
        assertEquals(codecs.av1, profile.supportsAv1)
        assertEquals(codecs.dolbyVision, profile.supportsDolbyVision)
        assertEquals(codecs.hdr10, profile.supportsHdr10)
    }

    @Test
    fun unknown1080pBoxKeepsItsExistingCap() {
        val profile = unknownProfile(DisplayResolution(1920, 1080), DisplayResolution(1280, 720))
        assertDisplay(profile, 1920, 1080, 40)
    }

    @Test
    fun unknown720pBoxGetsALowerCap() {
        val profile = unknownProfile(DisplayResolution(1280, 720), DisplayResolution(0, 0))
        assertDisplay(profile, 1280, 720, 25)
    }

    @Test
    fun missingOrImplausibleModesUseTheLegacyFallback() {
        assertDisplay(unknownProfile(), 1920, 1080, 40)
        val profile = unknownProfile(
            DisplayResolution(3840, 0),
            DisplayResolution(-1920, 1080),
            DisplayResolution(320, 470), // Robolectric's default display is not a TV mode.
            DisplayResolution(Int.MAX_VALUE, 2160),
        )
        assertDisplay(profile, 1920, 1080, 40)
    }

    @Test
    fun portraitAndOddSizedModesKeepTheirPhysicalPixelPair() {
        val profile = unknownProfile(
            DisplayResolution(3840, 1080),
            DisplayResolution(2560, 1440),
            DisplayResolution(1440, 2561),
        )
        assertDisplay(profile, 2561, 1440, 40)
    }

    @Test
    fun unknownHardwareAssumesStereoUnlessOverridden() {
        val mode = DisplayResolution(3840, 2160)
        val profile = unknownProfile(mode)
        assertEquals(AudioOutput.STEREO_PCM, profile.audioOutput)
        assertEquals(profile, unknownProfile(mode, audioOverride = "auto"))
        assertEquals(profile.copy(audioOutput = AudioOutput.HDMI_EARC), unknownProfile(mode, audioOverride = "hdmi_earc"))
    }

    @Test
    fun opticalPreferenceRanksNativeCodecsAheadOfDownmixAndOmitsLossless() {
        val optical = AudioOutput.OPTICAL_SPDIF.preferredAudioMimeTypes
        assertEquals(listOf("audio/ac3", "audio/vnd.dts", "audio/raw"), optical.take(3))
        assertTrue(optical.indexOf("audio/eac3") > optical.indexOf("audio/raw"))
        assertTrue("audio/true-hd" !in optical && "audio/vnd.dts.hd" !in optical)
    }
}
