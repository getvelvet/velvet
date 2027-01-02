package tv.getvelvet

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** The Specials of an anime franchise, and files the Brain lists under a number of its own. */
class AnimeSpecialsTest {
    // Works 7 and 9 each have an S00E01, and so does the second show of work 7. Work 12 is no part of the page.
    private val specials = JSONObject(
        """{"total":4,"units":[
            {"work_id":7,"unit":1,"unit_kind":"special","title":"Trailer"},
            {"work_id":7,"unit":10001,"unit_kind":"special"},
            {"work_id":9,"unit":1,"unit_kind":"special","title":"Champion Road"},
            {"work_id":12,"unit":4,"unit_kind":"special","title":"Elsewhere"}]}""",
    ).getJSONArray("units")

    private fun work(extra: String = "") = JSONObject(
        """{"work_id":7,"active_work_id":7,"item":{"id":"al:1","kind":"anime","title":"Ippo"},
            "spine":[{"work_id":7,"media_id":"al:1","label":"Season 1","entity_kind":"cour","episode_count":2},
                     {"work_id":9,"media_id":"al:5","label":"Season 2","entity_kind":"cour","episode_count":1}],
            "units":[{"work_id":7,"unit":1,"unit_kind":"episode","title":"One"},
                     {"work_id":7,"unit":1,"unit_kind":"special","title":"Trailer"},
                     {"work_id":7,"unit":2005,"unit_kind":"episode","title":"S02E05 · Lost"}],
            "total_units":3,"specials_count":4$extra}""",
    )

    private fun detail(extra: String = "") = WorkDetailAdapter.toSeriesDetailJson(work(extra), "al:1")
    private fun specialsList() = WorkDetailAdapter.toSeasonEpisodesJson(specials, 0, "al:1", "Specials", workId = 7L)
    private fun rows(o: JSONObject) = o.getJSONArray("episodes").objects()

    @Test
    fun theTabFollowsTheSpineOnlyWhenTheBrainCountsSpecials() {
        val seasons = detail().getJSONArray("seasons").objects()
        assertEquals(listOf(1, 2, 0), seasons.map { it.getInt("season_number") })
        assertEquals("Specials", seasons.last().getString("name"))
        assertFalse(seasons.last().has("work_id"))
        assertEquals(1, detail().getInt("active_season"))

        for (count in listOf(",\"specials_count\":0", null)) {
            val plain = work().apply { remove("specials_count") }
            if (count != null) plain.put("specials_count", 0)
            val parts = WorkDetailAdapter.toSeriesDetailJson(plain, "al:1").getJSONArray("seasons").objects()
            assertEquals(listOf(1, 2), parts.map { it.getInt("season_number") })
        }

        val only = work().put("total_units", 0)
        val opened = WorkDetailAdapter.toSeriesDetailJson(only, "al:1", specials)
        assertEquals(0, opened.getInt("active_season"))
        assertEquals(listOf(0, 0, 0, 0), rows(opened).map { it.getInt("season") })

        // A Brain that lists owned parts only has none to send. No empty season stands in for them.
        val bare = WorkDetailAdapter.toSeriesDetailJson(
            work(""","next_up":{"work_id":9,"unit":1}""").put("total_units", 0).put("spine", JSONArray()), "al:1", specials,
        )
        assertEquals(listOf(0), bare.getJSONArray("seasons").objects().map { it.getInt("season_number") })
        assertEquals(0, bare.getInt("active_season"))
        val next = bare.getJSONObject("next_up")
        assertEquals(listOf(0, 0, 9), listOf("season", "display_season", "work_id").map(next::getInt))
        // An anime with nothing at all still has its one season.
        val empty = work().put("total_units", 0).put("specials_count", 0).put("spine", JSONArray())
        assertEquals(1, WorkDetailAdapter.toSeriesDetailJson(empty, "al:1").getJSONArray("seasons").length())
    }

    /** Work [work]'s S00E[episode], picked in the Specials list of a page whose card has [progress]. */
    private fun picked(work: Long, episode: Int = 1, progress: String? = null, page: JSONObject? = detail()): PlayContext {
        val card = JSONObject("""{"id":"al:1","kind":"anime","title":"Ippo","work_id":7}""")
        if (progress != null) card.put("progress", JSONObject(progress))
        return WorkDetailAdapter.bindSpinePart(
            PlayContext.of("al:1", card, 0, episode).copy(displaySeason = 0), page, seasonIsSpineIndex = true, specialWorkId = work,
        )
    }

    @Test
    fun equalNumbersOfTwoWorksAreTwoUnits() {
        assertFalse(picked(7).isSameUnit(picked(9)))
        assertFalse(picked(9).isSameUnit(picked(12)))
        assertTrue(picked(9).isSameUnit(picked(9)))
        assertEquals(3, listOf(7L, 9L, 12L).map { picked(it).unitKey }.toSet().size)
        assertEquals(picked(9).unitKey, picked(9).unitKey)
        // Season and episode are enough anywhere else.
        fun episode(item: String?) = PlayContext.of("series:7", item?.let(::JSONObject), 1, 1)
        assertTrue(episode(null).isSameUnit(episode("""{"id":"series:7","work_id":3}""")))
    }

    @Test
    fun aSpecialNeverResumesAtThePlaceOfAnotherWorks() {
        fun at(media: String) =
            """{"media_id":"$media","season":0,"episode":1,"position_secs":300.0,"duration_secs":1200.0,"percent":25.0,"watched":false}"""
        for ((media, work) in listOf("al:1" to 7L, "work:7" to 7L, "al:5" to 9L, "work:9" to 9L, "work:12" to 12L)) {
            for (other in listOf(7L, 9L, 12L)) {
                assertEquals("$media for $other", if (other == work) 300.0 else 0.0, picked(other, progress = at(media)).bookmarkSecs(), 0.0)
            }
        }
        // Before the page is read, the progress itself still says whose it is.
        val card = JSONObject("""{"id":"al:1","kind":"anime","work_id":7}""").put("progress", JSONObject(at("al:5")))
        assertEquals(0.0, PlayContext.of("al:1", card, 0, 1).bookmarkSecs(), 0.0)
        card.put("up_next", JSONObject("""{"season":0,"episode":1,"work_id":9}"""))
        fun arrival(work: Long) = WorkDetailAdapter.bindSpinePart(PlayContext.of("al:1", card, 0, 1), null, specialWorkId = work)
        assertEquals(300.0, arrival(9L).bookmarkSecs(), 0.0)
        assertEquals(0.0, arrival(7L).bookmarkSecs(), 0.0)
    }

    @Test
    fun anArrivalIsKeptForTheWorkItOffers() {
        fun place(media: String, secs: Double, at: String) = JSONObject(
            """{"media_id":"$media","season":0,"episode":1,"position_secs":$secs,"duration_secs":1200.0,"percent":25.0,"watched":false,"last_played":"$at"}""",
        )
        fun EpisodeProgress.arrive(at: String, progress: JSONObject?, upNextWork: Long? = 9L) {
            val next = JSONObject("""{"season":0,"episode":1}""").putOpt("work_id", upNextWork)
            val card = JSONObject("""{"id":"al:1","kind":"anime","title":"Ippo","work_id":7}""")
                .put("up_next", next).put("progress", progress ?: JSONObject.NULL)
            rememberArrivals(
                listOf(JSONObject().put("id", "newly_ready_anime").put("items", JSONArray().put(card))), at, ProgressRemovalGate(),
            )
        }
        fun EpisodeProgress.at(work: Long) = apply(picked(work)).bookmarkSecs()

        val cache = EpisodeProgress()
        cache.arrive("2026-11-01T10:05:00Z", place("al:5", 300.0, "2026-11-01T10:00:00Z"))
        assertEquals(listOf(0.0, 300.0, 0.0), listOf(7L, 9L, 12L).map { cache.at(it) })

        // Work 7's own place is neither replaced nor cleared by what the card says of work 9.
        cache.remember(picked(7), place("al:1", 120.0, "2026-11-01T10:10:00Z"))
        cache.arrive("2026-11-01T10:20:00Z", place("al:5", 400.0, "2026-11-01T10:15:00Z"))
        assertEquals(listOf(120.0, 400.0), listOf(7L, 9L).map { cache.at(it) })
        cache.arrive("2026-11-01T10:30:00Z", null)
        assertEquals(listOf(120.0, 0.0), listOf(7L, 9L).map { cache.at(it) })

        // A place that is not the offered work's is nobody's: neither named by the card nor by `up_next`.
        for ((media, work) in listOf("al:5" to null, "al:5" to 7L, "al:1" to 9L, "work:12" to 9L)) {
            val other = EpisodeProgress()
            other.arrive("2026-11-01T10:05:00Z", place(media, 300.0, "2026-11-01T10:00:00Z"), work)
            assertEquals("$media for $work", listOf(0.0, 0.0, 0.0), listOf(7L, 9L, 12L).map { other.at(it) })
        }
        // The card's own special is kept as before.
        val own = EpisodeProgress()
        own.arrive("2026-11-01T10:05:00Z", place("al:1", 300.0, "2026-11-01T10:00:00Z"), 7L)
        assertEquals(listOf(300.0, 0.0), listOf(7L, 9L).map { own.at(it) })
    }

    @Test
    fun theVerdictOnAMarkNamesTheWorkItWasFor() {
        val mark = EngineCommand.parse(
            """{"cmd":"mark_watched","media_id":"al:1","kind":"anime","title":"Ippo","scope":"episode","watched":true,"season":0,"episode":1,"work_id":9}""",
        ) as EngineCommand.MarkWatched
        for (ok in listOf(true, false)) assertEquals(9L, JSONObject(EnginePayloads.markWatchedResult(mark, ok)).getLong("work_id"))
        assertFalse(JSONObject(EnginePayloads.markWatchedResult(mark.copy(workId = null), true)).has("work_id"))
    }

    @Test
    fun everySpecialNamesItsOwnWorkAndKeepsItsWholeNumber() {
        val inline = rows(detail())[1]
        assertEquals(listOf(0, 1, 1, 7), listOf("season", "episode", "display_season", "work_id").map(inline::getInt))
        assertFalse(rows(detail())[0].has("work_id"))
        val listed = rows(specialsList())
        assertEquals(listOf(7 to 1, 7 to 10001, 9 to 1, 12 to 4), listed.map { it.getInt("work_id") to it.getInt("episode") })
        assertTrue(listed.all { it.getInt("season") == 0 && it.getInt("display_season") == 0 })
        assertEquals("Special 1", listed[1].getString("title"))

        val next = detail(""","next_up":{"work_id":9,"unit_kind":"special","season":0,"unit":1}""").getJSONObject("next_up")
        assertEquals(listOf(0, 9), listOf(next.getInt("season"), next.getInt("work_id")))

        fun bound(episode: Int, work: Long) = WorkDetailAdapter.bindSpinePart(
            PlayContext.of("al:1", JSONObject("""{"id":"al:1","kind":"anime","title":"Ippo","work_id":7}"""), 0, episode)
                .copy(displaySeason = 0),
            detail(), seasonIsSpineIndex = true, specialWorkId = work,
        )
        for ((episode, work, media) in listOf(Triple(10001, 7L, "al:1"), Triple(1, 9L, "al:5"), Triple(4, 12L, "work:12"))) {
            val request = bound(episode, work).resolveRequest("tv")
            assertEquals(media, request.getString("media_id"))
            assertEquals(work, request.getLong("work_id"))
            assertEquals(listOf(0, episode, episode), listOf("season", "episode", "unit").map(request::getInt))
            assertEquals(0 to episode, ProgressReports.wireUnit(bound(episode, work)))
            // The list it was picked in, which the tray goes on from.
            assertEquals(0, bound(episode, work).displaySeason)
        }
    }

    @Test
    fun engineCommandsCarryTheWorkOfASpecialOnly() {
        val play = EngineCommand.parse(
            """{"cmd":"play_media","media_id":"al:1","season":0,"episode":10001,"display_season":0,"work_id":9,"season_is_spine":true}""",
        ) as EngineCommand.PlayMedia
        assertEquals(9L, play.specialWorkId)
        assertEquals(10001, play.episode)
        for (cmd in listOf("prepare_play", "fetch_streams", "play_next_episode")) {
            fun workOf(season: Int) = when (
                val parsed = EngineCommand.parse("""{"cmd":"$cmd","media_id":"al:1","season":$season,"episode":1,"work_id":9}""")
            ) {
                is EngineCommand.PreparePlay -> parsed.specialWorkId
                is EngineCommand.FetchStreams -> parsed.specialWorkId
                is EngineCommand.PlayNextEpisode -> parsed.specialWorkId
                else -> error("$cmd was not parsed")
            }
            assertEquals(cmd, 9L, workOf(0))
            assertNull(cmd, workOf(1))
        }
    }

    private fun queue(episode: Int, work: Long?, displaySeason: Int? = 0): PlaybackSeriesQueue {
        val item = JSONObject("""{"id":"al:1","kind":"anime","title":"Ippo","work_id":7}""")
        val context = WorkDetailAdapter.bindSpinePart(
            PlayContext.of("al:1", item, 0, episode).copy(displaySeason = displaySeason),
            detail(), seasonIsSpineIndex = true, specialWorkId = work,
        )
        return PlaybackSeriesQueue(context, 0L).apply {
            mergeSeries(detail())
            if (displaySeason == 0) mergeSeason(0, specialsList())
        }
    }

    @Test
    fun theSpecialsQueueFollowsWorksAndTellsEqualNumbersApart() {
        val queue = queue(10001, 7L)
        assertEquals(7L, queue.listingWorkFor(0))
        assertNull(queue.workIdForSeason(0))
        val next = queue.nextEpisode()!!
        assertEquals(listOf<Any?>(0, 1, 9L, 0), listOf<Any?>(next.season, next.episode, next.workId, next.displaySeason))
        val context = queue.contextFor(next)
        assertEquals("al:5" to 9L, context.effectiveWireMediaId to context.effectiveWireWorkId)
        assertEquals("Champion Road", context.unitTitle)

        val second = queue(1, 9L)
        assertEquals("Champion Road", second.episodeTitle)
        val sent = JSONObject(second.toEngineJson(1500.0))
        assertEquals(9, sent.getInt("current_work_id"))
        assertEquals(listOf(7, 7, 9, 12), rows(sent).map { it.getInt("work_id") })
        assertEquals(12, sent.getJSONObject("next_episode").getInt("work_id"))

        // An offer for one S00E01 is not for the other.
        val resolved = VelvetBrainClient.ResolvedStreams("{}", JSONObject(), "{}")
        queue.storePreResolved(0, 1, context, resolved)
        assertNull(queue.getPreResolved("al:1", 0, 1, 7L))
        assertEquals(context, queue.getPreResolved("al:1", 0, 1, 9L)?.context)

        // Among the episodes of its season, S00E01 is followed by what is listed after it.
        val placed = queue(1, 7L, displaySeason = 1)
        assertEquals("Trailer", placed.episodeTitle)
        assertEquals(1 to 2005, placed.nextEpisode()!!.let { it.season to it.episode })
    }

    @Test
    fun aMarkMovesTheSpecialOfItsOwnWorkOnly() {
        val queue = queue(1, 9L)
        fun watched() = queue.episodesFor(0).map { it.optJSONObject("progress")?.optBoolean("watched") == true }
        fun mark(season: Int, episode: Int?, work: Long, media: String) = queue.applyWatchedChanged(
            media, if (episode == null) "season" else "episode", true, season, episode, workId = work, kind = "anime",
        )
        assertTrue(mark(1, 1, 7L, "al:1"))
        assertEquals(listOf(false, false, false, false), watched())
        assertTrue(mark(0, 1, 7L, "al:1"))
        assertEquals(listOf(true, false, false, false), watched())
        // The season's own list has the same special.
        assertTrue(queue.episodesFor(1)[1].getJSONObject("progress").getBoolean("watched"))
        assertTrue(mark(0, 4, 12L, "work:12"))
        queue.markEpisodeWatchedLocal(0, 1)
        assertEquals(listOf(true, false, true, true), watched())
    }

    @Test
    fun labelsShowTheNumberTheViewerKnows() {
        assertEquals("Special · E1", UnitLabels.tag(0, 10001))
        assertEquals("S1 · E1100", UnitLabels.tag(1, 1100, "Powers on a Different Level!"))
        assertEquals("S02E05", UnitLabels.tag(1, 2005, "S02E05 · Lost"))
        assertEquals("Episode", UnitLabels.tag(1, 60015, "Episode 15 · Lost"))
        assertFalse(UnitLabels.titleHasNumber(1, 5, "S2E5th Avenue"))

        fun context(season: Int, episode: Int, title: String?) =
            PlayContext.of("al:1", JSONObject("""{"id":"al:1","kind":"anime","title":"Ippo"}"""), season, episode).copy(unitTitle = title)
        assertEquals("Ippo · SP1", context(0, 20001, "Recap").pickerTitle)
        assertEquals("Ippo · S02E05", context(1, 2005, "S02E05 · Lost").pickerTitle)
        assertEquals("Ippo · S1 E1100", context(1, 1100, "Powers on a Different Level!").pickerTitle)
        // What is asked for is the unit as it came.
        assertEquals(2005, context(1, 2005, "S02E05 · Lost").resolveRequest("tv").getInt("episode"))

        val queue = PlaybackSeriesQueue(PlayContext.of("al:1", null, 1, 1), 0L).apply { mergeSeries(detail()) }
        queue.applyWatchedChanged("al:1", "episode", true, 1, 1, workId = 7L)
        assertEquals("Special · E1 · Trailer", queue.nextEpisodeLabel())
        val placed = queue(1, 7L, displaySeason = 1)
        assertEquals("S02E05 · Lost", placed.nextEpisodeLabel())
    }
}
