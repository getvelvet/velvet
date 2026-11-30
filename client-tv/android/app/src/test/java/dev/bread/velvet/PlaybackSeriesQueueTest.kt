package dev.bread.velvet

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
                    .put("runtime_mins", 51).put("still_path", "/art/s1e6.webp").put("air_date", "2024-04-05"),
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
}
