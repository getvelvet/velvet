package tv.getvelvet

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
            .put("cached", true)
            .put("veto", 8)
            .put("score", -2000)
        val playable = JSONObject()
            .put("id", "c-good")
            .put("info_hash", "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb")
            .put("cached", true)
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

        // Late rank-2 duration GET must never clobber rank-3 chapter POST (suppress_up_next).
        queue.setExternalSegments(parsed, rank = 3)
        queue.setExternalSegments(VelvetBrainClient.EpisodeSegments.EMPTY, rank = 2)
        assertEquals(0.0, queue.creditsWindowSecs(1440.0), 0.001)
        assertEquals(2, queue.resolvedSegments(1440.0).size)

        // parseStrict distinguishes malformed JSON and trailing junk from valid empty timeline.
        assertEquals(0, VelvetBrainClient.EpisodeSegments.parseStrict("{}").segments.size)
        for (bad in listOf("{not-json", "{}truncated", "[]")) {
            var threw = false
            try {
                VelvetBrainClient.EpisodeSegments.parseStrict(bad)
            } catch (_: org.json.JSONException) {
                threw = true
            }
            assertTrue("parseStrict must throw on malformed input: $bad", threw)
        }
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
              "next_up": {"work_id": 43, "unit_kind": "episode", "unit": 1, "title": "Episode 1", "work_title": "Frieren Cour 2", "resume_secs": 120.0, "is_resume": true, "crosses_format": false},
              "item": {"id":"al:154587","kind":"anime","title":"Frieren","overview":"Journey","work_id":42},
              "spine": [
                {"work_id":42,"anilist_id":154587,"media_id":"al:154587","title":"Frieren Cour 1","entity_kind":"cour","episode_count":28,"watched_count":1,"is_optional":false,"is_airing":true},
                {"work_id":43,"anilist_id":182255,"media_id":"al:182255","title":"Frieren Cour 2","entity_kind":"cour","episode_count":12,"watched_count":0,"is_optional":false,"is_airing":false},
                {"work_id":44,"anilist_id":190000,"media_id":"al:190000","title":"Frieren Film","entity_kind":"movie","episode_count":1,"watched_count":0,"is_optional":false,"is_airing":false}
              ],
              "units": [
                {"work_id":42,"unit_kind":"episode","unit":1,"title":"Episode 1","overview":"","is_aired":true,"runtime_mins":24,"progress":{"media_id":"al:154587","kind":"anime","title":"Frieren","season":1,"episode":1,"position_secs":1400.0,"duration_secs":1440.0,"percent":97.2,"watched":true,"last_played":"2026-12-01T00:00:00Z"}},
                {"work_id":42,"unit_kind":"episode","unit":2,"title":"Episode 2","overview":"","is_aired":false,"runtime_mins":24}
              ]
            }
            """.trimIndent(),
        )
        val adapted = WorkDetailAdapter.toSeriesDetailJson(workDetail, fallbackMediaId = "al:154587")
        assertEquals(1, adapted.getInt("active_season"))
        val nextUp = adapted.getJSONObject("next_up")
        assertEquals(2, nextUp.getInt("season"))
        assertEquals(1, nextUp.getInt("episode"))
        assertTrue(nextUp.getBoolean("is_resume"))
        val seasons = adapted.getJSONArray("seasons")
        assertEquals(3, seasons.length())
        assertEquals(42L, seasons.getJSONObject(0).getLong("work_id"))
        assertEquals(43L, seasons.getJSONObject(1).getLong("work_id"))
        val eps = adapted.getJSONArray("episodes")
        assertEquals(2, eps.length())
        assertTrue(eps.getJSONObject(0).getJSONObject("progress").getBoolean("watched"))
        assertTrue(PlaybackSeriesQueue.isAired(eps.getJSONObject(0), "2026-12-01"))
        assertFalse(PlaybackSeriesQueue.isAired(eps.getJSONObject(1), "2026-12-01"))

        // SeasonEpisodesResponse adapter must carry media_id, tmdb_id=0, and season=2 for Zig!
        val part2Season = WorkDetailAdapter.toSeasonEpisodesJson(
            units = org.json.JSONArray().put(JSONObject().put("unit", 1).put("title", "Episode 1").put("is_aired", true)),
            seasonNumber = 2,
            rootMediaId = "al:154587",
            name = "Frieren Cour 2",
        )
        assertEquals("al:154587", part2Season.getString("media_id"))
        assertEquals(0, part2Season.getInt("tmdb_id"))
        assertEquals(2, part2Season.getInt("season"))

        val ctx1 = PlayContext.of("al:154587", adapted.getJSONObject("item"), 1, 1)
        val queue = PlaybackSeriesQueue(ctx1, tmdbId = 0L)
        queue.mergeSeries(adapted)
        // Unaired Episode 2 must not appear as nextEpisode.
        assertNull(queue.nextEpisode("2026-12-01"))

        // Building context for cour 2 binds wire identity to Cour 2 (`al:182255`, `work_id=43`, `season=1`, `unit=1`)!
        val ctx2 = queue.buildContextFor(2, 1)
        val resolveReq = ctx2.resolveRequest("tv-1")
        assertEquals("al:182255", resolveReq.getString("media_id"))
        assertEquals(43L, resolveReq.getLong("work_id"))
        assertEquals(1, resolveReq.getInt("season"))
        assertEquals(1, resolveReq.getInt("episode"))
        assertEquals(1, resolveReq.getInt("unit"))
        val playReq = StreamPayloads.playRequest(JSONObject().put("id", "s1"), ctx2, "tv-1")
        assertEquals("al:182255", playReq.getString("media_id"))
        assertEquals(1, playReq.getInt("season"))
        assertEquals(1, playReq.getInt("episode"))
        assertEquals(1, playReq.getInt("unit"))
        val progress = ProgressReports.build(ctx2, positionSecs = 1400.0, durationSecs = 1440.0)!!
        assertEquals("al:182255", progress.getString("media_id"))
        assertEquals(1, progress.getInt("season"))
        assertEquals(1, progress.getInt("episode"))

        // Canon film part on the spine binds as kind="movie" with null season/episode.
        val filmCtx = queue.buildContextFor(3, 1)
        val filmResolve = filmCtx.resolveRequest("tv-1")
        assertEquals("al:190000", filmResolve.getString("media_id"))
        assertEquals("movie", filmResolve.getString("kind"))
        assertTrue(filmResolve.isNull("season"))
        assertTrue(filmResolve.isNull("episode"))
        assertFalse(filmResolve.has("unit"))

        // Continue Watching sequel cour resume (`al:182255`, season=1, ep=3) with cached multi-cour
        // spine MUST keep Cour 2 (`al:182255`, work_id=43) — NEVER rebind to Cour 1 (`al:154587`) —
        // and MUST preserve the card's 600s bookmark even when `adapted.episodes` holds Cour 1!
        val s2Card = JSONObject()
            .put("id", "al:182255")
            .put("work_id", 43)
            .put("kind", "anime")
            .put("title", "Frieren Cour 2")
            .put("ids", JSONObject().put("tmdb", 209867))
            .put(
                "progress",
                JSONObject()
                    .put("season", 1)
                    .put("episode", 3)
                    .put("position_secs", 600.0)
                    .put("duration_secs", 1440.0)
                    .put("watched", false),
            )
        val cwBase = PlayContext.of("al:182255", s2Card, season = 1, episode = 3)
        // EpisodeProgress.tmdbIdOf must return null for native works even when they carry a TMDb alias.
        assertNull(EpisodeProgress.tmdbIdOf(cwBase))
        val cwBound = WorkDetailAdapter.bindSpinePart(cwBase, adapted, seasonIsSpineIndex = false)
        assertEquals("al:182255", cwBound.effectiveWireMediaId)
        assertEquals(43L, cwBound.effectiveWireWorkId)
        assertEquals(2, cwBound.season) // seeds PlaybackSeriesQueue.currentSeason = spine part 2
        assertEquals(600.0, cwBound.resumeSecs(), 0.01)
        val cwResolve = cwBound.resolveRequest("tv-1")
        assertEquals("al:182255", cwResolve.getString("media_id"))
        assertEquals(1, cwResolve.getInt("season"))
        assertEquals(3, cwResolve.getInt("episode"))
        assertEquals(3, cwResolve.getInt("unit"))

        // Cold-start Continue Watching sequel cour resume (`workDetailCache` empty, so `cwBase` has
        // `wireWorkId == null && wireMediaId == null` and wire `season == 1`): once `mergeSeries`
        // loads the multi-cour spine, the queue MUST re-anchor to Part 2 (`currentSeason == 2`,
        // `workId == 43`) so Up Next advances to Part 2 E4 (`al:182255`) instead of Part 1 E4!
        val coldQueue = PlaybackSeriesQueue(cwBase, tmdbId = 0L)
        assertEquals(1, coldQueue.currentSeason)
        coldQueue.mergeSeries(adapted)
        assertEquals(2, coldQueue.currentSeason)
        assertEquals(2, coldQueue.loadedSeason)
        assertEquals(43L, coldQueue.workId)
        val part2WithEp3And4 = WorkDetailAdapter.toSeasonEpisodesJson(
            units = org.json.JSONArray()
                .put(JSONObject().put("unit", 3).put("title", "Episode 3").put("is_aired", true))
                .put(JSONObject().put("unit", 4).put("title", "Episode 4").put("is_aired", true)),
            seasonNumber = 2,
            rootMediaId = "al:182255",
            name = "Frieren Cour 2",
        )
        coldQueue.mergeSeason(2, part2WithEp3And4)
        val coldNext = coldQueue.nextEpisode("2026-12-01")!!
        assertEquals(2, coldNext.season)
        assertEquals(4, coldNext.episode)
        val coldNextCtx = coldQueue.buildContextFor(coldNext.season, coldNext.episode)
        assertEquals("al:182255", coldNextCtx.effectiveWireMediaId)
        assertEquals(43L, coldNextCtx.effectiveWireWorkId)
        val coldNextResolve = coldNextCtx.resolveRequest("tv-1")
        assertEquals("al:182255", coldNextResolve.getString("media_id"))
        assertEquals(1, coldNextResolve.getInt("season"))
        assertEquals(4, coldNextResolve.getInt("episode"))
        assertEquals(4, coldNextResolve.getInt("unit"))

        // Auto-fallback retrying the unbound cold Continue Watching context must keep the Part 2 spine anchor!
        coldQueue.advanceTo(cwBase)
        assertEquals(2, coldQueue.currentSeason)
        assertEquals(2, coldQueue.loadedSeason)
        assertEquals(43L, coldQueue.workId)

        // Rebinding from root Cour 1 (carrying ids.tmdb=209867) to Cour 2 via series detail
        // (`seasonIsSpineIndex = true`) must NOT leak Cour 1's TMDb/IMDb IDs onto Cour 2!
        val rootWithTmdb = JSONObject(adapted.getJSONObject("item").toString())
            .put("ids", JSONObject().put("tmdb", 209867).put("imdb", "tt22248376"))
        val detailCour2 = WorkDetailAdapter.bindSpinePart(
            PlayContext.of("al:154587", rootWithTmdb, season = 2, episode = 1),
            adapted,
            seasonIsSpineIndex = true,
        )
        assertEquals("al:182255", detailCour2.effectiveWireMediaId)
        assertFalse(detailCour2.resolveRequest("tv-1").getJSONObject("ids").has("tmdb"))
        assertFalse(detailCour2.resolveRequest("tv-1").getJSONObject("ids").has("imdb"))

        // Opening a `work:42` card whose Brain detail carries canonical `al:154587` preserves `work:42`
        // as the adapted item `id` so Zig's `seriesMatches` never discards the response.
        val workIdAdapted = WorkDetailAdapter.toSeriesDetailJson(workDetail, fallbackMediaId = "work:42")
        assertEquals("work:42", workIdAdapted.getJSONObject("item").getString("id"))

        // Legacy anime:<tmdb> must NOT emit work_id/unit and PlaybackSeriesQueue.workId must be null!
        val legacyItem = JSONObject().put("id", "anime:105248").put("kind", "anime").put("work_id", 99)
        val legacyCtx = PlayContext.of("anime:105248", legacyItem, 2, 3)
        val legacyReq = legacyCtx.resolveRequest("tv-1")
        assertFalse(legacyReq.has("work_id"))
        assertFalse(legacyReq.has("unit"))
        assertEquals(2, legacyReq.getInt("season"))
        val legacyQueue = PlaybackSeriesQueue(legacyCtx, tmdbId = 105248L)
        assertNull("legacy anime:<tmdb> queue must not route timelines through workId", legacyQueue.workId)
    }

    @Test
    fun timelinePayloadMatchesBrainChapterMarkerContractAndUtf8ByteCap() {
        val longJapanese = "葬送のフリーレン".repeat(20) // 160 chars = 480 UTF-8 bytes
        val chapters = listOf(
            MkvChapterReader.Chapter(startSecs = 0.0, endSecs = null, titles = listOf("Prologue\u0007\u0085\u009B")),
            MkvChapterReader.Chapter(startSecs = 90.0, endSecs = 180.0, titles = listOf("Opening")),
            MkvChapterReader.Chapter(startSecs = 180.0, endSecs = 1260.0, titles = listOf(longJapanese)),
            MkvChapterReader.Chapter(startSecs = 1260.0, endSecs = 1350.0, titles = listOf("Ending")),
            MkvChapterReader.Chapter(startSecs = 1350.0, endSecs = null, titles = listOf("Post-Credits")),
        )
        val body = TimelinePayloads.buildBody(chapters, durationSecs = 1440.0)
        assertFalse("actual_duration_ms belongs in URL query, not JSON body", body.has("actual_duration_ms"))
        val arr = body.getJSONArray("chapters")
        assertEquals(5, arr.length())
        assertEquals(0, arr.getJSONObject(0).getInt("index"))
        assertEquals("Prologue", arr.getJSONObject(0).getString("title"))
        assertEquals(90_000L, arr.getJSONObject(0).getLong("end_ms"))
        assertEquals("intro", arr.getJSONObject(1).getString("kind"))
        val truncatedTitle = arr.getJSONObject(2).getString("title")
        val utf8Len = truncatedTitle.toByteArray(Charsets.UTF_8).size
        assertTrue("UTF-8 byte cap violated: $utf8Len", utf8Len in 1..256)
        assertEquals("credits", arr.getJSONObject(3).getString("kind"))
        assertEquals("post_credits", arr.getJSONObject(4).getString("kind"))
        assertEquals(1_440_000L, arr.getJSONObject(4).getLong("end_ms"))
    }

    @Test
    fun untaggedOriginalAudioUnderDubPreferenceKeepsFullDialogueSubtitles() {
        val audio = listOf(
            TrackCatalog.AudioInput("a1", 1, "und", "Track 1", "audio/aac", 2, true, false, false, true),
        )
        val subs = listOf(
            TrackCatalog.SubtitleInput("s-signs", 1, "en", "English [Signs & Songs]", "text/x-ssa", null, true, false, false, false, false, false),
            TrackCatalog.SubtitleInput("s-full", 2, "en", "English [Full]", "text/x-ssa", null, false, true, false, false, false, false),
        )
        val pick = TrackCatalog.pickAnimeTracks(
            mode = "dub",
            originalLang = "ja",
            preferredAudioLang = "en",
            preferredSubLang = "en",
            audioTracks = audio,
            subtitleTracks = subs,
        )
        assertEquals("s-full", pick.subtitleIndex?.let { subs[it].id })
    }

    @Test
    fun timelineParseStrictRejectsLiteralNulAndTrailingTokens() {
        var threwNul = false
        try {
            VelvetBrainClient.EpisodeSegments.parseStrict("{}\u0000")
        } catch (_: org.json.JSONException) {
            threwNul = true
        }
        assertTrue("parseStrict must reject literal NUL byte", threwNul)

        var threwTrailing = false
        try {
            VelvetBrainClient.EpisodeSegments.parseStrict("{} extra")
        } catch (_: org.json.JSONException) {
            threwTrailing = true
        }
        assertTrue("parseStrict must reject trailing tokens", threwTrailing)

        val valid = VelvetBrainClient.EpisodeSegments.parseStrict("""{"timeline":[]}""")
        assertTrue(valid.segments.isEmpty())
    }

    @Test
    fun legacyAnimeCardsOpenTheAniListSpineWithASilentTmdbFallback() {
        // Legacy `anime:<tmdb>` cards ask for the spine first and carry their TMDb fallback.
        val legacy = EngineCommand.parse(
            """{"cmd":"load_work","media_id":"anime:209867","work_id":42,"tmdb_id":209867}""",
        ) as EngineCommand.LoadWork
        assertEquals("anime:209867", legacy.mediaId)
        assertEquals(42L, legacy.workId)
        assertEquals(209867L, legacy.fallbackTmdbId)
        val native = EngineCommand.parse("""{"cmd":"load_work","media_id":"al:154587"}""") as EngineCommand.LoadWork
        assertNull(native.workId)
        assertNull(native.fallbackTmdbId)
        val bogus = EngineCommand.parse("""{"cmd":"load_work","media_id":"anime:1","tmdb_id":0}""") as EngineCommand.LoadWork
        assertNull(bogus.fallbackTmdbId)

        // The adapted spine answers the legacy request but continues under the cour's native id.
        val workDetail = JSONObject(
            """
            {"work_id":42,"active_work_id":43,"anilist_id":154587,"total_units":10,
             "item":{"id":"al:154587","kind":"anime","title":"Frieren","work_id":42,"ids":{"tmdb":209867}},
             "spine":[
               {"work_id":42,"anilist_id":154587,"media_id":"al:154587","title":"Frieren","entity_kind":"cour","episode_count":28,"watched_count":28},
               {"work_id":43,"anilist_id":182255,"media_id":"al:182255","title":"Frieren Season 2","entity_kind":"cour","episode_count":10,"watched_count":1,"in_progress_unit":2}
             ],
             "units":[{"work_id":43,"unit_kind":"episode","unit":2,"title":"Episode 2","is_aired":true,
               "progress":{"media_id":"al:182255","kind":"anime","title":"Frieren","season":1,"episode":2,"position_secs":600.0,"duration_secs":1440.0,"percent":41.0,"watched":false,"last_played":"2026-12-01T00:00:00Z"}}],
             "next_up":{"work_id":43,"unit_kind":"episode","unit":2,"title":"Episode 2","work_title":"Frieren Season 2","resume_secs":600.0,"is_resume":true,"crosses_format":false}}
            """.trimIndent(),
        )
        val adapted = WorkDetailAdapter.toSeriesDetailJson(workDetail, fallbackMediaId = "anime:209867")
        assertEquals("al:154587", adapted.getJSONObject("item").getString("id"))
        assertTrue(adapted.getBoolean("work_native"))
        assertEquals("anime:209867", adapted.getString("request_media_id"))
        assertEquals(2, adapted.getInt("active_season"))
        val nextUp = adapted.getJSONObject("next_up")
        assertEquals(2, nextUp.getInt("season"))
        assertEquals(2, nextUp.getInt("episode"))
        assertEquals(600.0, nextUp.getDouble("resume_secs"), 0.001)
        assertEquals(600.0, adapted.getJSONArray("episodes").getJSONObject(0).getJSONObject("progress").getDouble("position_secs"), 0.001)

        // Rail labels are distinct; playback keeps the full cour title for scrapers.
        val labeled = WorkDetailAdapter.toSeriesDetailJson(
            JSONObject(workDetail.toString()).apply {
                getJSONArray("spine").getJSONObject(0).put("label", "Season 1")
                getJSONArray("spine").getJSONObject(1).put("label", "Season 2")
            },
            fallbackMediaId = "al:154587",
        )
        val rail = labeled.getJSONArray("seasons")
        assertEquals("Season 1", rail.getJSONObject(0).getString("name"))
        assertEquals("Season 2", rail.getJSONObject(1).getString("name"))
        assertEquals("Frieren Season 2", rail.getJSONObject(1).getString("work_title"))
        val cour2 = WorkDetailAdapter.bindSpinePart(
            PlayContext.of("al:154587", labeled.getJSONObject("item"), 2, 1),
            labeled,
            seasonIsSpineIndex = true,
        )
        assertEquals("Frieren Season 2", cour2.effectiveWireTitle)
        assertEquals("al:182255", cour2.effectiveWireMediaId)

        assertTrue(MediaIds.isNativeWork("al:154587"))
        assertTrue(MediaIds.isNativeWork("work:9"))
        assertFalse(MediaIds.isNativeWork("anime:209867"))
        assertFalse(MediaIds.isNativeWork("al:"))
        assertFalse(MediaIds.isNativeWork("al:12x"))
    }
}
