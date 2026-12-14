package tv.getvelvet

import okhttp3.Request
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class ViewerProfilesTest {
    @Test
    fun selectionKeepsOpaqueIdsAndRequiresAnExplicitStopDecision() {
        val select = JSONObject("""{"cmd":"select_profile","profile_id":"profile:ABC","expected_profile_id":"viewer:pat smith","stop_playback":false}""")
        val parsed = EngineCommand.parse(select.toString()) as EngineCommand.SelectProfile
        val request = parsed.requestBody("tv")
        assertEquals("tv", request.getString("device_id"))
        assertEquals("profile:ABC", request.getString("profile_id"))
        assertEquals("viewer:pat smith", request.getString("expected_profile_id"))
        assertFalse(request.getBoolean("stop_playback"))
        assertFalse(request.has("cmd"))
        for (bad in listOf("true", 1, JSONObject.NULL)) {
            assertNull(EngineCommand.parse(select.put("stop_playback", bad).toString()))
        }
        select.put("stop_playback", true)
        for (bad in listOf("", "profile:\nwrong", " guest", "å", "a".repeat(129), 2)) {
            assertNull(EngineCommand.parse(select.put("profile_id", bad).toString()))
        }
    }

    @Test
    fun rosterIsSmallAndAuthoritativeEvenForATemporaryTonightViewer() {
        val raw = JSONObject("""{"profiles":[{"id":"household","name":"Everyone","avatar":"private","source_matching":"exact"},{"id":"guest","name":"Guest"}],"active_id":"viewer:pat","default_id":"household"}""")
        raw.getJSONArray("profiles").getJSONObject(0).put("color", "bottle")
        raw.getJSONArray("profiles").getJSONObject(1).put("color", "unknown")
        val profiles = ViewerProfiles.parse(raw.toString())
        val json = JSONObject(profiles.engineJson(reset = true))
        assertTrue(json.getBoolean("reset"))
        assertTrue(json.getBoolean("ok"))
        assertEquals("profiles", json.getString("action"))
        assertEquals("household", json.getString("default_id"))
        assertEquals("viewer:pat", json.getString("active_id"))
        val rows = json.getJSONArray("profiles")
        assertEquals(3, rows.getJSONObject(0).length())
        assertEquals("bottle", rows.getJSONObject(0).getString("color"))
        assertFalse(rows.getJSONObject(1).has("color"))
        assertEquals("viewer:pat", rows.getJSONObject(2).getString("id"))
        assertEquals("pat", rows.getJSONObject(2).getString("name"))
        assertFalse(JSONObject(profiles.engineJson(reset = false)).has("reset"))
        raw.put("active_id", "profile:unknown")
        assertTrue(runCatching { ViewerProfiles.parse(raw.toString()) }.isFailure)
        raw.put("active_id", "household")
        raw.getJSONArray("profiles").getJSONObject(1).put("id", "household")
        assertTrue(runCatching { ViewerProfiles.parse(raw.toString()) }.isFailure)
    }

    @Test
    fun temporaryViewerKeepsBothBuiltInsAndAllSixteenProfiles() {
        val ids = listOf("household") + (1..16).map { "profile:$it" } + "guest"
        val rows = JSONArray()
        for (id in ids) rows.put(JSONObject().put("id", id).put("name", id))
        val body = JSONObject().put("profiles", rows).put("default_id", "profile:16")
        fun roster(active: String): List<String> {
            val snapshot = ViewerProfiles.parse(body.put("active_id", active).toString())
            return JSONObject(snapshot.engineJson(false)).getJSONArray("profiles").objects().map { it.getString("id") }
        }
        assertEquals(ids + "viewer:pat", roster("viewer:pat"))
        assertEquals(ids, roster("household"))
        rows.put(JSONObject().put("id", "viewer:pat").put("name", "Pat"))
        assertEquals(ids + "viewer:pat", roster("viewer:pat"))
        assertTrue(runCatching { roster("viewer:another") }.isFailure)
        assertTrue(runCatching { roster("household") }.isFailure)
    }

    @Test
    fun onlyPersistentProfilesCanUseRadar() {
        fun canMonitor(id: String?) = ViewerScope("base", "fp", "tv", id).canMonitor
        assertTrue(canMonitor("household"))
        assertTrue(canMonitor("profile:alice"))
        for (id in listOf(null, "viewer:pat", "guest", "unknown", "profile:")) {
            assertFalse(canMonitor(id))
        }
    }

    @Test
    fun legacyViewerKeepsUnicodeExceptOnHttpHeaders() {
        val id = "viewer:zoë +李"
        val body = JSONObject("""{"active_id":"$id","default_id":"household","profiles":[{"id":"household","name":"Everyone"}]}""")
        val profiles = ViewerProfiles.parse(body.toString())
        val roster = JSONObject(profiles.engineJson(false))
        assertEquals(id, roster.getString("active_id"))
        assertEquals("zoë +李", roster.getJSONArray("profiles").getJSONObject(1).getString("name"))
        val command = EngineCommand.parse("""{"cmd":"select_profile","profile_id":"household",
            "expected_profile_id":"$id","stop_playback":false}""") as EngineCommand.SelectProfile
        assertEquals(id, command.requestBody("tv").getString("expected_profile_id"))
        val base = "https://brain.example"
        val viewer = ViewerScope(base, "key", "tv", profiles.activeId)
        val request = viewer.bind(Request.Builder().url("$base/api/v1/home").build())
        assertEquals("utf8:viewer%3Azo%C3%AB%20%2B%E6%9D%8E", request.header("X-Velvet-Profile"))
        assertEquals("viewer:pat smith", ViewerScope(base, "key", "tv", "viewer:pat smith").profileHeader)
        for (bad in listOf("viewer:zoë\nx", "viewer:zoë\u007f", "viewer:x\u0085x", "viewer:${"李".repeat(41)}", "profile:zoë")) {
            assertNull(ViewerScope.id(bad))
        }
    }

    @Test
    fun onlyPersonalRoutesOnTheVerifiedBrainReceiveViewerHeaders() {
        val base = "https://brain.example/tv"
        val scope = ViewerScope(base, "key", "tv1", "profile:a")
        fun request(url: String) = scope.bind(Request.Builder().url(url).build())
        val api = "$base/api/v1"
        for (route in listOf(
            "home", "playback/prefs", "progress", "radar", "saved", "watched", "history/remove",
            "search?q=test", "media/movie:1", "feed/saved_movies", "works/1/units?offset=40",
            "series/2/season/1", "streams/play", "streams/resolve", "playback/outcome", "profiles/select",
        )) {
            val request = request("$api/$route")
            assertEquals(route, "profile:a", request.header("X-Velvet-Profile"))
            assertEquals(route, "tv1", request.header("X-Velvet-Device"))
        }
        for (url in listOf(
            "https://brain.example.evil/tv/api/v1/home", "https://brain.example:8000/tv/api/v1/home",
            "https://brain.example/api/v1/home", "http://brain.example/tv/api/v1/home",
            "$base/movie.mp4", "$api/home-preview", "$api/household/prefs", "$api/pairing",
            "$api/devices/register", "$api/identity/challenge", "$api/system/update", "$api/trailer/movie/1",
            "$api/series/2/season/1/episode/1/segments", "$api/works/1/units/1/timeline",
        )) {
            assertNull(url, request(url).header("X-Velvet-Device"))
            assertNull(url, request(url).header("X-Velvet-Profile"))
        }
        val legacy = ViewerScope(base, "key", "tv1", null)
        assertNull(legacy.bind(Request.Builder().url("$api/home").build()).header("X-Velvet-Profile"))
        val url = "https://cdn.example/title.mkv"
        val reply = JSONObject("""{"direct_url":"$url","headers":[
            ["X-Velvet-Device","tv1"],["x-velvet-profile","profile:a"],["X-Supplier","ok"]
        ]}""")
        val headers = requireNotNull(CreditsPin.headers(reply, url))
        assertEquals(setOf("X-Supplier"), headers.names())
    }

    @Test
    fun diskSnapshotsBelongToOneVerifiedBrainDeviceAndViewerAndNeverGuest() {
        fun key(base: String = "one", fp: String = "key", device: String = "tv", id: String? = "profile:a") =
            ViewerScope(base, fp, device, id).cacheKey
        assertNull(key(id = "guest"))
        assertEquals(key(), key())
        assertNotEquals(key(), key(base = "two"))
        assertNotEquals(key(), key(fp = "replaced"))
        assertNotEquals(key(), key(device = "tv2"))
        assertNotEquals(key(), key(id = "profile:b"))
        assertNotEquals(key(id = null), key(id = "household"))
        fun capsule(id: String) = MkvIgnitionController.buildCapsuleKey("infohash", 0, ViewerScope("one", "key", "tv", id))
        assertNull(capsule("guest"))
        assertNotEquals(capsule("profile:a"), capsule("profile:b"))
    }

    @Test
    fun radarAcknowledgesTheRequestedActionEvenWhenTheRowDisappears() {
        for (mode in listOf("copy", "season", "stop", "dismiss")) {
            val wire = """{"cmd":"set_radar","media_id":"work:91","kind":"anime","title":"Series","mode":"$mode","work_id":91,"season":2}"""
            val command = EngineCommand.parse(wire) as EngineCommand.SetRadar
            val body = command.requestBody()
            assertFalse(body.has("cmd"))
            assertEquals(91L, body.getLong("work_id"))
            assertEquals(2, body.getInt("season"))
            val success = JSONObject(ReleaseRadar.parse("""{"items":[]}""", command))
            val failure = JSONObject(ReleaseRadar.result(command))
            for (reply in listOf(success, failure)) {
                assertEquals("radar", reply.getString("action"))
                assertEquals("work:91", reply.getString("media_id"))
                assertEquals(mode, reply.getString("mode"))
                assertEquals(2, reply.getInt("season"))
            }
            assertTrue(success.getBoolean("ok"))
            assertEquals(0, success.getJSONArray("items").length())
            assertFalse(failure.getBoolean("ok"))
            assertFalse(failure.has("items"))
        }
        assertNull(EngineCommand.parse("""{"cmd":"set_radar","media_id":"m","title":"Title","kind":"movie","mode":"on"}"""))
        val reply = JSONObject(ReleaseRadar.parse(
            """{"items":[{"media_id":"series:2","mode":"season","summary":"Ready","season":2,"newly_ready":true,"evidence":"hidden"}]}""",
        ))
        assertFalse(reply.has("media_id"))
        val item = reply.getJSONArray("items").getJSONObject(0)
        assertEquals(5, item.length())
        assertTrue(item.getBoolean("newly_ready"))
        assertEquals("Ready", item.getString("summary"))
        assertEquals(2, item.getInt("season"))
    }

    @Test
    fun radarDismissRoundTripsOpaqueRevisionAndRejectsWrongTypes() {
        val revision = "00001982981234567890"
        val list = JSONObject(ReleaseRadar.parse("""{"items":[{"media_id":"movie:1","mode":"copy","revision":"$revision"}]}"""))
        val row = list.getJSONArray("items").getJSONObject(0)
        val action = JSONObject("""{"cmd":"set_radar","media_id":"movie:1","title":"Film","kind":"movie","mode":"dismiss"}""")
        action.put("revision", row.getString("revision"))
        val dismiss = EngineCommand.parse(action.toString()) as EngineCommand.SetRadar
        assertEquals(revision, dismiss.requestBody().getString("revision"))
        assertNull(EngineCommand.parse(action.put("revision", 123).toString()))
    }

    @Test
    fun pendingPlayNeedsOneConfirmationAndIsCancelledByStopOrSupersedingSwitch() {
        val active = ViewerScope("base", "key", "tv", "profile:a")
        val next = ViewerScope("base", "key", "tv", "viewer:zoë")
        val announcement = RemoteCommand.DeviceAudience(null, "viewer", "Zoë")
        assertEquals(next.viewerId, announcement.expectedViewer)
        val pending = PendingRoomPlay()
        val play = RemoteCommand.PlayMedia("movie:1", null, null, null, 32.0, next.viewerId)
        fun queue() {
            pending.announce(announcement.expectedViewer, active.viewerId)
            assertTrue(pending.hold(play))
        }
        queue()
        pending.hold(play.copy(viewerId = active.viewerId))
        assertEquals(play, pending.confirm(next))
        assertNull(pending.confirm(next))
        queue()
        pending.hold(RemoteCommand.Control(PlaybackAction.STOP, null))
        assertNull(pending.confirm(next))
        queue()
        pending.announce("guest", active.viewerId)
        pending.announce(announcement.expectedViewer, active.viewerId)
        assertNull(pending.confirm(next))
        queue()
        assertNull(pending.confirm(active))
        assertNull(pending.confirm(next))
        queue()
        val newer = play.copy(startSecs = 48.0)
        pending.hold(newer)
        assertEquals(newer, pending.confirm(next))
    }

    @Test
    fun manualChoiceIdentifiesOnlyExplicitPicksIncludingUntokenedMoviesAndDirectLinks() {
        val context = PlayContext.of("movie:42", null, null, null)
        for (candidate in listOf(
            JSONObject("""{"id":"offer","info_hash":"opaque"}"""),
            JSONObject("""{"id":"link","direct_url":"https://example.org/movie.mp4"}"""),
        )) {
            val selected = StreamPayloads.playRequest(candidate, context, "tv", manualChoice = true)
            assertTrue(selected.getBoolean("manual_choice"))
            assertFalse(selected.has("season_choice"))
            assertFalse(StreamPayloads.playRequest(candidate, context, "tv").has("manual_choice"))
        }
    }

    @Test
    fun genericDirectRegistrationCannotBecomeAHashLookup() {
        val context = PlayContext.of("series:7", null, 3, 4)
        val source = JSONObject("""{"id":"plain","cached":true,"score":1,"direct_url":"https://example.invalid/watch",
            "info_hash":"${"b".repeat(40)}","file_idx":1,"provider":"example"}""")
        val direct = StreamPayloads.playRequest(source, context, "tv", startSecs = 119.0)
        assertEquals("https://example.invalid/watch", direct.getString("direct_url"))
        assertEquals("plain", direct.getString("stream_id"))
        assertEquals(3, direct.getInt("season"))
        assertEquals(4, direct.getInt("episode"))
        assertEquals(119.0, direct.getDouble("start_secs"), 0.0)
        assertFalse(direct.has("candidate"))
        assertFalse(direct.has("info_hash"))
        assertFalse(direct.has("file_idx"))
        assertTrue(source.has("info_hash"))
        for (id in listOf("local:abc", "adapter:server", "aio:play:${"1".repeat(32)}")) {
            val req = StreamPayloads.playRequest(source.put("id", id), context, "tv")
            assertEquals(id, req.getJSONObject("candidate").getString("id"))
            assertFalse(req.has("direct_url"))
        }
    }

    @Test
    fun guestLeaseUsesValidProgressEvenBeforeDurationIsKnownAndNeverMarksWatched() {
        val context = PlayContext.of("movie:1", null, null, null)
        assertNull(ProgressReports.build(context, 0.0, 0.0))
        val beat = requireNotNull(ProgressReports.build(context, 0.0, 0.0, guest = true))
        assertEquals(0.0, beat.getDouble("duration_secs"), 0.0)
        assertFalse(beat.getBoolean("watched"))
        val ended = requireNotNull(ProgressReports.build(context, 120.0, 120.0, true, forceWatched = true, guest = true))
        assertFalse(ended.getBoolean("watched"))
    }

    @Test
    fun remoteResumeChecksTheRawViewerOnReceiptAndTheSameStayAtDispatch() {
        fun scope(id: String?) = ViewerScope("base", "key", "tv", id)
        val resume = JSONObject("""{"type":"play_media","target_device_id":"tv","media_id":"series:7",
            "season":1,"episode":3,"start_secs":134,"season_pick":"season:one"}""")
        fun parse() = RemoteCommand.parse(resume.toString(), "tv") as? RemoteCommand.PlayMedia
        val legacy = requireNotNull(parse())
        assertTrue(legacy.acceptedFor(scope(null)))
        assertFalse(legacy.acceptedFor(null))
        for (id in listOf("household", "guest", "profile:alex", "viewer:zoë +李")) {
            val current = scope(id)
            val switched = scope("profile:blake")
            resume.put("viewer_id", id)
            val play = requireNotNull(parse())
            assertEquals(id, play.viewerId)
            assertEquals("season:one", play.streamId)
            assertEquals(134.0, play.startSecs)
            assertTrue(play.acceptedFor(current))
            assertFalse(play.acceptedFor(switched))
            assertFalse(play.acceptedFor(switched, current))
            assertFalse(play.acceptedFor(scope(id), current))
            assertFalse(legacy.acceptedFor(switched, current))
        }
        for (bad in listOf(JSONObject.NULL, 7, true, "", " guest", "viewer:a\nb", "profile:zoë", JSONObject())) {
            resume.put("viewer_id", bad)
            assertNull(parse())
        }
        val queued = scope("profile:alex")
        val active = scope("profile:blake")
        assertFalse(RemoteCommand.Control(PlaybackAction.STOP, null).acceptedFor(active, queued))
        assertFalse(RemoteCommand.Dpad(DpadAction.SELECT).acceptedFor(active, queued))
        assertTrue(RemoteCommand.DeviceAudience(active.profileId, "viewer", "Blake").acceptedFor(active, queued))
    }

    @Test
    fun legacyBroadcastsAreHouseholdOnlyAndDeviceListIsAHintForThisTv() {
        val event = JSONObject("""{"type":"watch_progress","progress":{"media_id":"m","viewer_id":"profile:a"}}""")
        fun parsed() = RemoteCommand.parse(event.toString(), "tv") as RemoteCommand.ProgressUpdated
        assertTrue(parsed().matches("household"))
        assertFalse(parsed().matches("profile:a"))
        event.put("viewer_id", "profile:a")
        assertTrue(parsed().matches("profile:a"))
        assertFalse(parsed().matches("household"))
        event.put("viewer_id", "")
        assertNull(RemoteCommand.parse(event.toString(), "tv"))
        val list = """{"type":"device_list","devices":[{"device_id":"other"},{"device_id":"tv","audience":{"profile_id":"profile:a","kind":"viewer","name":"A"}}]}"""
        assertEquals(RemoteCommand.DeviceAudience("profile:a", "viewer", "A"), RemoteCommand.parse(list, "tv"))
        assertNull(RemoteCommand.parse(list, "missing"))
        assertEquals(RemoteCommand.DeviceAudience(null, null, null), RemoteCommand.parse(list, "other"))
        val stop = JSONObject("""{"type":"playback_control","target_device_id":"tv","action":"stop"}""")
        assertTrue(requireNotNull(RemoteCommand.parse(stop.toString(), "tv")).matches("profile:a"))
        stop.put("viewer_id", "profile:b")
        assertFalse(requireNotNull(RemoteCommand.parse(stop.toString(), "tv")).matches("profile:a"))
    }

    @Test
    fun optimisticPrefsKeepNewerBroadcastsAndRepeatsWithoutSharingDeviceOptions() {
        val device = PlaybackSettings(audioOutput = AudioOutputSetting.HDMI_EARC, matchFrameRate = true)
        val prefs = ViewerPlaybackPrefs(device, CaptionSettings(), guest = false)
        prefs.adopt(JSONObject("""{"rev":3,"audio_lang":"en","subtitle_lang":"ja","match_frame_rate":false}"""))
        assertTrue(prefs.playback(device).matchFrameRate)
        assertEquals(SubtitleLanguagePref.JA, prefs.captions(false).language)
        prefs.change(prefs.playback(device).copy(audioLang = AudioLanguagePref.FR, audioOutput = AudioOutputSetting.AUTO))
        val first = requireNotNull(prefs.nextPatch())
        assertEquals(1, first.length())
        assertEquals("fr", first.getString("audio_lang"))
        prefs.change(prefs.playback(device).copy(seekStep = SeekStep.S10))
        prefs.change(prefs.playback(device).copy(seekStep = SeekStep.S30))
        assertNull(prefs.nextPatch())
        prefs.adopt(JSONObject("""{"rev":5,"audio_lang":"es","seek_step_secs":15}"""))
        assertEquals(AudioLanguagePref.FR, prefs.playback(device).audioLang)
        prefs.finish(first, JSONObject("""{"rev":4,"audio_lang":"fr"}"""))
        assertEquals(AudioLanguagePref.ES, prefs.playback(device).audioLang)
        assertEquals(SeekStep.S30, prefs.playback(device).seekStep)
        val second = requireNotNull(prefs.nextPatch())
        assertEquals(1, second.length())
        assertEquals(30, second.getInt("seek_step_secs"))
        prefs.finish(second, null)
        assertEquals(SeekStep.S15, prefs.playback(device).seekStep)
        val guest = ViewerPlaybackPrefs(device, CaptionSettings(), guest = true)
        guest.change(device.copy(audioLang = AudioLanguagePref.JA))
        guest.adopt(JSONObject("""{"rev":1,"audio_lang":"original"}"""))
        assertEquals(AudioLanguagePref.JA, guest.playback(device).audioLang)
        assertNull(guest.nextPatch())
    }

    @Test
    fun blurFallbackKeyScopesPerProfileAndExcludesGuestAndLegacyScopes() {
        val a = ViewerScope("http://brain.local:8080", "fp-1", "tv-1", "profile:a")
        val household1 = ViewerScope("http://brain.local:8080", "fp-1", "tv-1", ViewerScope.HOUSEHOLD)
        val household2 = ViewerScope("http://other.local:8080", "fp-2", "tv-1", ViewerScope.HOUSEHOLD)
        val guest = ViewerScope("http://brain.local:8080", "fp-1", "tv-1", "guest")
        val tempViewer = ViewerScope("http://brain.local:8080", "fp-1", "tv-1", "viewer:pat")
        val legacy = ViewerScope("http://brain.local:8080", "fp-1", "tv-1", null)

        val keyA = requireNotNull(ViewerPlaybackPrefs.blurFallbackPrefKey(a))
        val keyHousehold1 = requireNotNull(ViewerPlaybackPrefs.blurFallbackPrefKey(household1))
        val keyHousehold2 = requireNotNull(ViewerPlaybackPrefs.blurFallbackPrefKey(household2))
        assertNotEquals(keyA, keyHousehold1)
        assertNotEquals(keyHousehold1, keyHousehold2)
        assertNull(ViewerPlaybackPrefs.blurFallbackPrefKey(guest))
        assertNull(ViewerPlaybackPrefs.blurFallbackPrefKey(tempViewer))
        assertNull(ViewerPlaybackPrefs.blurFallbackPrefKey(legacy))

        // Rev-only older-Brain reply preserves patched blur_unwatched_episodes even if edited before initial GET.
        val prefs = ViewerPlaybackPrefs(PlaybackSettings(), CaptionSettings(), guest = false)
        prefs.change(PlaybackSettings(blurUnwatchedEpisodes = true))
        val patch = requireNotNull(prefs.nextPatch())
        assertTrue(patch.getBoolean(ViewerPlaybackPrefs.BLUR_FIELD))
        prefs.finish(patch, JSONObject("""{"rev":2,"audio_lang":"original"}"""))
        assertTrue(prefs.playback(PlaybackSettings()).blurUnwatchedEpisodes)
        assertFalse(prefs.isServerSupported(ViewerPlaybackPrefs.BLUR_FIELD))
    }
}
