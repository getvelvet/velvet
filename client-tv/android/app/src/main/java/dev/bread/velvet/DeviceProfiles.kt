package dev.bread.velvet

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
     * @param model `Build.MODEL`
     * @param device `Build.DEVICE`. Chromecast with Google TV reports MODEL "Chromecast" and
     *   DEVICE "sabrina", so both have to be checked.
     * @param audioOverride optional wire value, for a device wired differently than its preset.
     * @param displayModes active and supported physical modes, probed for HDMI dongles and unknown devices.
     */
    fun resolve(
        model: String,
        device: String,
        deviceId: String,
        probe: () -> CodecSupport,
        audioOverride: String? = null,
        displayModes: () -> List<DisplayResolution> = { emptyList() },
    ): VelvetDeviceProfile {
        val base = when {
            model.equals("AFTDCT31", ignoreCase = true) -> VelvetDeviceProfile(
                deviceId, "Fire TV (AFTDCT31)", "AFTDCT31", 3840, 2160,
                supportsHevc = true, supportsAv1 = true, supportsDolbyVision = true,
                supportsHdr10 = true, audioOutput = AudioOutput.OPTICAL_SPDIF, maxBitrateMbps = 65,
            )

            model.equals("sabrina", ignoreCase = true) ||
                device.equals("sabrina", ignoreCase = true) -> {
                val resolution = highestResolution(displayModes(), fallback = DisplayResolution(3840, 2160))
                VelvetDeviceProfile(
                    deviceId, "Chromecast with Google TV", "sabrina", resolution.width, resolution.height,
                    supportsHevc = true, supportsAv1 = false, supportsDolbyVision = true,
                    supportsHdr10 = true, audioOutput = AudioOutput.STEREO_PCM,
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
                    // Stereo is the only output that is safe to assume on unknown hardware.
                    audioOutput = AudioOutput.STEREO_PCM, maxBitrateMbps = bitrateCapForHeight(resolution.height),
                    hasHi10pHw = codecs.hi10pHw,
                )
            }
        }
        val override = AudioOutput.fromWire(audioOverride) ?: return base
        return base.copy(audioOutput = override)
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
