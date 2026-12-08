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
                "id", "Fire TV (AFTDCT31)", "AFTDCT31", 3840, 2160,
                supportsHevc = true, supportsAv1 = true, supportsDolbyVision = true,
                supportsHdr10 = true, audioOutput = AudioOutput.OPTICAL_SPDIF, maxBitrateMbps = 65,
            ),
            profile,
        )
    }

    @Test
    fun androidDolbyVisionDoesNotAdvertiseFelSupport() {
        val preset = DeviceProfiles.resolve(
            "Chromecast", "sabrina", "id", unexpectedProbe,
            displayModes = { listOf(DisplayResolution(3840, 2160)) },
        ).toJson()
        assertTrue(preset.getBoolean("supports_dolby_vision"))
        assertEquals(false, preset.has("supports_dv_fel"))

        val unknown4k = unknownProfile(DisplayResolution(3840, 2160)).toJson()
        assertTrue(unknown4k.getBoolean("supports_dolby_vision"))
        assertEquals(false, unknown4k.has("supports_dv_fel"))
    }

    @Test
    fun chromecastDefaultsToStereoPcmAndProbesDisplayModesFor4kAnd1080p() {
        val on4kTv = DeviceProfiles.resolve(
            "Chromecast", "sabrina", "id", unexpectedProbe,
            displayModes = { listOf(DisplayResolution(1920, 1080), DisplayResolution(3840, 2160)) },
        )
        assertEquals(
            VelvetDeviceProfile(
                "id", "Chromecast with Google TV", "sabrina", 3840, 2160,
                supportsHevc = true, supportsAv1 = false, supportsDolbyVision = true,
                supportsHdr10 = true, audioOutput = AudioOutput.STEREO_PCM, maxBitrateMbps = 65,
            ),
            on4kTv,
        )

        val on1080pTv = DeviceProfiles.resolve(
            "Chromecast", "sabrina", "id", unexpectedProbe,
            displayModes = { listOf(DisplayResolution(1920, 1080)) },
        )
        assertDisplay(on1080pTv, 1920, 1080, 40)
        assertEquals(AudioOutput.STEREO_PCM, on1080pTv.audioOutput)

        // Empty display modes fall back to 4K for the known-4K sabrina dongle.
        val noModes = DeviceProfiles.resolve("Chromecast", "sabrina", "id", unexpectedProbe, displayModes = { emptyList() })
        assertDisplay(noModes, 3840, 2160, 65)
        assertEquals(AudioOutput.STEREO_PCM, noModes.audioOutput)

        // Explicit audio override still works.
        val overridden = DeviceProfiles.resolve(
            "Chromecast", "sabrina", "id", unexpectedProbe,
            audioOverride = "hdmi_earc",
            displayModes = { listOf(DisplayResolution(3840, 2160)) },
        )
        assertEquals(AudioOutput.HDMI_EARC, overridden.audioOutput)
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

class ProgressiveSeekTrackerTest {
    private var pos = 600.0
    private var dur = 7200.0
    private var baseStep = 15
    private var pending: Runnable? = null
    private val previews = mutableListOf<Pair<Double, String>>()
    private val commits = mutableListOf<Double>()
    private var clears = 0

    private val tracker = ProgressiveSeekTracker(
        schedule = { task, _ -> pending = task },
        cancel = { if (pending === it) pending = null },
        baseStepSecs = { baseStep },
        positionAndDuration = { pos to dur },
        onPreview = { target, label -> previews += target to label },
        onCommit = { target ->
            commits += target
            pos = target
        },
        onCleared = { clears++ },
    )

    private fun elapse() = pending?.also { pending = null }?.run()

    @Test
    fun rapidTapsClimbKodiLadderAndCommitOnce() {
        repeat(7) { tracker.tap(1) }
        assertEquals(
            listOf("+15s", "+30s", "+1m", "+3m", "+5m", "+10m", "+30m"),
            previews.map { it.second },
        )
        assertEquals(emptyList<Double>(), commits)

        elapse()
        assertEquals(listOf(2400.0), commits)
    }

    @Test
    fun oppositeTapStepsBackDownAndCancelsAtZero() {
        repeat(4) { tracker.tap(1) } // +3m
        tracker.tap(-1) // +1m
        assertEquals("+1m", previews.last().second)
        assertEquals(660.0, previews.last().first, 0.01)

        repeat(3) { tracker.tap(-1) } // +30s -> +15s -> 0s
        assertEquals("0s", previews.last().second)
        elapse()
        assertEquals(emptyList<Double>(), commits)
    }

    @Test
    fun holdRepeatPreservesContinuousScrubbingWithoutEscalating() {
        tracker.tap(1) // initial keydown previews +15s (615)
        tracker.holdRepeat(1) // hold repeat absorbs +15s and steps to 630
        tracker.holdRepeat(1) // 645
        tracker.holdRepeat(1) // 660
        assertEquals(listOf(630.0, 645.0, 660.0), commits)
        assertTrue(!tracker.isActive)
    }

    @Test
    fun boundaryClampDoesNotStackInvisibleRungs() {
        pos = 50.0
        dur = 100.0
        repeat(6) { tracker.tap(1) } // +15s (65), +30s (80), +1m (100 clamped), extra taps clamped
        assertEquals("+1m", previews.last().second)
        assertEquals(100.0, previews.last().first, 0.01)
        tracker.tap(-1) // one opposite tap immediately steps back to +30s (80)
        assertEquals("+30s", previews.last().second)
        assertEquals(80.0, previews.last().first, 0.01)
    }
}
