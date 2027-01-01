package tv.getvelvet

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ProtocolV2Test {
    private fun parse(json: String) = EngineCommand.parse(json)

    @Test
    fun parsesLoadFeed() {
        assertEquals(
            EngineCommand.LoadFeed("popular_movies", 1, false),
            parse("""{"cmd":"load_feed","feed":"popular_movies","page":1,"append":false}"""),
        )
        assertEquals(
            EngineCommand.LoadFeed("genre:movie:53", 3, true),
            parse("""{"cmd":"load_feed","feed":"genre:movie:53","page":3,"append":true}"""),
        )
        assertEquals(EngineCommand.LoadFeed("x", 1, false), parse("""{"cmd":"load_feed","feed":"x"}"""))
        assertEquals(EngineCommand.LoadFeed("x", 1, false), parse("""{"cmd":"load_feed","feed":"x","page":0}"""))
        assertNull(parse("""{"cmd":"load_feed","page":1}"""))
        assertEquals(
            EngineCommand.LoadFeed("library:tv:az", 1, false, LibraryFilter("unwatched", "Sci-Fi & Fantasy", "Date Night", "adapter:jf")),
            parse(
                """{"cmd":"load_feed","feed":"library:tv:az","page":1,"append":false,"watch":"unwatched",
                    "genre":"Sci-Fi & Fantasy","tag":"Date Night","source":"adapter:jf"}""",
            ),
        )
        // Only a Library feed can be narrowed.
        assertEquals(EngineCommand.LoadFeed("x", 1, false), parse("""{"cmd":"load_feed","feed":"x","genre":"Noir"}"""))
        assertEquals(EngineCommand.FetchLibraryFacets("movies"), parse("""{"cmd":"fetch_library_facets","section":"movies"}"""))
        assertNull(parse("""{"cmd":"fetch_library_facets"}"""))
        assertEquals(EngineCommand.FetchLibraryFacets("shelf:noir"), parse("""{"cmd":"fetch_library_facets","section":"shelf:noir"}"""))
        assertEquals(EngineCommand.RefreshLibraryShelves, parse("""{"cmd":"load_discovery","after_watching":true}"""))
        assertEquals(EngineCommand.FetchLibraryFacets("custom:kids"), parse("""{"cmd":"fetch_library_facets","section":"custom:kids"}"""))
        assertEquals(
            EngineCommand.LoadFeed("library:custom:kids:az", 1, false, LibraryFilter("unwatched", null, null, null)),
            parse("""{"cmd":"load_feed","feed":"library:custom:kids:az","page":1,"append":false,"watch":"unwatched"}"""),
        )
    }

    @Test
    fun parsesFolderAndExtrasRequests() {
        assertEquals(
            EngineCommand.LoadCollection("collection:local:home:00ff", 7),
            parse("""{"cmd":"load_collection","id":"collection:local:home:00ff","gen":7}"""),
        )
        assertNull(parse("""{"cmd":"load_collection","gen":7}"""))
        assertEquals(EngineCommand.LoadExtras("movie:7", null, null, 2), parse("""{"cmd":"load_extras","media_id":"movie:7","gen":2}"""))
        assertEquals(
            EngineCommand.LoadExtras("series:42", "95396", null, 3),
            parse("""{"cmd":"load_extras","media_id":"series:42","show_id":"95396","gen":3}"""),
        )
        assertEquals(
            EngineCommand.LoadExtras("al:21", null, 77, 4),
            parse("""{"cmd":"load_extras","media_id":"al:21","work_id":77,"gen":4}"""),
        )
        assertNull(parse("""{"cmd":"load_extras","gen":4}"""))
    }

    @Test
    fun anAnimeWorkKeepsItsExtrasAsASeries() {
        val extras = """[{"id":"local:x","title":"Clean Opening","kind":"trailer"}]"""
        val work = JSONObject("""{"work_id":71,"item":{"id":"work:71","kind":"anime","title":"Show"},"units":[],"extras":$extras}""")
        assertEquals("local:x", WorkDetailAdapter.toSeriesDetailJson(work).getJSONArray("extras").getJSONObject(0).getString("id"))
        work.remove("extras")
        assertFalse(WorkDetailAdapter.toSeriesDetailJson(work).has("extras"))
    }

    @Test
    fun parsesLoadSeriesAndSeason() {
        assertEquals(
            EngineCommand.LoadSeries(105248, "series:105248"),
            parse("""{"cmd":"load_series","tmdb_id":105248,"media_id":"series:105248"}"""),
        )
        assertEquals(EngineCommand.LoadSeries(7, null), parse("""{"cmd":"load_series","tmdb_id":7}"""))
        assertNull(parse("""{"cmd":"load_series","media_id":"series:7"}"""))
        assertNull(parse("""{"cmd":"load_series","tmdb_id":0}"""))
        assertEquals(
            EngineCommand.LoadSeriesByShowId("tt0944947", "series:tt0944947"),
            parse("""{"cmd":"load_series","imdb_id":"tt0944947","media_id":"series:tt0944947"}"""),
        )
        assertEquals(EngineCommand.LoadSeasonByShowId("tt1", 2), parse("""{"cmd":"load_season","imdb_id":"tt1","season":2}"""))
        assertNull(parse("""{"cmd":"load_series","imdb_id":"tt1/../x","media_id":"series:tt1"}"""))
        assertNull(parse("""{"cmd":"load_season","imdb_id":"1","season":2}"""))
        assertEquals(
            EngineCommand.LoadWork("anime:tt1", null, null, "tt1"),
            parse("""{"cmd":"load_work","media_id":"anime:tt1","imdb_id":"tt1"}"""),
        )
        val local = "lshow_0123456789abcdef"
        assertEquals(
            EngineCommand.LoadSeriesByShowId(local, "anime:$local"),
            parse("""{"cmd":"load_series","show_id":"$local","media_id":"anime:$local"}"""),
        )
        assertEquals(
            EngineCommand.LoadSeasonByShowId(local, 1930),
            parse("""{"cmd":"load_season","show_id":"$local","season":1930}"""),
        )
        for (bad in listOf("lshow_0123", "lshow_0123456789ABCDEF", "$local/../x")) {
            assertNull(parse("""{"cmd":"load_series","show_id":"$bad","media_id":"series:$bad"}"""))
        }
        // The episode queue finds the show by the same id.
        assertEquals(local, MediaIds.showWithoutTmdb("series:$local"))
        assertEquals("tt0944947", MediaIds.showWithoutTmdb("anime:tt0944947"))
        assertNull(MediaIds.showWithoutTmdb("series:1399"))
        assertNull(MediaIds.showWithoutTmdb("movie:$local"))
        assertEquals(EngineCommand.LoadSeason(105248, 2), parse("""{"cmd":"load_season","tmdb_id":105248,"season":2}"""))
        assertEquals(EngineCommand.LoadSeason(105248, 0), parse("""{"cmd":"load_season","tmdb_id":105248,"season":0}"""))
        assertNull(parse("""{"cmd":"load_season","tmdb_id":105248}"""))
        assertNull(parse("""{"cmd":"load_season","season":2}"""))
        assertNull(parse("""{"cmd":"load_season","tmdb_id":105248,"season":-1}"""))
    }

    @Test
    fun parsesTrailerMuteAndNeedsAnExplicitValue() {
        assertEquals(EngineCommand.SetTrailerMuted(false), parse("""{"cmd":"set_trailer_muted","muted":false}"""))
        assertEquals(EngineCommand.SetTrailerMuted(true), parse("""{"cmd":"set_trailer_muted","muted":true}"""))
        assertNull(parse("""{"cmd":"set_trailer_muted"}"""))
        assertNull(parse("""{"cmd":"set_trailer_muted","muted":null}"""))
    }

    @Test
    fun parsesTrailerRectAndFallsBackToFullscreen() {
        assertEquals(
            EngineCommand.PlayTrailer(null, "movie:561", true, TrailerRect(750f, 150f, 1080f, 608f)),
            parse("""{"cmd":"play_trailer","media_id":"movie:561","muted":true,"rect":[750,150,1080,608]}"""),
        )
        for (bad in listOf("[1,2,3]", "[1,2,3,4,5]", "[0,0,0,10]", "[0,0,10,-1]", """[0,0,"a",10]""", "null", "7")) {
            val command = parse("""{"cmd":"play_trailer","media_id":"movie:1","rect":$bad}""")
            assertEquals(bad, EngineCommand.PlayTrailer(null, "movie:1", null, null), command)
        }
    }

    @Test
    fun parsesStartFromBeginning() {
        assertEquals(
            EngineCommand.PlayMedia("series:5", 2, 3, true),
            parse("""{"cmd":"play_media","media_id":"series:5","season":2,"episode":3,"start_from_beginning":true}"""),
        )
        assertEquals(
            EngineCommand.PlayMedia("movie:1", null, null, false),
            parse("""{"cmd":"play_media","media_id":"movie:1","start_from_beginning":false}"""),
        )
    }

    @Test
    fun trailerRectScalesToTheRealPanelAndStaysOnIt() {
        val rect = TrailerRect(750f, 150f, 1080f, 608f)
        assertEquals(PixelBox(750, 150, 1080, 608), rect.toPixels(1920, 1080))
        assertEquals(PixelBox(1500, 300, 2160, 1216), rect.toPixels(3840, 2160))
        assertEquals(PixelBox(500, 100, 720, 405), rect.toPixels(1280, 720))
        assertEquals(PixelBox(1820, 0, 100, 50), TrailerRect(1820f, -50f, 500f, 100f).toPixels(1920, 1080))
        assertNull(TrailerRect(2000f, 0f, 100f, 100f).toPixels(1920, 1080))
        assertNull("not laid out yet", rect.toPixels(0, 0))
    }

    @Test
    fun anyPartWatchedEpisodeResumesNotJustTheLatestOne() {
        // The show's own progress points at E7, the viewer picks E4 from the episode list.
        val item = JSONObject(
            """{"id":"series:5","kind":"series","title":"S","ids":{"tmdb":5},
               "progress":{"season":1,"episode":7,"position_secs":600,"watched":false}}""",
        )
        val progress = EpisodeProgress()
        progress.rememberAll(
            5,
            JSONObject(
                """{"episodes":[{"season":1,"episode":3,"progress":null},
                   {"season":1,"episode":4,"progress":{"season":1,"episode":4,"position_secs":321,
                    "watched":false,"last_played":"2026-11-01T10:00:00.123456789Z"}}]}""",
            ).getJSONArray("episodes"),
        )
        val picked = progress.apply(PlayContext.of("series:5", item, 1, 4))
        assertEquals(321.0, picked.resumeSecs(), 0.0)
        assertEquals("the shared item is untouched", 7, item.getJSONObject("progress").getInt("episode"))
        assertEquals(600.0, progress.apply(PlayContext.of("series:5", item, 1, 7)).resumeSecs(), 0.0)
        assertEquals(0.0, progress.apply(PlayContext.of("series:5", item, 1, 3)).resumeSecs(), 0.0)
        assertEquals("works before the item is indexed", 321.0,
            progress.apply(PlayContext.of("series:5", null, 1, 4)).resumeSecs(), 0.0)

        // An older answer from the brain must not undo a newer local report.
        progress.remember(5, 1, 4, JSONObject("""{"season":1,"episode":4,"position_secs":900,"last_played":"2026-11-02T10:00:00Z"}"""))
        progress.remember(5, 1, 4, JSONObject("""{"season":1,"episode":4,"position_secs":321,"last_played":"2026-11-01T10:00:00Z"}"""))
        assertEquals(900.0, progress.apply(PlayContext.of("series:5", item, 1, 4)).resumeSecs(), 0.0)

        progress.clear()
        assertEquals(0.0, progress.apply(PlayContext.of("series:5", item, 1, 4)).resumeSecs(), 0.0)
    }

    @Test
    fun aLocalOnlyShowKeepsABookmarkForEachEpisode() {
        val id = "lshow_0123456789abcdef"
        fun episodes(season: Int, at: Int) = JSONArray().put(
            JSONObject().put("season", season).put("episode", 2).put(
                "progress",
                JSONObject("""{"season":$season,"episode":2,"position_secs":$at,"last_played":"2026-11-01T10:00:00Z"}"""),
            ),
        )
        val cache = EpisodeProgress()
        fun resume(mediaId: String, season: Int) = cache.apply(PlayContext.of(mediaId, null, season, 2)).resumeSecs()
        // The detail answers for one season, the season request for another, in either spelling.
        cache.rememberAll(null, episodes(1930, 120), "anime:$id")
        cache.rememberAll(null, episodes(1932, 240), "series:$id")
        assertEquals(120.0, resume("series:$id", 1930), 0.0)
        assertEquals(240.0, resume("anime:$id", 1932), 0.0)
        assertEquals(0.0, resume("series:lshow_fedcba9876543210", 1930), 0.0)

        val played = PlayContext.of("anime:$id", null, 1930, 2)
        cache.remember(played, JSONObject("""{"season":1930,"episode":2,"position_secs":300,"last_played":"2026-11-02T10:00:00Z"}"""))
        assertEquals(300.0, resume("series:$id", 1930), 0.0)
        cache.forget(null, "series:$id")
        assertEquals(0.0, resume("anime:$id", 1930), 0.0)
        cache.restore("anime:$id", null, null, episodes(1932, 60).getJSONObject(0).getJSONObject("progress"))
        assertEquals(60.0, resume("series:$id", 1932), 0.0)
    }

    @Test
    fun arrivalClearSupersedesAPreparedBookmarkButRespectsNewerWrites() {
        val cache = EpisodeProgress()
        val writes = ProgressRemovalGate()
        val item = JSONObject("""{"id":"series:7","kind":"series","up_next":{"season":2,"episode":2}}""")
        val rail = JSONObject().put("id", "newly_ready_tv").put("items", JSONArray().put(item))
        val latest = JSONObject("""{"kind":"series","progress":{"season":1,"episode":5,"position_secs":800}}""")
        val target = PlayContext.of("series:7", latest, 2, 2)
        fun home(at: String) = cache.rememberArrivals(listOf(rail), at, writes)
        fun position() = cache.apply(target).resumeSecs()

        item.put("progress", JSONObject("""{"season":2,"episode":2,"position_secs":315,"last_played":"2026-11-01T10:00:00Z"}"""))
        home("2026-11-01T11:00:00Z")
        val prepared = cache.apply(target)
        assertEquals(315.0, prepared.resumeSecs(), 0.0)
        assertEquals(0.0, cache.apply(target.copy(episode = 3)).resumeSecs(), 0.0)
        assertEquals(800.0, cache.apply(PlayContext.of("series:7", latest, null, null)).resumeSecs(), 0.0)

        val local = JSONObject("""{"season":2,"episode":2,"position_secs":450,"last_played":"2026-11-01T12:00:00Z"}""")
        cache.remember(target, local)
        home("2026-11-01T11:00:00Z")
        assertEquals(450.0, position(), 0.0)
        item.put("progress", JSONObject.NULL)
        home("2026-11-01T11:00:00Z")
        assertEquals(450.0, position(), 0.0)
        writes.onProgressStarted("show:7", local)
        home("2026-11-01T13:00:00Z")
        assertEquals(450.0, position(), 0.0)
        writes.onProgressFinished("show:7", local)
        writes.onProgressStarted("show:7", latest.getJSONObject("progress"))
        home("2026-11-01T14:00:00Z")
        assertEquals(0.0, cache.apply(prepared).resumeSecs(), 0.0)
        cache.remember(7, 2, 2, local)
        assertEquals(0.0, position(), 0.0)
        assertEquals(800.0, cache.apply(PlayContext.of("series:7", latest, null, null)).resumeSecs(), 0.0)
    }

    @Test
    fun nativeSpecialKeepsSeasonZeroAcrossSpineBindingResolvePlayAndHistory() {
        val detail = WorkDetailAdapter.toSeriesDetailJson(JSONObject(
            """{"work_id":71,"active_work_id":72,"spine":[{"work_id":71},{"work_id":72}],
                "units":[{"unit":1,"unit_kind":"episode","progress":{"position_secs":315}},
                         {"unit":1,"unit_kind":"special","display_season":2,"progress":{"position_secs":95}}],
                "next_up":{"work_id":72,"unit_kind":"special","unit":1}}""",
        ))
        val rows = detail.getJSONArray("episodes")
        assertEquals(2, rows.getJSONObject(0).getInt("season"))
        assertEquals(0, detail.getJSONObject("next_up").getInt("season"))
        val special = rows.getJSONObject(1)
        assertEquals(0, special.getInt("season"))
        assertEquals(2, special.getInt("display_season"))
        val context = WorkDetailAdapter.bindSpinePart(
            PlayContext.of("work:71", detail.getJSONObject("item"), 0, 1).copy(displaySeason = 2),
            detail, seasonIsSpineIndex = true,
        )
        assertEquals(72L, context.effectiveWireWorkId)
        assertEquals(95.0, context.resumeSecs(), 0.0)
        assertEquals(0, context.resolveRequest("tv").getInt("season"))
        assertEquals(0, StreamPayloads.playRequest(JSONObject(), context, "tv").getInt("season"))
        assertEquals(0 to 1, ProgressReports.wireUnit(context))
        val queue = PlaybackSeriesQueue(context.copy(season = 2, displaySeason = null), tmdbId = 0L)
        queue.mergeSeries(detail)
        val next = requireNotNull(queue.nextEpisode())
        val queued = queue.buildContextFor(next.season, next.episode, next.displaySeason)
        assertEquals(0 to 1, ProgressReports.wireUnit(queued))
        assertEquals(72L, queued.effectiveWireWorkId)
        assertEquals(2, queued.displaySeason)
        assertTrue(MediaIds.namesSpinePart("work:71", 0, 2))
        assertFalse(MediaIds.namesSpinePart("work:71", 0))
        val first = JSONObject("""{"episodes":[{"season":0,"episode":1}]}""")
        queue.mergeSeason(1, first)
        assertTrue(queue.applyWatchedChanged("work:72", "episode", true, 0, 1, 72L))
        assertTrue(special.getJSONObject("progress").getBoolean("watched"))
        assertFalse(rows.getJSONObject(0).getJSONObject("progress").optBoolean("watched"))
        assertFalse(queue.episodesFor(1).single().has("progress"))
        assertTrue(queue.applyWatchedChanged("work:72", "episode", false, 0, 1, 72L))
        val cache = EpisodeProgress()
        cache.remember(context, context.item!!.getJSONObject("progress"))
        assertEquals(0.0, cache.apply(context.copy(season = 2, displaySeason = null, item = null)).resumeSecs(), 0.0)
    }

    @Test
    fun standaloneSpecialUsesTheWorkLocalSeasonForDetailPagesAndNextUp() {
        val raw = JSONObject("""{"work_id":74,"spine":[{"work_id":74,"entity_kind":"special"}],
            "units":[{"unit":1,"unit_kind":"special","progress":{"position_secs":110}}],
            "next_up":{"unit_kind":"special","unit":1}}""")
        val detail = WorkDetailAdapter.toSeriesDetailJson(raw)
        val page = WorkDetailAdapter.toSeasonEpisodesJson(raw, 1, "work:74")
        for (payload in listOf(detail, page)) {
            val row = payload.getJSONArray("episodes").getJSONObject(0)
            assertEquals(1, row.getInt("season"))
            assertEquals(1, row.getJSONObject("progress").getInt("season"))
        }
        assertEquals(1, detail.getJSONObject("next_up").getInt("season"))
        val play = WorkDetailAdapter.bindSpinePart(PlayContext.of("work:74", detail.getJSONObject("item"), 1, 1), detail)
        assertEquals(1 to 1, ProgressReports.wireUnit(play))
        assertEquals(110.0, play.resumeSecs(), 0.0)
    }

    @Test
    fun arrivalFollowsTheBoundWorkNotTheSpineIndexOrTmdbAlias() {
        val cache = EpisodeProgress()
        val rail = JSONObject(
            """{"id":"newly_ready_anime","items":[
               {"id":"al:70001","work_id":72,"ids":{"tmdb":7},"kind":"anime","up_next":{"season":1,"episode":2},
                "progress":{"season":1,"episode":2,"position_secs":315}},
               {"id":"work:71","work_id":71,"ids":{"tmdb":7},"kind":"anime","up_next":{"season":1,"episode":2},
                "progress":{"season":1,"episode":2,"position_secs":510}}]}""",
        )
        cache.rememberArrivals(listOf(rail), null, ProgressRemovalGate())
        val detail = WorkDetailAdapter.toSeriesDetailJson(
            JSONObject("""{"work_id":71,"spine":[{"work_id":71},{"work_id":72,"media_id":"al:70001"}]}"""),
        )
        val card = JSONObject("""{"id":"al:70001","work_id":72,"ids":{"tmdb":7},"kind":"anime"}""")
        val base = PlayContext.of("al:70001", card, 1, 2)
        assertEquals(0.0, cache.apply(base.copy(season = 2)).resumeSecs(), 0.0)
        val part = cache.apply(WorkDetailAdapter.bindSpinePart(base, detail))
        assertEquals(2, part.season)
        assertEquals(315.0, part.resumeSecs(), 0.0)
        assertEquals(1, part.resolveRequest("tv").getInt("season"))
        val first = WorkDetailAdapter.bindSpinePart(base, detail, seasonIsSpineIndex = true)
        assertEquals(510.0, cache.apply(first).resumeSecs(), 0.0)
        assertEquals(0.0, cache.apply(PlayContext.of("anime:7", null, 1, 2)).resumeSecs(), 0.0)
        val sequel = cache.apply(base)
        cache.forgetWork("work:71", 71L)
        val other = WorkDetailAdapter.bindSpinePart(sequel, detail, seasonIsSpineIndex = true)
        assertEquals(0.0, cache.apply(other).resumeSecs(), 0.0)
        assertEquals(315.0, cache.apply(base).resumeSecs(), 0.0)
        // A native arrival without work_id still binds after spine resolution and clears once work_id is known.
        val unlinked = EpisodeProgress()
        val pendingRail = JSONObject(
            """{"id":"newly_ready_anime","items":[
               {"id":"al:70001","ids":{"tmdb":7},"kind":"anime","up_next":{"season":1,"episode":2},
                "progress":{"season":1,"episode":2,"position_secs":315,"last_played":"2026-11-01T10:00:00Z"}}]}""",
        )
        unlinked.rememberArrivals(listOf(pendingRail), "2026-11-01T10:05:00Z", ProgressRemovalGate())
        val boundPart = unlinked.apply(WorkDetailAdapter.bindSpinePart(base, detail))
        assertEquals(315.0, boundPart.resumeSecs(), 0.0)
        val clearedRail = JSONObject(
            """{"id":"newly_ready_anime","items":[
               {"id":"al:70001","work_id":72,"ids":{"tmdb":7},"kind":"anime","up_next":{"season":1,"episode":2},
                "progress":null}]}""",
        )
        unlinked.rememberArrivals(listOf(clearedRail), "2026-11-01T11:00:00Z", ProgressRemovalGate())
        assertEquals(0.0, unlinked.apply(boundPart).resumeSecs(), 0.0)
        assertEquals(0.0, unlinked.apply(PlayContext.of("al:70001", null, 1, 2)).resumeSecs(), 0.0)
        cache.clear()
        assertEquals(0.0, cache.apply(base).resumeSecs(), 0.0)
    }

    @Test
    fun localStopSupersedesFutureArrivalBeforeReceiptAndStillAllowsALaterClear() {
        val cache = EpisodeProgress()
        val writes = ProgressRemovalGate()
        val arrival = JSONObject("""{"season":2,"episode":2,"position_secs":315,"last_played":"2026-11-02T14:00:00Z"}""")
        val item = JSONObject("""{"id":"series:7","kind":"series","up_next":{"season":2,"episode":2}}""")
            .put("progress", arrival)
        val rail = JSONObject().put("id", "newly_ready_tv").put("items", JSONArray().put(item))
        fun home(at: String) = cache.rememberArrivals(listOf(rail), at, writes)

        home("2026-11-01T14:00:00Z")
        val prepared = PlayContext.of("series:7", JSONObject(item.toString()), 2, 2)
        val stop = JSONObject("""{"season":2,"episode":2,"position_secs":355,"last_played":"2026-11-01T13:59:40Z"}""")
        cache.remember(prepared, stop, localWrite = true)
        assertEquals(355.0, cache.apply(prepared).resumeSecs(), 0.0)

        // A season response and the same Home can both carry the imported timestamp.
        cache.remember(7L, 2, 2, arrival)
        home("2026-11-01T14:00:00Z")
        assertEquals(355.0, cache.apply(prepared).resumeSecs(), 0.0)
        assertEquals("2026-11-01T13:59:40Z", stop.getString("last_played"))

        item.put("progress", JSONObject.NULL)
        home("2026-11-01T14:01:00Z")
        assertEquals(0.0, cache.apply(prepared).resumeSecs(), 0.0)
    }

    @Test
    fun arrivalClearRetiresFutureDatedBookmarkWhileAllowingTodayRewatch() {
        val cache = EpisodeProgress()
        val writes = ProgressRemovalGate()
        val item = JSONObject("""{"id":"series:7","kind":"series","up_next":{"season":2,"episode":2}}""")
        val rail = JSONObject().put("id", "newly_ready_tv").put("items", JSONArray().put(item))
        val latest = JSONObject("""{"kind":"series","progress":{"season":1,"episode":5,"position_secs":800}}""")
        val target = PlayContext.of("series:7", latest, 2, 2)
        val futureJson = """{"season":2,"episode":2,"position_secs":315,"last_played":"2026-11-02T12:00:00Z"}"""
        fun home(at: String) = cache.rememberArrivals(listOf(rail), at, writes)

        item.put("progress", JSONObject(futureJson))
        home("2026-11-01T14:00:00Z")
        val prepared = cache.apply(target)
        assertEquals(315.0, prepared.resumeSecs(), 0.0)

        // An in-flight write on S1E5 must not block clearing S2E2's future-dated bookmark.
        writes.onProgressStarted("show:7", latest.getJSONObject("progress"))
        item.put("progress", JSONObject.NULL)
        home("2026-11-01T14:00:03Z")
        assertEquals(0.0, cache.apply(target).resumeSecs(), 0.0)
        assertEquals(0.0, cache.apply(prepared).resumeSecs(), 0.0)
        assertEquals(800.0, cache.apply(PlayContext.of("series:7", latest, null, null)).resumeSecs(), 0.0)

        // Cached season data and an older Home snapshot must not resurrect the retired bookmark.
        cache.rememberAll(
            7L,
            JSONArray().put(JSONObject().put("season", 2).put("episode", 2).put("progress", JSONObject(futureJson))),
        )
        assertEquals(0.0, cache.apply(target).resumeSecs(), 0.0)
        assertEquals(0.0, cache.apply(prepared).resumeSecs(), 0.0)
        item.put("progress", JSONObject(futureJson))
        home("2026-11-01T14:00:00Z")
        assertEquals(0.0, cache.apply(target).resumeSecs(), 0.0)
        assertEquals(0.0, cache.apply(prepared).resumeSecs(), 0.0)

        // A genuinely new rewatch at today's clock is accepted and protected against stale reads and retired caches.
        val rewatch = JSONObject("""{"season":2,"episode":2,"position_secs":120,"last_played":"2026-11-01T14:05:00Z"}""")
        cache.remember(target, rewatch)
        assertEquals(120.0, cache.apply(target).resumeSecs(), 0.0)
        assertEquals(120.0, cache.apply(prepared).resumeSecs(), 0.0)
        cache.remember(7L, 2, 2, JSONObject(futureJson))
        home("2026-11-01T14:02:00Z")
        item.put("progress", JSONObject.NULL)
        home("2026-11-01T14:02:00Z")
        assertEquals(120.0, cache.apply(target).resumeSecs(), 0.0)
        assertEquals(120.0, cache.apply(prepared).resumeSecs(), 0.0)

        // Pending write on S2E2 still shields the rewatch from a newer Home clear until finished.
        writes.onProgressStarted("show:7", rewatch)
        home("2026-11-01T14:06:00Z")
        assertEquals(120.0, cache.apply(target).resumeSecs(), 0.0)
        writes.onProgressFinished("show:7", rewatch)

        // A newer Home carrying a today-clock rewatch supersedes the local echo while keeping the future receipt retired.
        item.put("progress", JSONObject("""{"season":2,"episode":2,"position_secs":180,"last_played":"2026-11-01T14:05:30Z"}"""))
        home("2026-11-01T14:06:30Z")
        assertEquals(180.0, cache.apply(target).resumeSecs(), 0.0)
        assertEquals(180.0, cache.apply(prepared).resumeSecs(), 0.0)
        cache.remember(7L, 2, 2, JSONObject(futureJson))
        assertEquals(180.0, cache.apply(target).resumeSecs(), 0.0)

        // Replacing a future-dated arrival directly with a lower-dated rewatch also retires the future receipt.
        val direct = EpisodeProgress()
        val directItem = JSONObject("""{"id":"series:7","kind":"series","up_next":{"season":2,"episode":2}}""")
        val directRail = JSONObject().put("id", "newly_ready_tv").put("items", JSONArray().put(directItem))
        directItem.put("progress", JSONObject(futureJson))
        direct.rememberArrivals(listOf(directRail), "2026-11-01T14:00:00Z", ProgressRemovalGate())
        val directPrepared = direct.apply(target)
        assertEquals(315.0, directPrepared.resumeSecs(), 0.0)
        directItem.put("progress", JSONObject("""{"season":2,"episode":2,"position_secs":90,"last_played":"2026-11-01T14:00:02Z"}"""))
        direct.rememberArrivals(listOf(directRail), "2026-11-01T14:00:05Z", ProgressRemovalGate())
        assertEquals(90.0, direct.apply(target).resumeSecs(), 0.0)
        assertEquals(90.0, direct.apply(directPrepared).resumeSecs(), 0.0)
        direct.remember(7L, 2, 2, JSONObject(futureJson))
        assertEquals(90.0, direct.apply(target).resumeSecs(), 0.0)
    }

    @Test
    fun newerHomeRestoresOlderBookmarkAfterClearUnlikeOlderStaleHome() {
        val cache = EpisodeProgress()
        val writes = ProgressRemovalGate()
        val item = JSONObject("""{"id":"series:7","kind":"series","up_next":{"season":2,"episode":2}}""")
        val rail = JSONObject().put("id", "newly_ready_tv").put("items", JSONArray().put(item))
        val target = PlayContext.of("series:7", JSONObject("""{"id":"series:7","kind":"series"}"""), 2, 2)
        val oldBookmark = """{"season":2,"episode":2,"position_secs":315,"last_played":"2026-11-01T10:00:00Z"}"""
        fun home(at: String) = cache.rememberArrivals(listOf(rail), at, writes)

        // Live Home G1 clears the episode.
        item.put("progress", JSONObject.NULL)
        home("2026-11-01T14:00:03Z")
        assertEquals(0.0, cache.apply(target).resumeSecs(), 0.0)

        // An older stale Home G0 carrying last_played L < G1 must stay ignored.
        item.put("progress", JSONObject(oldBookmark))
        home("2026-11-01T14:00:00Z")
        assertEquals(0.0, cache.apply(target).resumeSecs(), 0.0)

        // A newer Home G2 restoring the same bookmark with L < G1 (Undo or external import) must be honored.
        home("2026-11-01T14:00:06Z")
        val restored = cache.apply(target)
        assertEquals(315.0, restored.resumeSecs(), 0.0)

        // Older G0 snapshots and pre-clear cached season rows cannot clobber G2.
        item.put("progress", JSONObject.NULL)
        home("2026-11-01T14:00:00Z")
        cache.remember(7L, 2, 2, JSONObject("""{"season":2,"episode":2,"position_secs":450,"last_played":"2026-11-01T12:00:00Z"}"""))
        assertEquals(315.0, cache.apply(target).resumeSecs(), 0.0)
        assertEquals(315.0, cache.apply(restored).resumeSecs(), 0.0)

        // Same snapshot ordering across native work aliases before the alias link is recorded.
        val aliasCache = EpisodeProgress()
        val futureRail = JSONObject(
            """{"id":"newly_ready_anime","items":[
               {"id":"al:70001","ids":{"tmdb":7},"kind":"anime","up_next":{"season":1,"episode":2},
                "progress":{"season":1,"episode":2,"position_secs":315,"last_played":"2026-11-02T12:00:00Z"}}]}""",
        )
        val detail = WorkDetailAdapter.toSeriesDetailJson(
            JSONObject("""{"work_id":71,"spine":[{"work_id":71},{"work_id":72,"media_id":"al:70001"}]}"""),
        )
        val boundPart = WorkDetailAdapter.bindSpinePart(
            PlayContext.of("al:70001", JSONObject("""{"id":"al:70001","work_id":72,"ids":{"tmdb":7},"kind":"anime"}"""), 1, 2),
            detail,
        )
        aliasCache.rememberArrivals(listOf(futureRail), "2026-11-01T14:00:00Z", ProgressRemovalGate())
        val preparedAlias = aliasCache.apply(boundPart)
        assertEquals(315.0, preparedAlias.resumeSecs(), 0.0)

        val workClearRail = JSONObject(
            """{"id":"newly_ready_anime","items":[
               {"id":"work:72","work_id":72,"ids":{"tmdb":7},"kind":"anime","up_next":{"season":1,"episode":2},
                "progress":null}]}""",
        )
        aliasCache.rememberArrivals(listOf(workClearRail), "2026-11-01T14:00:03Z", ProgressRemovalGate())
        assertEquals(0.0, aliasCache.apply(boundPart).resumeSecs(), 0.0)
        assertEquals(0.0, aliasCache.apply(preparedAlias).resumeSecs(), 0.0)

        val aliasRewatch = JSONObject("""{"season":1,"episode":2,"position_secs":95,"last_played":"2026-11-01T14:05:00Z"}""")
        aliasCache.rememberWork("al:70001", 72L, 2, aliasRewatch)
        assertEquals(95.0, aliasCache.apply(boundPart).resumeSecs(), 0.0)
        assertEquals(95.0, aliasCache.apply(preparedAlias).resumeSecs(), 0.0)
        aliasCache.rememberWork(
            "work:72",
            72L,
            2,
            JSONObject("""{"season":1,"episode":2,"position_secs":315,"last_played":"2026-11-02T12:00:00Z"}"""),
        )
        assertEquals(95.0, aliasCache.apply(boundPart).resumeSecs(), 0.0)
    }

    @Test
    fun parsesPlaybackPlay() {
        assertEquals(EngineCommand.PlaybackPlay, parse("""{"cmd":"playback_play"}"""))
    }

    @Test
    fun parsesSubtitleSettingsAndSafeRect() {
        assertEquals(
            EngineCommand.SetSubtitleSettings(
                CaptionStyle.MINIMAL,
                CaptionSize.LARGE,
                StreamStyling.AS_AUTHORED,
                reducedMotion = true,
            ),
            parse("""{"cmd":"set_subtitle_settings","style":"off","size":"large","stream_styling":"as_authored","reduced_motion":true}"""),
        )
        assertEquals(
            EngineCommand.SetSubtitleSettings(
                CaptionStyle.MINIMAL,
                CaptionSize.DEFAULT,
                StreamStyling.VELVET,
                reducedMotion = false,
            ),
            parse("""{"cmd":"set_subtitle_settings","style":"unknown","size":"nope","stream_styling":"bad"}"""),
        )
        assertEquals(
            EngineCommand.CaptionSafeRect(
                CaptionSafeRect(0f, 196f, 1920f, 868f, osdVisible = true, hidden = true),
            ),
            parse("""{"cmd":"caption_safe_rect","left":0,"top":196,"right":1920,"bottom":868,"osd_visible":true,"hidden":true}"""),
        )
        assertEquals(
            EngineCommand.SetNavSound(NavSound.WARM_MARIMBA),
            parse("""{"cmd":"set_nav_sound","sound":"warm_marimba"}"""),
        )
        assertEquals(
            EngineCommand.SetNavSound(NavSound.OFF),
            parse("""{"cmd":"set_nav_sound","sound":"off"}"""),
        )
        assertEquals(
            EngineCommand.SetLibrarySort(LibrarySort.AZ),
            parse("""{"cmd":"set_library_sort","sort":"az"}"""),
        )
        assertEquals(
            EngineCommand.SetLibrarySort(LibrarySort.RECENT),
            parse("""{"cmd":"set_library_sort","sort":"recent"}"""),
        )
        assertNull(parse("""{"cmd":"set_library_sort","sort":"sideways"}"""))
        assertEquals(
            EngineCommand.SetSubtitleSettings(
                CaptionStyle.GLASS,
                CaptionSize.LARGE,
                StreamStyling.AS_AUTHORED,
                reducedMotion = true,
                defaultMode = SubtitleDefaultMode.FORCED_ONLY,
                language = SubtitleLanguagePref.JA,
                opacity = CaptionOpacity.SOLID,
                position = CaptionPosition.RAISED,
                speakerSfxStyling = false,
                color = CaptionColor.GOLD,
            ),
            parse("""{"cmd":"set_subtitle_settings","style":"glass","color":"gold","size":"large","stream_styling":"as_authored","reduced_motion":true,"default_mode":"forced_only","lang":"ja","opacity":"solid","position":"raised","speaker_sfx":false}"""),
        )
        assertEquals(
            EngineCommand.SetPlaybackSettings(
                audioOutput = AudioOutputSetting.HDMI_EARC,
                volumeLeveling = true,
                audioLang = AudioLanguagePref.ORIGINAL,
                seekStep = SeekStep.S30,
                instantTrailer = true,
                autoPlayNext = false,
                reducedMotion = true,
            ),
            parse("""{"cmd":"set_playback_settings","audio_output":"hdmi_earc","volume_leveling":true,"audio_lang":"original","seek_step_secs":30,"instant_trailer":true,"auto_play_next":false,"reduced_motion":true}"""),
        )
        assertEquals(
            EngineCommand.LoadPlaybackSeason("series:77001", 2),
            parse("""{"cmd":"load_playback_season","media_id":"series:77001","season":2}"""),
        )
        assertNull(parse("""{"cmd":"load_playback_season","media_id":"","season":2}"""))
        assertEquals(
            EngineCommand.PlayNextEpisode("series:77001", 1, 7, markCurrentWatched = true),
            parse("""{"cmd":"play_next_episode","media_id":"series:77001","season":1,"episode":7,"mark_current_watched":true}"""),
        )
        assertNull(parse("""{"cmd":"play_next_episode","media_id":"series:77001","season":1,"episode":0}"""))
        assertEquals(
            EngineCommand.PlayNextEpisode("series:77001", 1, 7, markCurrentWatched = true, binge = true, playbackId = "pb-1"),
            parse("""{"cmd":"play_next_episode","media_id":"series:77001","season":1,"episode":7,"mark_current_watched":true,"binge":true,"playback_id":"pb-1"}"""),
        )
        assertEquals(
            EngineCommand.PlaybackOverlayState(trayOpen = true, upNextVisible = false, postEpisodeActive = true),
            parse("""{"cmd":"playback_overlay_state","tray_open":true,"up_next_visible":false,"post_episode_active":true}"""),
        )
        assertEquals(EngineCommand.ReconnectBrain, parse("""{"cmd":"reconnect_brain"}"""))
        assertEquals(EngineCommand.RefreshHome, parse("""{"cmd":"refresh_home"}"""))
        assertEquals(EngineCommand.ClearCache, parse("""{"cmd":"clear_cache"}"""))
        assertEquals(EngineCommand.ResetSettings, parse("""{"cmd":"reset_settings"}"""))
        assertEquals(EngineCommand.FetchPairing, parse("""{"cmd":"fetch_pairing"}"""))
        assertEquals(EngineCommand.SelectSubtitle("off"), parse("""{"cmd":"select_subtitle","id":"off"}"""))
        assertEquals(EngineCommand.SelectSubtitle("0:2"), parse("""{"cmd":"select_subtitle","id":"0:2"}"""))
        assertNull(parse("""{"cmd":"select_subtitle"}"""))
        assertEquals(EngineCommand.SelectAudio("1:0"), parse("""{"cmd":"select_audio","id":"1:0"}"""))
        assertEquals(EngineCommand.FetchExternalSubtitles, parse("""{"cmd":"fetch_external_subtitles"}"""))
    }

    @Test
    fun playContextExtractsAndUpgradesOriginalLanguage() {
        val koreanMovie = JSONObject("""{"id":"movie:496243","kind":"movie","title":"Parasite","original_language":"ko"}""")
        val movieCtx = PlayContext.of("movie:496243", koreanMovie, null, null)
        assertEquals("ko", movieCtx.originalLanguage)
        assertEquals("ko", movieCtx.resolveRequest("tv-1", "ko", "en").getString("original_language"))

        // Anime falls back to Japanese even when an older cached item omitted original_language.
        val cachedAnime = JSONObject("""{"id":"anime:209867","kind":"anime","title":"Frieren"}""")
        val animeCtx = PlayContext.of("anime:209867", cachedAnime, 1, 1)
        assertEquals("ja", animeCtx.originalLanguage)

        // Hydrated language upgrades a bare context.
        val bare = PlayContext.of("movie:194", null, null, null)
        assertNull(bare.originalLanguage)
        assertEquals("fr", bare.withOriginalLanguage("fra").originalLanguage)
    }

    @Test
    fun parsesNextEpisodeRemoteAndAlignedWatchedThresholds() {
        val remote = RemoteCommand.parse(
            """{"type":"playback_control","target_device_id":"tv-1","action":"next_episode"}""",
            "tv-1",
        )
        assertEquals(RemoteCommand.Control(PlaybackAction.NEXT_EPISODE, null), remote)

        val np = DeviceStates.nowPlaying(
            "series:77001", "The Glass Coast", "S1 · E6", 10.0, 3000.0, false, "4K", "S1 · E7 · Lamp Room",
        )
        assertEquals("S1 · E7 · Lamp Room", np.getString("next_episode"))
        val movieNp = DeviceStates.nowPlaying("movie:9", "Constantine", null, 10.0, 7200.0, false, "4K")
        assertEquals(false, movieNp.has("next_episode"))

        val animeCtx = PlayContext("anime:10", "anime", "Frieren", 1, 4, null)
        val anime89 = ProgressReports.build(animeCtx, 89.0, 100.0)!!
        assertEquals(true, anime89.getBoolean("watched"))
        val tvCtx = PlayContext("series:10", "series", "Show", 1, 4, null)
        val tv89 = ProgressReports.build(tvCtx, 89.0, 100.0)!!
        assertEquals(false, tv89.getBoolean("watched"))
        val forced = ProgressReports.build(tvCtx, 2.0, 100.0, ended = false, forceWatched = true)!!
        assertEquals(true, forced.getBoolean("watched"))
    }

    @Test
    fun parsesResumePromptCommandsAndPayloads() {
        assertEquals(
            EngineCommand.PlayMedia("movie:1", null, null, startFromBeginning = false, resumeConfirmed = true, streamId = "st-9"),
            parse("""{"cmd":"play_media","media_id":"movie:1","resume_confirmed":true,"stream_id":"st-9"}"""),
        )
        assertEquals(
            EngineCommand.PreparePlay("series:77", 1, 6),
            parse("""{"cmd":"prepare_play","media_id":"series:77","season":1,"episode":6}"""),
        )
        assertEquals(
            EngineCommand.CancelPreparePlay,
            parse("""{"cmd":"cancel_prepare_play"}"""),
        )
        assertEquals(
            EngineCommand.PrefetchFocus("series:77", "series", 77L, 1, 6),
            parse("""{"cmd":"prefetch_focus","media_id":"series:77","kind":"series","tmdb_id":77,"season":1,"episode":6}"""),
        )
        assertEquals(
            EngineCommand.PrefetchFocus("movie:42", "movie", 42L, null, null),
            parse("""{"cmd":"prefetch_focus","media_id":"movie:42","kind":"movie","tmdb_id":42}"""),
        )
        assertNull(parse("""{"cmd":"prefetch_focus","kind":"movie"}"""))
        assertEquals(
            EngineCommand.PlayStream("http://x/v.mkv", "Film", "4K", "st-1", 42L, startFromBeginning = true, resumeConfirmed = false),
            parse("""{"cmd":"play_stream","url":"http://x/v.mkv","title":"Film","badge":"4K","stream_id":"st-1","resolve_id":42,"start_from_beginning":true}"""),
        )
        assertEquals(
            EngineCommand.PlayNextEpisode("series:77", 1, 6, markCurrentWatched = false, startFromBeginning = false, resumeConfirmed = true),
            parse("""{"cmd":"play_next_episode","media_id":"series:77","season":1,"episode":6,"mark_current_watched":false,"start_from_beginning":false,"resume_confirmed":true}"""),
        )
        assertEquals(
            EngineCommand.PlaybackOverlayState(trayOpen = false, upNextVisible = false, postEpisodeActive = false, resumePromptOpen = true),
            parse("""{"cmd":"playback_overlay_state","tray_open":false,"up_next_visible":false,"post_episode_active":false,"resume_prompt_open":true}"""),
        )

        val item = JSONObject(
            """{"id":"movie:1","kind":"movie","title":"Constantine","runtime_mins":121,"progress":{"position_secs":1846.0,"duration_secs":7260.0,"percent":25.4,"watched":false}}""",
        )
        val ctx = PlayContext.of("movie:1", item, null, null)
        val prompt = JSONObject(EnginePayloads.resumePrompt(ctx, streamId = "st-remote"))
        assertEquals("movie:1", prompt.getString("media_id"))
        assertEquals("Constantine", prompt.getString("title"))
        assertEquals("st-remote", prompt.getString("stream_id"))
        assertEquals(1846.0, prompt.getDouble("position_secs"), 0.001)
        assertEquals(7260.0, prompt.getDouble("duration_secs"), 0.001)

        val epCtx = PlayContext("series:77", "series", "The Glass Coast", 1, 6, null)
        val epPrompt = JSONObject(EnginePayloads.resumePrompt(epCtx))
        assertEquals("S1 · E6", epPrompt.getString("subtitle"))

        val stamped = JSONObject(
            StreamPayloads.prepareForEngine(
                """{"candidates":[]}""",
                StreamPayloads.EngineMeta(
                    mediaId = "movie:1",
                    title = "Constantine",
                    season = null,
                    episode = null,
                    requestId = 3,
                    resolveId = 9L,
                    unsolicited = false,
                    resumeSecs = 1846.0,
                    durationSecs = 7260.0,
                    percent = 25.4,
                ),
            ),
        )
        assertEquals(1846.0, stamped.getDouble("resume_secs"), 0.001)
        assertEquals(7260.0, stamped.getDouble("duration_secs"), 0.001)
        assertEquals(25.4, stamped.getDouble("percent"), 0.001)
    }

    @Test
    fun parsesHistoryCommandsAndBroadcastEvents() {
        assertEquals(
            EngineCommand.RemoveHistory("movie:550"),
            parse("""{"cmd":"remove_history","media_id":"movie:550"}"""),
        )
        assertNull(parse("""{"cmd":"remove_history"}"""))
        assertNull(parse("""{"cmd":"remove_history","media_id":""}"""))

        assertEquals(
            EngineCommand.RestoreHistory("rem-42", "series:105248"),
            parse("""{"cmd":"restore_history","removal_id":"rem-42","media_id":"series:105248"}"""),
        )
        assertNull(parse("""{"cmd":"restore_history","removal_id":"rem-42"}"""))
        assertNull(parse("""{"cmd":"restore_history","media_id":"series:105248"}"""))
        assertNull(parse("""{"cmd":"restore_history","removal_id":"","media_id":"series:105248"}"""))

        // Broadcast WS event has no target_device_id and still parses for any TV device.
        assertEquals(
            RemoteCommand.HistoryRemoved("series:105248"),
            RemoteCommand.parse("""{"type":"history_removed","media_id":"series:105248"}""", "tv-1"),
        )
        assertNull(RemoteCommand.parse("""{"type":"history_removed"}""", "tv-1"))

        val removeOk = JSONObject(EnginePayloads.historyRemoveSuccess("anime:7", "rem-1", 23))
        assertEquals("remove", removeOk.getString("action"))
        assertEquals(true, removeOk.getBoolean("ok"))
        assertEquals("anime:7", removeOk.getString("media_id"))
        assertEquals("rem-1", removeOk.getString("removal_id"))
        assertEquals(23, removeOk.getInt("removed_rows"))

        val removeFail = JSONObject(EnginePayloads.historyRemoveFailure("anime:7"))
        assertEquals("remove", removeFail.getString("action"))
        assertEquals(false, removeFail.getBoolean("ok"))
        assertEquals("anime:7", removeFail.getString("media_id"))

        val restoreOk = JSONObject(
            EnginePayloads.historyRestoreSuccess(
                "anime:7",
                "rem-1",
                23,
                JSONObject("""{"season":1,"episode":4,"position_secs":321}"""),
            ),
        )
        assertEquals("restore", restoreOk.getString("action"))
        assertEquals(true, restoreOk.getBoolean("ok"))
        assertEquals(23, restoreOk.getInt("restored_rows"))
        assertEquals(4, restoreOk.getJSONObject("latest_progress").getInt("episode"))

        val restoreNull = JSONObject(EnginePayloads.historyRestoreSuccess("movie:5", "rem-2", 0, null))
        assertTrue(restoreNull.isNull("latest_progress"))

        val restoreFail = JSONObject(EnginePayloads.historyRestoreFailure("anime:7", "rem-1"))
        assertEquals("restore", restoreFail.getString("action"))
        assertEquals(false, restoreFail.getBoolean("ok"))
        assertEquals("rem-1", restoreFail.getString("removal_id"))

        val extRemove = JSONObject(EnginePayloads.historyExternalRemove("series:7"))
        assertEquals("external_remove", extRemove.getString("action"))
        assertEquals(true, extRemove.getBoolean("ok"))
        assertEquals("series:7", extRemove.getString("media_id"))
    }

    @Test
    fun episodeProgressForgetClearsOnlyTargetShow() {
        val progress = EpisodeProgress()
        progress.remember(5L, 1, 2, JSONObject("""{"season":1,"episode":2,"position_secs":200,"watched":false,"last_played":"2026-11-01T10:00:00Z"}"""))
        progress.remember(5L, 2, 1, JSONObject("""{"season":2,"episode":1,"position_secs":400,"watched":false,"last_played":"2026-11-01T11:00:00Z"}"""))
        progress.remember(9L, 1, 1, JSONObject("""{"season":1,"episode":1,"position_secs":500,"watched":false,"last_played":"2026-11-01T12:00:00Z"}"""))

        progress.forget(null)
        assertEquals(200.0, progress.apply(PlayContext.of("series:5", null, 1, 2)).resumeSecs(), 0.0)

        progress.forget(5L)
        assertEquals(0.0, progress.apply(PlayContext.of("series:5", null, 1, 2)).resumeSecs(), 0.0)
        assertEquals(0.0, progress.apply(PlayContext.of("anime:5", null, 2, 1)).resumeSecs(), 0.0)
        assertEquals(500.0, progress.apply(PlayContext.of("series:9", null, 1, 1)).resumeSecs(), 0.0)
    }

    @Test
    fun localHistoryCleanerPurgesAcrossAliasesAndPreventsResurrection() {
        val mediaIndex = HashMap<String, JSONObject>()
        val browsedItems = LinkedHashMap<String, JSONObject>()
        val prog = """{"season":2,"episode":4,"position_secs":640,"watched":false,"last_played":"2026-11-01T10:00:00Z"}"""
        val seriesItem = JSONObject("""{"id":"series:7","kind":"series","title":"The Show","ids":{"tmdb":7},"progress":$prog}""")
        val animeAlias = JSONObject("""{"id":"anime:7","kind":"anime","title":"The Show","ids":{"tmdb":7},"progress":$prog}""")
        val otherShow = JSONObject("""{"id":"series:8","kind":"series","title":"Other","ids":{"tmdb":8},"progress":$prog}""")
        val searchItem = JSONObject("""{"id":"series:7","kind":"series","title":"The Show","ids":{"tmdb":7},"progress":$prog}""")
        val searchArray = JSONArray().put(searchItem)

        mediaIndex["series:7"] = seriesItem
        mediaIndex["anime:7"] = animeAlias
        mediaIndex["series:8"] = otherShow
        browsedItems["series:7"] = JSONObject(seriesItem.toString())
        browsedItems["anime:7"] = JSONObject(animeAlias.toString())
        browsedItems["series:8"] = JSONObject(otherShow.toString())

        val ep = EpisodeProgress()
        ep.remember(7L, 2, 4, JSONObject(prog))
        ep.remember(8L, 2, 4, JSONObject(prog))
        val cache = ResponseCache({ 0L })
        cache.put(ResponseCache.seriesKey(7L), "{}", setOf(ResponseCache.showTag(7L)), cache.revision)
        cache.put(ResponseCache.seriesKey(8L), "{}", setOf(ResponseCache.showTag(8L)), cache.revision)

        val cleared = LocalHistoryCleaner.clearLocalProgress("anime:7", mediaIndex, browsedItems, searchArray, ep, cache)
        assertEquals("show:7", cleared.titleTag)
        assertEquals("show:7", cleared.canonicalKey)

        assertTrue(mediaIndex["series:7"]!!.isNull("progress"))
        assertTrue(mediaIndex["anime:7"]!!.isNull("progress"))
        assertTrue(browsedItems["series:7"]!!.isNull("progress"))
        assertTrue(browsedItems["anime:7"]!!.isNull("progress"))
        assertTrue(searchArray.getJSONObject(0).isNull("progress"))
        assertEquals(0.0, ep.apply(PlayContext.of("series:7", null, 2, 4)).resumeSecs(), 0.0)
        assertNull(cache.get(ResponseCache.seriesKey(7L)))

        // Other show is completely untouched.
        assertFalse(mediaIndex["series:8"]!!.isNull("progress"))
        assertFalse(browsedItems["series:8"]!!.isNull("progress"))
        assertEquals(640.0, ep.apply(PlayContext.of("series:8", null, 2, 4)).resumeSecs(), 0.0)
        assertEquals("{}", cache.get(ResponseCache.seriesKey(8L)))

        // Restore re-attaches latest_progress across aliases and episodeProgress.
        val restoredProg = JSONObject(prog)
        LocalHistoryCleaner.restoreLocalProgress("series:7", restoredProg, mediaIndex, browsedItems, searchArray, ep, cache)
        assertEquals(640.0, PlayContext.of("anime:7", mediaIndex["anime:7"], null, null).resumeSecs(), 0.0)
        assertEquals(640.0, ep.apply(PlayContext.of("anime:7", null, 2, 4)).resumeSecs(), 0.0)

        // Movie watched flag clears and restores alongside progress.
        val movieCard = JSONObject("""{"id":"movie:42","kind":"movie","watched":true,"progress":{"percent":100.0,"watched":true}}""")
        val movieMedia = mutableMapOf("movie:42" to movieCard)
        val movieBrowsed = mutableMapOf("movie:42" to JSONObject(movieCard.toString()))
        LocalHistoryCleaner.clearLocalProgress("movie:42", movieMedia, movieBrowsed, null, ep, cache)
        assertFalse(movieMedia["movie:42"]!!.getBoolean("watched"))
        assertFalse(movieBrowsed["movie:42"]!!.getBoolean("watched"))
        LocalHistoryCleaner.restoreLocalProgress("movie:42", JSONObject("""{"percent":100.0,"watched":true}"""), movieMedia, movieBrowsed, null, ep, cache)
        assertTrue(movieMedia["movie:42"]!!.getBoolean("watched"))
        assertTrue(movieBrowsed["movie:42"]!!.getBoolean("watched"))
    }

    @Test
    fun nativeHistoryEditsKeepOtherPartsOfTheSameShowIntact() {
        fun card(id: String, work: Long, position: Int) = JSONObject(
            """{"id":"$id","kind":"anime","work_id":$work,"ids":{"tmdb":7},
                "progress":{"season":1,"episode":2,"position_secs":$position,"duration_secs":1200}}""",
        )
        val first = card("al:12", 77, 315)
        val same = card("work:77", 77, 315)
        val sibling = card("al:13", 78, 500)
        val legacy = card("anime:7", 77, 240)
        val media = mutableMapOf("al:12" to first, "al:13" to sibling, "anime:7" to legacy)
        val browsed = mutableMapOf("work:77" to same)
        val search = JSONArray().put(JSONObject(sibling.toString()))
        val progress = EpisodeProgress()
        val cache = ResponseCache({ 0L })
        val restored = first.getJSONObject("progress")

        val target = LocalHistoryCleaner.clearLocalProgress("al:12", media, browsed, search, progress, cache)
        assertTrue(LocalHistoryCleaner.matchesSavedItem(null, legacy, target))
        assertFalse(LocalHistoryCleaner.matchesSavedItem(null, sibling, target))
        assertTrue(first.isNull("progress"))
        assertTrue(same.isNull("progress"))
        assertEquals(500, sibling.getJSONObject("progress").getInt("position_secs"))
        assertEquals(240, legacy.getJSONObject("progress").getInt("position_secs"))
        LocalHistoryCleaner.restoreLocalProgress("work:77", restored, media, browsed, search, progress, cache)
        assertEquals(315, first.getJSONObject("progress").getInt("position_secs"))
        assertEquals(500, sibling.getJSONObject("progress").getInt("position_secs"))
        assertEquals(500, search.getJSONObject(0).getJSONObject("progress").getInt("position_secs"))
        assertEquals(240, legacy.getJSONObject("progress").getInt("position_secs"))

        LocalHistoryCleaner.clearLocalProgress("tv:7", media, browsed, search, progress, cache)
        assertTrue(legacy.isNull("progress"))
        assertEquals(315, first.getJSONObject("progress").getInt("position_secs"))
        assertEquals(500, sibling.getJSONObject("progress").getInt("position_secs"))
    }

    @Test
    fun progressRemovalGateSerializesRemovalsBehindInFlightProgressByCanonicalKey() {
        val gate = ProgressRemovalGate()
        val events = mutableListOf<String>()

        assertEquals("show:7", MediaIds.canonicalTitleKey("series:7"))
        assertEquals("show:7", MediaIds.canonicalTitleKey("anime:7"))
        assertEquals("show:7", MediaIds.canonicalTitleKey("tv:7"))
        assertEquals("movie:7", MediaIds.canonicalTitleKey("movie:7"))

        gate.onProgressStarted("show:7")
        gate.onProgressStarted("show:7")
        gate.runAfterProgress("show:7") { events += "remove:show:7" }
        gate.runAfterProgress("movie:7") { events += "remove:movie:7" }
        assertEquals(listOf("remove:movie:7"), events)
        assertTrue(gate.hasPendingRemoval("show:7"))

        gate.onProgressFinished("show:7")
        assertEquals(listOf("remove:movie:7"), events)
        gate.onProgressFinished("show:7")
        assertEquals(listOf("remove:movie:7", "remove:show:7"), events)
        assertFalse(gate.hasInFlight("show:7"))
        assertFalse(gate.hasPendingRemoval("show:7"))
    }
}
