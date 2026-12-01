package dev.bread.velvet

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.File

class AnimeTrackPolicyTest {

    private fun locateFixture(): File {
        var dir = File(System.getProperty("user.dir") ?: ".").absoluteFile
        repeat(6) {
            val candidate = File(dir, "testdata/anime-track-policy.json")
            if (candidate.exists()) return candidate
            dir = dir.parentFile ?: return@repeat
        }
        error("Could not locate testdata/anime-track-policy.json from ${System.getProperty("user.dir")}")
    }

    @Test
    fun sharedAnimeTrackPolicyFixtureMatchesTrackCatalog() {
        val doc = JSONObject(locateFixture().readText())
        val cases = doc.getJSONArray("cases")
        assertTrue(cases.length() >= 6)

        for (i in 0 until cases.length()) {
            val c = cases.getJSONObject(i)
            val name = c.getString("name")
            val mode = c.getString("mode")
            val orig = c.getString("original_lang")
            val prefAudio = c.getString("preferred_audio_lang")
            val prefSub = c.getString("preferred_sub_lang")

            val audioArr = c.getJSONArray("audio")
            val audioInputs = (0 until audioArr.length()).map { idx ->
                val a = audioArr.getJSONObject(idx)
                TrackCatalog.AudioInput(
                    id = a.getString("id"),
                    containerIndex = idx + 1,
                    rawLanguage = a.optString("lang", null),
                    rawLabel = a.optString("label", null),
                    sampleMimeType = "audio/aac",
                    channelCount = 2,
                    defaultFlag = idx == 0,
                    commentaryRole = a.optBoolean("commentary", false),
                    audioDescriptionRole = false,
                    selected = false,
                )
            }

            val subArr = c.getJSONArray("subtitles")
            val subInputs = (0 until subArr.length()).map { idx ->
                val s = subArr.getJSONObject(idx)
                TrackCatalog.SubtitleInput(
                    id = s.getString("id"),
                    containerIndex = idx + 1,
                    rawLanguage = s.optString("lang", null),
                    rawLabel = s.optString("label", null),
                    sampleMimeType = "text/x-ssa",
                    codecs = null,
                    forcedFlag = s.optBoolean("forced", false),
                    defaultFlag = idx == 0,
                    captionRole = false,
                    sdhRole = false,
                    commentaryRole = false,
                    selected = false,
                )
            }

            val picked = TrackCatalog.pickAnimeTracks(
                mode = mode,
                originalLang = orig,
                preferredAudioLang = prefAudio,
                preferredSubLang = prefSub,
                audioTracks = audioInputs,
                subtitleTracks = subInputs,
            )

            val expectedAudio = if (c.isNull("expect_audio_id")) null else c.getString("expect_audio_id")
            val expectedSub = if (c.isNull("expect_sub_id")) null else c.getString("expect_sub_id")
            assertEquals("case $name audio", expectedAudio, picked.audioIndex?.let { audioInputs[it].id })
            assertEquals("case $name subtitle", expectedSub, picked.subtitleIndex?.let { subInputs[it].id })
        }
    }

    @Test
    fun deviceProfileSerializesHi10pHardwareFlag() {
        val fireTv = DeviceProfiles.resolve(
            model = "AFTDCT31",
            device = "sheldon",
            deviceId = "fire-tv",
            probe = { CodecSupport(hevc = true, av1 = true, dolbyVision = true, hdr10 = true, hi10pHw = true) },
        )
        assertFalse(fireTv.hasHi10pHw)
        assertFalse(fireTv.toJson().getBoolean("has_hi10p_hw"))

        val custom = DeviceProfiles.resolve(
            model = "CustomTV",
            device = "custom",
            deviceId = "custom-tv",
            probe = { CodecSupport(hevc = true, av1 = false, dolbyVision = false, hdr10 = true, hi10pHw = true) },
        )
        assertTrue(custom.hasHi10pHw)
        assertTrue(custom.toJson().getBoolean("has_hi10p_hw"))
    }

    @Test
    fun mediaRefAndAutoPlayFallbacksRespectAnimeNativeIdsAndVeto() {
        val al = MediaRef.parse("al:154587")
        assertEquals("anime", al.kind)
        assertNull(al.tmdbId)

        val work = MediaRef.parse("work:42")
        assertEquals("anime", work.kind)
        assertNull(work.tmdbId)

        val vetoed = JSONObject()
            .put("id", "c-hi10p")
            .put("info_hash", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
            .put("veto", 8)
            .put("score", -2000)
        val playable = JSONObject()
            .put("id", "c-good")
            .put("info_hash", "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
            .put("veto", 0)
            .put("score", 900)
        val fallbacks = StreamPayloads.selectAutoPlayFallbacks(null, listOf(vetoed, playable), 4)
        assertEquals(1, fallbacks.size)
        assertEquals("c-good", fallbacks[0].getString("id"))
    }

    @Test
    fun postCreditsStingerSuppressesUpNextAndEmitsManualCreditsSkipAndChapterTicks() {
        val item = JSONObject()
            .put("id", "al:154587")
            .put("work_id", 77)
            .put("kind", "anime")
            .put("title", "Frieren: Beyond Journey's End")
        val ctx = PlayContext.of("al:154587", item, season = 1, episode = 8)
        assertEquals("ja", ctx.originalLanguage)
        val req = ctx.resolveRequest("fire-tv", audioMode = "sub")
        assertEquals(77L, req.getLong("work_id"))
        assertEquals(8, req.getInt("unit"))
        assertEquals("sub", req.getString("audio_mode"))

        val queue = PlaybackSeriesQueue(ctx, tmdbId = 0L)
        assertTrue(queue.isAnime)
        assertEquals(77L, queue.workId)

        val brainTimeline = """
            {
              "suppress_up_next": true,
              "outro_start_ms": 1300000,
              "chapters": [
                {"start_ms": 0, "end_ms": 95000, "title": "Prologue"},
                {"start_ms": 95000, "end_ms": 185000, "title": "OP"},
                {"start_ms": 185000, "end_ms": 720000, "title": "Part A"},
                {"start_ms": 720000, "end_ms": 1300000, "title": "Part B"},
                {"start_ms": 1300000, "end_ms": 1390000, "title": "ED"},
                {"start_ms": 1390000, "end_ms": 1440000, "title": "After Credits"}
              ],
              "timeline": [
                {"kind": "opening", "source": "chapter", "start_ms": 95000, "end_ms": 185000, "display_only": false},
                {"kind": "ending", "source": "chapter", "start_ms": 1300000, "end_ms": 1390000, "display_only": false}
              ]
            }
        """.trimIndent()
        val parsed = VelvetBrainClient.EpisodeSegments.parse(brainTimeline)
        assertTrue(parsed.suppressUpNext)
        assertEquals(6, parsed.chapters.size)

        queue.markChaptersSettled()
        queue.setExternalSegments(parsed)

        assertEquals(0.0, queue.creditsWindowSecs(1440.0), 0.001)
        val segs = queue.resolvedSegments(1440.0)
        assertEquals(2, segs.size)
        assertEquals(MkvChapterReader.SegmentKind.INTRO, segs[0].kind)
        assertEquals(MkvChapterReader.SegmentKind.CREDITS, segs[1].kind)
        assertFalse(segs[1].exact)

        val engineJson = JSONObject(queue.toEngineJson(1440.0))
        assertTrue(engineJson.getBoolean("suppress_up_next"))
        assertEquals(0.0, engineJson.getDouble("credits_window_secs"), 0.001)
        val ticks = engineJson.getJSONArray("ticks")
        assertTrue("expected Fore-Edge chapter ticks", ticks.length() >= 4)

        // Late rank-1 initial GET must never clobber rank-2 refined timeline.
        queue.setExternalSegments(parsed, rank = 2)
        queue.setExternalSegments(VelvetBrainClient.EpisodeSegments.EMPTY, rank = 1)
        assertEquals(0.0, queue.creditsWindowSecs(1440.0), 0.001)
        assertEquals(2, queue.resolvedSegments(1440.0).size)
    }

    @Test
    fun workDetailAdapterAndCommandsWireNativeAnimeSpineAndUnairedClamp() {
        val loadWork = EngineCommand.parse("""{"cmd":"load_work","media_id":"al:154587","work_id":42}""")
            as EngineCommand.LoadWork
        assertEquals("al:154587", loadWork.mediaId)
        assertEquals(42L, loadWork.workId)

        val loadWorkSeason = EngineCommand.parse("""{"cmd":"load_work_season","media_id":"al:154587","season":2}""")
            as EngineCommand.LoadWorkSeason
        assertEquals("al:154587", loadWorkSeason.mediaId)
        assertEquals(2, loadWorkSeason.season)

        val workDetail = JSONObject(
            """
            {
              "work_id": 42,
              "active_work_id": 42,
              "anilist_id": 154587,
              "audio_mode": "sub",
              "total_units": 2,
              "item": {"id":"al:154587","kind":"anime","title":"Frieren","overview":"Journey","work_id":42},
              "spine": [
                {"work_id":42,"anilist_id":154587,"media_id":"al:154587","title":"Frieren Cour 1","entity_kind":"cour","episode_count":28,"watched_count":1,"is_optional":false,"is_airing":true},
                {"work_id":43,"anilist_id":182255,"media_id":"al:182255","title":"Frieren Cour 2","entity_kind":"cour","episode_count":12,"watched_count":0,"is_optional":false,"is_airing":false}
              ],
              "units": [
                {"work_id":42,"unit_kind":"episode","unit":1,"title":"Episode 1","overview":"","is_aired":true,"runtime_mins":24},
                {"work_id":42,"unit_kind":"episode","unit":2,"title":"Episode 2","overview":"","is_aired":false,"runtime_mins":24}
              ]
            }
            """.trimIndent(),
        )
        val adapted = WorkDetailAdapter.toSeriesDetailJson(workDetail, fallbackMediaId = "al:154587")
        assertEquals(1, adapted.getInt("active_season"))
        val seasons = adapted.getJSONArray("seasons")
        assertEquals(2, seasons.length())
        assertEquals(42L, seasons.getJSONObject(0).getLong("work_id"))
        assertEquals(43L, seasons.getJSONObject(1).getLong("work_id"))
        val eps = adapted.getJSONArray("episodes")
        assertEquals(2, eps.length())
        assertTrue(PlaybackSeriesQueue.isAired(eps.getJSONObject(0), "2026-12-01"))
        assertFalse(PlaybackSeriesQueue.isAired(eps.getJSONObject(1), "2026-12-01"))

        val ctx1 = PlayContext.of("al:154587", adapted.getJSONObject("item"), 1, 1)
        val queue = PlaybackSeriesQueue(ctx1, tmdbId = 0L)
        queue.mergeSeries(adapted)
        // Unaired Episode 2 must not appear as nextEpisode.
        assertNull(queue.nextEpisode("2026-12-01"))
        // Building context for cour 2 stamps cour 2's work_id (43) into resolveRequest and unit into playRequest.
        val ctx2 = queue.buildContextFor(2, 1)
        val resolveReq = ctx2.resolveRequest("tv-1")
        assertEquals(43L, resolveReq.getLong("work_id"))
        assertEquals(1, resolveReq.getInt("unit"))
        val playReq = StreamPayloads.playRequest(JSONObject().put("id", "s1"), ctx2, "tv-1")
        assertEquals(1, playReq.getInt("unit"))

        // Legacy anime:<tmdb> must NOT emit work_id/unit so season 2 is never overwritten!
        val legacyItem = JSONObject().put("id", "anime:105248").put("kind", "anime").put("work_id", 99)
        val legacyReq = PlayContext.of("anime:105248", legacyItem, 2, 3).resolveRequest("tv-1")
        assertFalse(legacyReq.has("work_id"))
        assertFalse(legacyReq.has("unit"))
    }

    @Test
    fun timelinePayloadMatchesBrainChapterMarkerContract() {
        val chapters = listOf(
            MkvChapterReader.Chapter(startSecs = 0.0, endSecs = null, titles = listOf("Prologue\u0007")),
            MkvChapterReader.Chapter(startSecs = 90.0, endSecs = 180.0, titles = listOf("Opening")),
            MkvChapterReader.Chapter(startSecs = 1260.0, endSecs = 1350.0, titles = listOf("Ending")),
            MkvChapterReader.Chapter(startSecs = 1350.0, endSecs = null, titles = listOf("Post-Credits")),
        )
        val body = TimelinePayloads.buildBody(chapters, durationSecs = 1440.0)
        assertFalse("actual_duration_ms belongs in URL query, not JSON body", body.has("actual_duration_ms"))
        val arr = body.getJSONArray("chapters")
        assertEquals(4, arr.length())
        assertEquals(0, arr.getJSONObject(0).getInt("index"))
        assertEquals("Prologue", arr.getJSONObject(0).getString("title"))
        assertEquals(90_000L, arr.getJSONObject(0).getLong("end_ms"))
        assertEquals("intro", arr.getJSONObject(1).getString("kind"))
        assertEquals("credits", arr.getJSONObject(2).getString("kind"))
        assertEquals("post_credits", arr.getJSONObject(3).getString("kind"))
        assertEquals(1_440_000L, arr.getJSONObject(3).getLong("end_ms"))
    }
}
