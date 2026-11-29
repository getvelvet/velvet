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
    private val noCodecs = { CodecSupport(hevc = false, av1 = false, dolbyVision = false, hdr10 = false) }

    @Test
    fun insigniaFireTvIsOptical() {
        val profile = DeviceProfiles.resolve("AFTDCT31", "croma", "id", noCodecs)
        assertEquals("AFTDCT31", profile.model)
        assertEquals(AudioOutput.OPTICAL_SPDIF, profile.audioOutput)
    }

    @Test
    fun chromecastIsRecognisedByDeviceCodenameNotMarketingModel() {
        val profile = DeviceProfiles.resolve("Chromecast", "sabrina", "id", noCodecs)
        assertEquals("sabrina", profile.model)
        assertEquals(false, profile.supportsAv1)
        assertEquals(AudioOutput.OPTICAL_SPDIF, profile.audioOutput)
    }

    @Test
    fun androidDolbyVisionDoesNotAdvertiseFelSupport() {
        val profile = DeviceProfiles.resolve("Chromecast", "sabrina", "id", noCodecs).toJson()
        assertTrue(profile.getBoolean("supports_dolby_vision"))
        assertEquals(false, profile.has("supports_dv_fel"))
    }

    @Test
    fun unknownHardwareIsProbedAndAssumesStereoUnlessOverridden() {
        val probe = { CodecSupport(hevc = true, av1 = false, dolbyVision = false, hdr10 = true) }
        val profile = DeviceProfiles.resolve("Mystery", "box", "id", probe)
        assertEquals(AudioOutput.STEREO_PCM, profile.audioOutput)
        assertTrue(profile.supportsHevc)
        assertEquals(AudioOutput.HDMI_EARC, DeviceProfiles.resolve("Mystery", "box", "id", probe, "hdmi_earc").audioOutput)
    }

    @Test
    fun opticalPreferenceRanksNativeCodecsAheadOfDownmixAndOmitsLossless() {
        val optical = AudioOutput.OPTICAL_SPDIF.preferredAudioMimeTypes
        assertEquals(listOf("audio/ac3", "audio/vnd.dts", "audio/raw"), optical.take(3))
        assertTrue(optical.indexOf("audio/eac3") > optical.indexOf("audio/raw"))
        assertTrue("audio/true-hd" !in optical && "audio/vnd.dts.hd" !in optical)
    }
}
