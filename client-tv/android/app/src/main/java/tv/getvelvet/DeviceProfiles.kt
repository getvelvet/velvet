package tv.getvelvet

import org.json.JSONObject

/** Wire values and track preference for `velvet_proto::AudioOutputProfile`. */
enum class AudioOutput(
    val wire: String,
    val label: String,
    /** Best first. Media3 only ranks by this among tracks the device can actually output. */
    val preferredAudioMimeTypes: List<String>,
) {
    OPTICAL_SPDIF(
        "optical_spdif",
        "Optical SPDIF",
        // AC-3 / DTS / stereo (2.0) LPCM reach the soundbar untouched (multichannel LPCM is gated
        // in TrackCatalog). AAC decodes to PCM. DD+ needs a TV-side downmix, so it ranks last;
        // TrueHD and DTS-HD are deliberately unlisted.
        listOf("audio/ac3", "audio/vnd.dts", "audio/raw", "audio/mp4a-latm", "audio/eac3"),
    ),
    HDMI_EARC(
        "hdmi_earc",
        "HDMI eARC",
        listOf(
            "audio/true-hd",
            "audio/vnd.dts.hd",
            "audio/eac3-joc",
            "audio/eac3",
            "audio/ac3",
            "audio/vnd.dts",
        ),
    ),
    STEREO_PCM(
        "stereo_pcm",
        "Stereo PCM",
        listOf("audio/raw", "audio/mp4a-latm", "audio/ac3"),
    );

    companion object {
        fun fromWire(value: String?): AudioOutput? = entries.firstOrNull { it.wire == value }
    }
}

/** What the platform decoders report; only consulted for devices without a preset. */
data class CodecSupport(
    val hevc: Boolean,
    val av1: Boolean,
    val dolbyVision: Boolean,
    val hdr10: Boolean,
    val hi10pHw: Boolean = false,
)

/** The physical width and height of one display mode, in pixels. */
data class DisplayResolution(val width: Int, val height: Int)

/** Pure, Android-free classification of an audio output sink. */
enum class AudioSinkKind {
    HDMI_EARC,
    HDMI,
    HDMI_ARC,
    OPTICAL_SPDIF,
    BUILTIN_SPEAKER,
    BLUETOOTH,
    USB_OR_WIRED,
    OTHER,
}

/** Pure, Android-free classification of audio bitstream encodings reported by the platform. */
enum class AudioPassthroughEncoding {
    DOLBY_TRUEHD,
    DTS_HD,
    DTS_HD_MA,
    DOLBY_MAT,
    EAC3_JOC,
    EAC3,
    AC3,
    DTS,
    PCM,
    OTHER,
}

/** One audio output sink and the usable non-IEC61937 bitstream encodings it advertises. */
data class AudioSinkCapabilities(
    val kind: AudioSinkKind,
    val encodings: Set<AudioPassthroughEncoding> = emptySet(),
)

/**
 * Pure snapshot of probed audio routing and passthrough capabilities, kept free of `android.*`
 * types so [DeviceProfiles.resolve] and [DeviceProfiles.detectAutoAudioOutput] run on plain JVM.
 */
data class AudioRouteCapabilities(
    /**
     * Authoritative routed output sinks for movie playback (`AudioManager.getAudioDevicesForAttributes`
     * on API 33+). `null` when the platform cannot report routed devices (API < 33).
     */
    val routedSinks: List<AudioSinkCapabilities>? = null,
    /** All currently connected output sinks (`AudioManager.getDevices(GET_DEVICES_OUTPUTS)`). */
    val connectedSinks: List<AudioSinkCapabilities> = emptyList(),
    /**
     * Direct passthrough encodings matching Media3 1.6.1's playback oracle:
     * - API 33+: non-IEC61937 `AudioManager.getDirectProfilesForAttributes`
     * - API 25–28: Media3 `AudioCapabilities.getCapabilities` (respects Bluetooth and external surround)
     */
    val directEncodings: Set<AudioPassthroughEncoding> = emptySet(),
    /**
     * True on API 29–32 where `AudioTrack.isDirectPlaybackSupported` is the active Media3 oracle
     * (rather than API 25–28's `AudioCapabilities` sticky-intent path).
     */
    val hasDirectPlaybackProbe: Boolean = false,
    /**
     * True when `AudioTrack.isDirectPlaybackSupported` (API 29–32) or `getDirectProfilesForAttributes`
     * (API 33+) confirmed Media3-usable lossless bitstream passthrough (TrueHD or DTS-HD).
     */
    val directPlaybackLosslessConfirmed: Boolean = false,
    /**
     * True when Android TV's global `encoded_surround_output` setting is not Auto (0):
     * Never (1) explicitly requests PCM, Always (2) forces all formats regardless of sink,
     * and Manual (3) overrides EDID discovery.
     */
    val surroundSettingUntrusted: Boolean = false,
)

/** Mirrors `velvet_proto::DeviceProfile`. */
data class VelvetDeviceProfile(
    val deviceId: String,
    val name: String,
    val model: String,
    val maxWidth: Int,
    val maxHeight: Int,
    val supportsHevc: Boolean,
    val supportsAv1: Boolean,
    val supportsDolbyVision: Boolean,
    val supportsHdr10: Boolean,
    val audioOutput: AudioOutput,
    val maxBitrateMbps: Int,
    val hasHi10pHw: Boolean = false,
) {
    fun toJson(): JSONObject = JSONObject()
        .put("device_id", deviceId)
        .put("name", name)
        .put("model", model)
        .put("max_width", maxWidth)
        .put("max_height", maxHeight)
        .put("supports_hevc", supportsHevc)
        .put("supports_av1", supportsAv1)
        .put("supports_dolby_vision", supportsDolbyVision)
        .put("supports_hdr10", supportsHdr10)
        .put("audio_output", audioOutput.wire)
        .put("max_bitrate_mbps", maxBitrateMbps)
        .put("has_hi10p_hw", hasHi10pHw)
}

object DeviceProfiles {
    /**
     * Lossless bitstream encodings supported by Media3 1.6.1 `AudioCapabilities` / `DefaultAudioSink`.
     * Platform `ENCODING_DTS_HD_MA` (29) is deliberately excluded because Media3 1.6.1 maps
     * `audio/vnd.dts.hd` exclusively to `C.ENCODING_DTS_HD` (8) and drops encoding 29.
     */
    private val LOSSLESS_PASSTHROUGH_ENCODINGS: Set<AudioPassthroughEncoding> = setOf(
        AudioPassthroughEncoding.DOLBY_TRUEHD,
        AudioPassthroughEncoding.DTS_HD,
    )

    /**
     * True when this device/override combination uses live HDMI eARC auto-detection rather than
     * a fixed hardware preset (`AFTDCT31`) or explicit user override.
     */
    fun usesAutoAudioProbe(model: String, audioOverride: String?): Boolean =
        !model.equals("AFTDCT31", ignoreCase = true) && AudioOutput.fromWire(audioOverride) == null

    /**
     * Classifies auto audio output conservatively from a probed [AudioRouteCapabilities] snapshot.
     *
     * Promotes to [AudioOutput.HDMI_EARC] only when:
     * 1. Android TV's `encoded_surround_output` is Auto (neither Never, Always, nor Manual).
     * 2. Movie audio is unambiguously routed over `HDMI` or `HDMI_EARC` (never `HDMI_ARC`,
     *    built-in speakers, Bluetooth, USB, wired, or optical).
     * 3. The same direct-playback oracle that Media3 1.6.1 consults confirms Dolby TrueHD or
     *    DTS-HD passthrough (raw sink EDID profiles alone never promote).
     */
    fun detectAutoAudioOutput(capabilities: AudioRouteCapabilities?): AudioOutput {
        if (capabilities == null || capabilities.surroundSettingUntrusted) {
            return AudioOutput.STEREO_PCM
        }
        val directLossless = capabilities.directEncodings.any { it in LOSSLESS_PASSTHROUGH_ENCODINGS }

        val routed = capabilities.routedSinks
        if (routed != null) {
            if (routed.isEmpty()) return AudioOutput.STEREO_PCM
            val allHdmiOrEarc = routed.all {
                it.kind == AudioSinkKind.HDMI || it.kind == AudioSinkKind.HDMI_EARC
            }
            if (!allHdmiOrEarc) return AudioOutput.STEREO_PCM
            return if (directLossless) {
                AudioOutput.HDMI_EARC
            } else {
                AudioOutput.STEREO_PCM
            }
        }

        // API < 33 fallback (no authoritative routed-device API): fail closed when any competing
        // output or built-in TV speaker coexists with HDMI (pre-33 `isDirectPlaybackSupported`
        // evaluates all available paths, not only the active route).
        val hdmiSinks = capabilities.connectedSinks.filter {
            it.kind == AudioSinkKind.HDMI || it.kind == AudioSinkKind.HDMI_EARC
        }
        if (hdmiSinks.isEmpty()) return AudioOutput.STEREO_PCM

        val hasCompetingOutput = capabilities.connectedSinks.any {
            it.kind == AudioSinkKind.BLUETOOTH ||
                it.kind == AudioSinkKind.USB_OR_WIRED ||
                it.kind == AudioSinkKind.OPTICAL_SPDIF ||
                it.kind == AudioSinkKind.BUILTIN_SPEAKER ||
                it.kind == AudioSinkKind.HDMI_ARC
        }
        if (hasCompetingOutput) return AudioOutput.STEREO_PCM

        return if (capabilities.hasDirectPlaybackProbe) {
            // API 29–32: require `AudioTrack.isDirectPlaybackSupported` confirmation (matching Media3).
            if (capabilities.directPlaybackLosslessConfirmed) AudioOutput.HDMI_EARC else AudioOutput.STEREO_PCM
        } else {
            // API 25–28: require Media3 `AudioCapabilities` confirmation.
            if (directLossless) AudioOutput.HDMI_EARC else AudioOutput.STEREO_PCM
        }
    }

    /**
     * @param model `Build.MODEL`
     * @param device `Build.DEVICE`. Chromecast with Google TV reports MODEL "Chromecast" and
     *   DEVICE "sabrina", so both have to be checked.
     * @param audioOverride optional wire value, for a device wired differently than its preset.
     * @param audioCapabilities live audio route/passthrough probe, only consulted when
     *   [audioOverride] is unset/auto on non-`AFTDCT31` hardware.
     * @param displayModes active and supported physical modes, probed for HDMI dongles and unknown devices.
     */
    fun resolve(
        model: String,
        device: String,
        deviceId: String,
        probe: () -> CodecSupport,
        audioOverride: String? = null,
        audioCapabilities: () -> AudioRouteCapabilities? = { null },
        displayModes: () -> List<DisplayResolution> = { emptyList() },
    ): VelvetDeviceProfile {
        val override = AudioOutput.fromWire(audioOverride)
        if (model.equals("AFTDCT31", ignoreCase = true)) {
            return VelvetDeviceProfile(
                deviceId, "Fire TV (AFTDCT31)", "AFTDCT31", 3840, 2160,
                supportsHevc = true, supportsAv1 = true, supportsDolbyVision = true,
                supportsHdr10 = true, audioOutput = override ?: AudioOutput.OPTICAL_SPDIF,
                maxBitrateMbps = 65,
            )
        }

        val resolvedAudio = override
            ?: detectAutoAudioOutput(runCatching { audioCapabilities() }.getOrNull())

        return when {
            model.equals("sabrina", ignoreCase = true) ||
                device.equals("sabrina", ignoreCase = true) -> {
                val resolution = highestResolution(displayModes(), fallback = DisplayResolution(3840, 2160))
                VelvetDeviceProfile(
                    deviceId, "Chromecast with Google TV", "sabrina", resolution.width, resolution.height,
                    supportsHevc = true, supportsAv1 = false, supportsDolbyVision = true,
                    supportsHdr10 = true, audioOutput = resolvedAudio,
                    maxBitrateMbps = bitrateCapForHeight(resolution.height),
                )
            }

            else -> {
                val codecs = probe()
                val resolution = highestResolution(displayModes())
                VelvetDeviceProfile(
                    deviceId, "Velvet TV ($model)", model, resolution.width, resolution.height,
                    supportsHevc = codecs.hevc, supportsAv1 = codecs.av1,
                    supportsDolbyVision = codecs.dolbyVision, supportsHdr10 = codecs.hdr10,
                    // Stereo is the safe baseline on unknown hardware unless eARC/lossless HDMI is confirmed.
                    audioOutput = resolvedAudio, maxBitrateMbps = bitrateCapForHeight(resolution.height),
                    hasHi10pHw = codecs.hi10pHw,
                )
            }
        }
    }

    private fun bitrateCapForHeight(height: Int): Int = when {
        height >= 2160 -> 65
        height >= 1080 -> 40
        else -> 25
    }

    private fun highestResolution(
        modes: List<DisplayResolution>,
        fallback: DisplayResolution = DisplayResolution(1920, 1080),
    ): DisplayResolution =
        modes.asSequence()
            .map { (width, height) -> DisplayResolution(maxOf(width, height), minOf(width, height)) }
            // Accept TV modes from SD through 8K. Bogus or placeholder sizes use the fallback.
            .filter { it.width in 640..8192 && it.height in 480..4320 }
            // The Brain ranks streams by height. Keep both dimensions from the same mode.
            .maxWithOrNull(compareBy<DisplayResolution> { it.height }.thenBy { it.width })
            ?: fallback

    fun encodeCodecSupport(codecs: CodecSupport): Int =
        (if (codecs.hevc) 1 else 0) or
            (if (codecs.av1) 2 else 0) or
            (if (codecs.dolbyVision) 4 else 0) or
            (if (codecs.hdr10) 8 else 0) or
            (if (codecs.hi10pHw) 16 else 0)

    fun decodeCodecSupport(mask: Int): CodecSupport = CodecSupport(
        hevc = (mask and 1) != 0,
        av1 = (mask and 2) != 0,
        dolbyVision = (mask and 4) != 0,
        hdr10 = (mask and 8) != 0,
        hi10pHw = (mask and 16) != 0,
    )
}
