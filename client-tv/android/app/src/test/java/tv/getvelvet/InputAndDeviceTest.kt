package tv.getvelvet

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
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
    fun androidProfilesAdvertiseNativeContainersAndGateAviOnMpeg4Decoder() {
        val withAvi = listOf("mkv", "mp4", "hls_fmp4", "webm", "avi")
        val withoutAvi = listOf("mkv", "mp4", "hls_fmp4", "webm")
        val presets = listOf(
            DeviceProfiles.resolve(
                "AFTDCT31", "croma", "fire", unexpectedProbe,
                displayModes = unexpectedProbe, mpeg4Probe = unexpectedProbe,
            ),
            DeviceProfiles.resolve(
                "Chromecast", "sabrina", "sabrina", unexpectedProbe,
                displayModes = { listOf(DisplayResolution(3840, 2160)) },
                mpeg4Probe = unexpectedProbe,
            ),
            DeviceProfiles.resolve(
                "SHIELD Android TV", "mdarcy", "shield", { codecs },
                displayModes = { listOf(DisplayResolution(3840, 2160)) },
                mpeg4Probe = unexpectedProbe,
            ),
            DeviceProfiles.resolve(
                "Mystery", "box", "generic-mpeg4", { codecs.copy(mpeg4 = true) },
                displayModes = { listOf(DisplayResolution(1920, 1080)) },
                mpeg4Probe = unexpectedProbe,
            ),
            DeviceProfiles.resolve(
                "Mystery", "box", "generic-probed-mpeg4", { codecs },
                displayModes = { listOf(DisplayResolution(1920, 1080)) },
                mpeg4Probe = { true },
            ),
        )
        for (profile in presets) {
            assertEquals(withAvi, profile.containers)
            val json = profile.toJson()
            assertTrue("missing containers on ${profile.model}", json.has("containers"))
            val wire = json.getJSONArray("containers")
            assertEquals(withAvi, (0 until wire.length()).map { wire.getString(it) })
        }

        // Generic box without a `video/mp4v-es` decoder omits "avi" while preserving MKV/MP4/HLS/WebM.
        for (noMpeg4 in listOf(
            DeviceProfiles.resolve(
                "Mystery", "box", "no-mpeg4-codec", { codecs.copy(mpeg4 = false) },
                displayModes = { listOf(DisplayResolution(1920, 1080)) },
                mpeg4Probe = unexpectedProbe,
            ),
            DeviceProfiles.resolve(
                "Mystery", "box", "no-mpeg4-probe", { codecs },
                displayModes = { listOf(DisplayResolution(1920, 1080)) },
                mpeg4Probe = { false },
            ),
        )) {
            assertEquals(withoutAvi, noMpeg4.containers)
            val wire = noMpeg4.toJson().getJSONArray("containers")
            assertEquals(withoutAvi, (0 until wire.length()).map { wire.getString(it) })
        }

        val withoutContainers = presets.first().copy(containers = emptyList()).toJson()
        assertFalse(withoutContainers.has("containers"))

        // CodecSupport bitmask round-trips unknown (legacy), false, and true MPEG-4 states.
        for (mpeg4 in listOf(null, false, true)) {
            val sample = CodecSupport(
                hevc = true, av1 = false, dolbyVision = true, hdr10 = false, hi10pHw = true, mpeg4 = mpeg4,
            )
            assertEquals(sample, DeviceProfiles.decodeCodecSupport(DeviceProfiles.encodeCodecSupport(sample)))
        }
        assertNull(DeviceProfiles.decodeCodecSupport(1).mpeg4)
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

        // Live display HDR probe overrides HDR10 and Dolby Vision without invoking MediaCodecList.
        val hdr10Only = DeviceProfiles.resolve(
            "Chromecast", "sabrina", "id", unexpectedProbe,
            displayModes = { listOf(DisplayResolution(3840, 2160)) },
            displayHdr = { DisplayHdrSupport(hdr10 = true, dolbyVision = false) },
        )
        assertTrue(hdr10Only.supportsHdr10)
        assertFalse(hdr10Only.supportsDolbyVision)

        val sdr = DeviceProfiles.resolve(
            "Chromecast", "sabrina", "id", unexpectedProbe,
            displayModes = { listOf(DisplayResolution(1920, 1080)) },
            displayHdr = { DisplayHdrSupport(hdr10 = false, dolbyVision = false) },
        )
        assertFalse(sdr.supportsHdr10)
        assertFalse(sdr.supportsDolbyVision)
    }

    @Test
    fun dolbyVisionDecoderIsJudgedPerDevice() {
        fun decodes(model: String, device: String) =
            DeviceProfiles.hasDolbyVisionDecoder(model, device) { true }
        assertTrue(decodes("Generic4K", "generic"))
        assertTrue(decodes("SHIELD Android TV", "mdarcy"))
        assertTrue(decodes("Chromecast", "sabrina"))
        for ((model, device) in listOf(
            "AFTMM" to "mantis", "SHIELD Android TV" to "foster", "SHIELD Android TV" to "darcy",
        )) {
            assertFalse(device, decodes(model, device))
        }
        assertFalse(DeviceProfiles.hasDolbyVisionDecoder("Generic4K", "generic") { false })
    }

    @Test
    fun onlyAPolicyThatDiffersFromTheRegisteredBaseIsAnOverride() {
        fun next(current: Boolean?, base: Boolean, effective: Boolean) =
            DeviceProfiles.dolbyVisionOverride(current, base, effective)
        for (base in listOf(true, false)) {
            assertNull("echo of $base", next(null, base, base))
            assertEquals(!base, next(null, base, !base))
            assertNull("override lifted", next(!base, base, base))
            assertEquals("base caught up with the override", base, next(base, base, base))
        }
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
    fun opticalPreferenceRanksNativeCodecsAheadOfDownmixAndOmitsTrueHd() {
        val optical = AudioOutput.OPTICAL_SPDIF.preferredAudioMimeTypes
        assertEquals(listOf("audio/ac3", "audio/vnd.dts", "audio/vnd.dts.hd", "audio/raw"), optical.take(4))
        assertTrue(optical.indexOf("audio/eac3") > optical.indexOf("audio/raw"))
        assertTrue("audio/true-hd" !in optical)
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
        )
        val routedHdmiDtsHd = AudioRouteCapabilities(
            routedSinks = listOf(
                AudioSinkCapabilities(
                    AudioSinkKind.HDMI,
                    setOf(AudioPassthroughEncoding.DTS_HD, AudioPassthroughEncoding.AC3),
                ),
            ),
            directEncodings = setOf(AudioPassthroughEncoding.DTS_HD, AudioPassthroughEncoding.AC3),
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

        // EDID lists TrueHD but direct playback only confirms AC-3.
        val sinkTrueHdDirectAc3 = AudioRouteCapabilities(
            routedSinks = listOf(
                AudioSinkCapabilities(AudioSinkKind.HDMI_EARC, setOf(AudioPassthroughEncoding.DOLBY_TRUEHD)),
            ),
            directEncodings = setOf(AudioPassthroughEncoding.PCM, AudioPassthroughEncoding.AC3),
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.resolve(
                "Chromecast", "sabrina", "id", unexpectedProbe,
                audioCapabilities = { sinkTrueHdDirectAc3 },
                displayModes = modes,
            ).audioOutput,
        )

        // Platform ENCODING_DTS_HD_MA (29) alone is not supported by Media3 1.9.5 -> STEREO_PCM.
        val dtsHdMaOnly = AudioRouteCapabilities(
            routedSinks = listOf(AudioSinkCapabilities(AudioSinkKind.HDMI)),
            directEncodings = setOf(AudioPassthroughEncoding.DTS_HD_MA),
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.resolve(
                "Chromecast", "sabrina", "id", unexpectedProbe,
                audioCapabilities = { dtsHdMaOnly },
                displayModes = modes,
            ).audioOutput,
        )

        // AC-3 and DTS only in EDID, direct support only for JOC and MAT.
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
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.resolve(
                "Chromecast", "sabrina", "id", unexpectedProbe,
                audioCapabilities = { lossyHdmi },
                displayModes = modes,
            ).audioOutput,
        )

        // Lossy eARC stays stereo even when both AC-3 and DD+ are available.
        val earcLossyOnly = AudioRouteCapabilities(
            routedSinks = listOf(
                AudioSinkCapabilities(
                    AudioSinkKind.HDMI_EARC,
                    setOf(AudioPassthroughEncoding.PCM, AudioPassthroughEncoding.AC3, AudioPassthroughEncoding.EAC3),
                ),
            ),
            directEncodings = setOf(AudioPassthroughEncoding.PCM, AudioPassthroughEncoding.AC3, AudioPassthroughEncoding.EAC3),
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
    fun shieldGenerationsUseLiveHdrAndAndroid11HdmiWithDummySpeaker() {
        val hd = DisplayResolution(1920, 1080)
        val uhd = DisplayResolution(3840, 2160)
        val hdmi = AudioRouteCapabilities(
            connectedSinks = listOf(
                AudioSinkCapabilities(AudioSinkKind.HDMI),
                AudioSinkCapabilities(AudioSinkKind.BUILTIN_SPEAKER),
            ),
            directEncodings = setOf(AudioPassthroughEncoding.DOLBY_TRUEHD, AudioPassthroughEncoding.AC3),
        )
        for ((code, dv, budget) in listOf(
            Triple("foster", false, 120),
            Triple("darcy", false, 120),
            Triple("sif", true, 65),
            Triple("mdarcy", true, 120),
        )) {
            var codecProbes = 0
            val profile = DeviceProfiles.resolve(
                "SHIELD Android TV", code.uppercase(), "id", { codecProbes++; codecs },
                audioCapabilities = { hdmi }, displayModes = { listOf(hd, uhd) },
            )
            assertEquals(1, codecProbes)
            assertEquals(code, profile.model)
            assertTrue(profile.name.startsWith("NVIDIA Shield TV"))
            assertTrue(profile.supportsHevc && profile.supportsHdr10)
            assertEquals(dv, profile.supportsDolbyVision)
            assertEquals(false, profile.supportsAv1)
            assertEquals(false, profile.hasHi10pHw)
            assertDisplay(profile, 3840, 2160, budget)
            assertEquals(AudioOutput.HDMI_EARC, profile.audioOutput)

            val dts = setOf(AudioPassthroughEncoding.DTS)
            val byDevice = DeviceProfiles.resolve(
                "unknown", code.uppercase(), "id", { codecs },
                audioCapabilities = {
                    AudioRouteCapabilities(
                        connectedSinks = listOf(AudioSinkCapabilities(AudioSinkKind.OPTICAL_SPDIF, dts)),
                        directEncodings = dts,
                    )
                },
                displayModes = { listOf(hd) },
            )
            assertEquals(
                profile.copy(
                    maxWidth = 1920, maxHeight = 1080, maxBitrateMbps = 40, audioOutput = AudioOutput.OPTICAL_SPDIF,
                ),
                byDevice,
            )

            var probes = 0
            val forced = DeviceProfiles.resolve(
                "SHIELD Android TV", code, "id", { codecs }, audioOverride = "stereo_pcm",
                audioCapabilities = {
                    probes++
                    hdmi
                },
            )
            assertEquals(0, probes)
            assertEquals(profile.copy(audioOutput = AudioOutput.STEREO_PCM), forced)
        }
    }

    @Test
    fun shieldRespectsSdrAndHdr10OnlyDisplays() {
        for (device in listOf("foster", "darcy", "sif", "mdarcy", "unknown")) {
            for (hdr10 in listOf(false, true)) {
                val profile = DeviceProfiles.resolve(
                    "SHIELD Android TV", device, "id", { codecs.copy(hdr10 = hdr10, dolbyVision = false) },
                )
                assertEquals(hdr10, profile.supportsHdr10)
                assertEquals(false, profile.supportsDolbyVision)
            }
        }
    }

    @Test
    fun unidentifiedShieldUsesTheCodecProbeForHdrOnly() {
        for (dv in listOf(true, false)) {
            val profile = DeviceProfiles.resolve(
                "shield ANDROID tv", "unknown", "id",
                probe = { CodecSupport(false, true, dv, false, hi10pHw = true) },
            )
            assertEquals(
                VelvetDeviceProfile(
                    "id", "NVIDIA Shield TV", "shield ANDROID tv", 3840, 2160,
                    supportsHevc = true, supportsAv1 = false, supportsDolbyVision = dv,
                    supportsHdr10 = false, audioOutput = AudioOutput.STEREO_PCM, maxBitrateMbps = 65,
                ),
                profile,
            )
        }
    }

    @Test
    fun genericAndroidTvPromotesOnLosslessEarcAndFallsBackSafely() {
        val modes = { listOf(DisplayResolution(3840, 2160)) }
        val earc = AudioRouteCapabilities(
            routedSinks = listOf(
                AudioSinkCapabilities(AudioSinkKind.HDMI_EARC, setOf(AudioPassthroughEncoding.DOLBY_TRUEHD)),
            ),
            directEncodings = setOf(AudioPassthroughEncoding.DOLBY_TRUEHD),
        )
        val promoted = DeviceProfiles.resolve(
            "Mystery", "box", "id", { codecs },
            audioCapabilities = { earc },
            displayModes = modes,
        )
        assertEquals(AudioOutput.HDMI_EARC, promoted.audioOutput)

        // Empty, null, or throwing audio probe falls back safely to STEREO_PCM.
        val emptyProbe = DeviceProfiles.resolve(
            "Mystery", "box", "id", { codecs },
            audioCapabilities = { AudioRouteCapabilities() },
            displayModes = modes,
        )
        assertEquals(AudioOutput.STEREO_PCM, emptyProbe.audioOutput)

        val nullProbe = DeviceProfiles.resolve(
            "Mystery", "box", "id", { codecs },
            audioCapabilities = { null },
            displayModes = modes,
        )
        assertEquals(AudioOutput.STEREO_PCM, nullProbe.audioOutput)

        val throwingProbe = DeviceProfiles.resolve(
            "Mystery", "box", "id", { codecs },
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
    fun autoAudioDistinguishesConnectedOutputsFromActiveRoutes() {
        val hdmi = AudioSinkCapabilities(AudioSinkKind.HDMI)
        val other = AudioSinkCapabilities(AudioSinkKind.OTHER)
        val mixed = listOf(hdmi, AudioSinkCapabilities(AudioSinkKind.HDMI_EARC))
        val connected = AudioRouteCapabilities(
            connectedSinks = listOf(hdmi, other),
            directEncodings = setOf(AudioPassthroughEncoding.DOLBY_TRUEHD),
        )
        assertEquals(AudioOutput.HDMI_EARC, DeviceProfiles.detectAutoAudioOutput(connected))
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.detectAutoAudioOutput(connected.copy(routedSinks = listOf(other))),
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.detectAutoAudioOutput(connected.copy(routedSinks = listOf(hdmi, other))),
        )

        val hdmiAndEarc = connected.copy(connectedSinks = mixed)
        assertEquals(AudioOutput.STEREO_PCM, DeviceProfiles.detectAutoAudioOutput(hdmiAndEarc))
        assertEquals(
            AudioOutput.HDMI_EARC,
            DeviceProfiles.detectAutoAudioOutput(hdmiAndEarc.copy(routedSinks = mixed)),
        )
    }

    @Test
    fun autoAudioClassifierRejectsCompetingSinksAndUntrustedSurround() {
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
                ),
            ),
        )
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.detectAutoAudioOutput(
                AudioRouteCapabilities(
                    routedSinks = listOf(earcWithTrueHd, AudioSinkCapabilities(AudioSinkKind.BUILTIN_SPEAKER)),
                    directEncodings = trueHd,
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
                ),
            ),
        )

        val direct = trueHd + AudioPassthroughEncoding.AC3
        val speaker = AudioSinkCapabilities(AudioSinkKind.BUILTIN_SPEAKER)
        val hdmiAndSpeaker = listOf(hdmiWithTrueHd, speaker)
        assertEquals(
            AudioOutput.STEREO_PCM,
            DeviceProfiles.detectAutoAudioOutput(
                AudioRouteCapabilities(routedSinks = hdmiAndSpeaker, directEncodings = direct),
            ),
        )
        for (kind in listOf(AudioSinkKind.HDMI_EARC, AudioSinkKind.OPTICAL_SPDIF)) {
            val panel = listOf(AudioSinkCapabilities(kind, direct), speaker)
            assertEquals(
                if (kind == AudioSinkKind.HDMI_EARC) AudioOutput.HDMI_EARC else AudioOutput.STEREO_PCM,
                DeviceProfiles.detectAutoAudioOutput(
                    AudioRouteCapabilities(connectedSinks = panel, directEncodings = direct),
                ),
            )
        }

        for (competing in listOf(
            AudioSinkKind.BLUETOOTH,
            AudioSinkKind.USB_OR_WIRED,
            AudioSinkKind.OPTICAL_SPDIF,
            AudioSinkKind.HDMI_ARC,
        )) {
            assertEquals(
                "competing $competing must block pre-33 auto-promotion",
                AudioOutput.STEREO_PCM,
                DeviceProfiles.detectAutoAudioOutput(
                    AudioRouteCapabilities(
                        routedSinks = null,
                        connectedSinks = listOf(hdmiWithTrueHd, AudioSinkCapabilities(competing, direct)),
                        directEncodings = direct,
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
