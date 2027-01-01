package tv.getvelvet

/**
 * User-selected audio output mode. `AUTO` follows the hardware preset in [DeviceProfiles].
 * Wire values mirror `client-tv/engine/src/core/types.zig::AudioOutputSetting`.
 */
enum class AudioOutputSetting(val wire: String, val label: String) {
    AUTO("auto", "Auto"),
    OPTICAL_SPDIF("optical_spdif", "Optical S/PDIF"),
    HDMI_EARC("hdmi_earc", "HDMI eARC"),
    STEREO_PCM("stereo_pcm", "Stereo PCM");

    fun toOverrideWire(): String? = if (this == AUTO) null else wire

    companion object {
        fun fromWire(value: String?): AudioOutputSetting? = entries.firstOrNull { it.wire == value }
    }
}

/** Preferred spoken audio track language. Wire values mirror `types.zig::AudioLanguagePref`. */
enum class AudioLanguagePref(val wire: String, val label: String) {
    ORIGINAL("original", "Original"),
    DEVICE_DEFAULT("device_default", "Device default"),
    EN("en", "English"),
    JA("ja", "Japanese"),
    ES("es", "Spanish"),
    FR("fr", "French");

    fun preferredLanguages(
        defaultLocaleLang: String,
        originalLanguage: String? = null,
    ): Array<String> = when (this) {
        ORIGINAL -> when (val norm = TrackCatalog.baseLanguage(originalLanguage)) {
            null -> emptyArray()
            "yue" -> arrayOf("yue", "zh")
            "zh" -> arrayOf("zh", "yue")
            else -> arrayOf(norm)
        }
        DEVICE_DEFAULT -> listOf(defaultLocaleLang, "en").filter { it.isNotBlank() }.distinct().toTypedArray()
        EN -> arrayOf("en")
        JA -> arrayOf("ja", "en")
        ES -> arrayOf("es", "en")
        FR -> arrayOf("fr", "en")
    }

    companion object {
        fun fromWire(value: String?): AudioLanguagePref? = entries.firstOrNull { it.wire == value }
    }
}

/** Seek interval in seconds for OSD scrubbing and remote FF/REW keys. */
enum class SeekStep(val secs: Int) {
    S10(10),
    S15(15),
    S30(30);

    companion object {
        val DEFAULT = S15

        fun fromSecs(value: Int?): SeekStep? = entries.firstOrNull { it.secs == value }
    }
}

/** Whether subtitles auto-enable at the start of a title. */
enum class SubtitleDefaultMode(val wire: String, val label: String) {
    ON("on", "On"),
    FORCED_ONLY("forced_only", "Forced only"),
    OFF("off", "Off");

    companion object {
        fun fromWire(value: String?): SubtitleDefaultMode? = entries.firstOrNull { it.wire == value }
    }
}

/** Preferred subtitle track language when subtitles are enabled. */
enum class SubtitleLanguagePref(val wire: String, val label: String) {
    DEVICE_DEFAULT("device_default", "Device default"),
    EN("en", "English"),
    JA("ja", "Japanese"),
    ES("es", "Spanish"),
    FR("fr", "French");

    fun preferredLanguages(defaultLocaleLang: String): Array<String> = when (this) {
        DEVICE_DEFAULT -> listOf(defaultLocaleLang, "en").filter { it.isNotBlank() }.distinct().toTypedArray()
        EN -> arrayOf("en")
        JA -> arrayOf("ja", "en")
        ES -> arrayOf("es", "en")
        FR -> arrayOf("fr", "en")
    }

    companion object {
        fun fromWire(value: String?): SubtitleLanguagePref? = entries.firstOrNull { it.wire == value }
    }
}

/**
 * Skip Intro / Skip Recap behaviour. `ASK` shows a chip, `AUTO_INTROS` auto-skips exact
 * (MKV-chapter) intros only, `AUTO_ALL` auto-skips exact intros and recaps, `OFF` hides both.
 * Imprecise (external database) segments are never auto-skipped.
 */
enum class SkipSegmentsMode(val wire: String) {
    ASK("ask"),
    AUTO_INTROS("auto_intros"),
    AUTO_ALL("auto_all"),
    OFF("off");

    companion object {
        fun fromWire(raw: String?): SkipSegmentsMode =
            entries.firstOrNull { it.wire.equals(raw?.trim(), ignoreCase = true) } ?: ASK
    }
}

/**
 * Velvet v3 5-dye Swatch Book choice for resting chrome and fallback felt color.
 * Wire values match `client-tv/engine/src/core/dye.zig::DyeId`.
 */
enum class FeltDye(val wire: String) {
    OXBLOOD("oxblood"),
    BOTTLE("bottle"),
    OCHRE("ochre"),
    RUST("rust"),
    TEAL("teal");

    companion object {
        val DEFAULT: FeltDye = OXBLOOD

        fun fromWire(raw: String?): FeltDye =
            entries.firstOrNull { it.wire.equals(raw?.trim(), ignoreCase = true) } ?: DEFAULT
    }
}

/**
 * Browse & connection wall poster density on this TV.
 * Wire values match `client-tv/engine/src/core/types.zig::PosterSize`.
 */
enum class PosterSize(val wire: String, val columns: Int) {
    REGULAR("regular", 6),
    COMPACT("compact", 8);

    companion object {
        val DEFAULT: PosterSize = REGULAR

        fun fromWire(raw: String?): PosterSize =
            entries.firstOrNull { it.wire.equals(raw?.trim(), ignoreCase = true) } ?: DEFAULT
    }
}

/**
 * Library tab-bar sort on this TV (device-level, like [PosterSize]; survives viewer switches).
 * Wire values match `client-tv/engine/src/core/types.zig::LibrarySort`.
 */
enum class LibrarySort(val wire: String) {
    RECENT("recent"),
    AZ("az");

    companion object {
        val DEFAULT: LibrarySort = RECENT

        fun fromWire(raw: String?): LibrarySort? =
            entries.firstOrNull { it.wire.equals(raw?.trim(), ignoreCase = true) }
    }
}

internal fun frameRateDelay(seconds: Int): Int = when (seconds) {
    2, 4, 5, 6, 8, 10 -> seconds
    else -> 0
}

internal fun audioDelay(ms: Int): Int = ms.coerceIn(-500, 500) / 25 * 25

data class PlaybackSettings(
    val audioOutput: AudioOutputSetting = AudioOutputSetting.AUTO,
    val volumeLeveling: Boolean = false,
    val audioLang: AudioLanguagePref = AudioLanguagePref.ORIGINAL,
    val seekStep: SeekStep = SeekStep.DEFAULT,
    val instantTrailer: Boolean = false,
    /** Settings › Playback › Trailer sound: start Detail theater trailers unmuted (default On). */
    val trailerSound: Boolean = true,
    val autoPlayNext: Boolean = true,
    val reducedMotion: Boolean = false,
    val skipSegments: SkipSegmentsMode = SkipSegmentsMode.ASK,
    val matchFrameRate: Boolean = false,
    val frameRateDelaySecs: Int = 0,
    val audioDelayMs: Int = 0,
    val ownedOnly: Boolean = false,
    /** Settings › Playback › Chapters: chapter markers, snapping and the Chapters list (default Off). */
    val chaptersEnabled: Boolean = false,
    /** Settings › System › Default felt: resting Swatch Book dye (default Velvet Oxblood). */
    val defaultFelt: FeltDye = FeltDye.DEFAULT,
    /** Settings › System › Adaptive color: shift title/playback accents toward focused artwork (default Off). */
    val adaptiveColor: Boolean = false,
    /** Settings › System › Poster size: browse & connection wall poster density (default Regular / 6 per row). */
    val posterSize: PosterSize = PosterSize.DEFAULT,
    /** Settings › System › Hide watched: browse walls drop watched titles (default Off). */
    val hideWatched: Boolean = false,
    /** Settings › System › Blur unwatched episodes: blur episode thumbnails until watched (default Off). */
    val blurUnwatchedEpisodes: Boolean = false,
)
