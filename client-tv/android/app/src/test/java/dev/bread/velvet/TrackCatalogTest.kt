package dev.bread.velvet

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class TrackCatalogTest {

    @Test
    fun normalizesIso639CodesScriptsAndAvoidsStartsWithFalseMatches() {
        assertEquals("en", TrackCatalog.normalizeLanguageTag("eng"))
        assertEquals("zh-Hans", TrackCatalog.normalizeLanguageTag("zhs"))
        assertEquals("zh-Hans", TrackCatalog.normalizeLanguageTag("zh-CN"))
        assertEquals("zh-Hant", TrackCatalog.normalizeLanguageTag("zh_TW"))
        assertEquals("pt-BR", TrackCatalog.normalizeLanguageTag("pob"))
        assertEquals("fr", TrackCatalog.normalizeLanguageTag("fre"))
        assertNull(TrackCatalog.normalizeLanguageTag("UND"))
        assertNull(TrackCatalog.normalizeLanguageTag("   "))

        assertTrue(TrackCatalog.matchesLanguage("jpn", "ja"))
        assertTrue(TrackCatalog.matchesLanguage("spa", "es"))
        assertTrue(TrackCatalog.matchesLanguage("chi", "zh"))
        assertFalse("ja must not match Javanese (jav)", TrackCatalog.matchesLanguage("jav", "ja"))
        assertFalse("es must not match Estonian (est)", TrackCatalog.matchesLanguage("est", "es"))
        assertFalse("fr must not match Frisian (fry)", TrackCatalog.matchesLanguage("fry", "fr"))

        assertEquals("Chinese (Simplified)", TrackCatalog.displayLanguageName("zh-Hans"))
        assertEquals("Chinese (Traditional)", TrackCatalog.displayLanguageName("zh-Hant"))
        assertEquals("Japanese", TrackCatalog.displayLanguageName("jpn"))
    }

    @Test
    fun detectsMedia3TranscodedFormatsAndSanitizesNonLatinLabelsForZig() {
        assertEquals("SRT" to false, TrackCatalog.subtitleFormat("application/x-media3-cues", "application/x-subrip"))
        assertEquals("PGS" to true, TrackCatalog.subtitleFormat("application/x-media3-cues", "application/pgs"))
        assertEquals("ASS" to false, TrackCatalog.subtitleFormat("application/x-media3-cues", "text/x-ssa"))
        assertEquals("VobSub" to true, TrackCatalog.subtitleFormat("application/vobsub", null))

        // Zig's baked atlas is Latin-only: strip CJK while keeping Latin/punctuation intact.
        assertEquals("", TrackCatalog.sanitizeForEngine("简体中文"))
        assertEquals("Signs & Songs", TrackCatalog.sanitizeForEngine("Signs & Songs 简体"))
    }

    @Test
    fun forcedOnlyNeverSelectsForeignForcedTrackAndDefaultOnPrefersCleanDialogue() {
        val tracks = listOf(
            TrackCatalog.SubtitleInput(
                id = "0:0", containerIndex = 1, rawLanguage = "fre", rawLabel = "Forced",
                sampleMimeType = "application/x-subrip", codecs = null,
                forcedFlag = true, defaultFlag = true, captionRole = false, sdhRole = false, commentaryRole = false, selected = false,
            ),
            TrackCatalog.SubtitleInput(
                id = "0:1", containerIndex = 2, rawLanguage = "eng", rawLabel = "SDH",
                sampleMimeType = "application/pgs", codecs = null,
                forcedFlag = false, defaultFlag = false, captionRole = false, sdhRole = true, commentaryRole = false, selected = false,
            ),
            TrackCatalog.SubtitleInput(
                id = "0:2", containerIndex = 3, rawLanguage = "eng", rawLabel = "English",
                sampleMimeType = "application/x-subrip", codecs = null,
                forcedFlag = false, defaultFlag = false, captionRole = false, sdhRole = false, commentaryRole = false, selected = false,
            ),
        )
        // FORCED_ONLY with English preferred must return null instead of picking French Forced!
        assertNull(TrackCatalog.pickBestForcedSubtitleIndex(tracks, listOf("en")))
        assertEquals(0, TrackCatalog.pickBestForcedSubtitleIndex(tracks, listOf("fr")))
        // DefaultMode.ON must prefer clean full English dialogue (index 2) over English SDH (index 1).
        assertEquals(2, TrackCatalog.pickBestDefaultSubtitleIndex(tracks, listOf("en")))
    }

    @Test
    fun buildsSortedDisambiguatedCatalogAndSerializesCleanJson() {
        val subs = listOf(
            TrackCatalog.SubtitleInput(
                id = "0:0", containerIndex = 1, rawLanguage = "chi", rawLabel = "简体中文",
                sampleMimeType = "application/x-media3-cues", codecs = "application/x-subrip",
                forcedFlag = false, defaultFlag = true, captionRole = false, sdhRole = false, commentaryRole = false, selected = false,
            ),
            TrackCatalog.SubtitleInput(
                id = "0:1", containerIndex = 2, rawLanguage = "eng", rawLabel = null,
                sampleMimeType = "application/x-media3-cues", codecs = "application/pgs",
                forcedFlag = false, defaultFlag = false, captionRole = false, sdhRole = false, commentaryRole = false, selected = false,
            ),
            TrackCatalog.SubtitleInput(
                id = "0:2", containerIndex = 3, rawLanguage = "eng", rawLabel = null,
                sampleMimeType = "application/x-media3-cues", codecs = "application/pgs",
                forcedFlag = false, defaultFlag = false, captionRole = false, sdhRole = false, commentaryRole = false, selected = true,
            ),
            TrackCatalog.SubtitleInput(
                id = "0:3", containerIndex = 4, rawLanguage = "eng", rawLabel = "Signs & Songs",
                sampleMimeType = "application/x-media3-cues", codecs = "text/x-ssa",
                forcedFlag = false, defaultFlag = false, captionRole = false, sdhRole = false, commentaryRole = false, selected = false,
            ),
        )
        val audios = listOf(
            TrackCatalog.AudioInput(
                id = "1:0", containerIndex = 1, rawLanguage = "eng", rawLabel = "",
                sampleMimeType = "audio/ac3", channelCount = 6, defaultFlag = true,
                commentaryRole = false, audioDescriptionRole = false, selected = true,
            ),
        )

        val catalog = TrackCatalog.build(
            subtitleInputs = subs,
            audioInputs = audios,
            textDisabled = false,
            unsupportedSubCount = 2,
            preferredSubLangs = listOf("en"),
            preferredAudioLangs = listOf("en"),
            audioOutput = AudioOutput.OPTICAL_SPDIF,
            tracksLoaded = true,
        )

        assertTrue(catalog.hasPreferredSub)
        assertTrue(catalog.activeIsBitmap)
        assertEquals(2, catalog.unsupportedSubCount)
        assertEquals("English · AC-3 5.1", catalog.audioLabel)
        assertEquals("English #2", catalog.subtitleLabel)
        // English tracks promoted ahead of Chinese, duplicate unlabeled English disambiguated as #1 / #2,
        // and label-only "Signs & Songs" recognized as Forced.
        assertEquals(listOf("English #1", "English #2", "English · Forced", "Chinese"), catalog.subtitleTracks.map { it.label })
        assertEquals(listOf("PGS", "PGS", "ASS", "SRT"), catalog.subtitleTracks.map { it.format })

        val parsed = JSONObject(catalog.toJson())
        assertEquals("English #2", parsed.getString("subtitle_label"))
        assertEquals(4, parsed.getJSONArray("subtitle_tracks").length())
        assertEquals("Optical native · Track 1", parsed.getJSONArray("audio_tracks").getJSONObject(0).getString("detail"))
    }
}
