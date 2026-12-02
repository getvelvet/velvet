package dev.bread.velvet

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.time.Instant

class ProtocolTest {
    @Test
    fun parsesEveryRequiredEngineCommand() {
        fun parse(json: String) = EngineCommand.parse(json)
        assertEquals(EngineCommand.PlayMedia("movie:1", null, null), parse("""{"cmd":"play_media","media_id":"movie:1"}"""))
        assertEquals(EngineCommand.FetchStreams("series:2", 3, 4), parse("""{"cmd":"fetch_streams","media_id":"series:2","season":3,"episode":4}"""))
        assertEquals(EngineCommand.FetchStreams("series:2", 3, 4, 9), parse("""{"cmd":"fetch_streams","media_id":"series:2","season":3,"episode":4,"request_id":9}"""))
        assertEquals(
            EngineCommand.PlayStream("http://x/v.mkv", "T", "B", null),
            parse("""{"cmd":"play_stream","url":"http://x/v.mkv","title":"T","badge":"B"}"""),
        )
        assertEquals(
            EngineCommand.PlayStream("http://x/v.mkv", "T", "B", "s1", 42L),
            parse("""{"cmd":"play_stream","url":"http://x/v.mkv","title":"T","badge":"B","stream_id":"s1","resolve_id":42}"""),
        )
        assertEquals(EngineCommand.PlayTrailer("http://x/t.mp4", null, null), parse("""{"cmd":"play_trailer","url":"http://x/t.mp4"}"""))
        assertEquals(EngineCommand.StopTrailer, parse("""{"cmd":"stop_trailer"}"""))
        assertEquals(EngineCommand.PlaybackToggle, parse("""{"cmd":"playback_toggle"}"""))
        assertEquals(EngineCommand.Seek(90.5, false), parse("""{"cmd":"seek","secs":90.5}"""))
        assertEquals(EngineCommand.CycleAudio, parse("""{"cmd":"cycle_audio"}"""))
        assertEquals(EngineCommand.CycleSubtitle, parse("""{"cmd":"cycle_subtitle"}"""))
        assertEquals(EngineCommand.Search("dune"), parse("""{"cmd":"search","query":"dune"}"""))
    }

    @Test
    fun negativeSeekIsASkipAndBadCommandsAreIgnored() {
        assertEquals(EngineCommand.Seek(-15.0, true), EngineCommand.parse("""{"cmd":"seek","secs":-15}"""))
        assertEquals(EngineCommand.Search(""), EngineCommand.parse("""{"cmd":"search","query":""}"""))
        assertNull(EngineCommand.parse("""{"cmd":"search"}"""))
        assertNull(EngineCommand.parse("not json"))
        assertNull(EngineCommand.parse("""{"cmd":"play_media","media_id":null}"""))
        assertNull(EngineCommand.parse("""{"cmd":"seek"}"""))
        assertNull(EngineCommand.parse("""{"cmd":"format_disk"}"""))
    }

    @Test
    fun remoteCommandsOnlyApplyToTheTargetedTv() {
        val dpad = """{"type":"dpad","target_device_id":"tv-1","action":"long_select"}"""
        assertEquals(RemoteCommand.Dpad(DpadAction.LONG_SELECT), RemoteCommand.parse(dpad, "tv-1"))
        assertEquals(
            RemoteCommand.Dpad(DpadAction.RIGHT, repeat = true),
            RemoteCommand.parse("""{"type":"dpad","target_device_id":"tv-1","action":"right","repeat":true}""", "tv-1"),
        )
        assertNull(RemoteCommand.parse(dpad, "tv-2"))
        assertEquals(
            RemoteCommand.Control(PlaybackAction.SEEK, 120.0),
            RemoteCommand.parse("""{"type":"playback_control","target_device_id":"tv-1","action":"seek","seek_secs":120}""", "tv-1"),
        )
        assertEquals(
            RemoteCommand.PlayMedia("movie:9", null, null, null),
            RemoteCommand.parse(
                """{"type":"play_media","target_device_id":"tv-1","media_id":"movie:9","season":null,"episode":null,"stream_id":null}""",
                "tv-1",
            ),
        )
        assertNull(RemoteCommand.parse("""{"type":"device_list","devices":[]}""", "tv-1"))
    }

    @Test
    fun dpadCodesMatchTheJniContract() {
        assertEquals((0..11).toList(), DpadAction.entries.map { it.code })
        assertEquals(
            listOf(
                "up", "down", "left", "right", "select", "long_select", "back", "home", "play_pause", "trailer",
                "media_next", "media_prev",
            ),
            DpadAction.entries.map { it.wire },
        )
    }

    @Test
    fun candidatesWithoutAUrlSurviveTheRoundTripThroughTheEngine() {
        val raw = """{"elapsed_ms":1,"auto_play":{"id":"a","direct_url":null},
            "candidates":[{"id":"a","direct_url":null},{"id":"b","direct_url":"http://cdn/b.mkv"}]}"""
        val forEngine = JSONObject(StreamPayloads.prepareForEngine(raw))
        val echoed = forEngine.getJSONArray("candidates").getJSONObject(0).getString("direct_url")
        val original = JSONObject(raw)
        val found = StreamPayloads.findCandidate(original, echoed, null)!!
        assertEquals("a", found.getString("id"))
        assertTrue("the brain's copy keeps no placeholder", found.isNull("direct_url"))
        assertEquals("b", StreamPayloads.findCandidate(original, "http://cdn/b.mkv", null)!!.getString("id"))
        assertNull(StreamPayloads.findCandidate(original, "http://cdn/other.mkv", null))

        val meta = StreamPayloads.EngineMeta(
            mediaId = "movie:55",
            title = "Whale Fall",
            season = null,
            episode = null,
            requestId = null,
            resolveId = 19L,
            unsolicited = true,
        )
        val stamped = JSONObject(StreamPayloads.prepareForEngine(original, meta))
        assertEquals("movie:55", stamped.getString("media_id"))
        assertEquals("Whale Fall", stamped.getString("title"))
        assertEquals(19L, stamped.getLong("resolve_id"))
        assertEquals(true, stamped.getBoolean("unsolicited"))
        assertTrue(stamped.isNull("request_id"))
        assertTrue("prepareForEngine must not mutate the source response", original.isNull("resolve_id"))

        val empty = JSONObject(EnginePayloads.noStreams("anime:95479", "Jujutsu Kaisen · S1 E59", 1, 59, requestId = 3))
        assertEquals("anime:95479", empty.getString("media_id"))
        assertEquals("Jujutsu Kaisen · S1 E59", empty.getString("title"))
        assertEquals(1, empty.getInt("season"))
        assertEquals(59, empty.getInt("episode"))
        assertEquals(3, empty.getInt("request_id"))
        assertEquals(false, empty.getBoolean("unsolicited"))
        assertEquals(true, JSONObject(EnginePayloads.CLOSE_PICKER).getBoolean("close"))
    }

    @Test
    fun playableUrlNeverAcceptsNonHttpSchemes() {
        assertEquals("https://cdn/x", StreamPayloads.playableUrl(JSONObject("""{"url":null,"direct_url":"https://cdn/x"}""")))
        assertNull(StreamPayloads.playableUrl(JSONObject("""{"url":"file:///data/data/x"}""")))
    }

    @Test
    fun badgeShowsOpticalCompatibilityOnlyOnOpticalOutput() {
        val candidate = JSONObject(
            """{"optical_badge":"optical_native","parsed":{"resolution":2160,"hdr":"DV","codec":"HEVC","audio":"AC3","channels":"5.1"}}""",
        )
        assertEquals("4K · DV · HEVC · AC3 5.1 · Optical native", StreamPayloads.badge(candidate, AudioOutput.OPTICAL_SPDIF))
        assertEquals("4K · DV · HEVC · AC3 5.1", StreamPayloads.badge(candidate, AudioOutput.HDMI_EARC))
    }

    @Test
    fun seriesResumeOnTheSavedEpisodeOnly() {
        val item = JSONObject(
            """{"id":"series:5","kind":"series","title":"S","ids":{"tmdb":5},"year":2020,
               "progress":{"season":2,"episode":7,"position_secs":600,"watched":false}}""",
        )
        val resumed = PlayContext.of("series:5", item, null, null)
        assertEquals(2 to 7, resumed.season to resumed.episode)
        assertEquals(600.0, resumed.resumeSecs(), 0.0)
        assertEquals(0.0, PlayContext.of("series:5", item, 2, 8).resumeSecs(), 0.0)

        val request = resumed.resolveRequest("tv-1")
        assertEquals(
            setOf("media_id", "ids", "kind", "title", "year", "season", "episode", "device_id"),
            request.keys().asSequence().toSet(),
        )
    }

    @Test
    fun unknownMediaStillResolvesFromItsId() {
        val request = PlayContext.of("movie:474350", null, null, null).resolveRequest("tv-1")
        assertEquals("movie", request.getString("kind"))
        assertEquals(474350, request.getJSONObject("ids").getInt("tmdb"))
        assertTrue(request.isNull("season"))
    }

    @Test
    fun progressFormatsTimestampsAndSkipsAccidentalStarts() {
        val context = PlayContext.of("movie:1", null, null, null)
        val now = Instant.parse("2026-11-28T10:00:00.123456Z")
        assertNull(ProgressReports.build(context, 2.0, 6000.0, now = now))
        assertNull(ProgressReports.build(context, 100.0, 0.0, now = now))
        val half = ProgressReports.build(context, 3000.0, 6000.0, now = now)!!
        assertEquals(50.0, half.getDouble("percent"), 0.001)
        assertEquals(false, half.getBoolean("watched"))
        assertEquals("2026-11-28T10:00:00.123Z", half.getString("last_played"))
        assertEquals(100.0, ProgressReports.build(context, 0.0, 6000.0, ended = true, now = now)!!.getDouble("percent"), 0.001)
    }

    @Test
    fun searchRailLeadsOnlyWhenNewAndReplacesAnyPreviousSearch() {
        val home = """{"brain_name":"b","generated_at":"x","rails":[{"id":"search"},{"id":"cw"}]}"""
        fun rails(lead: Boolean) =
            JSONObject(SearchRail.compose(home, "dune", JSONArray("""[{"id":"movie:1"}]"""), lead))
                .getJSONArray("rails").objects()
        assertEquals(listOf("search", "cw"), rails(lead = true).map { it.getString("id") })
        assertEquals(listOf("cw", "search"), rails(lead = false).map { it.getString("id") })
        assertEquals("poster", rails(lead = true).first().getString("card_style"))
    }

    @Test
    fun sharedVelvetProtoContractGoldensParseCleanly() {
        fun contract(name: String): String {
            val file = java.io.File("../../../testdata/contract/$name")
            assertTrue("Missing contract fixture ${file.absolutePath}", file.isFile)
            return file.readText()
        }

        val home = JSONObject(contract("home.json"))
        assertEquals("Contract Brain", home.getString("brain_name"))
        assertTrue(ArtworkPlan.forHome(home).isNotEmpty())

        val feed = JSONObject(contract("feed.json"))
        assertEquals("popular_movies", feed.getString("feed"))
        assertTrue(ArtworkPlan.forFeedPage(feed).isNotEmpty())

        val series = JSONObject(contract("series.json"))
        assertTrue(ArtworkPlan.forSeries(series).isNotEmpty())

        val streamsRaw = contract("streams.json")
        val streams = JSONObject(streamsRaw)
        val prepared = JSONObject(StreamPayloads.prepareForEngine(streamsRaw))
        val echoed = prepared.getJSONArray("candidates").getJSONObject(0).getString("direct_url")
        assertEquals("c-0", StreamPayloads.findCandidate(streams, echoed, null)!!.getString("id"))

        val events = JSONArray(contract("remote_events.json"))
        assertEquals(
            RemoteCommand.Dpad(DpadAction.LONG_SELECT),
            RemoteCommand.parse(events.getJSONObject(0).toString(), "tv-1"),
        )
        assertEquals(
            RemoteCommand.PlayMedia("movie:693134", null, null, null),
            RemoteCommand.parse(events.getJSONObject(1).toString(), "tv-1"),
        )
        assertEquals(
            RemoteCommand.Control(PlaybackAction.SEEK, 120.5),
            RemoteCommand.parse(events.getJSONObject(2).toString(), "tv-1"),
        )
    }

    @Test
    fun subtitleSearchRequestIncludesFilenameWhenAvailableAndOmitsWhenAbsent() {
        val item = JSONObject(
            """{"id":"movie:55","kind":"movie","title":"Constantine","ids":{"tmdb":55,"imdb":"tt0360486"}}""",
        )
        val ctx = PlayContext.of("movie:55", item, null, null)

        val candidateWithFilename = JSONObject(
            """{"id":"c1","filename":"Constantine.2005.2160p.BluRay.mkv","raw_title":"Fallback.Title.mkv"}""",
        )
        assertEquals(
            "Constantine.2005.2160p.BluRay.mkv",
            StreamPayloads.releaseFilename(candidateWithFilename),
        )
        assertEquals(
            "Constantine.2005.2160p.Remux.mkv",
            StreamPayloads.releaseFilename(
                candidateWithFilename,
                JSONObject("""{"filename":"Constantine.2005.2160p.Remux.mkv"}"""),
            ),
        )
        assertEquals(
            "Constantine.2005.1080p.WEB-DL.mkv",
            StreamPayloads.releaseFilename(
                JSONObject("""{"id":"c2","raw_title":"Constantine.2005.1080p.WEB-DL.mkv\n💾 12 GB"}"""),
            ),
        )
        assertNull(StreamPayloads.releaseFilename(JSONObject("""{"id":"c3","filename":"   ","raw_title":""}""")))
        assertNull(StreamPayloads.releaseFilename(null))

        val withFilename = ctx.subtitleSearchRequest(listOf("en"), "  Constantine.2005.2160p.BluRay.mkv  ")
        assertEquals("movie", withFilename.getString("kind"))
        assertEquals("tt0360486", withFilename.getString("imdb_id"))
        assertEquals(55L, withFilename.getLong("tmdb_id"))
        assertEquals("Constantine.2005.2160p.BluRay.mkv", withFilename.getString("filename"))

        val withoutFilename = ctx.subtitleSearchRequest(listOf("en"), null)
        assertTrue(!withoutFilename.has("filename"))

        val blankFilename = ctx.subtitleSearchRequest(listOf("en"), "   ")
        assertTrue(!blankFilename.has("filename"))
    }

    @Test
    fun selectAutoPlayFallbacksDeduplicatesByContentHashAndDirectUrl() {
        val primary = JSONObject(
            """{"id":"torz:aaaa","info_hash":"aaaa","debrid_provider":"premiumize"}""",
        )
        val candidates = listOf(
            primary,
            // Stereoscopic prints remain selectable manually, but do not consume a fallback slot.
            JSONObject("""{"id":"stereo","score":-2147483648}"""),
            // Same torrent hash + debrid provider from another scraper (with file_idx): must be skipped.
            JSONObject("""{"id":"torrentio:aaaa:0","info_hash":"AAAA","file_idx":0,"debrid_provider":"premiumize"}"""),
            // Unique torrent hash #2.
            JSONObject("""{"id":"torz:bbbb","info_hash":"bbbb","debrid_provider":"premiumize"}"""),
            // Duplicate of #2 from torrentio: must be skipped.
            JSONObject("""{"id":"torrentio:bbbb:0","info_hash":"bbbb","file_idx":0,"debrid_provider":"premiumize"}"""),
            // Same hash as primary on a DIFFERENT debrid provider: valid CDN failover, keep.
            JSONObject("""{"id":"torz:aaaa:rd","info_hash":"aaaa","debrid_provider":"realdebrid"}"""),
            // Direct URL candidate + duplicate direct URL under a different id.
            JSONObject("""{"id":"direct-1","direct_url":"https://cdn.example/video.mkv"}"""),
            JSONObject("""{"id":"direct-2","direct_url":"https://cdn.example/video.mkv"}"""),
            // Extra unique candidate beyond maxFallbacks=3.
            JSONObject("""{"id":"torz:cccc","info_hash":"cccc","debrid_provider":"premiumize"}"""),
        )

        val picked = StreamPayloads.selectAutoPlayFallbacks(primary, candidates, maxFallbacks = 3)
        assertEquals(
            listOf("torz:bbbb", "torz:aaaa:rd", "direct-1"),
            picked.map { it.getString("id") },
        )

        // Distinct explicit file_idx entries in a multi-file torrent must NOT be dropped as duplicates.
        val packPrimary = JSONObject(
            """{"id":"torrentio:pack:1","info_hash":"packhash","file_idx":1,"debrid_provider":"realdebrid"}""",
        )
        val packCandidates = listOf(
            packPrimary,
            JSONObject("""{"id":"comet:pack:1","info_hash":"PACKHASH","file_idx":1,"debrid_provider":"realdebrid"}"""),
            JSONObject("""{"id":"torrentio:pack:2","info_hash":"packhash","file_idx":2,"debrid_provider":"realdebrid"}"""),
        )
        val packPicked = StreamPayloads.selectAutoPlayFallbacks(packPrimary, packCandidates, maxFallbacks = 3)
        assertEquals(listOf("torrentio:pack:2"), packPicked.map { it.getString("id") })
    }

    @Test
    fun matchFrameRateReadsExplicitValuesAndPreservesLegacySettingsCommands() {
        assertEquals(false, PlaybackSettings().matchFrameRate)
        val command = """{"cmd":"set_playback_settings"}"""
        val legacy = EngineCommand.parse(command) as EngineCommand.SetPlaybackSettings
        assertNull(legacy.matchFrameRate)
        for (enabled in listOf(false, true)) {
            val json = JSONObject(command).put("match_frame_rate", enabled)
            val parsed = EngineCommand.parse(json.toString()) as EngineCommand.SetPlaybackSettings
            assertEquals(enabled, parsed.matchFrameRate)
        }
    }
}
