package tv.getvelvet

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Test

class PlaybackTrackDefaultsTest {
    private val anime = PlayContext.of("work:71", null, 1, 1)
    private val tracks = listOf("ja", "en", "fr", "es").mapIndexed { index, lang ->
        TrackCatalog.AudioInput(
            lang, index + 1, lang, null, "audio/aac", 2,
            defaultFlag = index == 0, commentaryRole = false, audioDescriptionRole = false, selected = false,
        )
    }
    private val subtitles = listOf("en", "en", "fr", "es").mapIndexed { index, lang ->
        TrackCatalog.SubtitleInput(
            "s$index", index + 1, lang, if (index == 0) "Signs & Songs" else "Dialogue", "text/x-ssa", null,
            forcedFlag = index == 0, defaultFlag = false, captionRole = false,
            sdhRole = false, commentaryRole = false, selected = false,
        )
    }

    private fun defaults(
        reply: String,
        deviceAudio: AudioLanguagePref = AudioLanguagePref.ORIGINAL,
        context: PlayContext = anime,
    ) = PlaybackTrackDefaults(context.withResolveResponse(JSONObject(reply)), deviceAudio, SubtitleLanguagePref.DEVICE_DEFAULT, "fr")

    @Test
    fun resolvedModeWinsOverDeviceAndHonorsHydratedOriginalAndExplicitLanguage() {
        fun verify(reply: String, expected: Int, deviceAudio: AudioLanguagePref = AudioLanguagePref.ORIGINAL) {
            val defaults = defaults(reply, deviceAudio)
            assertEquals(reply, tracks[expected].rawLanguage, defaults.audio.first())
            assertEquals(reply, expected, defaults.pickAudio(tracks, AudioOutput.STEREO_PCM))
        }
        verify("""{"audio_mode":"dub"}""", 1)
        verify("""{"audio_mode":"dub","preferred_subtitle_lang":"es"}""", 3)
        verify("""{"audio_mode":"dual"}""", 1, AudioLanguagePref.JA)
        verify("""{"audio_mode":"dual","preferred_audio_lang":"fr","preferred_subtitle_lang":"es"}""", 2)
        verify("""{"audio_mode":"sub","preferred_audio_lang":"es"}""", 0, AudioLanguagePref.DEVICE_DEFAULT)
        verify("""{"audio_mode":"sub","original_language":"fra"}""", 2, AudioLanguagePref.EN)
        verify("""{"audio_mode":"original","original_language":"ja"}""", 0, AudioLanguagePref.DEVICE_DEFAULT)
        verify("""{"audio_mode":"original","preferred_audio_lang":"es"}""", 3)
        val nativeFilm = PlayContext.of("al:42", JSONObject("""{"kind":"movie"}"""), null, null)
        val film = defaults("""{"audio_mode":"dub","preferred_audio_lang":"en","preferred_subtitle_lang":"en"}""", context = nativeFilm)
        assertEquals(1, film.pickAudio(tracks, AudioOutput.STEREO_PCM))
        assertEquals(0, film.pickSubtitle(subtitles, SubtitleDefaultMode.ON, "en"))
    }

    @Test
    fun dualUsesOriginalAndFullSubtitlesBeforeAnUnrelatedDefaultWhenTheDubIsMissing() {
        val reply = """{"audio_mode":"dual","original_language":"jpn","preferred_audio_lang":"fr","preferred_subtitle_lang":"es"}"""
        val noFrench = listOf(tracks[1].copy(defaultFlag = true), tracks[0].copy(defaultFlag = false))
        for (context in listOf(anime, PlayContext.of("series:11", null, 1, 1), PlayContext.of("movie:2", null, null, null))) {
            val dual = defaults(reply, AudioLanguagePref.EN, context)
            assertEquals(listOf("fr", "ja"), dual.audio)
            assertEquals(1, dual.pickAudio(noFrench, AudioOutput.STEREO_PCM))
            assertEquals(3, dual.pickSubtitle(subtitles, SubtitleDefaultMode.ON, "ja"))
            assertEquals(2, dual.pickAudio(noFrench + tracks[2], AudioOutput.STEREO_PCM))
        }
    }

    @Test
    fun onlyVerifiedSameLanguageDubUsesSignsAndManualCaptionDefaultsStillApply() {
        val dual = defaults("""{"audio_mode":"dual"}""")
        assertEquals(listOf("en"), dual.subtitles)
        assertEquals(0, dual.pickSubtitle(subtitles, SubtitleDefaultMode.ON, "eng"))
        assertNull(dual.pickSubtitle(subtitles.drop(1), SubtitleDefaultMode.ON, "en"))
        assertNull(dual.pickSubtitle(subtitles, SubtitleDefaultMode.OFF, "ja"))
        assertEquals(0, dual.pickSubtitle(subtitles, SubtitleDefaultMode.FORCED_ONLY, "ja"))
        for (audio in listOf("ja", "und", null)) {
            assertEquals(1, dual.pickSubtitle(subtitles, SubtitleDefaultMode.ON, audio))
        }
        val commentary = tracks[1].copy(commentaryRole = true)
        assertEquals(0, dual.pickAudio(listOf(tracks[0], commentary), AudioOutput.STEREO_PCM))
        val dub = defaults("""{"audio_mode":"dub","preferred_audio_lang":"en","preferred_subtitle_lang":"fr"}""")
        assertEquals(2, dub.pickSubtitle(subtitles, SubtitleDefaultMode.ON, "en"))
        val liveAction = defaults("""{"audio_mode":"original","original_language":"ja","preferred_audio_lang":"en","preferred_subtitle_lang":"en"}""",
            context = PlayContext.of("movie:1", null, null, null))
        assertEquals(1, liveAction.pickSubtitle(subtitles, SubtitleDefaultMode.ON, "en"))
    }

    @Test
    fun legacyOrInvalidResolveDoesNotInheritThePreviousWorkOrOverrideFutureRequests() {
        val previous = anime.withResolveResponse(JSONObject("""{"audio_mode":"dub","preferred_audio_lang":"es"}"""))
        val next = previous.resolveRequest("tv")
        assertFalse(next.has("audio_mode"))
        assertFalse(next.has("preferred_audio_lang"))
        assertFalse(next.has("preferred_subtitle_lang"))
        for (reply in listOf("{}", """{"audio_mode":"unknown","preferred_audio_lang":"es"}""")) {
            assertNull(previous.withResolveResponse(JSONObject(reply)).resolvedLanguages)
            assertEquals(0, defaults(reply, context = previous).pickAudio(tracks, AudioOutput.STEREO_PCM))
            assertEquals(2, defaults(reply, AudioLanguagePref.DEVICE_DEFAULT, previous).pickAudio(tracks, AudioOutput.STEREO_PCM))
        }
        val malformed = defaults("""{"audio_mode":"dual","preferred_audio_lang":42,"preferred_subtitle_lang":"x?"}""")
        assertEquals(listOf("en", "ja"), malformed.audio)
        assertEquals(listOf("en"), malformed.subtitles)
    }
}
