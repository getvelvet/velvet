package tv.getvelvet

import org.json.JSONObject

/** The Brain resolves per-work choices before profile defaults. An old Brain supplies no mode. */
data class ResolvedLanguages(
    val mode: String,
    val audio: String?,
    val subtitle: String?,
) {
    companion object {
        fun parse(response: JSONObject): ResolvedLanguages? {
            val mode = response.opt("audio_mode") as? String ?: return null
            if (mode !in setOf("original", "sub", "dub", "dual")) return null
            fun language(key: String) = (response.opt(key) as? String)?.takeIf { code ->
                code.length == 2 && code.all { it in 'a'..'z' }
            }
            val subtitle = language("preferred_subtitle_lang")
                ?: if (mode == "sub" || mode == "dual") "en" else null
            val preferred = language("preferred_audio_lang")
            val audio = when (mode) {
                "dub", "dual" -> preferred ?: subtitle ?: "en"
                "sub" -> null // Use the hydrated original, even with a conflicting language hint.
                else -> preferred
            }
            return ResolvedLanguages(mode, audio, subtitle)
        }
    }
}

internal fun PlayContext?.subtitleLanguages(pref: SubtitleLanguagePref, locale: String): List<String> =
    this?.resolvedLanguages?.subtitle?.let { listOf(it) } ?: pref.preferredLanguages(locale).toList()

/** One language order for Media3 startup, supported-track selection and the track picker. */
internal class PlaybackTrackDefaults(
    context: PlayContext?,
    audioPref: AudioLanguagePref,
    subtitlePref: SubtitleLanguagePref,
    locale: String,
) {
    private val resolved = context?.resolvedLanguages
    private val preferOriginal = resolved?.let { it.mode == "sub" || it.mode == "original" }
        ?: (audioPref == AudioLanguagePref.ORIGINAL)
    private val animeOriginal = context?.takeIf {
        (it.kind == "anime" || it.mediaId.startsWith("anime:") || it.isNativeWork) &&
            (resolved != null || preferOriginal || audioPref == AudioLanguagePref.DEVICE_DEFAULT)
    }?.let { it.originalLanguage ?: "ja" }
    private val fallback = AudioLanguagePref.DEVICE_DEFAULT.preferredLanguages(locale).toList()
    private val original = AudioLanguagePref.ORIGINAL.preferredLanguages(locale, context?.originalLanguage ?: animeOriginal)
    val audio = when {
        resolved == null -> audioPref.preferredLanguages(locale, context?.originalLanguage).toList()
        // Dual can qualify on original audio with the requested subtitles alone. Give Media3
        // and the supported-track picker the same fallback ahead of any container default.
        resolved.mode == "dual" -> (listOfNotNull(resolved.audio) + original).distinct()
        resolved.audio != null && !TrackCatalog.matchesLanguage(context?.originalLanguage, resolved.audio) ->
            listOf(resolved.audio)
        else -> original.toList()
    }
    val subtitles = context.subtitleLanguages(subtitlePref, locale)
    val preserveContainerDefault = preferOriginal && audio.isEmpty()

    fun pickAudio(inputs: List<TrackCatalog.AudioInput>, output: AudioOutput): Int? {
        if (animeOriginal != null) {
            val target = audio.firstOrNull() ?: animeOriginal
            val choice = TrackCatalog.pickAnimeTracks(
                mode = if (TrackCatalog.matchesLanguage(target, animeOriginal)) "sub" else "dub",
                originalLang = animeOriginal,
                preferredAudioLang = target,
                preferredSubLang = subtitles.firstOrNull() ?: "en",
                audioTracks = inputs,
                subtitleTracks = emptyList(),
            ).audioIndex
            if (choice != null) return choice
        }
        return TrackCatalog.pickBestDefaultAudioIndex(inputs, audio, output, preferOriginal, fallback)
    }

    fun pickSubtitle(
        inputs: List<TrackCatalog.SubtitleInput>,
        mode: SubtitleDefaultMode,
        selectedAudio: String?,
    ): Int? {
        when (mode) {
            SubtitleDefaultMode.OFF -> return null
            SubtitleDefaultMode.FORCED_ONLY -> return TrackCatalog.pickBestForcedSubtitleIndex(inputs, subtitles)
            SubtitleDefaultMode.ON -> Unit
        }
        if (animeOriginal != null) {
            val target = subtitles.firstOrNull() ?: "en"
            // Only a verified dub in the requested subtitle language can suppress full dialogue.
            // A missing dub, unknown audio or a different subtitle target still needs dialogue.
            val dub = TrackCatalog.matchesLanguage(selectedAudio, target) &&
                !TrackCatalog.matchesLanguage(selectedAudio, animeOriginal)
            val choice = TrackCatalog.pickAnimeTracks(
                mode = if (dub) "dub" else "sub",
                originalLang = animeOriginal,
                preferredAudioLang = target,
                preferredSubLang = target,
                audioTracks = emptyList(),
                subtitleTracks = inputs,
            ).subtitleIndex
            if (choice != null || dub) return choice
        }
        return TrackCatalog.pickBestDefaultSubtitleIndex(inputs, subtitles)
    }
}
