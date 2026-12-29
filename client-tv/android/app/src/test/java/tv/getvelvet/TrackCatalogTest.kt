package tv.getvelvet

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
        assertEquals("VobSub" to true, TrackCatalog.subtitleFormat("application/x-media3-cues", "application/vobsub"))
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

    @Test
    fun originalAudioPreferenceResolvesNativeLanguageAndBeatsEnglishDub() {
        assertEquals(listOf("ja"), AudioLanguagePref.ORIGINAL.preferredLanguages("en", "ja").toList())
        assertEquals(listOf("ko"), AudioLanguagePref.ORIGINAL.preferredLanguages("en", "ko").toList())
        assertEquals(listOf("yue", "zh"), AudioLanguagePref.ORIGINAL.preferredLanguages("en", "cn").toList())
        assertEquals(emptyList<String>(), AudioLanguagePref.ORIGINAL.preferredLanguages("en", null).toList())

        // Dual-audio anime MKV where the English dub is Track 1 with default=true and AC-3 5.1,
        // while the original Japanese track is Track 2 with AAC 2.0 and default=false.
        val dualAnime = listOf(
            TrackCatalog.AudioInput(
                id = "1:0", containerIndex = 1, rawLanguage = "eng", rawLabel = "English Dub",
                sampleMimeType = "audio/ac3", channelCount = 6, defaultFlag = true,
                commentaryRole = false, audioDescriptionRole = false, selected = true,
            ),
            TrackCatalog.AudioInput(
                id = "1:1", containerIndex = 2, rawLanguage = "jpn", rawLabel = "Japanese",
                sampleMimeType = "audio/mp4a-latm", channelCount = 2, defaultFlag = false,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
            TrackCatalog.AudioInput(
                id = "1:2", containerIndex = 3, rawLanguage = "jpn", rawLabel = "Director's Commentary",
                sampleMimeType = "audio/ac3", channelCount = 2, defaultFlag = false,
                commentaryRole = true, audioDescriptionRole = false, selected = false,
            ),
        )
        assertEquals(
            1,
            TrackCatalog.pickBestDefaultAudioIndex(
                tracks = dualAnime,
                preferredLangs = AudioLanguagePref.ORIGINAL.preferredLanguages("en", "ja").toList(),
                audioOutput = AudioOutput.OPTICAL_SPDIF,
                preferContainerDefaultOnNoMatch = true,
                fallbackLangs = listOf("en"),
            ),
        )

        // When multiple native tracks exist, respect audioOutput codec priority (AC-3 on optical, TrueHD on eARC).
        val multiJp = listOf(
            TrackCatalog.AudioInput(
                id = "1:0", containerIndex = 1, rawLanguage = "eng", rawLabel = null,
                sampleMimeType = "audio/ac3", channelCount = 6, defaultFlag = true,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
            TrackCatalog.AudioInput(
                id = "1:1", containerIndex = 2, rawLanguage = "jpn", rawLabel = null,
                sampleMimeType = "audio/true-hd", channelCount = 6, defaultFlag = false,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
            TrackCatalog.AudioInput(
                id = "1:2", containerIndex = 3, rawLanguage = "jpn", rawLabel = null,
                sampleMimeType = "audio/ac3", channelCount = 6, defaultFlag = false,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
        )
        assertEquals(
            2,
            TrackCatalog.pickBestDefaultAudioIndex(
                tracks = multiJp,
                preferredLangs = listOf("ja"),
                audioOutput = AudioOutput.OPTICAL_SPDIF,
                preferContainerDefaultOnNoMatch = true,
            ),
        )
        assertEquals(
            1,
            TrackCatalog.pickBestDefaultAudioIndex(
                tracks = multiJp,
                preferredLangs = listOf("ja"),
                audioOutput = AudioOutput.HDMI_EARC,
                preferContainerDefaultOnNoMatch = true,
            ),
        )
    }

    @Test
    fun originalAudioHandlesUntaggedFansubsUnknownMetadataAndDubOnlyReleases() {
        // 1. Untagged ("und") track with label "Japanese 2.0" matches "ja" via label inference.
        val labelOnly = listOf(
            TrackCatalog.AudioInput(
                id = "1:0", containerIndex = 1, rawLanguage = "und", rawLabel = "English Dub 5.1",
                sampleMimeType = "audio/ac3", channelCount = 6, defaultFlag = true,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
            TrackCatalog.AudioInput(
                id = "1:1", containerIndex = 2, rawLanguage = "und", rawLabel = "Japanese 2.0",
                sampleMimeType = "audio/mp4a-latm", channelCount = 2, defaultFlag = false,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
        )
        assertEquals(
            1,
            TrackCatalog.pickBestDefaultAudioIndex(
                tracks = labelOnly,
                preferredLangs = listOf("ja"),
                audioOutput = AudioOutput.OPTICAL_SPDIF,
                preferContainerDefaultOnNoMatch = true,
                fallbackLangs = listOf("en"),
            ),
        )

        // 2. Untagged ("und") default main track alongside a tagged English dub keeps the untagged default.
        val untaggedFansub = listOf(
            TrackCatalog.AudioInput(
                id = "1:0", containerIndex = 1, rawLanguage = "und", rawLabel = "Stereo 2.0",
                sampleMimeType = "audio/mp4a-latm", channelCount = 2, defaultFlag = true,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
            TrackCatalog.AudioInput(
                id = "1:1", containerIndex = 2, rawLanguage = "eng", rawLabel = null,
                sampleMimeType = "audio/ac3", channelCount = 6, defaultFlag = false,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
        )
        assertEquals(
            0,
            TrackCatalog.pickBestDefaultAudioIndex(
                tracks = untaggedFansub,
                preferredLangs = listOf("ja"),
                audioOutput = AudioOutput.OPTICAL_SPDIF,
                preferContainerDefaultOnNoMatch = true,
                fallbackLangs = listOf("en"),
            ),
        )

        // 3. Dub-only release with no Japanese track falls back to viewer's locale language ("en").
        val dubOnly = listOf(
            TrackCatalog.AudioInput(
                id = "1:0", containerIndex = 1, rawLanguage = "fre", rawLabel = null,
                sampleMimeType = "audio/ac3", channelCount = 6, defaultFlag = true,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
            TrackCatalog.AudioInput(
                id = "1:1", containerIndex = 2, rawLanguage = "eng", rawLabel = null,
                sampleMimeType = "audio/ac3", channelCount = 6, defaultFlag = false,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
        )
        assertEquals(
            1,
            TrackCatalog.pickBestDefaultAudioIndex(
                tracks = dubOnly,
                preferredLangs = listOf("ja"),
                audioOutput = AudioOutput.OPTICAL_SPDIF,
                preferContainerDefaultOnNoMatch = true,
                fallbackLangs = listOf("en"),
            ),
        )

        // 4. Unknown original language keeps the container's default non-commentary track instead of forcing English.
        val unknownMeta = listOf(
            TrackCatalog.AudioInput(
                id = "1:0", containerIndex = 1, rawLanguage = "kor", rawLabel = null,
                sampleMimeType = "audio/true-hd", channelCount = 6, defaultFlag = true,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
            TrackCatalog.AudioInput(
                id = "1:1", containerIndex = 2, rawLanguage = "eng", rawLabel = null,
                sampleMimeType = "audio/ac3", channelCount = 6, defaultFlag = false,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
        )
        assertEquals(
            0,
            TrackCatalog.pickBestDefaultAudioIndex(
                tracks = unknownMeta,
                preferredLangs = emptyList(),
                audioOutput = AudioOutput.OPTICAL_SPDIF,
                preferContainerDefaultOnNoMatch = true,
                fallbackLangs = listOf("en"),
            ),
        )
    }

    @Test
    fun opticalSpdifTreatsDtsHdAsItsCoreDtsButNotDtsExpress() {
        fun track(index: Int, mime: String, channels: Int, default: Boolean = false) = TrackCatalog.AudioInput(
            id = "1:$index", containerIndex = index + 1, rawLanguage = "eng", rawLabel = null,
            sampleMimeType = mime, channelCount = channels, defaultFlag = default,
            commentaryRole = false, audioDescriptionRole = false, selected = false,
        )
        fun best(vararg tracks: TrackCatalog.AudioInput) = TrackCatalog.pickBestDefaultAudioIndex(
            tracks = tracks.toList(),
            preferredLangs = listOf("en"),
            audioOutput = AudioOutput.OPTICAL_SPDIF,
        )
        val dtsHd = track(9, "audio/vnd.dts.hd", 6)
        for (stereo in listOf("audio/mp4a-latm", "audio/eac3")) {
            assertEquals(stereo, 1, best(track(0, stereo, 2, default = true), dtsHd))
        }
        assertEquals("plain DTS and AC-3 still win", 0, best(track(0, "audio/vnd.dts", 6), dtsHd))
        assertEquals(0, best(track(0, "audio/ac3", 6), dtsHd))

        assertEquals("Optical native", TrackCatalog.audioOpticalTruth("audio/vnd.dts.hd", AudioOutput.OPTICAL_SPDIF, 8))
        val express = "audio/vnd.dts.hd;profile=lbr"
        assertEquals("Heavy for optical", TrackCatalog.audioOpticalTruth(express, AudioOutput.OPTICAL_SPDIF, 6))
        assertEquals(0, best(track(0, "audio/mp4a-latm", 2), track(1, express, 6)))
    }

    @Test
    fun opticalSpdifGatesLpcmNativeToStereoAndDemotesMultichannelPcm() {
        assertEquals("Optical native", TrackCatalog.audioOpticalTruth("audio/raw", AudioOutput.OPTICAL_SPDIF, channelCount = 1))
        assertEquals("Optical native", TrackCatalog.audioOpticalTruth("audio/raw", AudioOutput.OPTICAL_SPDIF, channelCount = 2))
        assertEquals("Optical downmix", TrackCatalog.audioOpticalTruth("audio/raw", AudioOutput.OPTICAL_SPDIF, channelCount = 6))
        assertEquals("Optical downmix", TrackCatalog.audioOpticalTruth("audio/raw", AudioOutput.OPTICAL_SPDIF, channelCount = 8))

        // On Optical S/PDIF, DD+ 5.1 ranks ahead of multichannel PCM 5.1 (which cannot pass natively over TOSLINK).
        val multiPcmVsEac3 = listOf(
            TrackCatalog.AudioInput(
                id = "1:0", containerIndex = 1, rawLanguage = "eng", rawLabel = "PCM 5.1",
                sampleMimeType = "audio/raw", channelCount = 6, defaultFlag = true,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
            TrackCatalog.AudioInput(
                id = "1:1", containerIndex = 2, rawLanguage = "eng", rawLabel = "DD+ 5.1",
                sampleMimeType = "audio/eac3", channelCount = 6, defaultFlag = false,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
        )
        assertEquals(
            1,
            TrackCatalog.pickBestDefaultAudioIndex(
                tracks = multiPcmVsEac3,
                preferredLangs = listOf("en"),
                audioOutput = AudioOutput.OPTICAL_SPDIF,
            ),
        )

        // Stereo LPCM 2.0 remains optical-native and ranks ahead of DD+.
        val stereoPcmVsEac3 = listOf(
            TrackCatalog.AudioInput(
                id = "1:0", containerIndex = 1, rawLanguage = "eng", rawLabel = "DD+ 5.1",
                sampleMimeType = "audio/eac3", channelCount = 6, defaultFlag = true,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
            TrackCatalog.AudioInput(
                id = "1:1", containerIndex = 2, rawLanguage = "eng", rawLabel = "PCM 2.0",
                sampleMimeType = "audio/raw", channelCount = 2, defaultFlag = false,
                commentaryRole = false, audioDescriptionRole = false, selected = false,
            ),
        )
        assertEquals(
            1,
            TrackCatalog.pickBestDefaultAudioIndex(
                tracks = stereoPcmVsEac3,
                preferredLangs = listOf("en"),
                audioOutput = AudioOutput.OPTICAL_SPDIF,
            ),
        )
    }
}
