package tv.getvelvet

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

    @Test
    fun chromecastSabrinaPromotesToHdmiEarcOnlyWhenLosslessHdmiOrEarcConfirmed() {
        val modes = { listOf(DisplayResolution(3840, 2160)) }
        val routedEarcTrueHd = AudioRouteCapabilities(
            routedSinks = listOf(
                AudioSinkCapabilities(
                    AudioSinkKind.HDMI_EARC,
                    setOf(AudioPassthroughEncoding.DOLBY_TRUEHD, AudioPassthroughEncoding.PCM),
                ),
            ),
            directEncodings = setOf(AudioPassthroughEncoding.DOLBY_TRUEHD, AudioPassthroughEncoding.PCM),
            hasDirectPlaybackProbe = true,
            directPlaybackLosslessConfirmed = true,
        )
        val routedHdmiDtsHd = AudioRouteCapabilities(
            routedSinks = listOf(
                AudioSinkCapabilities(
                    AudioSinkKind.HDMI,
                    setOf(AudioPassthroughEncoding.DTS_HD, AudioPassthroughEncoding.AC3),
                ),
            ),
            directEncodings = setOf(AudioPassthroughEncoding.DTS_HD, AudioPassthroughEncoding.AC3),
            hasDirectPlaybackProbe = true,
            directPlaybackLosslessConfirmed = true,
        )
        assertEquals(
            AudioOutput.HDMI_EARC,
            DeviceProfiles.resolve(
                "Chromecast", "sabrina", "id", unexpectedProbe,
                audioCapabilities = { routedEarcTrueHd },
                displayModes = modes,
            ).audioOutput,
        )
        assertEquals(
            AudioOutput.HDMI_EARC,
            DeviceProfiles.resolve(
                "Chromecast", "sabrina", "id", unexpectedProbe,
                audioOverride = "auto",
                audioCapabilities = { routedHdmiDtsHd },
                displayModes = modes,
            ).audioOutput,
        )

        // Contradictory API 33+ case: routed sink EDID lists TrueHD, but direct profiles do NOT -> STEREO_PCM.
        val sinkOnlyTrueHdNoDirect = AudioRouteCapabilities(
            routedSinks = listOf(
                AudioSinkCapabilities(AudioSinkKind.HDMI_EARC, setOf(AudioPassthroughEncoding.DOLBY_TRUEHD)),
            ),
            directEncodings = setOf(AudioPassthroughEncoding.PCM, AudioPassthroughEncoding.AC3),
            hasDirectPlaybackProbe = true,
            directPlaybackLosslessConfirmed = false,
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.resolve(
                "Chromecast", "sabrina", "id", unexpectedProbe,
                audioCapabilities = { sinkOnlyTrueHdNoDirect },
                displayModes = modes,
            ).audioOutput,
        )

        // Platform ENCODING_DTS_HD_MA (29) alone is not supported by Media3 1.6.1 -> STEREO_PCM.
        val dtsHdMaOnly = AudioRouteCapabilities(
            routedSinks = listOf(AudioSinkCapabilities(AudioSinkKind.HDMI)),
            directEncodings = setOf(AudioPassthroughEncoding.DTS_HD_MA),
            hasDirectPlaybackProbe = true,
            directPlaybackLosslessConfirmed = false,
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.resolve(
                "Chromecast", "sabrina", "id", unexpectedProbe,
                audioCapabilities = { dtsHdMaOnly },
                displayModes = modes,
            ).audioOutput,
        )

        // Plain stereo / AC3 / EAC3 / DD+ Atmos (JOC) / DTS / Dolby MAT HDMI stays STEREO_PCM.
        val lossyHdmi = AudioRouteCapabilities(
            routedSinks = listOf(
                AudioSinkCapabilities(
                    AudioSinkKind.HDMI,
                    setOf(
                        AudioPassthroughEncoding.PCM,
                        AudioPassthroughEncoding.AC3,
                        AudioPassthroughEncoding.EAC3,
                        AudioPassthroughEncoding.EAC3_JOC,
                        AudioPassthroughEncoding.DTS,
                        AudioPassthroughEncoding.DOLBY_MAT,
                    ),
                ),
            ),
            directEncodings = setOf(AudioPassthroughEncoding.EAC3_JOC, AudioPassthroughEncoding.DOLBY_MAT),
            hasDirectPlaybackProbe = true,
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.resolve(
                "Chromecast", "sabrina", "id", unexpectedProbe,
                audioCapabilities = { lossyHdmi },
                displayModes = modes,
            ).audioOutput,
        )

        // Routed HDMI_EARC advertising only PCM/AC3/EAC3 (e.g. stereo/DD+ eARC bar or TV set to PCM) stays STEREO_PCM.
        val earcLossyOnly = AudioRouteCapabilities(
            routedSinks = listOf(
                AudioSinkCapabilities(
                    AudioSinkKind.HDMI_EARC,
                    setOf(AudioPassthroughEncoding.PCM, AudioPassthroughEncoding.AC3, AudioPassthroughEncoding.EAC3),
                ),
            ),
            directEncodings = setOf(AudioPassthroughEncoding.PCM, AudioPassthroughEncoding.AC3, AudioPassthroughEncoding.EAC3),
            hasDirectPlaybackProbe = true,
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.resolve(
                "Chromecast", "sabrina", "id", unexpectedProbe,
                audioCapabilities = { earcLossyOnly },
                displayModes = modes,
            ).audioOutput,
        )

        // Plain HDMI_ARC never promotes even if lossless encoding is claimed.
        val plainArc = AudioRouteCapabilities(
            routedSinks = listOf(
                AudioSinkCapabilities(AudioSinkKind.HDMI_ARC, setOf(AudioPassthroughEncoding.DOLBY_TRUEHD)),
            ),
            directEncodings = setOf(AudioPassthroughEncoding.DOLBY_TRUEHD),
            hasDirectPlaybackProbe = true,
            directPlaybackLosslessConfirmed = true,
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.resolve(
                "Chromecast", "sabrina", "id", unexpectedProbe,
                audioCapabilities = { plainArc },
                displayModes = modes,
            ).audioOutput,
        )
    }

    @Test
    fun genericAndroidTvPromotesOnLosslessEarcAndFallsBackSafely() {
        val modes = { listOf(DisplayResolution(3840, 2160)) }
        val earc = AudioRouteCapabilities(
            routedSinks = listOf(
                AudioSinkCapabilities(AudioSinkKind.HDMI_EARC, setOf(AudioPassthroughEncoding.DOLBY_TRUEHD)),
            ),
            directEncodings = setOf(AudioPassthroughEncoding.DOLBY_TRUEHD),
            hasDirectPlaybackProbe = true,
            directPlaybackLosslessConfirmed = true,
        )
        val promoted = DeviceProfiles.resolve(
            "SHIELD Android TV", "mdarcy", "id", { codecs },
            audioCapabilities = { earc },
            displayModes = modes,
        )
        assertEquals(AudioOutput.HDMI_EARC, promoted.audioOutput)

        // Empty, null, or throwing audio probe falls back safely to STEREO_PCM.
        val emptyProbe = DeviceProfiles.resolve(
            "SHIELD Android TV", "mdarcy", "id", { codecs },
            audioCapabilities = { AudioRouteCapabilities() },
            displayModes = modes,
        )
        assertEquals(AudioOutput.STEREO_PCM, emptyProbe.audioOutput)

        val nullProbe = DeviceProfiles.resolve(
            "SHIELD Android TV", "mdarcy", "id", { codecs },
            audioCapabilities = { null },
            displayModes = modes,
        )
        assertEquals(AudioOutput.STEREO_PCM, nullProbe.audioOutput)

        val throwingProbe = DeviceProfiles.resolve(
            "SHIELD Android TV", "mdarcy", "id", { codecs },
            audioCapabilities = { throw RuntimeException("AudioManager binder died") },
            displayModes = modes,
        )
        assertEquals(AudioOutput.STEREO_PCM, throwingProbe.audioOutput)
    }

    @Test
    fun fireTvAftdct31PreservesOpticalPresetAndSkipsAudioProbe() {
        var probeCalls = 0
        val profile = DeviceProfiles.resolve(
            "AFTDCT31", "croma", "id", unexpectedProbe,
            audioCapabilities = {
                probeCalls++
                AudioRouteCapabilities(
                    routedSinks = listOf(
                        AudioSinkCapabilities(AudioSinkKind.HDMI_EARC, setOf(AudioPassthroughEncoding.DOLBY_TRUEHD)),
                    ),
                    directEncodings = setOf(AudioPassthroughEncoding.DOLBY_TRUEHD),
                )
            },
            displayModes = unexpectedProbe,
        )
        assertEquals(AudioOutput.OPTICAL_SPDIF, profile.audioOutput)
        assertEquals(0, probeCalls)
        assertEquals(false, DeviceProfiles.usesAutoAudioProbe("AFTDCT31", null))

        // Explicit override on AFTDCT31 still wins and skips the probe.
        val forced = DeviceProfiles.resolve(
            "AFTDCT31", "croma", "id", unexpectedProbe,
            audioOverride = "hdmi_earc",
            audioCapabilities = unexpectedProbe,
            displayModes = unexpectedProbe,
        )
        assertEquals(AudioOutput.HDMI_EARC, forced.audioOutput)
    }

    @Test
    fun explicitAudioOverrideAlwaysWinsAndSkipsAudioProbe() {
        val modes = { listOf(DisplayResolution(3840, 2160)) }
        for (override in listOf("stereo_pcm", "optical_spdif", "hdmi_earc")) {
            val expected = AudioOutput.fromWire(override)!!
            var sabrinaCalls = 0
            val sabrina = DeviceProfiles.resolve(
                "Chromecast", "sabrina", "id", unexpectedProbe,
                audioOverride = override,
                audioCapabilities = {
                    sabrinaCalls++
                    AudioRouteCapabilities(
                        routedSinks = listOf(
                            AudioSinkCapabilities(AudioSinkKind.HDMI_EARC, setOf(AudioPassthroughEncoding.DOLBY_TRUEHD)),
                        ),
                        directEncodings = setOf(AudioPassthroughEncoding.DOLBY_TRUEHD),
                    )
                },
                displayModes = modes,
            )
            assertEquals(expected, sabrina.audioOutput)
            assertEquals(0, sabrinaCalls)

            var genericCalls = 0
            val generic = DeviceProfiles.resolve(
                "Mystery", "box", "id", { codecs },
                audioOverride = override,
                audioCapabilities = {
                    genericCalls++
                    AudioRouteCapabilities(
                        routedSinks = listOf(
                            AudioSinkCapabilities(AudioSinkKind.HDMI_EARC, setOf(AudioPassthroughEncoding.DOLBY_TRUEHD)),
                        ),
                        directEncodings = setOf(AudioPassthroughEncoding.DOLBY_TRUEHD),
                    )
                },
                displayModes = modes,
            )
            assertEquals(expected, generic.audioOutput)
            assertEquals(0, genericCalls)
            assertEquals(false, DeviceProfiles.usesAutoAudioProbe("Chromecast", override))
        }
        assertTrue(DeviceProfiles.usesAutoAudioProbe("Chromecast", null))
        assertTrue(DeviceProfiles.usesAutoAudioProbe("Chromecast", "auto"))
        assertTrue(DeviceProfiles.usesAutoAudioProbe("Chromecast", "unrecognized"))
    }

    @Test
    fun autoAudioClassifierRejectsNonHdmiRoutesCompetingSinksAndUntrustedSurround() {
        val trueHd = setOf(AudioPassthroughEncoding.DOLBY_TRUEHD)
        val hdmiWithTrueHd = AudioSinkCapabilities(AudioSinkKind.HDMI, trueHd)
        val earcWithTrueHd = AudioSinkCapabilities(AudioSinkKind.HDMI_EARC, trueHd)

        // API 33+ authoritative routed list: speaker/BT/USB/mixed/empty reject even when eARC is connected.
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.detectAutoAudioOutput(
                AudioRouteCapabilities(
                    routedSinks = listOf(AudioSinkCapabilities(AudioSinkKind.BUILTIN_SPEAKER)),
                    connectedSinks = listOf(earcWithTrueHd, AudioSinkCapabilities(AudioSinkKind.BUILTIN_SPEAKER)),
                    directEncodings = trueHd,
                    hasDirectPlaybackProbe = true,
                    directPlaybackLosslessConfirmed = true,
                ),
            ),
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.detectAutoAudioOutput(
                AudioRouteCapabilities(
                    routedSinks = listOf(AudioSinkCapabilities(AudioSinkKind.BLUETOOTH)),
                    connectedSinks = listOf(hdmiWithTrueHd, AudioSinkCapabilities(AudioSinkKind.BLUETOOTH)),
                    directEncodings = trueHd,
                    hasDirectPlaybackProbe = true,
                    directPlaybackLosslessConfirmed = true,
                ),
            ),
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.detectAutoAudioOutput(
                AudioRouteCapabilities(
                    routedSinks = listOf(earcWithTrueHd, AudioSinkCapabilities(AudioSinkKind.BUILTIN_SPEAKER)),
                    directEncodings = trueHd,
                    hasDirectPlaybackProbe = true,
                    directPlaybackLosslessConfirmed = true,
                ),
            ),
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.detectAutoAudioOutput(
                AudioRouteCapabilities(
                    routedSinks = emptyList(),
                    connectedSinks = listOf(earcWithTrueHd),
                    directEncodings = trueHd,
                    hasDirectPlaybackProbe = true,
                    directPlaybackLosslessConfirmed = true,
                ),
            ),
        )

        // API 29-32 (routedSinks == null, hasDirectPlaybackProbe == true):
        // HDMI-only dongle requires directPlaybackLosslessConfirmed (raw sink/sticky encodings alone do NOT promote).
        assertEquals(
            AudioOutput.HDMI_EARC,
            DeviceProfiles.detectAutoAudioOutput(
                AudioRouteCapabilities(
                    routedSinks = null,
                    connectedSinks = listOf(AudioSinkCapabilities(AudioSinkKind.HDMI)),
                    hasDirectPlaybackProbe = true,
                    directPlaybackLosslessConfirmed = true,
                ),
            ),
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.detectAutoAudioOutput(
                AudioRouteCapabilities(
                    routedSinks = null,
                    connectedSinks = listOf(hdmiWithTrueHd),
                    directEncodings = trueHd,
                    hasDirectPlaybackProbe = true,
                    directPlaybackLosslessConfirmed = false,
                ),
            ),
        )

        // API 28 (routedSinks == null, hasDirectPlaybackProbe == false):
        // HDMI-only dongle promotes on Media3-confirmed directEncodings; raw sink encodings alone do NOT promote.
        assertEquals(
            AudioOutput.HDMI_EARC,
            DeviceProfiles.detectAutoAudioOutput(
                AudioRouteCapabilities(
                    routedSinks = null,
                    connectedSinks = listOf(AudioSinkCapabilities(AudioSinkKind.HDMI)),
                    directEncodings = trueHd,
                    hasDirectPlaybackProbe = false,
                ),
            ),
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.detectAutoAudioOutput(
                AudioRouteCapabilities(
                    routedSinks = null,
                    connectedSinks = listOf(hdmiWithTrueHd),
                    directEncodings = emptySet(),
                    hasDirectPlaybackProbe = false,
                ),
            ),
        )

        // Pre-33 competing sinks (including BUILTIN_SPEAKER and HDMI_ARC) always fail closed.
        for (competing in listOf(
            AudioSinkKind.BLUETOOTH,
            AudioSinkKind.USB_OR_WIRED,
            AudioSinkKind.OPTICAL_SPDIF,
            AudioSinkKind.BUILTIN_SPEAKER,
            AudioSinkKind.HDMI_ARC,
        )) {
            assertEquals(
                "competing $competing must block pre-33 auto-promotion",
                AudioOutput.STEREO_PCM,
                DeviceProfiles.detectAutoAudioOutput(
                    AudioRouteCapabilities(
                        routedSinks = null,
                        connectedSinks = listOf(hdmiWithTrueHd, AudioSinkCapabilities(competing)),
                        directEncodings = trueHd,
                        hasDirectPlaybackProbe = true,
                        directPlaybackLosslessConfirmed = true,
                    ),
                ),
            )
        }

        // Android TV Surround Sound != Auto (Never / Always / Manual) never auto-promotes.
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.detectAutoAudioOutput(
                AudioRouteCapabilities(
                    routedSinks = listOf(earcWithTrueHd),
                    directEncodings = trueHd,
                    hasDirectPlaybackProbe = true,
                    directPlaybackLosslessConfirmed = true,
                    surroundSettingUntrusted = true,
                ),
            ),
        )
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
