package tv.getvelvet

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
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
    fun remotePhonePickPrefersExactIdentityOverTheLegacyId() {
        val command = JSONObject("""{"type":"play_media","target_device_id":"tv-1","media_id":"series:9",
            "season":1,"episode":3,"stream_id":"candidate","start_secs":42}""")
        fun parse() = RemoteCommand.parse(command.toString(), "tv-1")
        assertEquals(RemoteCommand.PlayMedia("series:9", 1, 3, "candidate", 42.0), parse())
        command.put("season_pick", "season:bound")
        assertEquals(RemoteCommand.PlayMedia("series:9", 1, 3, "season:bound", 42.0), parse())
    }

    @Test
    fun dpadCodesMatchTheJniContract() {
        assertEquals((0..21).toList(), DpadAction.entries.map { it.code })
        assertEquals(
            listOf(
                "up", "down", "left", "right", "select", "long_select", "back", "home", "play_pause", "trailer",
                "media_next", "media_prev",
                "digit_0", "digit_1", "digit_2", "digit_3", "digit_4",
                "digit_5", "digit_6", "digit_7", "digit_8", "digit_9",
            ),
            DpadAction.entries.map { it.wire },
        )
    }

    @Test
    fun contentBlockedStopsAutoFallbackAndShowsCalmNotice() {
        assertEquals(
            "Not available on this profile.",
            AutoFallbackPolicy.failureNotice("CONTENT_BLOCKED", null, null, "HTTP 403"),
        )
        assertEquals(
            "Blocked by maturity rating.",
            AutoFallbackPolicy.failureNotice("CONTENT_BLOCKED", "Blocked by maturity rating.", null, "HTTP 403"),
        )
        val queue = listOf(JSONObject().put("provider", "local"), JSONObject().put("provider", "rd"))
        assertEquals(emptyList<JSONObject>(), AutoFallbackPolicy.prune("CONTENT_BLOCKED", queue[0], queue, mutableSetOf()))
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
    fun mkvResumeOptInKeepsLegacySecondsAndExactByteOffsets() {
        fun request(start: Double, offset: Long? = null) = StreamPayloads.playRequest(
            JSONObject(), PlayContext.of("movie:42", null, null, null), "tv", start, resumeByteOffset = offset,
        )
        assertEquals(12_345L, request(12.345).getLong("start_position_ms"))
        assertEquals(12.345, request(12.345).getDouble("start_secs"), 0.0)
        assertFalse(request(0.0).has("start_position_ms"))
        assertFalse(request(12.345, 42).has("start_position_ms"))
        assertNull(StreamPayloads.mkvResume(JSONObject()))
        val reply = JSONObject("""{"size_bytes":90000000000,"mkv_resume":{"time_ms":12000,"cluster_offset":50000000001}}""")
        assertEquals(StreamPayloads.MkvResume(12000, 50000000001, 90000000000), StreamPayloads.mkvResume(reply))
        reply.getJSONObject("mkv_resume").put("cluster_offset", 1.5)
        assertNull(StreamPayloads.mkvResume(reply))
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
        // The Brain counts a high percent as watched, so an earlier part of a split episode never sends one.
        val part = ProgressReports.build(context, 6000.0, 6000.0, now = now, morePartsFollow = true)!!
        assertEquals(85.0, part.getDouble("percent"), 0.001)
        assertEquals(5995.0, part.getDouble("position_secs"), 0.001)
        assertFalse(part.getBoolean("watched"))
        val marked = ProgressReports.build(context, 600.0, 6000.0, now = now, forceWatched = true, morePartsFollow = true)!!
        assertTrue(marked.getBoolean("watched"))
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
    fun seasonPickIsScopedToOneCandidateEvenWhenTheSupplierRepeatedItsId() {
        val response = JSONObject("""{
            "candidates":[{"id":"reused","filename":"A/E02.mkv"},{"id":"reused","filename":"B/E02.mkv"}],
            "season_plan":{"work_id":71,"remembered":{"pin_id":8,"revision":3},"sources":[
                {"index":0,"choice":"token-a","pick_id":"season:first"},
                {"index":1,"choice":"token-b","pick_id":"season:second","remembered":true}
            ]}}""")
        SeasonPlayback.attach(response)
        val engine = JSONObject(StreamPayloads.prepareForEngine(response))
        val pick = engine.getJSONArray("candidates").getJSONObject(1).getString("id")
        assertEquals("season:second", pick)
        assertNull(StreamPayloads.findCandidate(response, null, "reused"))
        assertNull(StreamPayloads.findCandidate(response, null, "season:changed"))
        val chosen = requireNotNull(StreamPayloads.findCandidate(response, null, pick))
        assertEquals("reused", chosen.getString("id"))
        assertEquals("B/E02.mkv", chosen.getString("filename"))
        assertEquals("token-b", chosen.getString("season_choice"))
        assertTrue(SeasonPlayback.bound(chosen))
    }

    @Test
    fun promotedSeasonPickCarriesOnlyTheUniqueMatchingOfferWithoutRerankingManualSources() {
        val hash = "a".repeat(40)
        val chosen = """{"id":"dup","provider":"one","debrid_provider":"p","info_hash":"$hash",
            "filename":"Pack/B/E02.mkv","size_bytes":991,"file_idx":2,"score":90,"cached":true}"""
        val other = chosen.replace("Pack/B", "Pack/A")
        fun resolve(first: String = other, mutate: JSONObject.() -> Unit = {}): JSONObject {
            val response = JSONObject("""{
                "auto_play":$chosen,"candidates":[$first,$chosen],
                "season_plan":{"work_id":71,"remembered":{"pin_id":8,"revision":3},"sources":[
                    {"index":0,"choice":"token-a","pick_id":"season:first"},
                    {"index":1,"choice":"token-b","pick_id":"season:second","remembered":true}
                ]}}""")
            response.getJSONObject("auto_play").mutate()
            SeasonPlayback.attach(response)
            return response
        }
        val response = resolve()
        val pick = response.getJSONObject("auto_play")
        assertEquals("token-b", pick.getString("season_choice"))
        assertEquals(8, pick.getInt("season_pin"))
        assertEquals(3, pick.getInt("season_revision"))
        assertEquals(71, pick.getInt("season_work"))
        val picker = JSONObject(StreamPayloads.prepareForEngine(response))
        assertEquals("season:first", picker.getJSONArray("candidates").getJSONObject(0).getString("id"))
        assertEquals("season:second", picker.getJSONArray("candidates").getJSONObject(1).getString("id"))
        assertEquals("season:second", picker.getJSONObject("auto_play").getString("id"))
        assertFalse(picker.toString().contains("token-b"))
        val ambiguous = resolve(chosen)
        assertFalse(ambiguous.getJSONObject("auto_play").has("season_choice"))
        assertEquals("token-b", ambiguous.getJSONArray("candidates").getJSONObject(1).getString("season_choice"))
        for ((field, value) in listOf("provider" to "different", "debrid_provider" to "other", "size_bytes" to 990,
            "file_idx" to 2.1, "info_hash" to "b".repeat(40), "direct_url" to "https://example.invalid/direct")
        ) {
            val mismatch = resolve { put(field, value) }
            assertFalse(field, mismatch.getJSONObject("auto_play").has("season_choice"))
        }
    }

    @Test
    fun automaticFallbackRequiresPositiveCachedNonVetoedCandidate() {
        val candidates = listOf(
            """{"id":"cold","score":10,"cached":false}""",
            """{"id":"unknown","score":10}""",
            """{"id":"unranked","cached":true}""",
            """{"id":"zero","score":0,"cached":true}""",
            """{"id":"penalized","score":-1,"cached":true}""",
            """{"id":"veto","score":10,"cached":true,"veto":8}""",
            """{"id":"ready","score":1,"cached":true}""",
        ).map { JSONObject(it) }
        val picks = StreamPayloads.selectAutoPlayFallbacks(null, candidates, maxFallbacks = 1)
        assertEquals("ready", picks.single().getString("id"))
    }

    @Test
    fun automaticFallbackUsesOriginalResponseIndicesWithoutChangingRankEligibilityOrManualChoices() {
        val response = JSONObject("""{
            "auto_play":{"id":"primary","cached":true,"score":100},
            "candidates":[
                {"id":"first","cached":true,"score":95},
                null,
                {"id":"manual","cached":true,"score":90},
                {"id":"veto","cached":true,"score":80,"veto":1},
                {"id":"primary","cached":true,"score":75},
                {"id":"second","cached":true,"score":70}
            ]
        }""")
        val primary = response.getJSONObject("auto_play")
        fun retries() = StreamPayloads.selectAutoPlayFallbacks(primary, response, 4).map { it.getString("id") }
        assertEquals(listOf("first", "manual", "second"), retries())
        response.put("auto_fallback_indices", JSONArray("[5,3,4,0,5]"))
        assertEquals(listOf("first", "second"), retries())
        assertEquals("manual", StreamPayloads.findCandidate(response, null, "manual")?.getString("id"))
        val picker = JSONObject(StreamPayloads.prepareForEngine(response))
        assertFalse(picker.has("auto_fallback_indices"))
        assertEquals("primary", picker.getJSONObject("auto_play").getString("id"))
        assertEquals("manual", picker.getJSONArray("candidates").getJSONObject(1).getString("id"))
        // One invalid index makes the whole restriction unusable, even after valid entries.
        for (invalid in listOf("-1", "2.5", "\"2\"", "true", "null", "6", "4294967296", "[]", "{}")) {
            response.put("auto_fallback_indices", JSONArray("[0,$invalid,5]"))
            assertTrue("Accepted malformed restriction containing $invalid", retries().isEmpty())
        }
        for (restriction in listOf(JSONArray(), "5", JSONObject.NULL)) {
            response.put("auto_fallback_indices", restriction)
            assertTrue(retries().isEmpty())
        }
    }

    @Test
    fun selectAutoPlayFallbacksDeduplicatesByContentHashAndDirectUrl() {
        val primary = JSONObject(
            """{"cached":true,"score":100,"id":"torz:aaaa","info_hash":"aaaa","debrid_provider":"premiumize"}""",
        )
        val candidates = listOf(
            primary,
            // Stereoscopic prints remain selectable manually, but do not consume a fallback slot.
            JSONObject("""{"cached":true,"id":"stereo","score":-2147483648}"""),
            // Same torrent hash + debrid provider from another scraper (with file_idx): must be skipped.
            JSONObject("""{"cached":true,"score":100,"id":"torrentio:aaaa:0","info_hash":"AAAA","file_idx":0,"debrid_provider":"premiumize"}"""),
            // Unique torrent hash #2.
            JSONObject("""{"cached":true,"score":100,"id":"torz:bbbb","info_hash":"bbbb","debrid_provider":"premiumize"}"""),
            // Duplicate of #2 from torrentio: must be skipped.
            JSONObject("""{"cached":true,"score":100,"id":"torrentio:bbbb:0","info_hash":"bbbb","file_idx":0,"debrid_provider":"premiumize"}"""),
            // Same hash as primary on a DIFFERENT debrid provider: valid CDN failover, keep.
            JSONObject("""{"cached":true,"score":100,"id":"torz:aaaa:rd","info_hash":"aaaa","debrid_provider":"realdebrid"}"""),
            // Direct URL candidate + duplicate direct URL under a different id.
            JSONObject("""{"cached":true,"score":100,"id":"direct-1","direct_url":"https://cdn.example/video.mkv"}"""),
            JSONObject("""{"cached":true,"score":100,"id":"direct-2","direct_url":"https://cdn.example/video.mkv"}"""),
            // Extra unique candidate beyond maxFallbacks=3.
            JSONObject("""{"cached":true,"score":100,"id":"torz:cccc","info_hash":"cccc","debrid_provider":"premiumize"}"""),
        )

        val picked = StreamPayloads.selectAutoPlayFallbacks(primary, candidates, maxFallbacks = 3)
        assertEquals(
            listOf("torz:bbbb", "torz:aaaa:rd", "direct-1"),
            picked.map { it.getString("id") },
        )

        // Distinct explicit file_idx entries in a multi-file torrent must NOT be dropped as duplicates.
        val packPrimary = JSONObject(
            """{"cached":true,"score":100,"id":"torrentio:pack:1","info_hash":"packhash","file_idx":1,"debrid_provider":"realdebrid"}""",
        )
        val packCandidates = listOf(
            packPrimary,
            JSONObject("""{"cached":true,"score":100,"id":"comet:pack:1","info_hash":"PACKHASH","file_idx":1,"debrid_provider":"realdebrid"}"""),
            JSONObject("""{"cached":true,"score":100,"id":"torrentio:pack:2","info_hash":"packhash","file_idx":2,"debrid_provider":"realdebrid"}"""),
        )
        val packPicked = StreamPayloads.selectAutoPlayFallbacks(packPrimary, packCandidates, maxFallbacks = 3)
        assertEquals(listOf("torrentio:pack:2"), packPicked.map { it.getString("id") })
    }

    // ---- Ticketed addon links in automatic play (docs/AIOSTREAMS.md, section 8) --------------

    @Test
    fun automaticPlaySkipsUncachedAddonLinksWithoutUsingFallbackSlots() {
        fun addon(n: Int, cached: Any?) = JSONObject()
            .put("id", "aio:play:${n.toString().repeat(32)}")
            .put("provider", "aio")
            .put("score", 10)
            .put("cached", cached)
        val primary = addon(1, true)
        val manual = listOf(
            addon(2, false),
            addon(3, null),
            addon(4, "true"),
            addon(5, true).put("score", 0),
            addon(6, true).put("veto", 1),
            addon(7, true).put("veto_line", "Unsupported codec"),
        )
        assertTrue(StreamPayloads.isAutoPlayEligible(primary))
        for (candidate in manual) assertFalse(StreamPayloads.isAutoPlayEligible(candidate))
        val ready = listOf(addon(8, true), addon(9, true))
        val candidates = listOf(primary) + manual + ready
        assertEquals(ready, StreamPayloads.selectAutoPlayFallbacks(primary, candidates, maxFallbacks = 2))
    }

    // ---- Fallback policy (docs/AIOSTREAMS.md, section 2) -------------------------------------

    private fun cand(id: String, provider: String?) =
        JSONObject().put("id", id).apply { if (provider != null) put("provider", provider) }

    /** A queue with three more sources from `aio` interleaved with two from `torz`. */
    private fun fallbackQueue() = listOf(
        cand("aio:2", "aio"),
        cand("torz:1", "torz"),
        cand("aio:3", "aio"),
        cand("torz:2", "torz"),
        cand("aio:4", "aio"),
    )

    private fun pruneIds(code: String?, failed: JSONObject, queue: List<JSONObject>, retried: MutableSet<String> = HashSet()) =
        AutoFallbackPolicy.prune(code, failed, queue, retried).map { it.getString("id") }

    @Test
    fun skipCodesDropEveryQueuedSourceFromTheFailedProviderOnly() {
        for (code in listOf(
            "ADDON_RATE_LIMITED",
            "ADDON_RETRY_PAUSED",
            "ADDON_ACCOUNT",
            "ADDON_BASE_URL_MISMATCH",
            "PLAYBACK_EXPIRED",
        )) {
            assertEquals(code, AutoFallbackPolicy.Effect.SKIP_PROVIDER, AutoFallbackPolicy.effectOf(code))
            assertEquals(code, listOf("torz:1", "torz:2"), pruneIds(code, cand("aio:1", "aio"), fallbackQueue()))
        }
    }

    @Test
    fun oneMoreCodesKeepASingleSameProviderRetryAndThenSkipIt() {
        for (code in listOf(
            "ADDON_NOT_READY", "ADDON_SOURCE_GONE", "ADDON_STREAM_UNSUPPORTED", "ADDON_P2P_REFUSED",
            "ADDON_PLAYBACK_FAILED",
        )) {
            assertEquals(code, AutoFallbackPolicy.Effect.ONE_MORE_FROM_PROVIDER, AutoFallbackPolicy.effectOf(code))
            val retried = HashSet<String>()
            val afterFirst = AutoFallbackPolicy.prune(code, cand("aio:1", "aio"), fallbackQueue(), retried)
            assertEquals(code, listOf("aio:2", "torz:1", "torz:2"), afterFirst.map { it.getString("id") })
            // The kept retry fails the same way: nothing more from that provider.
            val afterRetry = AutoFallbackPolicy.prune(code, afterFirst[0], afterFirst.drop(1), retried)
            assertEquals(code, listOf("torz:1", "torz:2"), afterRetry.map { it.getString("id") })
        }
        // Another provider's allowance is its own.
        val retried = HashSet<String>()
        val queue = AutoFallbackPolicy.prune("ADDON_SOURCE_GONE", cand("aio:1", "aio"), fallbackQueue(), retried)
        assertEquals(
            listOf("aio:2", "torz:1"),
            AutoFallbackPolicy.prune("ADDON_NOT_READY", cand("torz:0", "torz"), queue, retried).map { it.getString("id") },
        )
    }

    @Test
    fun stopCodesEmptyTheQueue() {
        for (code in listOf("ADDON_PLAYBACK_BUSY", "PIN_CONFLICT")) {
            assertEquals(code, AutoFallbackPolicy.Effect.STOP, AutoFallbackPolicy.effectOf(code))
            assertEquals(code, emptyList<String>(), pruneIds(code, cand("aio:1", "aio"), fallbackQueue()))
        }
    }

    @Test
    fun anOlderBrainsErrorsLeaveTheQueueAsItWas() {
        // An older brain sends no code, or codes outside the table such as TORBOX_MONTHLY_LIMIT.
        val all = listOf("aio:2", "torz:1", "aio:3", "torz:2", "aio:4")
        for (code in listOf(null, "", "TORBOX_MONTHLY_LIMIT", "ADDON_NOT_FOUND", "SOMETHING_NEW")) {
            assertEquals(code, AutoFallbackPolicy.Effect.UNCHANGED, AutoFallbackPolicy.effectOf(code))
            val retried = HashSet<String>()
            assertEquals(code, all, pruneIds(code, cand("aio:1", "aio"), fallbackQueue(), retried))
            assertTrue(retried.isEmpty())
        }
        // A failed candidate with no provider cannot be grouped, so only STOP narrows the queue.
        assertEquals(all, pruneIds("ADDON_RATE_LIMITED", cand("x", null), fallbackQueue()))
        assertEquals(all, pruneIds("ADDON_SOURCE_GONE", cand("x", " "), fallbackQueue()))
        assertEquals(emptyList<String>(), pruneIds("ADDON_PLAYBACK_BUSY", cand("x", null), fallbackQueue()))
    }

    @Test
    fun anExhaustedQueueShowsTheBrainsMessageAndHint() {
        assertEquals(
            "Could not open that source: The addon or its provider hit a limit. Try again later.",
            AutoFallbackPolicy.failureNotice(
                "ADDON_RATE_LIMITED", "The addon or its provider hit a limit.", "Try again later.", "ignored",
            ),
        )
        assertEquals(
            "Could not open that source: The addon couldn't play this.",
            AutoFallbackPolicy.failureNotice("ADDON_PLAYBACK_FAILED", "The addon couldn't play this.", null, null),
        )
        // Unchanged special case and fallbacks.
        assertEquals(
            "TorBox monthly limit reached. Upgrade or wait.",
            AutoFallbackPolicy.failureNotice("TORBOX_MONTHLY_LIMIT", "TorBox monthly limit reached.", "Upgrade or wait.", null),
        )
        assertEquals("Could not open that source: HTTP 500", AutoFallbackPolicy.failureNotice(null, null, null, "HTTP 500"))
        assertEquals("Could not open that source: no playable URL", AutoFallbackPolicy.failureNotice(null, null, null, null))
    }

    @Test
    fun matchFrameRateReadsExplicitValuesAndPreservesLegacySettingsCommands() {
        assertEquals(false, PlaybackSettings().matchFrameRate)
        val command = """{"cmd":"set_playback_settings"}"""
        val legacy = EngineCommand.parse(command) as EngineCommand.SetPlaybackSettings
        assertNull(legacy.matchFrameRate)
        assertNull(legacy.frameRateDelaySecs)
        assertNull(legacy.audioDelayMs)
        assertNull(legacy.ownedOnly)
        val timing = EngineCommand.parse(
            """{"cmd":"set_playback_settings","frame_rate_delay_secs":8,"audio_delay_ms":-125,"owned_only":true}""",
        ) as EngineCommand.SetPlaybackSettings
        assertEquals(8, timing.frameRateDelaySecs)
        assertEquals(-125, timing.audioDelayMs)
        assertEquals(true, timing.ownedOnly)
        for (enabled in listOf(false, true)) {
            val json = JSONObject(command).put("match_frame_rate", enabled)
            val parsed = EngineCommand.parse(json.toString()) as EngineCommand.SetPlaybackSettings
            assertEquals(enabled, parsed.matchFrameRate)
        }
    }

    private fun contractEvents(): List<JSONObject> {
        val file = java.io.File("../../../testdata/contract/remote_events.json")
        assertTrue("Missing contract fixture ${file.absolutePath}", file.isFile)
        val array = JSONArray(file.readText())
        return (0 until array.length()).map { array.getJSONObject(it) }
    }

    @Test
    fun playMediaCarriesAnExactStartAndOlderPayloadsStillParse() {
        val thrown = contractEvents().last { it.optString("type") == "play_media" }
        assertEquals(
            RemoteCommand.PlayMedia("series:1399", 1, 1, null, startSecs = 4313.5),
            RemoteCommand.parse(thrown.toString(), "tv-1"),
        )
        assertEquals(
            RemoteCommand.PlayMedia("movie:9", null, null, null),
            RemoteCommand.parse("""{"type":"play_media","target_device_id":"tv-1","media_id":"movie:9","start_secs":-4}""", "tv-1"),
        )
    }

    @Test
    fun playheadMovedIsABroadcastAndOnlyYieldsTheSameUnitToAnotherScreen() {
        val raw = contractEvents().last { it.optString("type") == "playhead_moved" }
        val moved = RemoteCommand.parse(raw.toString(), "tv-1") as RemoteCommand.PlayheadMoved
        assertEquals(
            RemoteCommand.PlayheadMoved(
                "series:1399", 1, 1, 4318.5, "iPhone", "phone-1", 2L, null,
                prevPlaybackId = "tv-play-1", viewerId = "household",
            ),
            moved,
        )
        // Broadcast: no target_device_id, every TV hears it.
        assertEquals(moved, RemoteCommand.parse(raw.toString(), "tv-2"))

        val ids = listOf("tv:1399", "series:1399")
        assertTrue(Playheads.shouldYield(moved, "tv-1", ids, 1, 1, "tv-play-1"))
        assertEquals(false, Playheads.shouldYield(moved, "tv-1", ids, 1, 2, "tv-play-1"))
        assertEquals(false, Playheads.shouldYield(moved, "tv-1", listOf("movie:1"), 1, 1, "tv-play-1"))
        assertEquals(false, Playheads.shouldYield(moved, "tv-1", ids, 1, 1, "phone-1"))
        val ours = moved.copy(playbackId = "tv-play-2", ownerDevice = "tv-1", ownerName = "Living Room")
        assertEquals(false, Playheads.shouldYield(ours, "tv-1", ids, 1, 1, "tv-play-1"))
        assertTrue(Playheads.shouldYield(ours, "tv-2", ids, 1, 1, "tv-play-1"))
        // The brain names the replaced lease: only the playback under it yields. Another TV
        // playing the same episode under its own (another viewer's) lease plays on.
        assertEquals(false, Playheads.shouldYield(moved, "tv-2", ids, 1, 1, "den-play-7"))
        // Older brains send neither prev id nor viewerId: same unit, another id still yields.
        assertTrue(Playheads.shouldYield(moved.copy(prevPlaybackId = null, viewerId = null), "tv-2", ids, 1, 1, "den-play-7"))
        // Wave 3B brain first acquisition (`viewerId != null`, `prevPlaybackId == null`) replaced
        // no existing lease, so a TV holding its own lease (e.g. a named viewer) plays on.
        assertEquals(false, Playheads.shouldYield(moved.copy(prevPlaybackId = null), "tv-2", ids, 1, 1, "den-play-7"))
        assertNull(RemoteCommand.parse("""{"type":"playhead_moved","media_id":"movie:1"}""", "tv-1"))

        val progress = RemoteCommand.parse(
            """{"type":"watch_progress","progress":{"media_id":"movie:7","position_secs":12.5}}""",
            "tv-1",
        ) as RemoteCommand.ProgressUpdated
        assertEquals("movie:7", progress.progress.getString("media_id"))
        assertNull(RemoteCommand.parse("""{"type":"watch_progress","progress":{}}""", "tv-1"))
    }

    /**
     * The overnight loop, TV side: the TV pauses at 1:12 when the phone catches it in bed, the
     * phone watches on to 1:48, and the morning resume on the TV starts at 1:48, not 1:12.
     */
    @Test
    fun overnightTvToBedToTvResumesWhereThePhoneGotTo() {
        val item = JSONObject("""{"id":"movie:603","kind":"movie","title":"The Matrix","ids":{"tmdb":603}}""")
        val ctx = PlayContext.of("movie:603", item, null, null)
        val ids = listOf(ctx.mediaId, ctx.effectiveWireMediaId)
        val (season, episode) = ProgressReports.wireUnit(ctx)
        val tvPlay = "tv-play-1"
        val yielded = YieldedPlayhead()
        assertFalse(yielded.isYielded(tvPlay))

        // 23:40, 1:12 in: the phone shows its first frame five seconds back and takes the lease.
        val moved = RemoteCommand.PlayheadMoved("movie:603", null, null, 4315.0, "iPhone", "phone-1", 2L, null)
        assertTrue(Playheads.shouldYield(moved, "tv-1", ids, season, episode, tvPlay))
        yielded.yieldTo(tvPlay, ids, season, episode, moved.positionSecs, moved.ownerName)
        assertTrue("the pause that follows writes no stale copy", yielded.isYielded(tvPlay))
        assertFalse(yielded.isYielded("tv-play-2"))
        assertEquals(4315.0, yielded.resumeAt()!!, 0.0)

        // The phone saves through the night; the TV takes each broadcast for its unit.
        val at = { iso: String, secs: Double -> ProgressReports.build(ctx, secs, 8160.0, now = Instant.parse(iso))!! }
        assertTrue(yielded.accept(at("2026-12-02T00:10:00Z", 5600.0)))
        assertTrue(yielded.accept(at("2026-12-02T00:46:00Z", 6480.0)))
        assertFalse("a late, older broadcast never moves it back", yielded.accept(at("2026-12-02T00:20:00Z", 5900.0)))
        val otherTitle = JSONObject(at("2026-12-02T01:00:00Z", 100.0).toString()).put("media_id", "movie:604")
        assertFalse(yielded.accept(otherTitle))
        // A superseded reply for the same playback keeps what the TV already knows.
        val superseded = ProgressAck.parse("""{"ok":true,"applied":false,"reason":"superseded","owner_name":"iPhone"}""")
        assertTrue(superseded.superseded)
        yielded.yieldTo(tvPlay, ids, season, episode, null, superseded.ownerName)

        // 07:30: the morning resume starts at 1:48 (6480 s), not where the TV paused (4320 s).
        assertEquals(6480.0, yielded.resumeAt()!!, 0.0)
        assertEquals("iPhone", yielded.ownerName)
        // The shelf took the same broadcast, so a replay from Home resumes there too.
        val shelf = ctx.copy(item = JSONObject(item.toString()).put("progress", at("2026-12-02T00:46:00Z", 6480.0)))
        assertEquals(6480.0, shelf.resumeSecs(), 0.0)

        // Finished on the phone: the TV starts over rather than at the credits.
        assertTrue(yielded.accept(ProgressReports.build(ctx, 8160.0, 8160.0, ended = true, now = Instant.parse("2026-12-02T01:30:00Z"))!!))
        assertEquals(0.0, yielded.resumeAt()!!, 0.0)
        yielded.clear()
        assertFalse(yielded.isYielded(tvPlay))
        assertNull(yielded.resumeAt())
    }

    /**
     * Undo after a catch: the brain hands the unit back to the TV's own playback id. The TV
     * stops being yielded (its next report writes again) instead of starting a new resolve.
     */
    @Test
    fun aMoveBackToThisPlaybackClearsTheYieldInsteadOfReResolving() {
        val ids = listOf("movie:603")
        val tvPlay = "tv-play-1"
        val yielded = YieldedPlayhead()
        val caught = RemoteCommand.PlayheadMoved("movie:603", null, null, 4315.0, "iPhone", "phone-1", 2L, null, prevPlaybackId = tvPlay)
        assertTrue(Playheads.shouldYield(caught, "tv-1", ids, null, null, tvPlay))
        assertFalse(Playheads.returnsHere(caught, tvPlay))
        yielded.yieldTo(tvPlay, ids, null, null, caught.positionSecs, caught.ownerName)

        val undone = RemoteCommand.parse(
            """{"type":"playhead_moved","media_id":"movie:603","position_secs":4320,"owner_name":"Living Room",""" +
                """"playback_id":"tv-play-1","epoch":3,"owner_device":"tv-1","prev_playback_id":"phone-1","viewer_id":"viewer:sam"}""",
            "tv-1",
        ) as RemoteCommand.PlayheadMoved
        assertEquals("phone-1", undone.prevPlaybackId)
        assertEquals("viewer:sam", undone.viewerId)
        assertTrue(Playheads.returnsHere(undone, tvPlay))
        assertFalse("its own lease coming back is never a reason to yield", Playheads.shouldYield(undone, "tv-1", ids, null, null, tvPlay))
        assertFalse(Playheads.returnsHere(undone, null))
        assertFalse(Playheads.returnsHere(undone, "tv-play-2"))
    }

    @Test
    fun aSeasonPastTheFirstOnANativeWorkNamesASpinePart() {
        assertTrue(MediaIds.namesSpinePart("al:5114", 2))
        assertTrue(MediaIds.namesSpinePart("work:31964", 3))
        assertFalse("a part's own wire id comes with season 1", MediaIds.namesSpinePart("al:21856", 1))
        assertFalse(MediaIds.namesSpinePart("al:5114", null))
        assertFalse("TMDb seasons are seasons", MediaIds.namesSpinePart("series:1399", 2))
    }

    @Test
    fun progressAcksReadTheFenceVerdictAndOlderBrainsCountAsApplied() {
        assertEquals(ProgressAck(true, null, null), ProgressAck.parse("""{"ok":true}"""))
        assertEquals(ProgressAck(true, null, null), ProgressAck.parse(""))
        assertEquals(true, ProgressAck.parse("""{"ok":true,"applied":true}""").applied)
        val guest = ProgressAck.parse("""{"ok":true,"applied":false,"reason":"guest"}""")
        assertEquals(false, guest.applied)
        assertFalse("guest night isn't a lost lease", guest.superseded)
        val lost = ProgressAck.parse("""{"ok":true,"applied":false,"reason":"superseded","owner_name":"iPhone"}""")
        assertTrue(lost.superseded)
        assertFalse(lost.stale)
        assertEquals("iPhone", lost.ownerName)
        // An out-of-order or unsequenced report from the lease holder: dropped, never a yield.
        val stale = ProgressAck.parse("""{"ok":true,"applied":false,"reason":"stale"}""")
        assertTrue(stale.stale)
        assertFalse("the lease is still this TV's", stale.superseded)
    }

    /** An anime franchise part names its own wire id in `now_playing`, so a catch finds its lease. */
    @Test
    fun nowPlayingNamesTheWireUnitOfAnAnimeFranchisePart() {
        val part = PlayContext(
            mediaId = "work:31964",
            kind = "series",
            title = "My Hero Academia",
            season = 2,
            episode = 3,
            item = null,
            wireMediaId = "al:21856",
            wireWorkId = 31964L,
            wireKind = "series",
        )
        assertEquals("al:21856", DeviceStates.nowPlayingMediaId(part))
        assertEquals(1 to 3, ProgressReports.wireUnit(part))
        val movie = PlayContext.of("movie:603", null, null, null)
        assertEquals("movie:603", DeviceStates.nowPlayingMediaId(movie))
        assertEquals("", DeviceStates.nowPlayingMediaId(null))
        // The TV yields that part when the phone takes it under the wire id.
        val moved = RemoteCommand.PlayheadMoved("al:21856", 1, 3, 600.0, "iPhone", "phone-1", 2L, null)
        assertTrue(Playheads.shouldYield(moved, "tv-1", listOf(part.mediaId, part.effectiveWireMediaId), 1, 3, "tv-play-1"))
    }

    @Test
    fun progressReportsAreFencedUnderTheBrainLeaseAndNowPlayingNamesTheUnit() {
        val item = JSONObject("""{"id":"series:1399","kind":"series","title":"Game of Thrones","ids":{"tmdb":1399}}""")
        val ctx = PlayContext.of("series:1399", item, 1, 1)
        val report = ProgressReports.build(ctx, 1200.0, 3600.0, now = Instant.parse("2026-12-01T22:00:00Z"))!!
        assertEquals(1 to 1, ProgressReports.wireUnit(ctx))
        assertEquals(1, report.getInt("season"))

        val first = ProgressReports.nextEventSeq()
        val second = ProgressReports.nextEventSeq()
        assertTrue(second > first)
        val fenced = ProgressReports.fence(report, "brain-play-1", second, "tv-1")
        assertEquals("brain-play-1", fenced.getString("playback_id"))
        assertEquals(second, fenced.getLong("event_seq"))
        assertEquals("tv-1", fenced.getString("device_id"))
        assertEquals("fencing copies; the local echo stays plain", false, report.has("playback_id"))
        val legacy = ProgressReports.fence(report, null, 3L, "tv-1")
        assertEquals(false, legacy.has("playback_id"))
        assertEquals(false, legacy.has("event_seq"))

        val nowPlaying = DeviceStates.nowPlaying(
            "series:1399", "Winter Is Coming", "S1 · E1", 4318.5, 5480.5, false, "1080p",
            playbackId = "brain-play-1", season = 1, episode = 1,
        )
        assertEquals(1, nowPlaying.getInt("season"))
        assertEquals(1, nowPlaying.getInt("episode"))
        val movie = DeviceStates.nowPlaying("movie:9", "Heat", null, 1.0, 2.0, true, "")
        assertEquals(false, movie.has("season"))
        assertEquals(false, movie.has("episode"))
    }

    @Test
    fun setSavedCommandBroadcastAndResponseCacheBypassWorkCleanly() {
        val cmd = EngineCommand.parse(
            """{"cmd":"set_saved","media_id":"movie:603","kind":"movie","title":"The Matrix","saved":true}"""
        ) as EngineCommand.SetSaved
        assertEquals("movie:603", cmd.mediaId)
        assertEquals("movie", cmd.kind)
        assertEquals("The Matrix", cmd.title)
        assertEquals(true, cmd.saved)
        assertEquals("Saved for later", cmd.notice)
        val body = cmd.requestBody()
        assertEquals("movie:603", body.getString("media_id"))
        assertEquals(true, body.getBoolean("saved"))

        val verdict = JSONObject(EnginePayloads.setSavedResult(cmd, ok = false))
        assertEquals("set_saved", verdict.getString("action"))
        assertEquals(false, verdict.getBoolean("ok"))
        assertEquals(true, verdict.getBoolean("saved"))

        val broadcast = RemoteCommand.parse(
            """{"type":"saved_changed","media_id":"series:1399","canonical_key":"show:1399","saved":false}""",
            deviceId = "tv-1",
        ) as RemoteCommand.SavedChanged
        assertEquals("series:1399", broadcast.mediaId)
        assertEquals("show:1399", broadcast.canonicalKey)
        assertEquals(false, broadcast.saved)

        val ext = JSONObject(EnginePayloads.externalSavedChanged(broadcast.mediaId, broadcast.saved))
        assertEquals("external_saved", ext.getString("action"))
        assertEquals(true, ext.getBoolean("ok"))
        assertEquals(false, ext.getBoolean("saved"))

        val watchedBroadcast = RemoteCommand.parse(
            """{"type":"watched_changed","media_id":"movie:42","kind":"movie","scope":"title","watched":true}""",
            deviceId = "tv-1",
        ) as RemoteCommand.WatchedChanged
        assertEquals("movie:42", watchedBroadcast.mediaId)
        assertEquals("title", watchedBroadcast.scope)
        assertEquals(true, watchedBroadcast.watched)

        val extWatched = JSONObject(EnginePayloads.externalWatchedChanged(watchedBroadcast.mediaId, watchedBroadcast.watched!!))
        assertEquals("external_watched", extWatched.getString("action"))
        assertEquals(true, extWatched.getBoolean("ok"))
        assertEquals("movie:42", extWatched.getString("media_id"))
        assertEquals("title", extWatched.getString("scope"))
        assertEquals(true, extWatched.getBoolean("watched"))
        assertEquals(false, extWatched.has("latest_progress"))

        val rewatch = JSONObject(
            EnginePayloads.externalWatchedChanged(
                "movie:42",
                watched = false,
                latestProgress = JSONObject("""{"percent":25.0,"watched":false}"""),
            ),
        )
        assertEquals(false, rewatch.getBoolean("watched"))
        assertEquals(25.0, rewatch.getJSONObject("latest_progress").getDouble("percent"), 0.0)

        // Normal movie echoes its own ID; an anime franchise film part targets the film part, not the parent franchise.
        val movieCtx = PlayContext.of("movie:42", null, null, null)
        assertEquals("movie:42", EnginePayloads.movieWatchedEchoTarget(movieCtx))
        val filmPartCtx = PlayContext.of("al:10", null, 2, 1).copy(
            wireMediaId = "al:20",
            wireKind = "movie",
        )
        assertEquals("al:20", EnginePayloads.movieWatchedEchoTarget(filmPartCtx))
        val epCtx = PlayContext.of("series:99", null, 1, 2)
        assertEquals(null, EnginePayloads.movieWatchedEchoTarget(epCtx))

        assertEquals(null, ResponseCache.feedCacheKey("saved_all", page = 1, append = false))
        assertEquals(null, ResponseCache.feedCacheKey("saved_movies", page = 1, append = false))
        assertEquals("feed:trending_movies", ResponseCache.feedCacheKey("trending_movies", page = 1, append = false))
    }

    @Test
    fun episodePartsFollowThePlayingFileThroughItsOwnCopy() {
        fun response(parts: String) = JSONObject(
            """{"candidates":[{"id":"b1"},{"id":"a1"},{"id":"whole"},{"id":"a2"},{"id":"a3"},{"id":"b2"}],"episode_parts":$parts}""",
        )
        val split = response(
            """[{"total":4,"parts":[{"candidate_id":"a1","part":1,"title":"Title One"},
                    {"candidate_id":"a2","part":2},{"candidate_id":"a3","part":3}]},
                {"total":2,"parts":[{"candidate_id":"b1","part":1},{"candidate_id":"b2","part":2}]}]""",
        )
        fun playing(id: String) = EpisodeParts.of(split, JSONObject().put("id", id))
        val first = playing("a1")!!
        assertEquals("Part 1 of 4", first.label)
        assertEquals(listOf("a2", "a3"), listOf(first.next?.candidateId, first.next?.next?.candidateId))
        assertNull("the last file that is there", first.next?.next?.next)
        assertEquals("b2", playing("b1")?.next?.candidateId)
        assertNull(playing("b2")?.next)
        assertNull(playing("whole"))
        for (broken in listOf("null", "{}", "[]", "[null,{}]", """[{"parts":[{"candidate_id":"a1","part":1}]}]""",
            """[{"parts":[{"candidate_id":"a1","part":1},{"candidate_id":"gone","part":2}]}]""")) {
            assertNull(broken, EpisodeParts.of(response(broken), JSONObject().put("id", "a1")))
        }
    }
}
