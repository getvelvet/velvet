package tv.getvelvet

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class PlaybackSeriesQueueTest {
    private fun showContext(kind: String = "series", season: Int = 1, episode: Int = 6) = PlayContext(
        mediaId = "$kind:77001",
        kind = kind,
        title = "The Glass Coast",
        season = season,
        episode = episode,
        item = JSONObject()
            .put("id", "$kind:77001")
            .put("kind", kind)
            .put("title", "The Glass Coast")
            .put("ids", JSONObject().put("tmdb", 77001))
            .put("backdrop_path", "/art/backdrop/gc.webp"),
    )

    private fun sampleSeries(
        includeSpecials: Boolean = true,
        s2AirDate: String = "2026-03-01",
        kind: String = "series",
    ): JSONObject {
        val seasons = JSONArray()
        if (includeSpecials) {
            seasons.put(
                JSONObject()
                    .put("season_number", 0)
                    .put("name", "Specials")
                    .put("episode_count", 2)
                    .put("air_date", "2024-01-01"),
            )
        }
        seasons.put(
            JSONObject()
                .put("season_number", 1)
                .put("name", "Season 1")
                .put("episode_count", 8)
                .put("air_date", "2024-03-01"),
        )
        seasons.put(
            JSONObject()
                .put("season_number", 2)
                .put("name", "Season 2")
                .put("episode_count", 6)
                .put("air_date", s2AirDate),
        )
        val episodes = JSONArray()
            .put(
                JSONObject()
                    .put("season", 1).put("episode", 6).put("title", "What the Water Keeps")
                    .put("rating", 9.2).put("runtime_mins", 51).put("still_path", "/art/s1e6.webp").put("air_date", "2024-04-05"),
            )
            .put(
                JSONObject()
                    .put("season", 1).put("episode", 7).put("title", "Lamp Room")
                    .put("overview", "The lighthouse holds one more secret.")
                    .put("runtime_mins", 53).put("still_path", "/art/s1e7.webp").put("air_date", "2024-04-12"),
            )
            .put(
                JSONObject()
                    .put("season", 1).put("episode", 8).put("title", "High Water Mark")
                    .put("runtime_mins", 58).put("still_path", "/art/s1e8.webp").put("air_date", "2024-04-19"),
            )
            .put(
                JSONObject()
                    .put("season", 1).put("episode", 9).put("title", "Unaired Bonus")
                    .put("runtime_mins", 45).put("air_date", "2027-01-15"),
            )

        return JSONObject()
            .put("item", showContext(kind = kind).item)
            .put("seasons", seasons)
            .put("active_season", 1)
            .put("episodes", episodes)
    }

    @Test
    fun resolvesNextEpisodeInSeasonSkipsUnairedAndSerializesEngineJson() {
        val q = PlaybackSeriesQueue(showContext(season = 1, episode = 6), 77001L)
        q.mergeSeries(sampleSeries())

        val nxt = q.nextEpisode("2026-11-29")
        assertNotNull(nxt)
        assertEquals(1, nxt!!.season)
        assertEquals(7, nxt.episode)
        assertEquals("Lamp Room", nxt.title)
        assertEquals("S1 · E7 · Lamp Room", q.nextEpisodeLabel("2026-11-29"))
        assertNull(q.nextSeasonToPreload("2026-11-29"))

        // Check unaired future episode is skipped on E8 and season 2 becomes preload target
        q.advanceTo(showContext(season = 1, episode = 8))
        assertNull(q.nextEpisode("2026-11-29")) // S2 episodes not loaded yet
        assertEquals(2, q.nextSeasonToPreload("2026-11-29"))

        val engineObj = JSONObject(q.toEngineJson(3000.0, "2026-11-29"))
        assertTrue(engineObj.getBoolean("active"))
        assertEquals("The Glass Coast", engineObj.getString("show_title"))
        assertEquals(1, engineObj.getInt("current_season"))
        assertEquals(8, engineObj.getInt("current_episode"))
        assertEquals(75.0, engineObj.getDouble("credits_window_secs"), 0.01)
        assertFalse(engineObj.getBoolean("credits_exact"))
        // The episode tray carries per-episode scores; unrated episodes send null.
        val trayEps = engineObj.getJSONArray("episodes")
        assertEquals(9.2, trayEps.getJSONObject(0).getDouble("rating"), 0.0001)
        assertTrue(trayEps.getJSONObject(1).isNull("rating"))
    }

    @Test
    fun rollsFromSeasonFinaleIntoNextPositiveSeasonSkippingSpecialsAndFutureSeasons() {
        val q = PlaybackSeriesQueue(showContext(season = 1, episode = 8), 77001L)
        q.mergeSeries(sampleSeries(includeSpecials = true, s2AirDate = "2026-03-01"))
        q.mergeSeason(
            0,
            JSONObject().put(
                "episodes",
                JSONArray().put(JSONObject().put("season", 0).put("episode", 1).put("title", "Making Of").put("air_date", "2024-05-01")),
            ),
            selectLoadedSeason = false,
        )
        q.mergeSeason(
            2,
            JSONObject().put(
                "episodes",
                JSONArray().put(
                    JSONObject()
                        .put("season", 2)
                        .put("episode", 1)
                        .put("title", "New Harbor")
                        .put("still_path", "/art/s2e1.webp")
                        .put("air_date", "2026-03-01"),
                ),
            ),
            selectLoadedSeason = false,
        )

        val nxt = q.nextEpisode("2026-11-29")
        assertNotNull(nxt)
        assertEquals(2, nxt!!.season)
        assertEquals(1, nxt.episode)
        assertEquals("New Harbor", nxt.title)
        assertEquals(1, q.loadedSeason) // preloading S2 never hijacks tray season

        // Unaired next season returns null cleanly (no rollover into future seasons or Specials)
        val futureQ = PlaybackSeriesQueue(showContext(season = 1, episode = 8), 77001L)
        futureQ.mergeSeries(sampleSeries(includeSpecials = true, s2AirDate = "2027-03-01"))
        futureQ.mergeSeason(
            2,
            JSONObject().put(
                "episodes",
                JSONArray().put(JSONObject().put("season", 2).put("episode", 1).put("title", "Future").put("air_date", "2027-03-01")),
            ),
            selectLoadedSeason = false,
        )
        assertNull(futureQ.nextEpisode("2026-11-29"))
        assertNull(futureQ.nextSeasonToPreload("2026-11-29"))

        // Series finale (last episode of last aired season) returns null
        val finaleQ = PlaybackSeriesQueue(showContext(season = 2, episode = 1), 77001L)
        finaleQ.mergeSeries(sampleSeries(includeSpecials = true, s2AirDate = "2026-03-01"))
        finaleQ.mergeSeason(
            2,
            JSONObject().put(
                "episodes",
                JSONArray().put(JSONObject().put("season", 2).put("episode", 1).put("title", "Last Light").put("air_date", "2026-03-01")),
            ),
            selectLoadedSeason = true,
        )
        assertNull(finaleQ.nextEpisode("2026-11-29"))
    }

    @Test
    fun suppressingCreditsKeepsEpisodeQueueAvailable() {
        val queue = PlaybackSeriesQueue(showContext(season = 1, episode = 6), 77001L)
        queue.mergeSeries(sampleSeries())
        val suppressed = JSONObject(queue.toEngineJson(900.0, "2026-11-29", suppressCredits = true))
        assertEquals(0.0, suppressed.getDouble("credits_window_secs"), 0.001)
        assertTrue(suppressed.getBoolean("active"))
        assertEquals(7, suppressed.getJSONObject("next_episode").getInt("episode"))
        val restored = JSONObject(queue.toEngineJson(900.0, "2026-11-29"))
        assertEquals(75.0, restored.getDouble("credits_window_secs"), 0.001)
        assertFalse(restored.getBoolean("buffering"))
    }

    @Test
    fun bufferingFlagPreservesCreditsWindowForCountdownPause() {
        val queue = PlaybackSeriesQueue(showContext(season = 1, episode = 6), 77001L)
        queue.mergeSeries(sampleSeries())
        val buffering = JSONObject(queue.toEngineJson(900.0, "2026-11-29", buffering = true))
        assertEquals(75.0, buffering.getDouble("credits_window_secs"), 0.001)
        assertTrue(buffering.getBoolean("buffering"))
        assertTrue(buffering.getBoolean("active"))
        assertTrue(queue.inCreditsWindow(823.5, 900.0, "2026-11-29", exitHysteresisSecs = 2.0))
        assertFalse(queue.inCreditsWindow(822.5, 900.0, "2026-11-29", exitHysteresisSecs = 2.0))
    }

    @Test
    fun enforcesCreditsPreResolveWindowsAndBoundedArtPaths() {
        val tv = PlaybackSeriesQueue(showContext(kind = "series", season = 1, episode = 6), 77001L)
        tv.mergeSeries(sampleSeries())
        assertEquals(0.0, tv.creditsWindowSecs(90.0), 0.001)
        assertEquals(30.0, tv.creditsWindowSecs(300.0), 0.001) // 10%
        assertEquals(75.0, tv.creditsWindowSecs(3600.0), 0.001) // capped at 75s
        assertFalse(tv.inCreditsWindow(2000.0, 3600.0, "2026-11-29"))
        assertTrue(tv.inCreditsWindow(3535.0, 3600.0, "2026-11-29"))

        val anime = PlaybackSeriesQueue(showContext(kind = "anime", season = 1, episode = 6), 77001L)
        anime.mergeSeries(sampleSeries(kind = "anime"))
        assertEquals(0.0, anime.creditsWindowSecs(119.0), 0.001)
        assertEquals(115.0, anime.creditsWindowSecs(1440.0), 0.001) // 12% of 24m = 172.8s capped at 115s

        // Embedded MKV ED chapter overrides fallback timing so Up Next fires right when ED music starts
        anime.setStreamChapters(
            listOf(
                MkvChapterReader.Chapter(0.0, listOf("OP")),
                MkvChapterReader.Chapter(1300.0, listOf("ED")),
                MkvChapterReader.Chapter(1390.0, listOf("Preview")),
            ),
        )
        assertEquals(140.0, anime.creditsWindowSecs(1440.0), 0.01)
        assertTrue(anime.hasExactCreditsChapter(1440.0))
        assertTrue(JSONObject(anime.toEngineJson(1440.0, "2026-11-29")).getBoolean("credits_exact"))
        assertTrue(anime.inCreditsWindow(1305.0, 1440.0, "2026-11-29"))
        // Pre-resolve fires ~25s ahead of the chapter-driven Up Next window
        assertNotNull(anime.shouldPreResolve(1280.0, 1440.0, "2026-11-29"))

        // Advancing to next episode clears previous episode's stream chapters
        anime.advanceTo(showContext(kind = "anime", season = 1, episode = 7))
        assertEquals(115.0, anime.creditsWindowSecs(1440.0), 0.01)
        assertFalse(anime.hasExactCreditsChapter(1440.0))
        assertFalse(JSONObject(anime.toEngineJson(1440.0, "2026-11-29")).getBoolean("credits_exact"))

        // Pre-resolve fires once inside lead window and stops once in-flight or stored
        assertNull(tv.shouldPreResolve(3400.0, 3600.0, "2026-11-29"))
        val candidate = tv.shouldPreResolve(3515.0, 3600.0, "2026-11-29")
        assertNotNull(candidate)
        tv.markPreResolveInFlight(candidate!!.season, candidate.episode)
        assertNull(tv.shouldPreResolve(3516.0, 3600.0, "2026-11-29"))

        // Bounded artwork paths even for a 1000-episode season
        val bigEps = JSONArray()
        for (i in 1..1000) {
            bigEps.put(
                JSONObject()
                    .put("season", 1)
                    .put("episode", i)
                    .put("title", "Ep $i")
                    .put("still_path", "/art/s1e$i.webp"),
            )
        }
        tv.mergeSeason(1, JSONObject().put("episodes", bigEps), selectLoadedSeason = true)
        val keys = tv.visibleArtPaths("2026-11-29")
        assertTrue(keys.size <= 16)
        assertTrue("/art/s1e7.webp" in keys)
    }

    // ---- Skip Intro / Skip Recap ------------------------------------------------------------

    private fun ext(kind: MkvChapterReader.SegmentKind, start: Double, end: Double) =
        VelvetBrainClient.EpisodeSegment(kind, "intro_db", start, end)

    private fun animeQueue(): PlaybackSeriesQueue =
        PlaybackSeriesQueue(showContext(kind = "anime", season = 1, episode = 6), 77001L).apply {
            mergeSeries(sampleSeries(kind = "anime"))
        }

    @Test
    fun mkvChapterBeatsDatabasePerKindAndDatabaseSegmentsAreNeverExact() {
        val q = animeQueue()
        q.setStreamChapters(
            listOf(
                MkvChapterReader.Chapter(90.0, listOf("Opening")),
                MkvChapterReader.Chapter(180.0, listOf("Part A")),
            ),
        )
        q.setExternalSegments(
            VelvetBrainClient.EpisodeSegments(
                listOf(
                    ext(MkvChapterReader.SegmentKind.INTRO, 100.0, 190.0), // loses to the MKV intro
                    ext(MkvChapterReader.SegmentKind.RECAP, 2.0, 60.0),
                ),
                outroStartSecs = null,
            ),
        )
        val segs = q.resolvedSegments(1440.0)
        assertEquals(2, segs.size)
        assertEquals(MkvChapterReader.SkipSegment(MkvChapterReader.SegmentKind.RECAP, 2.0, 60.0, exact = false), segs[0])
        assertEquals(MkvChapterReader.SkipSegment(MkvChapterReader.SegmentKind.INTRO, 90.0, 180.0, exact = true), segs[1])
        // Memoized: the same list instance until duration (whole seconds) or a source changes.
        assertTrue(segs === q.resolvedSegments(1440.4))
        q.markExternalSettled()
        assertTrue(segs === q.resolvedSegments(1440.0))
    }

    @Test
    fun databaseSegmentsAreValidatedAgainstBoundsAndMkvOverlap() {
        val q = animeQueue()
        q.setStreamChapters(
            listOf(
                MkvChapterReader.Chapter(0.0, listOf("Recap")),
                MkvChapterReader.Chapter(50.0, listOf("Part A")),
            ),
        )
        q.setExternalSegments(
            VelvetBrainClient.EpisodeSegments(
                listOf(
                    ext(MkvChapterReader.SegmentKind.INTRO, 40.0, 130.0), // overlaps MKV recap by 10 s
                    ext(MkvChapterReader.SegmentKind.INTRO, 600.0, 690.0), // starts too late
                    ext(MkvChapterReader.SegmentKind.INTRO, 49.5, 140.0), // 0.5 s overlap is tolerated
                ),
                outroStartSecs = null,
            ),
        )
        val segs = q.resolvedSegments(1440.0)
        // The surviving database intro still clips the recap so the two never overlap.
        assertEquals(listOf(0.0 to 49.5, 49.5 to 140.0), segs.map { it.startSecs to it.endSecs })
        assertEquals(listOf(true, false), segs.map { it.exact })

        val tail = animeQueue()
        tail.setExternalSegments(
            VelvetBrainClient.EpisodeSegments(listOf(ext(MkvChapterReader.SegmentKind.RECAP, 10.0, 290.0)), null),
        )
        assertTrue(tail.resolvedSegments(300.0).isEmpty()) // ends within 15 s of the end
        assertTrue(tail.resolvedSegments(299.0).isEmpty()) // too short an episode
    }

    @Test
    fun databaseOutroMovesCreditsWindowButNeverMakesItExact() {
        val q = animeQueue()
        q.setExternalSegments(VelvetBrainClient.EpisodeSegments(emptyList(), outroStartSecs = 1320.0))
        assertEquals(120.0, q.creditsWindowSecs(1440.0), 0.01)
        assertFalse(q.hasExactCreditsChapter(1440.0))
        val json = JSONObject(q.toEngineJson(1440.0, "2026-11-29"))
        assertEquals(120.0, json.getDouble("credits_window_secs"), 0.01)
        assertFalse(json.getBoolean("credits_exact"))

        // An MKV credits chapter still wins, and an out-of-bounds outro falls back to the heuristic.
        q.setStreamChapters(listOf(MkvChapterReader.Chapter(1300.0, listOf("ED"))))
        assertEquals(140.0, q.creditsWindowSecs(1440.0), 0.01)
        assertTrue(q.hasExactCreditsChapter(1440.0))
        val early = animeQueue()
        early.setExternalSegments(VelvetBrainClient.EpisodeSegments(emptyList(), outroStartSecs = 400.0))
        assertEquals(115.0, early.creditsWindowSecs(1440.0), 0.01)
    }

    @Test
    fun segmentPhaseMirrorsEngineBoundariesSeekabilityAndCredits() {
        val q = animeQueue()
        q.setStreamChapters(
            listOf(
                MkvChapterReader.Chapter(90.0, listOf("OP")),
                MkvChapterReader.Chapter(180.0, listOf("Part A")),
            ),
        )
        assertEquals(-1, q.segmentPhase(89.9, 1440.0))
        assertEquals(0, q.segmentPhase(90.0, 1440.0))
        assertEquals(0, q.segmentPhase(177.9, 1440.0))
        assertEquals(-1, q.segmentPhase(178.5, 1440.0)) // under 2 s left
        assertEquals(-1, q.segmentPhase(179.0, 1440.0)) // within the last second
        assertEquals(MkvChapterReader.SegmentKind.INTRO, q.activeSegment(120.0, 1440.0)?.kind)
        assertNull(q.activeSegment(200.0, 1440.0))
        q.seekable = false
        assertEquals(-1, q.segmentPhase(120.0, 1440.0))
        assertNull(q.activeSegment(120.0, 1440.0))

        // A long recap that runs into the credits window is not offered there.
        val short = animeQueue()
        short.setStreamChapters(listOf(MkvChapterReader.Chapter(70.0, 285.0, listOf("Recap"))))
        assertEquals(0, short.segmentPhase(100.0, 300.0))
        assertEquals(-1, short.segmentPhase(270.0, 300.0))
    }

    @Test
    fun engineJsonCarriesSegmentsSettledSeekableAndSuppressFlags() {
        val q = animeQueue()
        val pending = JSONObject(q.toEngineJson(1440.0, "2026-11-29"))
        assertEquals(0, pending.getJSONArray("segments").length())
        assertFalse(pending.getBoolean("segments_settled"))
        assertTrue(pending.getBoolean("seekable"))
        assertFalse(pending.getBoolean("suppress_auto_skip"))

        q.setStreamChapters(
            listOf(
                MkvChapterReader.Chapter(0.0, listOf("Recap")),
                MkvChapterReader.Chapter(34.123456, listOf("OP")),
                MkvChapterReader.Chapter(124.0, listOf("Part A")),
            ),
        )
        assertFalse(JSONObject(q.toEngineJson(1440.0, "2026-11-29")).getBoolean("segments_settled"))
        q.markExternalSettled()
        q.suppressAutoSkip = true
        q.seekable = false
        val json = JSONObject(q.toEngineJson(1440.0, "2026-11-29", playbackId = "pb-sess-42"))
        assertEquals("pb-sess-42", json.getString("playback_id"))
        assertTrue(json.getBoolean("segments_settled"))
        assertTrue(json.getBoolean("suppress_auto_skip"))
        assertFalse(json.getBoolean("seekable"))
        val segs = json.getJSONArray("segments")
        assertEquals(2, segs.length())
        assertEquals("recap", segs.getJSONObject(0).getString("kind"))
        assertEquals(0.0, segs.getJSONObject(0).getDouble("start"), 0.0)
        assertEquals(34.123, segs.getJSONObject(0).getDouble("end"), 0.0)
        assertTrue(segs.getJSONObject(0).getBoolean("exact"))
        assertEquals("intro", segs.getJSONObject(1).getString("kind"))
        assertEquals(34.123, segs.getJSONObject(1).getDouble("start"), 0.0)

        // A forced settle flips both sources at once, once.
        val timedOut = animeQueue()
        assertTrue(timedOut.forceSegmentsSettled())
        assertFalse(timedOut.forceSegmentsSettled())
        assertTrue(timedOut.segmentsSettled)
    }

    @Test
    fun advancingPromotesMatchingSegmentPrefetchAndClearsState() {
        val q = animeQueue()
        q.setStreamChapters(listOf(MkvChapterReader.Chapter(90.0, 180.0, listOf("OP"))))
        q.markExternalSettled()
        q.suppressAutoSkip = true
        q.seekable = false

        val url = "http://brain.local/next.mkv"
        q.beginSegmentPrefetch(1, 7, url)
        assertTrue(q.hasSegmentPrefetch(1, 7))
        q.storePrefetchedExternal(1, 7, VelvetBrainClient.EpisodeSegments(listOf(ext(MkvChapterReader.SegmentKind.RECAP, 0.0, 40.0)), null))
        q.storePrefetchedChapters(1, 7, url, listOf(MkvChapterReader.Chapter(40.0, 130.0, listOf("Opening"))))
        q.storePrefetchedChapters(1, 7, "http://brain.local/other.mkv", emptyList()) // wrong URL ignored
        assertEquals(1, q.segmentPrefetchFor(1, 7)!!.chapters!!.size)

        q.advanceTo(showContext(kind = "anime", season = 1, episode = 7), streamUrl = url)
        assertTrue(q.chaptersSettled)
        assertTrue(q.externalSettled)
        assertTrue(q.seekable)
        assertFalse(q.suppressAutoSkip)
        assertFalse(q.hasSegmentPrefetch(1, 7))
        assertEquals(
            listOf(MkvChapterReader.SegmentKind.RECAP to false, MkvChapterReader.SegmentKind.INTRO to true),
            q.resolvedSegments(1440.0).map { it.kind to it.exact },
        )

        // A different stream URL reuses only the Brain's markers; chapters must be probed again.
        q.beginSegmentPrefetch(1, 8, url)
        q.storePrefetchedExternal(1, 8, VelvetBrainClient.EpisodeSegments.EMPTY)
        q.storePrefetchedChapters(1, 8, url, listOf(MkvChapterReader.Chapter(40.0, 130.0, listOf("Opening"))))
        q.advanceTo(showContext(kind = "anime", season = 1, episode = 8), streamUrl = "http://brain.local/picked.mkv")
        assertFalse(q.chaptersSettled)
        assertTrue(q.externalSettled)
        assertTrue(q.resolvedSegments(1440.0).isEmpty())

        // A prefetch for another episode is dropped on advance.
        q.beginSegmentPrefetch(1, 9)
        q.storePrefetchedExternal(1, 9, VelvetBrainClient.EpisodeSegments.EMPTY)
        q.advanceTo(showContext(kind = "anime", season = 2, episode = 1))
        assertFalse(q.externalSettled)
        assertFalse(q.hasSegmentPrefetch(1, 9))
    }

    @Test
    fun applyWatchedChangedUpdatesNextEpisodeAndLoadedRowsLiveAcrossMarkAndUnmark() {
        val q = PlaybackSeriesQueue(showContext(season = 1, episode = 6), tmdbId = 77001L)
        q.mergeSeries(sampleSeries())
        assertFalse(q.nextEpisode("2026-11-29")!!.watched)

        // Unrelated show is ignored.
        assertFalse(q.applyWatchedChanged("series:999", "episode", watched = true, season = 1, episode = 7))
        assertFalse(q.nextEpisode("2026-11-29")!!.watched)

        // Matching alias (tv:77001) marks next episode watched in both next_episode and loaded episodes array.
        assertTrue(q.applyWatchedChanged("tv:77001", "episode", watched = true, season = 1, episode = 7))
        assertTrue(q.nextEpisode("2026-11-29")!!.watched)
        val markedJson = JSONObject(q.toEngineJson(2800.0, "2026-11-29"))
        assertTrue(markedJson.getJSONObject("next_episode").getBoolean("watched"))
        assertTrue(markedJson.getJSONArray("episodes").getJSONObject(1).getJSONObject("progress").getBoolean("watched"))

        // Unmarking flips next_episode.watched back to false and clears episode progress so blur re-applies.
        assertTrue(q.applyWatchedChanged("series:77001", "episode", watched = false, season = 1, episode = 7))
        assertFalse(q.nextEpisode("2026-11-29")!!.watched)
        val unmarkedJson = JSONObject(q.toEngineJson(2800.0, "2026-11-29"))
        assertFalse(unmarkedJson.getJSONObject("next_episode").getBoolean("watched"))
        assertTrue(unmarkedJson.getJSONArray("episodes").getJSONObject(1).isNull("progress"))

        // Season scope marks all episodes in season 1.
        assertTrue(q.applyWatchedChanged("series:77001", "season", watched = true, season = 1, episode = null))
        assertTrue(q.nextEpisode("2026-11-29")!!.watched)
    }
}
