package dev.bread.velvet

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Chapter title normalization and Picture › Fit / Fill (geometry, memory, bitmap cue placement). */
class TvPolishTest {
    private fun ch(start: Double, vararg titles: String) =
        MkvChapterReader.Chapter(startSecs = start, titles = titles.toList())

    // ---- Generic chapter titles ---------------------------------------------------------------

    @Test
    fun foreignGenericChapterLabelsBecomeChapterN() {
        val cases = mapOf(
            "Capitolo 5" to "Chapter 5",
            "Chapitre 05" to "Chapter 5",
            "Kapitel 12" to "Chapter 12",
            "Capítulo 3" to "Chapter 3",
            "capitulo 03" to "Chapter 3",
            "Hoofdstuk 7" to "Chapter 7",
            "Rozdział 2" to "Chapter 2",
            "Глава 4" to "Chapter 4",
            "глава 04" to "Chapter 4",
            "Ch. 04" to "Chapter 4",
            "CH04" to "Chapter 4",
            "Chapter 01" to "Chapter 1",
            "Chap #9" to "Chapter 9",
            "Chapter 0" to "Chapter 0",
            "第5章" to "Chapter 5",
            "  Kapitel 8  " to "Chapter 8",
        )
        for ((raw, want) in cases) {
            assertEquals(raw, want, PlaybackInfoPayloads.normalizeGenericChapterTitle(raw))
        }
    }

    @Test
    fun timestampTitlesBlankAndRealNamesPassThrough() {
        for (ts in listOf("00:05:00.000", "00:05:00", "5:00", "01:02:03,250", "1:02:03.5")) {
            assertEquals(ts, "", PlaybackInfoPayloads.normalizeGenericChapterTitle(ts))
        }
        for (name in listOf("Night Drive", "Chapter One: The Boy", "Kapitel Eins", "Ch 5 Night Drive", "Capitolo finale", "1984", "Part 2")) {
            assertEquals(name, name, PlaybackInfoPayloads.normalizeGenericChapterTitle(name))
        }
        assertEquals("", PlaybackInfoPayloads.normalizeGenericChapterTitle("   "))
    }

    @Test
    fun engineChaptersCarryTheEnglishAndNormalizedTitles() {
        val out = PlaybackInfoPayloads.chapters(
            listOf(
                ch(0.0, "Prologue", "Prologo"),
                ch(300.0, "Capitolo 2"),
                ch(600.0, "00:10:00.000"),
                ch(900.0, "Night Drive", "Kapitel 4"),
            ),
        )
        assertEquals(listOf("Prologue", "Chapter 2", "", "Night Drive"), out.map { it.title })
        val json = JSONObject(PlaybackInfoPayloads.build(out, print = null, printVerified = false))
        assertEquals("Chapter 2", json.getJSONArray("chapters").getJSONObject(1).getString("title"))
    }

    // ---- Picture › Fit / Fill ------------------------------------------------------------------

    @Test
    fun fillOnlyZoomsAFullscreenFeature() {
        val media = VelvetPlaybackController.Mode.MEDIA
        assertTrue(VelvetPlaybackController.videoFillEffective(fill = true, boxed = false, mode = media))
        assertFalse(VelvetPlaybackController.videoFillEffective(fill = false, boxed = false, mode = media))
        // A boxed stage and every trailer always show the whole frame.
        assertFalse(VelvetPlaybackController.videoFillEffective(fill = true, boxed = true, mode = media))
        assertFalse(VelvetPlaybackController.videoFillEffective(fill = true, boxed = false, mode = VelvetPlaybackController.Mode.TRAILER))
        assertFalse(VelvetPlaybackController.videoFillEffective(fill = true, boxed = false, mode = VelvetPlaybackController.Mode.IDLE))
    }

    @Test
    fun fitIsRememberedPerFilmAndPerSeries() {
        val memory = VideoFitMemory()
        assertFalse(memory.isFill("movie:438631"))
        memory.remember("movie:438631", true)
        assertTrue(memory.isFill("movie:438631"))
        assertFalse("another film keeps its own choice", memory.isFill("movie:693134"))
        // Episodes key on the series id; `tv:` and `series:` are the same show.
        memory.remember("tv:1399", true)
        assertTrue(memory.isFill("series:1399"))
        memory.remember("series:1399", false)
        assertFalse(memory.isFill("tv:1399"))
        // No id: nothing remembered, never a crash.
        memory.remember(null, true)
        memory.remember("  ", true)
        assertFalse(memory.isFill(null))
        assertFalse(memory.isFill(""))
    }

    @Test
    fun geometryJsonMatchesTheEngineContract() {
        val scope = JSONObject(VideoFitMemory.geometryJson(2.39f, fill = true))
        assertEquals(2.39, scope.getDouble("aspect"), 0.0001)
        assertEquals("fill", scope.getString("fit"))
        val unknown = JSONObject(VideoFitMemory.geometryJson(Float.NaN, fill = false))
        assertEquals(0.0, unknown.getDouble("aspect"), 0.0)
        assertEquals("fit", unknown.getString("fit"))
        assertEquals(0.0, JSONObject(VideoFitMemory.geometryJson(-1f, fill = false)).getDouble("aspect"), 0.0)
    }

    @Test
    fun bitmapCuesFollowTheVisiblePicture() {
        // 2.39:1 scope on a 16:9 screen. Fit letterboxes top and bottom.
        val fit = videoRectFor(1920f, 1080f, 2.39f, fill = false)
        assertEquals(0f, fit.left, 0.01f)
        assertEquals(1920f, fit.width, 0.01f)
        assertEquals(1920f / 2.39f, fit.height, 0.5f)
        assertEquals((1080f - 1920f / 2.39f) / 2f, fit.top, 0.5f)
        // Fill zooms: full height, the picture runs off both sides.
        val fill = videoRectFor(1920f, 1080f, 2.39f, fill = true)
        assertEquals(0f, fill.top, 0.01f)
        assertEquals(1080f, fill.height, 0.01f)
        assertEquals(1080f * 2.39f, fill.width, 0.5f)
        assertTrue(fill.left < 0f)
        // 4:3 pillarboxes on Fit and crops top and bottom on Fill.
        val narrowFit = videoRectFor(1920f, 1080f, 4f / 3f, fill = false)
        assertEquals(1440f, narrowFit.width, 0.5f)
        assertEquals(240f, narrowFit.left, 0.5f)
        val narrowFill = videoRectFor(1920f, 1080f, 4f / 3f, fill = true)
        assertEquals(1920f, narrowFill.width, 0.5f)
        assertEquals(1440f, narrowFill.height, 0.5f)
        assertEquals(-180f, narrowFill.top, 0.5f)
        // 16:9 or unknown: the whole view either way.
        for (aspect in listOf(16f / 9f, 0f, Float.NaN)) {
            for (f in listOf(false, true)) {
                assertEquals(VideoRect(0f, 0f, 1920f, 1080f), videoRectFor(1920f, 1080f, aspect, f))
            }
        }
    }

    // ---- Settings › Playback › Chapters ---------------------------------------------------------

    @Test
    fun chaptersSettingDefaultsOffAndParsesOnlyWhenPresent() {
        assertFalse(PlaybackSettings().chaptersEnabled)
        val base = """"cmd":"set_playback_settings","audio_output":"auto","audio_lang":"original","seek_step_secs":15,"instant_trailer":false,"reduced_motion":false"""
        val on = EngineCommand.parse("{$base,\"chapters_enabled\":true}") as EngineCommand.SetPlaybackSettings
        assertEquals(true, on.chaptersEnabled)
        val off = EngineCommand.parse("{$base,\"chapters_enabled\":false}") as EngineCommand.SetPlaybackSettings
        assertEquals(false, off.chaptersEnabled)
        val absent = EngineCommand.parse("{$base}") as EngineCommand.SetPlaybackSettings
        assertNull(absent.chaptersEnabled)
    }

    // ---- Per-episode ratings --------------------------------------------------------------------

    @Test
    fun animeWorkUnitsCarryValidEpisodeRatingsIntoSeasonEpisodes() {
        val units = org.json.JSONArray(
            """[
                {"work_id":21,"unit_kind":"episode","unit":13,"title":"Unit 13","overview":"","runtime_mins":24,"is_aired":true,"rating":7.9},
                {"work_id":21,"unit_kind":"episode","unit":14,"title":"Unit 14","overview":"","is_aired":true,"rating":0},
                {"work_id":21,"unit_kind":"episode","unit":15,"title":"Unit 15","overview":"","is_aired":true,"rating":12.5},
                {"work_id":21,"unit_kind":"episode","unit":16,"title":"Unit 16","overview":"","is_aired":false}
            ]""",
        )
        val eps = WorkDetailAdapter.toSeasonEpisodesJson(units, 2, "anime:21").getJSONArray("episodes")
        assertEquals(4, eps.length())
        assertEquals(7.9, eps.getJSONObject(0).getDouble("rating"), 0.0001)
        assertTrue(eps.getJSONObject(1).isNull("rating"))
        assertTrue(eps.getJSONObject(2).isNull("rating"))
        assertTrue(eps.getJSONObject(3).isNull("rating"))
    }

    @Test
    fun episodeRatingsKeepOnlyRealScores() {
        assertEquals(8.6, EpisodeRatings.valid(JSONObject("""{"rating":8.6}""")) ?: -1.0, 0.0001)
        assertEquals(10.0, EpisodeRatings.valid(JSONObject("""{"rating":10}""")) ?: -1.0, 0.0001)
        assertNull(EpisodeRatings.valid(JSONObject("""{"rating":0.0}""")))
        assertNull(EpisodeRatings.valid(JSONObject("""{"rating":10.5}""")))
        assertNull(EpisodeRatings.valid(JSONObject("""{"rating":null}""")))
        assertNull(EpisodeRatings.valid(JSONObject("""{}""")))
    }

    // ---- Mark Watched / Unwatched (`mark_watched` → `POST /api/v1/watched`) ---------------------

    @Test
    fun markWatchedParsesMovieSeasonAndEpisodeCommands() {
        assertEquals(
            EngineCommand.MarkWatched("movie:693134", "movie", "Dune: Part Two", "title", true),
            EngineCommand.parse(
                """{"cmd":"mark_watched","media_id":"movie:693134","kind":"movie","title":"Dune: Part Two","scope":"title","watched":true}""",
            ),
        )
        assertEquals(
            EngineCommand.MarkWatched("series:777", "series", "Severance", "season", false, season = 1),
            EngineCommand.parse(
                """{"cmd":"mark_watched","media_id":"series:777","kind":"series","title":"Severance","scope":"season","watched":false,"season":1}""",
            ),
        )
        assertEquals(
            EngineCommand.MarkWatched("al:117", "anime", "Frieren", "episode", true, season = 2, episode = 4, workId = 117L),
            EngineCommand.parse(
                """{"cmd":"mark_watched","media_id":"al:117","kind":"anime","title":"Frieren","scope":"episode","watched":true,"season":2,"episode":4,"work_id":117}""",
            ),
        )
        // A title mark drops stray season / episode numbers; a missing kind comes from the id.
        assertEquals(
            EngineCommand.MarkWatched("anime:21", "anime", "", "title", false),
            EngineCommand.parse("""{"cmd":"mark_watched","media_id":"anime:21","scope":"title","watched":false,"season":3,"episode":9}"""),
        )
    }

    @Test
    fun markWatchedRejectsCommandsTheBrainCannotActOn() {
        val bad = listOf(
            """{"cmd":"mark_watched","kind":"movie","scope":"title","watched":true}""",
            """{"cmd":"mark_watched","media_id":"movie:1","scope":"title"}""",
            """{"cmd":"mark_watched","media_id":"movie:1","scope":"title","watched":"yes"}""",
            """{"cmd":"mark_watched","media_id":"movie:1","scope":"show","watched":true}""",
            """{"cmd":"mark_watched","media_id":"series:7","scope":"season","watched":true}""",
            """{"cmd":"mark_watched","media_id":"series:7","scope":"episode","watched":true,"season":1}""",
        )
        for (json in bad) assertNull(json, EngineCommand.parse(json))
    }

    @Test
    fun markWatchedRequestBodyMatchesTheBrainContract() {
        val movie = EngineCommand.MarkWatched("movie:693134", "movie", "Dune: Part Two", "title", true)
        val m = movie.requestBody()
        assertEquals(setOf("media_id", "kind", "title", "watched", "scope"), m.keySet())
        assertEquals("movie:693134", m.getString("media_id"))
        assertEquals("movie", m.getString("kind"))
        assertEquals("Dune: Part Two", m.getString("title"))
        assertTrue(m.getBoolean("watched"))
        assertEquals("title", m.getString("scope"))

        val ep = EngineCommand.MarkWatched("al:117", "anime", "Frieren", "episode", false, season = 2, episode = 4, workId = 117L)
        val e = ep.requestBody()
        assertEquals(setOf("media_id", "kind", "title", "watched", "scope", "season", "episode", "work_id"), e.keySet())
        assertFalse(e.getBoolean("watched"))
        assertEquals(2, e.getInt("season"))
        assertEquals(4, e.getInt("episode"))
        assertEquals(117L, e.getLong("work_id"))
        // The shell's Franchise Spine part work overrides the root; a non-positive id is dropped.
        assertEquals(905L, ep.requestBody(905L).getLong("work_id"))
        assertFalse(ep.requestBody(0L).has("work_id"))
    }

    @Test
    fun markWatchedNoticesVerdictsAndReplies() {
        assertEquals("Marked as watched", EngineCommand.MarkWatched("movie:1", "movie", "", "title", true).notice)
        assertEquals("Marked as watched", EngineCommand.MarkWatched("series:7", "series", "", "episode", true, 1, 2).notice)
        assertEquals("Marked season watched", EngineCommand.MarkWatched("series:7", "series", "", "season", true, 1).notice)
        assertEquals("Marked unwatched", EngineCommand.MarkWatched("movie:1", "movie", "", "title", false).notice)
        assertEquals("Marked season unwatched", EngineCommand.MarkWatched("series:7", "series", "", "season", false, 1).notice)

        val cmd = EngineCommand.MarkWatched("series:7", "series", "S", "episode", false, season = 1, episode = 3)
        val verdict = JSONObject(EnginePayloads.markWatchedResult(cmd, ok = false))
        assertEquals("mark_watched", verdict.getString("action"))
        assertFalse(verdict.getBoolean("ok"))
        assertEquals("series:7", verdict.getString("media_id"))
        assertEquals("episode", verdict.getString("scope"))
        assertFalse(verdict.getBoolean("watched"))
        assertEquals(1, verdict.getInt("season"))
        assertEquals(3, verdict.getInt("episode"))
        val titleVerdict = JSONObject(EnginePayloads.markWatchedResult(EngineCommand.MarkWatched("movie:1", "movie", "", "title", true), ok = true))
        assertTrue(titleVerdict.getBoolean("ok"))
        assertFalse(titleVerdict.has("season"))

        assertEquals(MarkWatchedReply(ok = true, watched = true, updated = 3), MarkWatchedReply.parse("""{"ok":true,"watched":true,"updated":3}"""))
        assertEquals(MarkWatchedReply(ok = false, watched = false, updated = 0), MarkWatchedReply.parse("""{}"""))
    }
}
