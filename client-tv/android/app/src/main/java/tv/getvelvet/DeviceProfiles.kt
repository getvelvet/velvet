package tv.getvelvet

import org.json.JSONArray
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
        // in TrackCatalog). DTS-HD reaches it as its embedded core DTS, so it ranks right behind
        // plain DTS. AAC decodes to PCM. DD+ needs a TV-side downmix, so it ranks last; TrueHD has
        // no core to fall back to and is deliberately unlisted.
        listOf("audio/ac3", "audio/vnd.dts", "audio/vnd.dts.hd", "audio/raw", "audio/mp4a-latm", "audio/eac3"),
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

/** Video capabilities reported by the decoder and display probes. */
data class CodecSupport(
    val hevc: Boolean,
    val av1: Boolean,
    val dolbyVision: Boolean,
    val hdr10: Boolean,
    val hi10pHw: Boolean = false,
    /**
     * MPEG-4 (`video/mp4v-es`) decoder availability. `null` when the caller did not probe it
     * (e.g. a legacy cached codec mask), in which case [DeviceProfiles.resolve] checks
     * [DeviceProfiles.probeMpeg4Decoder].
     */
    val mpeg4: Boolean? = null,
)

/** The physical width and height of one display mode, in pixels. */
data class DisplayResolution(val width: Int, val height: Int)

/** Live HDR formats advertised by the currently attached display. */
data class DisplayHdrSupport(val hdr10: Boolean, val dolbyVision: Boolean)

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
     * Direct passthrough encodings matching Media3 1.9.5's playback oracle:
     * - API 33+: non-IEC61937 `AudioManager.getDirectProfilesForAttributes`
     * - API 29–32: per-encoding `AudioTrack.isDirectPlaybackSupported`
     * - API 25–28: Media3 `AudioCapabilities.getCapabilities` (respects Bluetooth and external surround)
     */
    val directEncodings: Set<AudioPassthroughEncoding> = emptySet(),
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
    val containers: List<String> = DeviceProfiles.NATIVE_CONTAINERS,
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
        .apply {
            if (containers.isNotEmpty()) {
                put("containers", JSONArray(containers))
            }
        }
}

object DeviceProfiles {
    /** Base containers played natively by Android TV / Fire TV Media3 without MPEG-4 AVI decode. */
    val BASE_CONTAINERS: List<String> = listOf("mkv", "mp4", "hls_fmp4", "webm")

    /**
     * Full native container set advertised when Media3's `AviExtractor` is paired with a
     * `video/mp4v-es` decoder. Android TV CDD guarantees MPEG-4 SP (`video/mp4v-es`); MPEG-4 ASP
     * (XviD/DivX) depends on the device decoder. Sent in `DeviceProfile.containers` so Brain lifts
     * the AVI legacy-container veto only for AVI-capable clients while keeping webOS, Tizen,
     * browsers, and older clients protected.
     */
    val NATIVE_CONTAINERS: List<String> = BASE_CONTAINERS + "avi"

    internal fun containersFor(supportsMpeg4: Boolean): List<String> =
        if (supportsMpeg4) NATIVE_CONTAINERS else BASE_CONTAINERS

    /**
     * Probes Android's `MediaCodecList` for a non-encoder `video/mp4v-es` decoder.
     * Returns `false` when no MPEG-4 decoder is listed or `MediaCodecList` is unavailable.
     */
    internal fun probeMpeg4Decoder(): Boolean = runCatching {
        android.media.MediaCodecList(android.media.MediaCodecList.REGULAR_CODECS)
            .codecInfos
            .any { info ->
                !info.isEncoder && info.supportedTypes.any {
                    it.equals("video/mp4v-es", ignoreCase = true)
                }
            }
    }.getOrDefault(false)
    /**
     * Lossless bitstream encodings supported by Media3 1.9.5 `AudioCapabilities` / `DefaultAudioSink`.
     * Platform `ENCODING_DTS_HD_MA` (29) is deliberately excluded because Media3 1.9.5 maps
     * `audio/vnd.dts.hd` exclusively to `C.ENCODING_DTS_HD` (8) and drops encoding 29.
     */
    private val LOSSLESS_PASSTHROUGH_ENCODINGS: Set<AudioPassthroughEncoding> = setOf(
        AudioPassthroughEncoding.DOLBY_TRUEHD,
        AudioPassthroughEncoding.DTS_HD,
    )

    private val OPTICAL_PASSTHROUGH_ENCODINGS = setOf(
        AudioPassthroughEncoding.AC3,
        AudioPassthroughEncoding.DTS,
    )

    /**
     * True when this device/override combination uses live audio detection rather than
     * a fixed hardware preset (`AFTDCT31`) or explicit user override.
     */
    fun usesAutoAudioProbe(model: String, audioOverride: String?): Boolean =
        !model.equals("AFTDCT31", ignoreCase = true) && AudioOutput.fromWire(audioOverride) == null

    /** Only the playback probe confirms passthrough. Sink advertisements alone are insufficient. */
    fun detectAutoAudioOutput(capabilities: AudioRouteCapabilities?): AudioOutput {
        if (capabilities == null || capabilities.surroundSettingUntrusted) {
            return AudioOutput.STEREO_PCM
        }
        val routed = capabilities.routedSinks
        val connected = capabilities.connectedSinks
        // Connected devices can include passive HAL endpoints and, on HDMI source
        // boxes such as Shield, a permanent DummySpeaker. Keep active routes intact.
        val hasHdmi = connected.any { it.kind == AudioSinkKind.HDMI }
        val hasEarc = connected.any { it.kind == AudioSinkKind.HDMI_EARC }
        val sinks = routed ?: connected.filterNot {
            it.kind == AudioSinkKind.OTHER ||
                ((hasHdmi || hasEarc) && it.kind == AudioSinkKind.BUILTIN_SPEAKER) ||
                (hasEarc && it.kind == AudioSinkKind.OPTICAL_SPDIF)
        }
        if (sinks.isEmpty()) return AudioOutput.STEREO_PCM

        val direct = capabilities.directEncodings
        val losslessRoute = if (routed == null) {
            sinks.all { it.kind == AudioSinkKind.HDMI } || sinks.all { it.kind == AudioSinkKind.HDMI_EARC }
        } else {
            sinks.all { it.kind == AudioSinkKind.HDMI || it.kind == AudioSinkKind.HDMI_EARC }
        }
        if (losslessRoute && direct.any { it in LOSSLESS_PASSTHROUGH_ENCODINGS }) {
            return AudioOutput.HDMI_EARC
        }
        // AC-3 on HDMI is common even on stereo TVs. Before API 33 direct support can
        // also come from another device or a forced surround setting.
        if (sinks.all { it.kind == AudioSinkKind.OPTICAL_SPDIF } &&
            direct.any { encoding ->
                encoding in OPTICAL_PASSTHROUGH_ENCODINGS &&
                    (routed != null || sinks.any { encoding in it.encodings })
            }
        ) {
            return AudioOutput.OPTICAL_SPDIF
        }
        return AudioOutput.STEREO_PCM
    }

    private enum class Shield(val codename: String, val label: String) {
        FOSTER("foster", "2015"),
        DARCY("darcy", "2017"),
        SIF("sif", "2019 Tube"),
        MDARCY("mdarcy", "2019 Pro"),
    }

    private fun shieldGeneration(device: String) =
        Shield.entries.firstOrNull { device.equals(it.codename, ignoreCase = true) }

    internal fun isShield(model: String, device: String) =
        model.equals("SHIELD Android TV", ignoreCase = true) || shieldGeneration(device) != null

    /**
     * Amazon Fire TV Stick 4K 1st Gen (`AFTMM` / `mantis`, Fire OS 6 / MT8695).
     * Its `OMX.MTK.VIDEO.DECODER.DVHE.STH` decoder fails silently with black video on 4K hybrid
     * DV+HDR10 / DV+HDR10+ MKVs; disabling DV by default routes compatible bases to hardware HEVC
     * while Brain's `/api/v1/devices/{id}/profile` override can still re-enable DV explicitly.
     */
    internal fun isAftmm(model: String, device: String): Boolean =
        model.equals("AFTMM", ignoreCase = true) || device.equals("mantis", ignoreCase = true)

    /**
     * True when this device can decode Dolby Vision itself, whatever display is attached.
     *
     * [VelvetDeviceProfile.supportsDolbyVision] also needs a Dolby Vision display, because Brain
     * ranks streams by it. The player gate must not: on an HDR10 TV a Profile 5 stream picked by
     * hand has no HEVC base layer, so blocking its decoder would make it unplayable.
     *
     * @param probe reports a Dolby Vision decoder; not called for devices with a fixed answer.
     */
    fun hasDolbyVisionDecoder(model: String, device: String, probe: () -> Boolean): Boolean = when {
        model.equals("AFTDCT31", ignoreCase = true) -> true
        isShield(model, device) ->
            shieldGeneration(device).let { it != Shield.FOSTER && it != Shield.DARCY } && probe()
        isSabrina(model, device) -> true
        isAftmm(model, device) -> false
        else -> probe()
    }

    private fun isSabrina(model: String, device: String): Boolean =
        model.equals("sabrina", ignoreCase = true) || device.equals("sabrina", ignoreCase = true)

    /**
     * The Brain's explicit Dolby Vision override implied by an [effective] policy, or null when it
     * only echoes the [base] this TV registered. Only for a Brain too old to name the override.
     *
     * An override the [base] has since come to match (a DV-off TV moved to an HDR10 display) looks
     * just like an echo, so [current] is kept until the Brain reports otherwise.
     */
    fun dolbyVisionOverride(current: Boolean?, base: Boolean, effective: Boolean): Boolean? =
        effective.takeIf { it != base || it == current }

    /**
     * Extracts `supports_dolby_vision` from a Brain effective `DeviceProfile` JSON payload.
     * Validates `device_id` when present and requires a literal JSON boolean so legacy/empty
     * responses return null ("keep local base").
     */
    fun parseEffectiveDolbyVision(json: JSONObject, expectedDeviceId: String): Boolean? {
        val reportedId = json.opt("device_id") as? String
        if (reportedId != null && reportedId != expectedDeviceId) return null
        return json.opt("supports_dolby_vision") as? Boolean
    }

    /**
     * The Dolby Vision policy in [json], a `/register` response or this TV's `device_list` row, whose
     * effective profile is [profile]. Null when it holds none for [expectedDeviceId].
     */
    fun parseDolbyVisionPolicy(
        json: JSONObject,
        profile: JSONObject?,
        expectedDeviceId: String,
    ): DolbyVisionPolicy? {
        val reportedId = json.opt("device_id") as? String
        if (reportedId != null && reportedId != expectedDeviceId) return null
        return when (val override = json.opt("dolby_vision_override")) {
            is Boolean -> DolbyVisionPolicy.Override(override)
            JSONObject.NULL -> DolbyVisionPolicy.Override(null)
            else -> profile?.let { parseEffectiveDolbyVision(it, expectedDeviceId) }
                ?.let(DolbyVisionPolicy::Effective)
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
     * @param displayHdr live HDR capabilities of the attached display, probed for HDMI dongles without waking MediaCodecList.
     */
    fun resolve(
        model: String,
        device: String,
        deviceId: String,
        probe: () -> CodecSupport,
        audioOverride: String? = null,
        audioCapabilities: () -> AudioRouteCapabilities? = { null },
        displayHdr: () -> DisplayHdrSupport? = { null },
        mpeg4Probe: () -> Boolean = ::probeMpeg4Decoder,
        displayModes: () -> List<DisplayResolution> = { emptyList() },
    ): VelvetDeviceProfile {
        val override = AudioOutput.fromWire(audioOverride)
        if (model.equals("AFTDCT31", ignoreCase = true)) {
            return VelvetDeviceProfile(
                deviceId, "Fire TV (AFTDCT31)", "AFTDCT31", 3840, 2160,
                supportsHevc = true, supportsAv1 = true, supportsDolbyVision = true,
                supportsHdr10 = true, audioOutput = override ?: AudioOutput.OPTICAL_SPDIF,
                maxBitrateMbps = 65, containers = NATIVE_CONTAINERS,
            )
        }

        val resolvedAudio = override
            ?: detectAutoAudioOutput(runCatching { audioCapabilities() }.getOrNull())

        if (isShield(model, device)) {
            val shield = shieldGeneration(device)
            val codecs = probe()
            val resolution = highestResolution(displayModes(), fallback = DisplayResolution(3840, 2160))
            // Brain scores average bitrate and vetoes trusted streams at 116% of this budget.
            // 120 Mbps puts 72–100 Mbps UHD remuxes in the best-fit band. Keep the standard
            // budget for the lower-memory Tube, unidentified generations and sub-4K displays.
            val remux = shield != null && shield != Shield.SIF && resolution.height >= 2160
            return VelvetDeviceProfile(
                deviceId, shield?.let { "NVIDIA Shield TV (${it.label})" } ?: "NVIDIA Shield TV",
                shield?.codename ?: model, resolution.width, resolution.height,
                supportsHevc = true, supportsAv1 = false,
                supportsDolbyVision = hasDolbyVisionDecoder(model, device) { codecs.dolbyVision },
                supportsHdr10 = codecs.hdr10, audioOutput = resolvedAudio,
                maxBitrateMbps = if (remux) 120 else bitrateCapForHeight(resolution.height),
                hasHi10pHw = false, containers = NATIVE_CONTAINERS,
            )
        }

        return when {
            isSabrina(model, device) -> {
                val resolution = highestResolution(displayModes(), fallback = DisplayResolution(3840, 2160))
                val hdr = runCatching { displayHdr() }.getOrNull()
                VelvetDeviceProfile(
                    deviceId, "Chromecast with Google TV", "sabrina", resolution.width, resolution.height,
                    supportsHevc = true, supportsAv1 = false,
                    supportsDolbyVision = hdr?.dolbyVision ?: true,
                    supportsHdr10 = hdr?.hdr10 ?: true,
                    audioOutput = resolvedAudio,
                    maxBitrateMbps = bitrateCapForHeight(resolution.height),
                    containers = NATIVE_CONTAINERS,
                )
            }

            else -> {
                val codecs = probe()
                val resolution = highestResolution(displayModes())
                val supportsMpeg4 = codecs.mpeg4 ?: runCatching { mpeg4Probe() }.getOrDefault(false)
                VelvetDeviceProfile(
                    deviceId, "Velvet TV ($model)", model, resolution.width, resolution.height,
                    supportsHevc = codecs.hevc, supportsAv1 = codecs.av1,
                    supportsDolbyVision = hasDolbyVisionDecoder(model, device) { codecs.dolbyVision },
                    supportsHdr10 = codecs.hdr10,
                    audioOutput = resolvedAudio, maxBitrateMbps = bitrateCapForHeight(resolution.height),
                    hasHi10pHw = codecs.hi10pHw,
                    containers = containersFor(supportsMpeg4),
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

    private const val CODEC_BIT_HEVC = 1
    private const val CODEC_BIT_AV1 = 2
    private const val CODEC_BIT_DOLBY_VISION = 4
    private const val CODEC_BIT_HDR10 = 8
    private const val CODEC_BIT_HI10P_HW = 16
    private const val CODEC_BIT_MPEG4_KNOWN = 32
    private const val CODEC_BIT_MPEG4_SUPPORTED = 64

    fun encodeCodecSupport(codecs: CodecSupport): Int =
        (if (codecs.hevc) CODEC_BIT_HEVC else 0) or
            (if (codecs.av1) CODEC_BIT_AV1 else 0) or
            (if (codecs.dolbyVision) CODEC_BIT_DOLBY_VISION else 0) or
            (if (codecs.hdr10) CODEC_BIT_HDR10 else 0) or
            (if (codecs.hi10pHw) CODEC_BIT_HI10P_HW else 0) or
            (if (codecs.mpeg4 != null) CODEC_BIT_MPEG4_KNOWN else 0) or
            (if (codecs.mpeg4 == true) CODEC_BIT_MPEG4_SUPPORTED else 0)

    fun decodeCodecSupport(mask: Int): CodecSupport = CodecSupport(
        hevc = (mask and CODEC_BIT_HEVC) != 0,
        av1 = (mask and CODEC_BIT_AV1) != 0,
        dolbyVision = (mask and CODEC_BIT_DOLBY_VISION) != 0,
        hdr10 = (mask and CODEC_BIT_HDR10) != 0,
        hi10pHw = (mask and CODEC_BIT_HI10P_HW) != 0,
        mpeg4 = if ((mask and CODEC_BIT_MPEG4_KNOWN) != 0) {
            (mask and CODEC_BIT_MPEG4_SUPPORTED) != 0
        } else {
            null
        },
    )
}
