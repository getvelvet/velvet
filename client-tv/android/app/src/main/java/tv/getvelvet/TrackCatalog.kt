package tv.getvelvet

import org.json.JSONArray
import org.json.JSONObject
import java.util.Locale

/**
 * Pure JVM-testable track normalization, labeling, sorting, disambiguation, and
 * Projectionist Rail JSON serialization for embedded + external audio & subtitle tracks.
 */
object TrackCatalog {

    data class SubtitleInput(
        val id: String,
        val containerIndex: Int, // 1-based for embedded, 0 for external
        val rawLanguage: String?,
        val rawLabel: String?,
        val sampleMimeType: String?,
        val codecs: String?,
        val forcedFlag: Boolean,
        val defaultFlag: Boolean,
        val captionRole: Boolean,
        val sdhRole: Boolean,
        val commentaryRole: Boolean,
        val selected: Boolean,
        val external: Boolean = false,
        val provider: String? = null,
    )

    data class AudioInput(
        val id: String,
        val containerIndex: Int,
        val rawLanguage: String?,
        val rawLabel: String?,
        val sampleMimeType: String?,
        val channelCount: Int,
        val defaultFlag: Boolean,
        val commentaryRole: Boolean,
        val audioDescriptionRole: Boolean,
        val selected: Boolean,
    )

    data class SubtitleItem(
        val id: String,
        val label: String,
        val detail: String,
        val format: String,
        val lang: String,
        val langName: String,
        val preferred: Boolean,
        val selected: Boolean,
        val forced: Boolean,
        val sdh: Boolean,
        val commentary: Boolean,
        val external: Boolean,
        val isBitmap: Boolean,
    )

    data class AudioItem(
        val id: String,
        val label: String,
        val codec: String,
        val detail: String,
        val lang: String,
        val selected: Boolean,
    )

    data class ExternalTrack(
        val id: String,
        val provider: String,
        val language: String,
        val languageName: String,
        val label: String,
        val format: String,
        val mimeType: String,
        val url: String,
        val hearingImpaired: Boolean,
        val forced: Boolean,
        /** Cue-Clock lease (`sync_id`): attach `url?sync=<id>` for the copy retimed to the playing file. Never logged. */
        val syncId: String? = null,
        /** OpenSubtitles matched the playing file's hash: already timed to this exact file. */
        val hashMatch: Boolean = false,
    )

    data class BuiltCatalog(
        val audioLabel: String,
        val subtitleLabel: String,
        val textDisabled: Boolean,
        val activeIsBitmap: Boolean,
        val unsupportedSubCount: Int,
        val hasPreferredSub: Boolean,
        val preferredLangLabel: String,
        val externalStatus: String,
        val externalMessage: String,
        val subtitleTracks: List<SubtitleItem>,
        val audioTracks: List<AudioItem>,
        /** Rail escape for an auto-synced online subtitle; see [SubtitleSync.decorate]. */
        val syncTiming: SubtitleSync.Timing = SubtitleSync.Timing.NONE,
        /** Active forced companion overlay mode (`"embedded"`, `"online"`, or `"none"`). */
        val forcedOverlay: String = "none",
    ) {
        fun toJson(): String = JSONObject()
            .put("audio_label", audioLabel)
            .put("subtitle_label", subtitleLabel)
            .put("text_disabled", textDisabled)
            .put("active_is_bitmap", activeIsBitmap)
            .put("unsupported_sub_count", unsupportedSubCount)
            .put("has_preferred_sub", hasPreferredSub)
            .put("preferred_lang_label", preferredLangLabel)
            .put("external_status", externalStatus)
            .put("external_message", externalMessage)
            .put("forced_overlay", forcedOverlay)
            .put(
                "sync_timing",
                JSONObject()
                    .put("available", syncTiming.available)
                    .put("original", syncTiming.original),
            )
            .put(
                "subtitle_tracks",
                JSONArray().apply {
                    for (t in subtitleTracks) {
                        put(
                            JSONObject()
                                .put("id", t.id)
                                .put("label", t.label)
                                .put("detail", t.detail)
                                .put("format", t.format)
                                .put("lang", t.lang)
                                .put("lang_name", t.langName)
                                .put("preferred", t.preferred)
                                .put("selected", t.selected)
                                .put("forced", t.forced)
                                .put("sdh", t.sdh)
                                .put("external", t.external)
                                .put("is_bitmap", t.isBitmap),
                        )
                    }
                },
            )
            .put(
                "audio_tracks",
                JSONArray().apply {
                    for (t in audioTracks) {
                        put(
                            JSONObject()
                                .put("id", t.id)
                                .put("label", t.label)
                                .put("codec", t.codec)
                                .put("detail", t.detail)
                                .put("lang", t.lang)
                                .put("selected", t.selected),
                        )
                    }
                },
            )
            .toString()
    }

    // ISO 639-2 (T & B) and common container aliases -> BCP-47 primary/script tags.
    private val ISO_MAP = mapOf(
        "eng" to "en", "en" to "en", "english" to "en",
        "chi" to "zh", "zho" to "zh", "zh" to "zh", "cmn" to "zh", "chinese" to "zh", "mandarin" to "zh",
        "zhs" to "zh-Hans", "chs" to "zh-Hans",
        "zht" to "zh-Hant", "cht" to "zh-Hant",
        "yue" to "yue", "cn" to "yue", "cantonese" to "yue",
        "jpn" to "ja", "ja" to "ja", "japanese" to "ja",
        "spa" to "es", "es" to "es", "spanish" to "es",
        "fre" to "fr", "fra" to "fr", "fr" to "fr", "french" to "fr",
        "ger" to "de", "deu" to "de", "de" to "de", "german" to "de",
        "por" to "pt", "pt" to "pt", "pob" to "pt-BR", "portuguese" to "pt",
        "ita" to "it", "it" to "it", "italian" to "it",
        "kor" to "ko", "ko" to "ko", "korean" to "ko",
        "rus" to "ru", "ru" to "ru", "russian" to "ru",
        "ara" to "ar", "ar" to "ar", "arabic" to "ar",
        "dut" to "nl", "nld" to "nl", "nl" to "nl", "dutch" to "nl",
        "pol" to "pl", "pl" to "pl", "polish" to "pl",
        "tur" to "tr", "tr" to "tr", "turkish" to "tr",
        "vie" to "vi", "vi" to "vi", "vietnamese" to "vi",
        "tha" to "th", "th" to "th", "thai" to "th",
        "heb" to "he", "he" to "he", "iw" to "he", "hebrew" to "he",
        "gre" to "el", "ell" to "el", "el" to "el", "greek" to "el",
        "swe" to "sv", "sv" to "sv", "swedish" to "sv",
        "nor" to "no", "nob" to "no", "nno" to "no", "nb" to "no", "nn" to "no", "no" to "no", "norwegian" to "no",
        "dan" to "da", "da" to "da", "danish" to "da",
        "fin" to "fi", "fi" to "fi", "finnish" to "fi",
        "cze" to "cs", "ces" to "cs", "cs" to "cs", "czech" to "cs",
        "rum" to "ro", "ron" to "ro", "ro" to "ro", "romanian" to "ro",
        "hun" to "hu", "hu" to "hu", "hungarian" to "hu",
        "ukr" to "uk", "uk" to "uk", "ukrainian" to "uk",
        "ind" to "id", "id" to "id", "in" to "id", "indonesian" to "id",
        "hin" to "hi", "hi" to "hi", "hindi" to "hi",
        "tam" to "ta", "ta" to "ta", "tamil" to "ta",
        "tel" to "te", "te" to "te", "telugu" to "te",
        "ben" to "bn", "bn" to "bn", "bengali" to "bn",
        "mar" to "mr", "mr" to "mr", "marathi" to "mr",
        "mal" to "ml", "ml" to "ml", "malayalam" to "ml",
        "pan" to "pa", "pa" to "pa", "punjabi" to "pa",
        "urd" to "ur", "ur" to "ur", "urdu" to "ur",
        "per" to "fa", "fas" to "fa", "fa" to "fa", "persian" to "fa",
        "ice" to "is", "isl" to "is", "is" to "is", "icelandic" to "is",
        "cat" to "ca", "ca" to "ca", "catalan" to "ca",
        "baq" to "eu", "eus" to "eu", "eu" to "eu", "basque" to "eu",
        "glg" to "gl", "gl" to "gl", "galician" to "gl",
        "est" to "et", "et" to "et", "estonian" to "et",
        "lav" to "lv", "lv" to "lv", "latvian" to "lv",
        "lit" to "lt", "lt" to "lt", "lithuanian" to "lt",
        "slv" to "sl", "sl" to "sl", "slovenian" to "sl",
        "slo" to "sk", "slk" to "sk", "sk" to "sk", "slovak" to "sk",
        "bul" to "bg", "bg" to "bg", "bulgarian" to "bg",
        "hrv" to "hr", "hr" to "hr", "croatian" to "hr",
        "srp" to "sr", "sr" to "sr", "serbian" to "sr",
        "may" to "ms", "msa" to "ms", "ms" to "ms", "malay" to "ms",
        "fil" to "fil", "tgl" to "tl", "tl" to "tl",
    )

    private val UNDETERMINED = setOf("", "und", "xx", "zxx", "mis", "mul", "unknown", "none")

    private val LABEL_LANGUAGE_RULES: List<Pair<Regex, String>> = listOf(
        Regex("""(\bjapanese\b|日本語)""", RegexOption.IGNORE_CASE) to "ja",
        Regex("""\benglish\b""", RegexOption.IGNORE_CASE) to "en",
        Regex("""(\bkorean\b|한국어)""", RegexOption.IGNORE_CASE) to "ko",
        Regex("""(\bcantonese\b|粤语|粵語)""", RegexOption.IGNORE_CASE) to "yue",
        Regex("""(\bmandarin\b|\bchinese\b|国语|國語|中文)""", RegexOption.IGNORE_CASE) to "zh",
        Regex("""(\bfrench\b|fran[cç]ais)""", RegexOption.IGNORE_CASE) to "fr",
        Regex("""(\bspanish\b|espa[nñ]ol|\blatino\b|\bcastellano\b)""", RegexOption.IGNORE_CASE) to "es",
        Regex("""(\bgerman\b|\bdeutsch\b)""", RegexOption.IGNORE_CASE) to "de",
        Regex("""(\bitalian\b|\bitaliano\b)""", RegexOption.IGNORE_CASE) to "it",
        Regex("""(\bportuguese\b|portugu[eê]s)""", RegexOption.IGNORE_CASE) to "pt",
        Regex("""(\brussian\b|русский)""", RegexOption.IGNORE_CASE) to "ru",
        Regex("""\bhindi\b""", RegexOption.IGNORE_CASE) to "hi",
    )

    private val FORCED_RE = Regex("""\b(forced|signs?\s*(&|and)\s*songs?|foreign\s+parts?)\b""", RegexOption.IGNORE_CASE)
    private val SIGNS_SONGS_RE = Regex("""\b(signs?|songs?)\b""", RegexOption.IGNORE_CASE)
    private val FULL_DIALOGUE_RE = Regex("""\b(full|dialogue)\b""", RegexOption.IGNORE_CASE)
    private val SDH_RE = Regex("""\b(sdh|cc|closed\s*captions?|hearing\s*impaired|hi)\b""", RegexOption.IGNORE_CASE)
    private val COMMENTARY_RE = Regex("""\b(commentary|director'?s?\s+commentary)\b""", RegexOption.IGNORE_CASE)
    private val AUDIO_DESC_RE = Regex("""\b(audio\s+description|descriptive|ad)\b""", RegexOption.IGNORE_CASE)

    /** Normalizes BCP-47 / ISO-639-1 / ISO-639-2(B/T) tags while preserving meaningful script/region subtags. */
    fun normalizeLanguageTag(raw: String?): String? {
        val cleaned = raw?.trim()?.replace('_', '-') ?: return null
        val lower = cleaned.lowercase(Locale.ROOT)
        if (lower in UNDETERMINED) return null

        val parts = lower.split('-').filter { it.isNotEmpty() }
        if (parts.isEmpty()) return null

        val primary = ISO_MAP[parts[0]] ?: parts[0]
        if (primary.contains('-')) return primary
        if (parts.size == 1) return primary

        val second = parts[1]
        return when {
            primary == "zh" && (second == "hans" || second == "cn" || second == "sg" || second == "chs") -> "zh-Hans"
            primary == "zh" && (second == "hant" || second == "tw" || second == "hk" || second == "mo" || second == "cht") -> "zh-Hant"
            primary == "pt" && second == "br" -> "pt-BR"
            primary == "pt" && second == "pt" -> "pt-PT"
            primary == "es" && (second == "419" || second == "mx" || second == "la") -> "es-419"
            primary == "es" && second == "es" -> "es-ES"
            else -> primary
        }
    }

    /** Primary 2/3-letter base language code (`"zh-Hans"` -> `"zh"`, `"jpn"` -> `"ja"`). */
    fun baseLanguage(raw: String?): String? =
        normalizeLanguageTag(raw)?.substringBefore('-')

    /** True when [trackLang] matches [wantedLang] on normalized base language (no `startsWith` false positives). */
    fun matchesLanguage(trackLang: String?, wantedLang: String): Boolean {
        val tBase = baseLanguage(trackLang) ?: return false
        val wBase = baseLanguage(wantedLang) ?: return false
        return tBase.equals(wBase, ignoreCase = true)
    }

    /** Infers a language tag from an untagged track's human label (e.g. `"Japanese 2.0"`). */
    fun inferLanguageFromLabel(rawLabel: String?): String? {
        if (rawLabel.isNullOrBlank()) return null
        return LABEL_LANGUAGE_RULES.firstOrNull { (re, _) -> re.containsMatchIn(rawLabel) }?.second
    }

    /** Normalized language from [rawLanguage], falling back to [rawLabel] when container tags are `"und"`. */
    fun effectiveLanguage(rawLanguage: String?, rawLabel: String?): String? =
        normalizeLanguageTag(rawLanguage) ?: inferLanguageFromLabel(rawLabel)

    /** Always renders in English so the TV engine's Latin font atlas never draws `?`. */
    fun displayLanguageName(code: String?): String? {
        val tag = normalizeLanguageTag(code) ?: return null
        return when (tag) {
            "zh-Hans" -> "Chinese (Simplified)"
            "zh-Hant" -> "Chinese (Traditional)"
            "yue" -> "Cantonese"
            "pt-BR" -> "Portuguese (Brazil)"
            "pt-PT" -> "Portuguese (Portugal)"
            "es-419" -> "Spanish (Latin America)"
            "es-ES" -> "Spanish (Spain)"
            else -> {
                val loc = Locale.forLanguageTag(tag)
                val name = loc.getDisplayLanguage(Locale.ENGLISH)
                if (name.isBlank() || name.equals(tag, ignoreCase = true)) {
                    tag.uppercase(Locale.ROOT)
                } else {
                    name.replaceFirstChar { it.titlecase(Locale.ENGLISH) }
                }
            }
        }
    }

    /**
     * Sanitizes arbitrary container metadata for Zig's baked font atlas (ASCII + Latin-1/Extended-A
     * + typographic punctuation `– — ‘ ’ “ ” • … € ™`), avoiding `?` tofu on CJK/Cyrillic/Arabic labels.
     */
    fun sanitizeForEngine(raw: String?): String {
        if (raw.isNullOrBlank()) return ""
        val sb = StringBuilder(raw.length)
        var prevSpace = false
        for (ch in raw) {
            val cp = ch.code
            val ok = (cp in 0x20..0x7E) ||
                (cp in 0xA0..0x17F) ||
                cp == 0x2013 || cp == 0x2014 ||
                cp == 0x2018 || cp == 0x2019 ||
                cp == 0x201C || cp == 0x201D ||
                cp == 0x2022 || cp == 0x2026 ||
                cp == 0x20AC || cp == 0x2122
            if (ok) {
                if (ch.isWhitespace()) {
                    if (!prevSpace && sb.isNotEmpty()) {
                        sb.append(' ')
                        prevSpace = true
                    }
                } else {
                    sb.append(ch)
                    prevSpace = false
                }
            } else if (ch.isWhitespace()) {
                if (!prevSpace && sb.isNotEmpty()) {
                    sb.append(' ')
                    prevSpace = true
                }
            }
        }
        return sb.toString().trim()
    }

    /** Detects subtitle format checking BOTH [sampleMimeType] and [codecs] (Media3 1.4+ `application/x-media3-cues`). */
    fun subtitleFormat(sampleMimeType: String?, codecs: String?): Pair<String, Boolean> {
        val effective = when {
            sampleMimeType.equals("application/x-media3-cues", ignoreCase = true) && !codecs.isNullOrBlank() -> codecs
            !sampleMimeType.isNullOrBlank() -> sampleMimeType
            !codecs.isNullOrBlank() -> codecs
            else -> ""
        }.lowercase(Locale.ROOT)

        return when {
            "pgs" in effective -> "PGS" to true
            "vobsub" in effective -> "VobSub" to true
            "dvbsubs" in effective || "dvb" in effective -> "DVB" to true
            "subrip" in effective || effective.endsWith("srt") -> "SRT" to false
            "ssa" in effective || "ass" in effective -> "ASS" to false
            "vtt" in effective -> "VTT" to false
            "cea-608" in effective || "cea-708" in effective -> "CC" to false
            "ttml" in effective -> "TTML" to false
            "tx3g" in effective -> "TX3G" to false
            else -> "" to false
        }
    }

    fun isForcedTrack(forcedFlag: Boolean, rawLabel: String?): Boolean =
        forcedFlag || (!rawLabel.isNullOrBlank() && FORCED_RE.containsMatchIn(rawLabel))

    fun isSdhTrack(captionRole: Boolean, sdhRole: Boolean, rawLabel: String?): Boolean =
        captionRole || sdhRole || (!rawLabel.isNullOrBlank() && SDH_RE.containsMatchIn(rawLabel))

    fun isCommentaryTrack(commentaryRole: Boolean, rawLabel: String?): Boolean =
        commentaryRole || (!rawLabel.isNullOrBlank() && COMMENTARY_RE.containsMatchIn(rawLabel))

    /** Clean codec + channels description for an audio track. */
    fun describeAudioCodec(sampleMimeType: String?, channelCount: Int): String {
        val mime = sampleMimeType?.lowercase(Locale.ROOT).orEmpty()
        val codec = when {
            mime == "audio/ac3" -> "AC-3"
            mime == "audio/eac3-joc" -> "DD+ Atmos"
            mime == "audio/eac3" -> "DD+"
            mime == "audio/ac4" -> "AC-4"
            mime == "audio/true-hd" -> "TrueHD"
            mime.startsWith("audio/vnd.dts.hd") -> "DTS-HD"
            mime.startsWith("audio/vnd.dts.uhd") -> "DTS:X"
            mime == "audio/vnd.dts" -> "DTS"
            mime == "audio/mp4a-latm" -> "AAC"
            mime == "audio/mpeg" -> "MP3"
            mime == "audio/flac" -> "FLAC"
            mime == "audio/opus" -> "Opus"
            mime == "audio/raw" -> "PCM"
            mime.isNotBlank() -> mime.substringAfter('/').substringBefore(';').uppercase(Locale.ROOT)
            else -> ""
        }
        val channels = when {
            channelCount <= 0 -> ""
            channelCount == 1 -> "Mono"
            channelCount == 2 -> "2.0"
            channelCount == 6 -> "5.1"
            channelCount == 8 -> "7.1"
            else -> "${channelCount}ch"
        }
        return listOf(codec, channels).filter { it.isNotEmpty() }.joinToString(" ")
    }

    fun audioOpticalTruth(
        sampleMimeType: String?,
        audioOutput: AudioOutput,
        channelCount: Int = 2,
    ): String? {
        val mime = sampleMimeType?.lowercase(Locale.ROOT).orEmpty()
        if (mime.isEmpty()) return null
        return when (audioOutput) {
            AudioOutput.OPTICAL_SPDIF -> when {
                // DTS-HD carries a core DTS stream that passes over optical untouched. DTS Express
                // (`audio/vnd.dts.hd;profile=lbr`) has no core, so it stays heavy below.
                mime == "audio/ac3" || mime == "audio/vnd.dts" || mime == "audio/vnd.dts.hd" -> "Optical native"
                // IEC 60958 Optical S/PDIF carries uncompressed LPCM up to 2.0 stereo only;
                // multichannel LPCM (5.1/7.1) cannot pass through natively and must be downmixed.
                mime == "audio/raw" -> if (channelCount <= 2) "Optical native" else "Optical downmix"
                mime.startsWith("audio/eac3") || mime == "audio/mp4a-latm" || mime == "audio/opus" || mime == "audio/mpeg" -> "Optical downmix"
                mime == "audio/true-hd" || mime.startsWith("audio/vnd.dts.hd") || mime.startsWith("audio/vnd.dts.uhd") -> "Heavy for optical"
                else -> null
            }
            AudioOutput.HDMI_EARC -> when {
                mime == "audio/true-hd" || mime.startsWith("audio/vnd.dts") || mime.startsWith("audio/eac3") || mime == "audio/ac3" -> "HDMI passthrough"
                else -> null
            }
            AudioOutput.STEREO_PCM -> "Stereo mix"
        }
    }

    /** Picks the best embedded/attached subtitle track for `SubtitleDefaultMode.ON`. */
    fun pickBestDefaultSubtitleIndex(
        tracks: List<SubtitleInput>,
        preferredLangs: List<String>,
    ): Int? {
        if (tracks.isEmpty()) return null
        // 1. Try preferred languages in priority order.
        for (lang in preferredLangs) {
            val matching = tracks.withIndex().filter { matchesLanguage(it.value.rawLanguage, lang) }
            if (matching.isNotEmpty()) {
                return matching.minByOrNull { (_, t) ->
                    val forced = isForcedTrack(t.forcedFlag, t.rawLabel)
                    val sdh = isSdhTrack(t.captionRole, t.sdhRole, t.rawLabel)
                    val commentary = isCommentaryTrack(t.commentaryRole, t.rawLabel)
                    val tier = when {
                        !forced && !commentary && !sdh -> 0
                        !forced && !commentary && sdh -> 1
                        forced && !commentary -> 2
                        else -> 3
                    }
                    val defaultBonus = if (t.defaultFlag) 0 else 1
                    val extPenalty = if (t.external) 1 else 0
                    tier * 10 + extPenalty * 2 + defaultBonus
                }?.index
            }
        }
        // 2. If only undetermined tracks exist (common on fansubs/rips), pick the first undetermined non-commentary track.
        if (tracks.all { baseLanguage(it.rawLanguage) == null }) {
            return tracks.withIndex().firstOrNull { !isCommentaryTrack(it.value.commentaryRole, it.value.rawLabel) }?.index
                ?: 0
        }
        return null
    }

    /** Picks the best forced subtitle track matching [preferredLangs], or null (never a wrong-language forced track!). */
    fun pickBestForcedSubtitleIndex(
        tracks: List<SubtitleInput>,
        preferredLangs: List<String>,
    ): Int? {
        val forced = tracks.withIndex().filter { isForcedTrack(it.value.forcedFlag, it.value.rawLabel) }
        if (forced.isEmpty()) return null
        for (lang in preferredLangs) {
            val match = forced.firstOrNull { matchesLanguage(it.value.rawLanguage, lang) }
            if (match != null) return match.index
        }
        return null
    }

    fun isAudioDescriptionTrack(audioDescriptionRole: Boolean, rawLabel: String?): Boolean =
        audioDescriptionRole || (!rawLabel.isNullOrBlank() && AUDIO_DESC_RE.containsMatchIn(rawLabel))

    /**
     * Picks the best default audio track index for [preferredLangs] and [audioOutput].
     *
     * Language always outranks codec and container flags so an English 5.1 dub never beats the
     * film's native Japanese/Korean/French audio. When [preferContainerDefaultOnNoMatch] is true
     * (used by [AudioLanguagePref.ORIGINAL]), an unknown native language or untagged default track
     * keeps the container's default non-commentary track instead of letting Media3's device-locale
     * tie-breaker switch to an English dub.
     */
    fun pickBestDefaultAudioIndex(
        tracks: List<AudioInput>,
        preferredLangs: List<String>,
        audioOutput: AudioOutput,
        preferContainerDefaultOnNoMatch: Boolean = false,
        fallbackLangs: List<String> = emptyList(),
    ): Int? {
        if (tracks.isEmpty()) return null

        fun roleTier(t: AudioInput): Int {
            val commentary = isCommentaryTrack(t.commentaryRole, t.rawLabel)
            val audioDesc = isAudioDescriptionTrack(t.audioDescriptionRole, t.rawLabel)
            return when {
                !commentary && !audioDesc -> 0
                audioDesc && !commentary -> 1
                else -> 2
            }
        }

        fun mimeRank(t: AudioInput): Int {
            val mime = t.sampleMimeType?.lowercase(Locale.ROOT).orEmpty()
            val prefs = audioOutput.preferredAudioMimeTypes
            // Multichannel LPCM (> 2 ch) is NOT native over Optical S/PDIF.
            if (audioOutput == AudioOutput.OPTICAL_SPDIF && mime == "audio/raw" && t.channelCount > 2) {
                return prefs.size
            }
            // Profiled DTS-HD variants (DTS Express) have no core DTS, so optical can't carry them.
            val matchDtsHdVariants = audioOutput != AudioOutput.OPTICAL_SPDIF
            val idx = prefs.indexOfFirst { pref ->
                mime == pref || (matchDtsHdVariants && pref == "audio/vnd.dts.hd" && mime.startsWith("audio/vnd.dts.hd"))
            }
            return if (idx >= 0) idx else prefs.size
        }

        fun bestQuality(candidates: List<IndexedValue<AudioInput>>): Int? =
            candidates.minWithOrNull(
                compareBy<IndexedValue<AudioInput>>(
                    { roleTier(it.value) },
                    { mimeRank(it.value) },
                    { if (it.value.defaultFlag) 0 else 1 },
                    { -it.value.channelCount.coerceAtLeast(0) },
                    { it.value.containerIndex },
                ),
            )?.index

        fun bestContainerDefault(candidates: List<IndexedValue<AudioInput>>): Int? =
            candidates.minWithOrNull(
                compareBy<IndexedValue<AudioInput>>(
                    { roleTier(it.value) },
                    { if (it.value.defaultFlag) 0 else 1 },
                    { it.value.containerIndex },
                ),
            )?.index

        // 1. Match preferred languages in priority order (e.g. title's original language under ORIGINAL).
        for (lang in preferredLangs) {
            val matching = tracks.withIndex().filter { (_, t) ->
                matchesLanguage(effectiveLanguage(t.rawLanguage, t.rawLabel), lang)
            }
            if (matching.isNotEmpty()) return bestQuality(matching)
        }

        if (!preferContainerDefaultOnNoMatch) return null

        val indexed = tracks.withIndex().toList()

        // 2a. Unknown native language (`preferredLangs` empty): keep the container's default main track
        // (or track 1) rather than letting ExoPlayer's system-locale tie-breaker pick an English dub.
        if (preferredLangs.isEmpty()) {
            return bestContainerDefault(indexed)
        }

        // 2b. Native language wasn't explicitly tagged on any track: if the container has an untagged
        // (`und`) default main track (common on fansubs/rips alongside a tagged English dub), keep it.
        val untaggedDefault = indexed.filter { (_, t) ->
            effectiveLanguage(t.rawLanguage, t.rawLabel) == null &&
                t.defaultFlag &&
                roleTier(t) == 0
        }
        if (untaggedDefault.isNotEmpty()) {
            return bestQuality(untaggedDefault)
        }

        // 2c. All tracks are explicitly tagged in other languages (e.g. a dub-only release with no
        // original-language track): prefer the viewer's fallback language, else container default.
        for (lang in fallbackLangs) {
            val matching = indexed.filter { (_, t) ->
                matchesLanguage(effectiveLanguage(t.rawLanguage, t.rawLabel), lang)
            }
            if (matching.isNotEmpty()) return bestQuality(matching)
        }
        return bestContainerDefault(indexed)
    }

    fun build(
        subtitleInputs: List<SubtitleInput>,
        audioInputs: List<AudioInput>,
        textDisabled: Boolean,
        unsupportedSubCount: Int,
        preferredSubLangs: List<String>,
        preferredAudioLangs: List<String>,
        audioOutput: AudioOutput,
        tracksLoaded: Boolean,
        externalStatus: String = "idle",
        externalMessage: String = "",
    ): BuiltCatalog {
        val primaryPrefLang = preferredSubLangs.firstOrNull() ?: "en"
        val primaryPrefLabel = displayLanguageName(primaryPrefLang) ?: "English"
        val activeAudioLang = audioInputs.firstOrNull { it.selected }?.rawLanguage?.let(::baseLanguage)

        data class SubCandidate(
            val input: SubtitleInput,
            val langTag: String,
            val langName: String,
            val forced: Boolean,
            val sdh: Boolean,
            val commentary: Boolean,
            val format: String,
            val isBitmap: Boolean,
            val preferred: Boolean,
            val baseLabel: String,
            val detail: String,
            val sortKey: String,
        )

        val rawSubs = subtitleInputs.map { inp ->
            val langTag = normalizeLanguageTag(inp.rawLanguage) ?: "und"
            val langName = displayLanguageName(inp.rawLanguage) ?: "Track ${inp.containerIndex.coerceAtLeast(1)}"
            val forced = isForcedTrack(inp.forcedFlag, inp.rawLabel)
            val sdh = isSdhTrack(inp.captionRole, inp.sdhRole, inp.rawLabel)
            val commentary = isCommentaryTrack(inp.commentaryRole, inp.rawLabel)
            val (fmt, isBitmap) = subtitleFormat(inp.sampleMimeType, inp.codecs)
            val isPreferred = preferredSubLangs.any { matchesLanguage(inp.rawLanguage, it) }

            val roleTag = when {
                commentary -> "Commentary"
                forced -> "Forced"
                sdh -> "SDH"
                else -> null
            }
            val baseLabel = buildString {
                append(langName)
                if (roleTag != null) {
                    append(" · ")
                    append(roleTag)
                }
                if (inp.external) {
                    append(" · Online")
                }
            }

            val cleanTitle = sanitizeForEngine(inp.rawLabel)
                .takeIf { title ->
                    title.isNotEmpty() &&
                        !title.equals(langName, ignoreCase = true) &&
                        !title.equals(roleTag, ignoreCase = true) &&
                        !title.equals("English", ignoreCase = true) &&
                        !title.equals("Full", ignoreCase = true)
                }
            val detailParts = ArrayList<String>(3)
            if (inp.external) {
                detailParts += (inp.provider?.takeIf { it.isNotBlank() } ?: "OpenSubtitles")
                val extra = cleanTitle?.let { title ->
                    if (title.startsWith("OpenSubtitles", ignoreCase = true)) {
                        title.substringAfter(" · ", "").takeIf { it.isNotBlank() }
                    } else {
                        title
                    }
                }
                if (extra != null) {
                    detailParts += extra
                }
            } else {
                if (cleanTitle != null) {
                    detailParts += cleanTitle
                } else {
                    detailParts += when {
                        commentary -> "Commentary"
                        forced -> "Forced / Signs"
                        sdh -> "Hearing impaired"
                        else -> "Full dialogue"
                    }
                }
                if (inp.containerIndex > 0) detailParts += "Track ${inp.containerIndex}"
            }

            val tier = when {
                isPreferred -> 0
                matchesLanguage(inp.rawLanguage, "en") -> 1
                activeAudioLang != null && matchesLanguage(inp.rawLanguage, activeAudioLang) -> 2
                langTag != "und" -> 3
                else -> 4
            }
            val subTier = when {
                !forced && !sdh && !commentary -> 0
                forced && !commentary -> 1
                sdh && !commentary -> 2
                else -> 3
            }
            val extOrder = if (inp.external) 1 else 0
            val defOrder = if (inp.defaultFlag) 0 else 1
            val sortKey = "%d|%s|%d|%d|%d|%04d".format(
                Locale.ROOT,
                tier,
                langName.lowercase(Locale.ROOT),
                subTier,
                extOrder,
                defOrder,
                inp.containerIndex,
            )

            SubCandidate(
                input = inp,
                langTag = langTag,
                langName = langName,
                forced = forced,
                sdh = sdh,
                commentary = commentary,
                format = if (inp.external && fmt.isEmpty()) "SRT" else fmt,
                isBitmap = isBitmap,
                preferred = isPreferred,
                baseLabel = baseLabel,
                detail = detailParts.joinToString(" · "),
                sortKey = sortKey,
            )
        }.sortedBy { it.sortKey }

        // Disambiguate identical labels (e.g. 4 unlabeled English PGS tracks -> "English #1", "English #2"...)
        val labelTotals = HashMap<String, Int>()
        for (c in rawSubs) labelTotals[c.baseLabel] = (labelTotals[c.baseLabel] ?: 0) + 1
        val labelSeen = HashMap<String, Int>()
        val subtitleItems = rawSubs.map { c ->
            val total = labelTotals[c.baseLabel] ?: 1
            val label = if (total > 1) {
                val n = (labelSeen[c.baseLabel] ?: 0) + 1
                labelSeen[c.baseLabel] = n
                "${c.baseLabel} #$n"
            } else {
                c.baseLabel
            }
            SubtitleItem(
                id = c.input.id,
                label = sanitizeForEngine(label).ifEmpty { "Track ${c.input.containerIndex}" },
                detail = sanitizeForEngine(c.detail),
                format = c.format,
                lang = c.langTag,
                langName = sanitizeForEngine(c.langName),
                preferred = c.preferred,
                selected = c.input.selected && !textDisabled,
                forced = c.forced,
                sdh = c.sdh,
                commentary = c.commentary,
                external = c.input.external,
                isBitmap = c.isBitmap,
            )
        }

        // Audio tracks sorted by preferred language, then default, then container index.
        val audioItems = audioInputs.map { inp ->
            val effLang = effectiveLanguage(inp.rawLanguage, inp.rawLabel)
            val langTag = effLang ?: "und"
            val langName = displayLanguageName(effLang) ?: "Track ${inp.containerIndex.coerceAtLeast(1)}"
            val commentary = isCommentaryTrack(inp.commentaryRole, inp.rawLabel)
            val audioDesc = isAudioDescriptionTrack(inp.audioDescriptionRole, inp.rawLabel)
            val codec = describeAudioCodec(inp.sampleMimeType, inp.channelCount)
            val primary = buildString {
                append(langName)
                if (commentary) append(" · Commentary") else if (audioDesc) append(" · AD")
            }
            val truth = audioOpticalTruth(inp.sampleMimeType, audioOutput, inp.channelCount)
            val cleanTitle = sanitizeForEngine(inp.rawLabel)
                .takeIf { it.isNotEmpty() && !it.equals(langName, ignoreCase = true) && !it.equals(codec, ignoreCase = true) }
            val detailParts = listOfNotNull(
                truth,
                cleanTitle,
                if (inp.containerIndex > 0) "Track ${inp.containerIndex}" else null,
            )
            val prefRank = preferredAudioLangs.indexOfFirst { matchesLanguage(effLang, it) }
            val tier = when {
                prefRank >= 0 -> prefRank
                inp.defaultFlag -> 10
                else -> 20
            }
            val sortKey = "%02d|%d|%04d".format(Locale.ROOT, tier, if (commentary) 1 else 0, inp.containerIndex)
            sortKey to AudioItem(
                id = inp.id,
                label = sanitizeForEngine(primary).ifEmpty { "Audio ${inp.containerIndex}" },
                codec = codec,
                detail = sanitizeForEngine(detailParts.joinToString(" · ")),
                lang = langTag,
                selected = inp.selected,
            )
        }.sortedBy { it.first }.map { it.second }

        val activeSub = subtitleItems.firstOrNull { it.selected }
        val activeAudio = audioItems.firstOrNull { it.selected } ?: audioItems.firstOrNull()

        val subtitleLabel = when {
            !tracksLoaded -> "…"
            subtitleItems.isEmpty() -> "None"
            textDisabled || activeSub == null -> "Off"
            else -> activeSub.label
        }
        val audioLabel = when {
            !tracksLoaded -> "…"
            activeAudio == null -> "None"
            activeAudio.codec.isNotEmpty() -> "${activeAudio.label} · ${activeAudio.codec}"
            else -> activeAudio.label
        }

        return BuiltCatalog(
            audioLabel = audioLabel,
            subtitleLabel = subtitleLabel,
            textDisabled = textDisabled || (tracksLoaded && activeSub == null && subtitleItems.isNotEmpty()),
            activeIsBitmap = activeSub?.isBitmap == true,
            unsupportedSubCount = unsupportedSubCount,
            hasPreferredSub = subtitleItems.any { it.preferred },
            preferredLangLabel = primaryPrefLabel,
            externalStatus = externalStatus,
            externalMessage = sanitizeForEngine(externalMessage),
            subtitleTracks = subtitleItems,
            audioTracks = audioItems,
        )
    }

    /**
     * Anime-aware Sub / Dub / Signs & Songs track selector matching `testdata/anime-track-policy.json`:
     * - Always skips commentary audio when a non-commentary track exists.
     * - `sub` mode: original-language audio + preferred-language full-dialogue subtitle (never Signs & Songs / Forced when full dialogue exists).
     * - `dub` mode: preferred-language audio + preferred-language Signs & Songs / Forced subtitle (or `null` — text disabled — if only full dialogue exists).
     */
    data class AnimeTrackSelection(
        val audioIndex: Int?,
        val subtitleIndex: Int?,
    )

    fun pickAnimeTracks(
        mode: String,
        originalLang: String,
        preferredAudioLang: String,
        preferredSubLang: String,
        audioTracks: List<AudioInput>,
        subtitleTracks: List<SubtitleInput>,
    ): AnimeTrackSelection {
        val wantsDub = mode.equals("dub", ignoreCase = true)
        fun findAudio(lang: String): Int? = audioTracks.indices.firstOrNull { i ->
            val t = audioTracks[i]
            !isCommentaryTrack(t.commentaryRole, t.rawLabel) &&
                matchesLanguage(effectiveLanguage(t.rawLanguage, t.rawLabel), lang)
        }
        val dubAudioIdx = if (wantsDub && !matchesLanguage(preferredAudioLang, originalLang)) {
            findAudio(preferredAudioLang)
        } else {
            null
        }
        val audioIdx = if (wantsDub) {
            dubAudioIdx ?: findAudio(originalLang)
        } else {
            findAudio(originalLang)
        }
        // Only apply dub/signs-only subtitle policy when the audio track is positively identified
        // as a non-original dub (or when caller explicitly passed emptyList() after verifying dub).
        // Untagged (`und`) or original-only releases fall back to full-dialogue subtitles.
        val effectiveDub = wantsDub && (audioTracks.isEmpty() || dubAudioIdx != null)
        fun isSignsOrForced(s: SubtitleInput): Boolean {
            if (s.forcedFlag) return true
            val lbl = s.rawLabel ?: return false
            // Tracks explicitly titled "English [Full + Songs]" or "Full Dialogue + Signs" carry
            // full dialogue and must NOT be misclassified as signs-only.
            if (FULL_DIALOGUE_RE.containsMatchIn(lbl)) return false
            return FORCED_RE.containsMatchIn(lbl) || SIGNS_SONGS_RE.containsMatchIn(lbl)
        }
        val subIdx = if (effectiveDub) {
            subtitleTracks.indices.firstOrNull { i ->
                val s = subtitleTracks[i]
                !isCommentaryTrack(s.commentaryRole, s.rawLabel) &&
                    matchesLanguage(effectiveLanguage(s.rawLanguage, s.rawLabel), preferredSubLang) &&
                    isSignsOrForced(s)
            }
        } else {
            subtitleTracks.indices.firstOrNull { i ->
                val s = subtitleTracks[i]
                !isCommentaryTrack(s.commentaryRole, s.rawLabel) &&
                    matchesLanguage(effectiveLanguage(s.rawLanguage, s.rawLabel), preferredSubLang) &&
                    !isSignsOrForced(s)
            }
        }
        return AnimeTrackSelection(audioIndex = audioIdx, subtitleIndex = subIdx)
    }
}
