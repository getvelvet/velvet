package tv.getvelvet

import android.content.Intent
import android.net.Uri
import android.os.Looper
import android.view.KeyEvent
import android.view.ViewGroup
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.extractor.avi.AviExtractor
import androidx.media3.extractor.mkv.MatroskaExtractor
import androidx.media3.extractor.mp3.Mp3Extractor
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okhttp3.mockwebserver.SocketPolicy
import org.json.JSONArray
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.android.controller.ActivityController
import org.robolectric.annotation.Config
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

/**
 * What the shell tells the engine when things fail, get cancelled or end: the real activity
 * against a fake brain, with a recording engine in place of the native one.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], qualifiers = "w960dp-h540dp-land-xhdpi")
class ShellSeamTest {
    private class RecordingEngine : EngineLink {
        val dpads = CopyOnWriteArrayList<DpadAction>()
        val streams = CopyOnWriteArrayList<JSONObject>()
        val feeds = CopyOnWriteArrayList<Pair<String, Boolean>>()
        val series = CopyOnWriteArrayList<String>()
        val homes = CopyOnWriteArrayList<JSONObject>()
        @Volatile var playback: VelvetEngineView.PlaybackState? = null
        val playbackStates = CopyOnWriteArrayList<VelvetEngineView.PlaybackState>()
        val playbackEvents = CopyOnWriteArrayList<String>()
        @Volatile var trailerStops = 0
        val subtitleSettings = CopyOnWriteArrayList<Triple<String, String, String>>()
        val navSounds = CopyOnWriteArrayList<String>()

        override fun sendDpad(action: DpadAction) {
            dpads += action
        }

        /** Whether each of [homes] came marked as one the Brain had not confirmed. */
        val homesCached = CopyOnWriteArrayList<Boolean>()

        override fun setHomeJson(json: String) {
            homes += JSONObject(json)
            homesCached += false
        }

        override fun setCachedHomeJson(json: String) {
            homes += JSONObject(json)
            homesCached += true
        }

        override fun setStreamsJson(json: String) {
            streams += JSONObject(json)
        }

        val feedGens = CopyOnWriteArrayList<Int>()

        override fun setFeedJson(json: String, append: Boolean, gen: Int) {
            feedGens += gen
            feeds += json to append
        }

        override fun setDiscoveryJson(json: String) = Unit

        val libraryFacets = CopyOnWriteArrayList<String>()

        override fun setLibraryFacetsJson(json: String) {
            libraryFacets += json
        }

        val collections = CopyOnWriteArrayList<Pair<String, Int>>()
        val extras = CopyOnWriteArrayList<Pair<String, Int>>()

        override fun setCollectionJson(json: String, gen: Int) {
            collections += json to gen
        }

        override fun setExtrasJson(json: String, gen: Int) {
            extras += json to gen
        }

        override fun setSeriesJson(json: String) {
            series += json
        }

        val pairings = CopyOnWriteArrayList<String>()
        val resumePrompts = CopyOnWriteArrayList<JSONObject>()
        val playbackQueues = CopyOnWriteArrayList<JSONObject>()
        val overlayNeedsArt = CopyOnWriteArrayList<Boolean>()

        override fun setPairingJson(json: String) {
            pairings += json
        }

        override fun setResumePromptJson(json: String): Boolean {
            resumePrompts += JSONObject(json)
            return true
        }

        override fun setPlaybackQueueJson(json: String) {
            playbackEvents += "queue"
            playbackQueues += JSONObject(json)
        }

        override fun setPlaybackOverlayNeedsArt(needsArt: Boolean) {
            overlayNeedsArt += needsArt
        }

        override fun setPlaybackState(state: VelvetEngineView.PlaybackState) {
            playbackEvents += "state"
            playback = state
            playbackStates += state
        }

        override fun setSubtitleSettings(style: String, size: String, streamStyling: String) {
            subtitleSettings += Triple(style, size, streamStyling)
        }

        val settingsJsons = CopyOnWriteArrayList<JSONObject>()
        val historyActions = CopyOnWriteArrayList<JSONObject>()

        override fun setNavSound(sound: String) {
            navSounds += sound
        }

        override fun setSettingsJson(json: String) {
            settingsJsons += JSONObject(json)
        }

        override fun setHistoryActionJson(json: String) {
            historyActions += JSONObject(json)
        }

        val connections = CopyOnWriteArrayList<JSONObject>()
        val walls = CopyOnWriteArrayList<JSONObject>()

        override fun setConnectionsJson(json: String) {
            connections += JSONObject(json)
        }

        override fun setConnectionWallJson(json: String) {
            walls += JSONObject(json)
        }

        override fun notifyTrailerStopped() {
            trailerStops++
        }

        val playbackInfos = CopyOnWriteArrayList<JSONObject>()

        override fun setPlaybackInfoJson(json: String) {
            playbackInfos += JSONObject(json)
        }

        override fun uploadTexture(key: String, art: DecodedArt, priority: Boolean) = emptyList<String>()
    }

    private val server = MockWebServer()
    private val identity = TestBrainIdentity()
    private val requests = CopyOnWriteArrayList<Pair<String, String>>()
    private val prefetchHeaders = CopyOnWriteArrayList<Pair<String, String?>>()
    private val engine = RecordingEngine()
    private lateinit var controller: ActivityController<MainActivity>
    private lateinit var activity: MainActivity

    @Volatile private var staleMediaReply: () -> MockResponse = { json("{}") }
    @Volatile private var serverSocket: WebSocket? = null
    @Volatile private var resolveReply: () -> MockResponse = { json("""{"candidates":[]}""") }
    private val supplierRequests = CopyOnWriteArrayList<Pair<String, String?>>()
    @Volatile private var stageReply: () -> MockResponse = { json(pinStage().toString()) }
    @Volatile private var playStreamReply: (String) -> MockResponse = { json("""{"url":"${server.url("/movie.mp4")}"}""") }
    @Volatile private var segmentsReply: () -> MockResponse = { MockResponse().setResponseCode(404) }
    @Volatile private var pairingReply: () -> MockResponse = {
        json("""{"brain_name":"Test Brain","pair_code":"482913","remote_url":"http://192.168.1.50:7420/remote"}""")
    }
    @Volatile private var homeReply: () -> MockResponse = { json(HOME) }
    @Volatile private var series7Reply: () -> MockResponse = { json(SERIES) }
    @Volatile private var seasonTwoReply: () -> MockResponse = { json(SEASON_TWO) }
    /** The playing show's queue data: empty (no known next episode) unless a test opts in. */
    @Volatile private var series1Reply: () -> MockResponse = { json("{}") }
    @Volatile private var series1SeasonThreeReply: () -> MockResponse = { json("{}") }
    @Volatile private var progressReply: () -> MockResponse = { json("{}") }
    @Volatile private var historyRemoveReply: (String) -> MockResponse = { body ->
        val mediaId = JSONObject(body).optString("media_id", "")
        json("""{"removal_id":"rem-1","media_id":"$mediaId","removed_rows":5}""")
    }
    @Volatile private var historyRestoreReply: (String) -> MockResponse = { body ->
        val removalId = JSONObject(body).optString("removal_id", "")
        json("""{"removal_id":"$removalId","media_id":"series:7","restored_rows":5,"latest_progress":null}""")
    }
    @Volatile private var feedReply: ((String) -> MockResponse?)? = null
    @Volatile private var worksReply: ((String) -> MockResponse)? = null
    @Volatile private var facetsReply: (String?) -> MockResponse = { json("""{"section":"$it"}""") }
    @Volatile private var folderReply: () -> MockResponse = { json(FOLDER) }
    @Volatile private var filmReply: () -> MockResponse = { json("{}") }
    @Volatile private var searchReply: () -> MockResponse = { json("[]") }
    @Volatile private var recallReply: () -> MockResponse = { json("{}") }
    @Volatile private var household: Household? = null

    private data class ScopedRequest(val route: String, val device: String?, val viewer: String?, val body: String)

    /** Opt in after the legacy boot so the recording engine observes the entire handshake. */
    private inner class Household(@Volatile var active: String) {
        @Volatile var selectError: String? = null
        @Volatile var intercept: ((ScopedRequest) -> MockResponse?)? = null
        val log = CopyOnWriteArrayList<ScopedRequest>()
        @Volatile var roster = listOf("household" to "Everyone", "profile:a" to "Ada", "profile:b" to "Bo", "guest" to "Guest")

        fun profiles(): MockResponse {
            val rows = roster.joinToString(",") { (id, name) -> """{"id":"$id","name":"$name","avatar":"moon"}""" }
            return json("""{"profiles":[$rows],"active_id":"$active","default_id":"household"}""")
        }

        fun respond(request: RecordedRequest): MockResponse? {
            val call = ScopedRequest(
                "${request.method} ${request.path.orEmpty().substringBefore('?')}",
                request.getHeader("X-Velvet-Device"), request.getHeader("X-Velvet-Profile"),
                request.body.clone().readUtf8(),
            )
            log += call
            intercept?.invoke(call)?.let { return it }
            return when (call.route) {
                "GET /api/v1/profiles" -> {
                    if (request.requestUrl?.queryParameter("device_id") != activity.currentProfile.deviceId) {
                        return MockResponse().setResponseCode(400)
                    }
                    profiles()
                }
                "POST /api/v1/profiles/select" -> {
                    selectError?.let { return json("""{"error":"$it"}""").setResponseCode(409) }
                    active = JSONObject(call.body).getString("profile_id")
                    profiles()
                }
                "GET /api/v1/home" -> json(JSONObject(HOME).put("owner", call.viewer).toString())
                "GET /api/v1/playback/prefs" -> {
                    val lang = if (call.viewer == "profile:a") "ja" else "fr"
                    json("""{"rev":1,"audio_lang":"$lang","subtitle_lang":"es"}""")
                }
                "POST /api/v1/playback/prefs" -> json(JSONObject(call.body).put("rev", 2).toString())
                "GET /api/v1/radar" -> json("""{"items":[{"media_id":"movie:1","mode":"copy","summary":"${call.viewer}","newly_ready":false}]}""")
                "POST /api/v1/radar" -> json("""{"items":[]}""")
                else -> null
            }
        }
    }

    private fun withProfiles(active: String = "profile:a"): Household {
        val room = Household(active)
        household = room
        command("""{"cmd":"reconnect_brain"}""")
        awaitViewer(active)
        await("connected room socket") { engine.settingsJsons.lastOrNull()?.optBoolean("brain_socket_open") == true }
        return room
    }

    private fun awaitViewer(id: String) {
        val radarExpected = id == "household" || id.startsWith("profile:")
        await("profile $id with scoped Home, playback preferences and eligible Radar") {
            val actions = engine.historyActions
            val expectedAudio = if (id == "profile:a") "ja" else "fr"
            actions.lastOrNull { it.optString("action") == "profiles" }?.optString("active_id") == id &&
                engine.homes.lastOrNull()?.optString("owner") == id &&
                engine.settingsJsons.lastOrNull()?.optString("audio_lang") == expectedAudio &&
                (!radarExpected || actions.lastOrNull { it.optString("action") == "radar" }
                    ?.optJSONArray("items")?.optJSONObject(0)?.optString("summary") == id)
        }
    }

    private fun selectProfile(from: String, to: String, stop: Boolean = false) {
        command("""{"cmd":"select_profile","expected_profile_id":"$from","profile_id":"$to","stop_playback":$stop}""")
    }

    private fun json(body: String) = MockResponse().setHeader("Content-Type", "application/json").setBody(body)

    @Before
    fun boot() {
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty().removeSuffix("&split_specials=1").removeSuffix("?inline_specials=1")
                household?.respond(request)?.let { return it }
                if (path.startsWith("/api/v1/profiles?")) return MockResponse().setResponseCode(404)
                if (path == "/ws/remote") {
                    return MockResponse().withWebSocketUpgrade(object : WebSocketListener() {
                        override fun onOpen(webSocket: WebSocket, response: Response) {
                            serverSocket = webSocket
                        }

                        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                            webSocket.close(1000, null)
                        }
                    })
                }
                if (path == "/api/v1/identity/challenge") {
                    return identity.challenge(request.body.readUtf8(), requireAuth = false)
                }
                if (path.startsWith("/supplier")) supplierRequests += path to request.getHeader("X-Test")
                val bodyText = request.body.readUtf8()
                requests += "${request.method} $path" to bodyText
                prefetchHeaders += "${request.method} $path" to request.getHeader(VelvetBrainClient.PREFETCH_HEADER)
                return when {
                    path == "/api/v1/discovery" -> json("""{"categories":[]}""")
                    path == "/api/v1/home" -> homeReply()
                    path == "/api/v1/pairing" -> pairingReply()
                    path.startsWith("/api/v1/library/facets") -> facetsReply(request.requestUrl?.queryParameter("section"))
                    path == "/api/v1/library/collection/collection:local:trips" -> folderReply()
                    path == "/api/v1/media/movie:77" -> filmReply()
                    path.startsWith("/api/v1/search") -> searchReply()
                    path.startsWith("/api/v1/recall") -> recallReply()
                    path == "/api/v1/media/movie:693134/connections" -> json(
                        """[{"role":"directed_by","kind":"person","id":"tmdb:person:137427","name":"Denis Villeneuve","titles":6},
                        {"role":"scored_by","kind":"person","id":"tmdb:person:947","name":"Hans Zimmer","titles":3}]""",
                    )
                    path.startsWith("/api/v1/connections/person/tmdb:person:947") -> json(
                        """{"role":"scored_by","kind":"person","id":"tmdb:person:947","name":"Hans Zimmer",
                        "enriched":${!path.contains("local=1")},"total":1,"watched":0,
                        "items":[{"id":"movie:693134","kind":"movie","title":"Dune: Part Two","poster_path":"/art/d2.jpg"}]}""",
                    )
                    path == "/api/v1/streams/resolve" -> resolveReply()
                    path == "/api/v1/pins/71/clear" -> MockResponse().setResponseCode(204)
                    path == "/api/v1/pins/71/resolve?stage_for_play=true" -> stageReply()
                    path == "/api/v1/streams/play" -> playStreamReply(bodyText)
                    path.startsWith("/split.mp4") -> MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE)
                    path == "/api/v1/media/movie:444" -> staleMediaReply()
                    path == "/api/v1/progress" -> progressReply()
                    path == "/api/v1/watched" -> json("""{"ok":true,"watched":${JSONObject(bodyText).getBoolean("watched")},"updated":1}""")
                    path == "/api/v1/history/remove" -> historyRemoveReply(bodyText)
                    path == "/api/v1/history/restore" -> historyRestoreReply(bodyText)
                    path == "/api/v1/media/series:1" -> json(
                        """{"id":"series:1","kind":"series","title":"Playing Show","ids":{"tmdb":1}}""",
                    )
                    path == "/api/v1/media/series:7" -> json(
                        """{"id":"series:7","kind":"series","title":"The Show","ids":{"tmdb":7}}""",
                    )
                    path == "/api/v1/series/1" -> series1Reply()
                    path == "/api/v1/series/1/season/3" -> series1SeasonThreeReply()
                    path == "/api/v1/series/7" -> series7Reply()
                    path == "/api/v1/series/204" -> MockResponse().setResponseCode(204)
                    path == "/api/v1/series/7/season/3" -> json(
                        """{"media_id":"series:7","tmdb_id":7,"season":3,"episodes":[{"season":3,"episode":1}]}""",
                    )
                    path.startsWith("/api/v1/works/") && worksReply != null -> worksReply!!(path)
                    path == "/api/v1/works/71" -> json(
                        """{"work_id":71,"item":{"id":"work:71","kind":"anime","title":"Show"},
                            "spine":[{"work_id":71},{"work_id":72},{"work_id":73}],
                            "units":[{"unit":1},{"unit":2}]}""",
                    )
                    path.startsWith("/api/v1/works/72/units?") -> seasonTwoReply()
                    path.startsWith("/api/v1/works/73/units?") -> json("""{"units":[{"unit":1}]}""")
                    path == "/api/v1/series/7/season/2" -> seasonTwoReply()
                    path.startsWith("/api/v1/series/") && path.endsWith("/segments") -> segmentsReply()
                    // A movie that stays buffering for as long as the test runs.
                    path == "/supplier.mp4" -> MockResponse().setResponseCode(302)
                        .setHeader("Location", server.url("/supplier-hop.mp4"))
                    path == "/supplier-hop.mp4" -> MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE)
                    path == "/movie.mp4" -> MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE)
                    path.startsWith("/api/v1/feed/") -> feedReply?.invoke(path) ?: MockResponse().setResponseCode(500)
                    path == "/api/v1/series/500" ||
                        path.startsWith("/api/v1/series/500/") || path.startsWith("/api/v1/trailer/") ->
                        MockResponse().setResponseCode(500)
                    else -> json("{}")
                }
            }
        }
        server.start()
        controller = Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
        ).setup()
        activity = controller.get()
        val root = activity.findViewById<ViewGroup>(android.R.id.content).getChildAt(0) as ViewGroup
        await("verified Brain boot") {
            val fallback = (0 until root.childCount)
                .firstNotNullOfOrNull { root.getChildAt(it) as? VelvetFallbackView }
            saw("GET /api/v1/discovery") && fallback?.state?.library != null && fallback.state.pairCode != null
        }
        activity.engine = engine
    }

    @After
    fun tearDown() {
        runCatching { controller.pause().stop().destroy() }
        runCatching { server.shutdown() }
    }

    private fun await(what: String, condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 15_000
        while (!condition()) {
            check(System.currentTimeMillis() < deadline) { "Timed out waiting for $what; saw ${requests.map { it.first }}" }
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(5)
        }
        shadowOf(Looper.getMainLooper()).idle()
    }

    private fun settle() {
        repeat(12) {
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(10)
        }
    }

    private fun saw(request: String) = requests.any { it.first == request }

    private fun command(json: String) = activity.onEngineCommand(json)

    private fun remote(action: DpadAction) = activity.onRemoteCommand(RemoteCommand.Dpad(action))

    private val playback: VelvetPlaybackController
        get() = MainActivity::class.java.getDeclaredField("playback").run {
            isAccessible = true
            get(activity) as VelvetPlaybackController
        }

    private fun resolveBodies() =
        requests.filter { it.first == "POST /api/v1/streams/resolve" }.map { JSONObject(it.second) }

    private fun playEpisode() {
        resolveReply = ::playableResolve
        command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5}""")
        await("playback") { engine.playback?.playing == true }
        requests.clear()
        resolveReply = { json("""{"candidates":[]}""") }
    }

    // ---- Household viewers and Release Radar -----------------------------------------------

    @Test
    fun householdLookupMustSucceedBeforeHomeAndOnly404EnablesTheLegacyPath() {
        val room = Household("profile:a")
        household = room
        room.intercept = { call ->
            if (call.route == "GET /api/v1/profiles") json("""{"profiles":[],"active_id":"profile:a","default_id":"household"}""")
            else null
        }
        command("""{"cmd":"reconnect_brain"}""")
        await("bad roster rejected") {
            engine.settingsJsons.lastOrNull()?.optString("brain_error") == "Could not load TV profiles"
        }
        assertTrue(room.log.none { it.route.endsWith("/home") || it.route.endsWith("/radar") })
        assertTrue(engine.homes.isEmpty())
        room.intercept = null
        command("""{"cmd":"reconnect_brain"}""")
        awaitViewer("profile:a")
        room.log.clear()
        engine.historyActions.clear()
        room.intercept = { call ->
            when (call.route) {
                "GET /api/v1/profiles" -> MockResponse().setResponseCode(404)
                "GET /api/v1/home" -> json("""{"rails":[],"owner":"legacy"}""")
                else -> null
            }
        }
        command("""{"cmd":"reconnect_brain"}""")
        await("legacy Home") { engine.homes.lastOrNull()?.optString("owner") == "legacy" }
        val reset = engine.historyActions.single()
        assertEquals("profiles", reset.getString("action"))
        assertTrue(reset.getBoolean("reset"))
        assertFalse(reset.getBoolean("ok"))
        assertNull(room.log.single { it.route == "GET /api/v1/home" }.viewer)
        assertTrue(room.log.none { it.route.endsWith("/radar") || it.route.endsWith("/playback/prefs") })
    }

    @Test
    fun householdSelectionRequiresConfirmationAndReconcilesStaleRoomWithoutRetrying() {
        val room = withProfiles()
        val device = activity.currentProfile.deviceId
        val roster = engine.historyActions.first { it.optString("action") == "profiles" }
        assertEquals("profile:a", roster.getString("active_id"))
        assertFalse(roster.getJSONArray("profiles").getJSONObject(1).has("avatar"))
        assertEquals("es", engine.settingsJsons.last().getString("sub_lang"))
        for (route in listOf("GET /api/v1/home", "GET /api/v1/playback/prefs", "GET /api/v1/radar")) {
            val request = room.log.first { it.route == route }
            assertEquals(device, request.device)
            assertEquals("profile:a", request.viewer)
        }
        assertTrue(room.log.filter { it.route == "GET /api/v1/household/prefs" || it.route == "GET /api/v1/pairing" }
            .all { it.device == null && it.viewer == null })

        room.selectError = "playback_active"
        selectProfile("profile:a", "profile:b")
        await("stop confirmation") { engine.historyActions.any { it.optBoolean("confirm_stop") } }
        assertEquals("profile:a", room.active)
        val first = room.log.single { it.route == "POST /api/v1/profiles/select" }
        assertEquals(device, first.device)
        assertEquals("profile:a", first.viewer)
        val body = JSONObject(first.body)
        assertFalse(body.getBoolean("stop_playback"))
        assertEquals(device, body.getString("device_id"))
        assertEquals("profile:a", body.getString("expected_profile_id"))
        assertFalse(body.has("cmd"))
        room.selectError = null
        selectProfile("profile:a", "profile:b", stop = true)
        awaitViewer("profile:b")
        val second = room.log.last { it.route == "POST /api/v1/profiles/select" }
        assertTrue(JSONObject(second.body).getBoolean("stop_playback"))
        room.active = "household"
        room.selectError = "profile_changed"
        selectProfile("profile:b", "profile:a")
        awaitViewer("household")
        assertEquals(3, room.log.count { it.route == "POST /api/v1/profiles/select" })
    }

    @Test
    fun householdBroadcastsAffectOnlyTheirViewerAndGuestDoesNotWrite() {
        val room = withProfiles()
        room.log.clear()
        engine.historyActions.clear()
        remoteWire("""{"type":"saved_changed","media_id":"movie:1","saved":true}""")
        remoteWire("""{"type":"saved_changed","viewer_id":"profile:b","media_id":"movie:1","saved":true}""")
        remoteWire("""{"type":"watch_progress","viewer_id":"profile:b","progress":{"media_id":"movie:1"}}""")
        remoteWire("""{"type":"playback_prefs","viewer_id":"profile:b","rev":7,"audio_lang":"en"}""")
        remoteWire("""{"type":"radar_changed","viewer_id":"profile:b"}""")
        assertNull(RemoteCommand.parse("""{"type":"radar_changed"}""", "fixture-tv"))
        remoteWire("""{"type":"history_removed","media_id":"movie:1"}""")
        settle()
        assertTrue(engine.historyActions.isEmpty())
        assertTrue(room.log.none { it.route.endsWith("/home") || it.route.endsWith("/radar") })
        assertEquals("ja", engine.settingsJsons.last().getString("audio_lang"))
        remoteWire("""{"type":"playback_prefs","viewer_id":"profile:a","rev":3,"audio_lang":"es"}""")
        assertEquals("es", engine.settingsJsons.last().getString("audio_lang"))
        remoteWire("""{"type":"saved_changed","viewer_id":"profile:a","media_id":"movie:1","saved":true}""")
        await("Saved event and fresh Radar") { engine.historyActions.size == 2 }
        assertEquals("external_saved", engine.historyActions.first().getString("action"))
        assertEquals("radar", engine.historyActions.last().getString("action"))

        room.active = "guest"
        remoteWire("""{"type":"device_list","devices":[{"device_id":"fixture-tv","audience":{"kind":"guest"}}]}""")
        awaitViewer("guest")
        assertTrue(room.log.none { it.viewer == "guest" && it.route.endsWith("/radar") })
        room.log.clear()
        engine.historyActions.clear()
        command("""{"cmd":"set_saved","media_id":"movie:1","saved":true}""")
        command("""{"cmd":"set_radar","media_id":"movie:1","mode":"copy","kind":"movie","title":"Movie"}""")
        command("""{"cmd":"set_playback_settings","audio_lang":"en"}""")
        assertEquals("en", engine.settingsJsons.last().getString("audio_lang"))
        assertEquals(listOf("set_saved", "radar"), engine.historyActions.map { it.getString("action") })
        assertTrue(engine.historyActions.none { it.getBoolean("ok") })
        playStreamReply = {
            json("""{"url":"${server.url("/movie.mp4")}","lease_id":"temporary","playback_id":"guest-session"}""")
        }
        playEpisode()
        val guestSession = requireNotNull(playback.session)
        assertEquals("guest-session", guestSession.brainPlaybackId)
        val registration = room.log.single { it.route == playRequest }
        assertEquals("guest", registration.viewer)
        assertEquals("one", JSONObject(registration.body).getString("stream_id"))
        activity.onMediaClosing(guestSession, 120.0, 360.0, ended = false)
        activity.onPlaybackError(VelvetPlaybackController.Mode.MEDIA, "decoder", guestSession, 4001)
        fun stopped() = room.log.firstOrNull { it.route == "POST /api/v1/progress" && JSONObject(it.body).optBoolean("playback_stopped") }
        await("Guest lease stop") { stopped() != null }
        val stop = JSONObject(requireNotNull(stopped()).body)
        assertEquals("guest", stop.getString("viewer_id"))
        assertEquals("temporary", stop.getString("lease_id"))
        assertEquals("guest-session", stop.getString("playback_id"))
        assertTrue(stop.getBoolean("playback_stopped"))
        assertFalse(stop.getBoolean("watched"))
        assertFalse(stop.has("watched_secs"))
        assertNull(guestSession.context?.item?.optJSONObject("progress"))
        assertTrue(room.log.none {
            it.route in setOf("POST /api/v1/watched", "POST /api/v1/saved", "POST /api/v1/radar",
                "POST /api/v1/playback/outcome", "POST /api/v1/playback/prefs")
        })
        assertEquals("guest", room.log.first { it.route == "POST /api/v1/streams/resolve" }.viewer)
        selectProfile("guest", "profile:a")
        awaitViewer("profile:a")
        assertNull(playback.session)
    }

    @Test
    fun householdGuestRenewsAndReleasesAStreamLeaseWithoutADurationOrPlaybackId() {
        val room = withProfiles("guest")
        playStreamReply = { json("""{"url":"${server.url("/movie.mp4")}","lease_id":"transient"}""") }
        playEpisode()
        val session = requireNotNull(playback.session)
        room.log.clear()
        fun progress() = room.log.filter { it.route.endsWith("/progress") }.map { JSONObject(it.body) }
        org.robolectric.shadows.ShadowSystemClock.advanceBy(java.time.Duration.ofSeconds(16))
        activity.onPlaybackChanged()
        await("heartbeat during buffering") { progress().any { !it.optBoolean("playback_stopped") } }
        val beat = progress().first()
        assertEquals("transient", beat.getString("lease_id"))
        assertEquals("guest", beat.getString("viewer_id"))
        assertFalse(beat.has("playback_id"))
        activity.onMediaClosing(session, 0.0, 0.0, ended = false, firstFrameRendered = false)
        await("lease-only stop") { progress().any { it.optBoolean("playback_stopped") } }
        assertTrue(progress().none { it.getBoolean("watched") })
        assertTrue(progress().none { it.has("watched_secs") })
        assertTrue(room.log.none { it.route.endsWith("/home") || it.route.endsWith("/outcome") })
        assertNull(session.context?.item?.optJSONObject("progress"))
    }

    private fun withProgressClock(
        firstFrameRendered: Boolean = true,
        atMs: Long = 40_000L,
        durationMs: Long = 120_000L,
        run: ((Long) -> Unit) -> Unit,
    ) {
        // Keep the real registered item, but drive its clock without a codec or network video.
        val original = exoPlayer
        var positionMs = atMs
        val player = object : androidx.media3.exoplayer.ExoPlayer by original {
            override fun getCurrentPosition() = positionMs
            override fun getDuration() = durationMs
            override fun getPlaybackState() = Player.STATE_READY
            override fun getPlayWhenReady() = true
            override fun isPlaying() = true
        }
        val field = VelvetPlaybackController::class.java.getDeclaredField("player").apply { isAccessible = true }
        field.set(playback, player)
        try {
            VelvetPlaybackController::class.java.getDeclaredField("videoVisible")
                .apply { isAccessible = true }.setBoolean(playback, firstFrameRendered)
            fun advance(ms: Long) {
                positionMs += ms
                org.robolectric.shadows.ShadowSystemClock.advanceBy(java.time.Duration.ofMillis(ms))
            }
            run(::advance)
        } finally {
            field.set(playback, original)
        }
    }

    @Test
    fun advancingAnEpisodeKeepsTheMarkAndCreditsViewingWhileResolving() {
        val room = withProfiles()
        playStreamReply = {
            json("""{"url":"${server.url("/movie.mp4")}","playback_id":"episode-five","lease_id":"reserve"}""")
        }
        knownSuccessor()
        playEpisode()
        awaitKnownSuccessor()
        val release = CountDownLatch(1)
        resolveReply = {
            release.await(5, TimeUnit.SECONDS)
            playableResolve()
        }
        fun reports() = room.log.filter { it.route == "POST /api/v1/progress" }.map { JSONObject(it.body) }
            .filter { it.optString("playback_id") == "episode-five" }
        try {
            withProgressClock { advance ->
                repeat(6) { tick ->
                    if (tick > 0) advance(5_000)
                    activity.onPlaybackChanged()
                    shadowOf(Looper.getMainLooper()).idle()
                }
                advance(4_000)
                command(bingeNext(6))
                await("outgoing episode marked at 29 seconds") { reports().any { it.optBoolean("watched") } }
                advance(3_000)
                release.countDown()
                await("next episode adopted") { playback.session?.context?.episode == 6 }
                await("terminal progress retained") { reports().any { it.optBoolean("playback_stopped") } }
            }
        } finally {
            release.countDown()
        }
        val marked = reports().filter { it.getBoolean("watched") }.sortedBy { it.getLong("event_seq") }
        assertEquals(29.0, marked.first().getDouble("watched_secs"), 0.01)
        assertEquals(32.0, marked.last().getDouble("watched_secs"), 0.01)
        assertTrue(marked.last().getBoolean("playback_stopped"))
    }

    @Test
    fun progressKeepsCountingAfterOneSuccessfulOutcomeAndIncludesTheLastPartialTick() {
        val room = withProfiles()
        playStreamReply = {
            json("""{"url":"${server.url("/movie.mp4")}","playback_id":"episode-five","lease_id":"reserve"}""")
        }
        playEpisode()
        withProgressClock { advance ->
            repeat(10) { tick ->
                if (tick > 0) advance(5_000)
                activity.onPlaybackChanged()
                shadowOf(Looper.getMainLooper()).idle()
            }
            advance(500)
            playback.stop()
        }

        fun bodies(route: String) = room.log.filter { it.route == "POST /api/v1/$route" }.map { JSONObject(it.body) }
        await("three heartbeats, stop, and outcome") {
            bodies("progress").size >= 4 && bodies("playback/outcome").isNotEmpty()
        }
        val outcome = bodies("playback/outcome").single()
        assertEquals("ok", outcome.getString("result"))
        assertEquals(30.0, outcome.getDouble("watched_secs"), 0.0)
        val reports = bodies("progress").sortedBy { it.getLong("event_seq") }
        assertTrue(reports.all { it.getString("playback_id") == "episode-five" && it.getString("lease_id") == "reserve" })
        assertEquals(listOf(15.0, 30.0, 45.0, 45.5), reports.map { it.getDouble("watched_secs") })
        assertTrue(reports.last().getBoolean("playback_stopped"))
        assertEquals(85.5, reports.last().getDouble("position_secs"), 0.0)
    }

    @Test
    fun phoneResumeFromThePreviousViewerCannotStartUnderTheNewViewer() {
        val room = withProfiles()
        val device = activity.currentProfile.deviceId
        fun resume(id: Any) = JSONObject().put("type", "play_media").put("target_device_id", device)
            .put("media_id", "series:1").put("season", 3).put("episode", 5)
            .put("start_secs", 124).put("viewer_id", id).toString()
        val delayed = resume(room.active)
        selectProfile(room.active, "profile:b")
        awaitViewer("profile:b")
        room.log.clear()
        resolveReply = ::playableResolve
        val socket = requireNotNull(serverSocket)
        assertTrue(socket.send(delayed))
        assertTrue(socket.send(resume(JSONObject.NULL)))
        // A later frame on the same socket makes this a deterministic delivery barrier.
        assertTrue(socket.send("""{"type":"playback_prefs","viewer_id":"profile:b","rev":2,"audio_lang":"en"}"""))
        await("Bo's following frame") { engine.settingsJsons.last().optString("audio_lang") == "en" }
        assertTrue(room.log.none { it.route.endsWith("/streams/resolve") || it.route.endsWith("/streams/play") })
        assertNull(playback.session)
        assertTrue(socket.send(resume("profile:b")))
        await("Bo's own Resume") { playback.session?.viewer?.viewerId == "profile:b" }
        assertEquals("profile:b", room.log.single { it.route.endsWith("/streams/resolve") }.viewer)
    }

    @Test
    fun savedChangeFencesPendingHomeAndPersistsThroughAnotherViewer() {
        val room = withProfiles()
        val reading = CountDownLatch(1)
        val gate = CountDownLatch(1)
        engine.homes.clear()
        fun item(home: JSONObject) = home.getJSONArray("rails").getJSONObject(0).getJSONArray("items").getJSONObject(0)
        room.intercept = { call ->
            if (call.route == "GET /api/v1/home") {
                val saved = reading.count == 0L
                reading.countDown()
                gate.await(15, TimeUnit.SECONDS)
                json("""{"owner":"profile:a","rails":[{"id":"popular","section":"movies","title":"Popular",
                    "items":[{"id":"movie:1","kind":"movie","title":"Movie","saved":$saved}]}]}""")
            } else null
        }
        try {
            remoteWire("""{"type":"radar_changed","viewer_id":"profile:a"}""")
            await("an older Home snapshot") { reading.count == 0L }
            remoteWire("""{"type":"saved_changed","viewer_id":"profile:a","media_id":"movie:1","saved":true}""")
        } finally {
            gate.countDown()
        }
        await("Home fetched after the new Save") { engine.homes.isNotEmpty() }
        assertTrue(item(engine.homes.single()).getBoolean("saved"))
        remoteWire("""{"type":"saved_changed","viewer_id":"profile:a","media_id":"movie:1","saved":false}""")
        val live = CountDownLatch(1)
        room.intercept = { call ->
            if (call.route == "GET /api/v1/home" && call.viewer == "profile:a") live.await(15, TimeUnit.SECONDS)
            null
        }
        try {
            selectProfile("profile:a", "profile:b")
            awaitViewer("profile:b")
            selectProfile("profile:b", "profile:a")
            awaitViewer("profile:a")
            assertFalse(item(engine.homes.last()).getBoolean("saved"))
        } finally {
            live.countDown()
        }
    }

    @Test
    fun savedEventsAndRadarEnrollmentExpireRawFeedsAndDetailsIncludingPendingReads() {
        val room = withProfiles()
        val gate = CountDownLatch(1)
        val waiting = CountDownLatch(2)
        fun item(): JSONObject {
            val saved = gate.count == 0L
            waiting.countDown()
            gate.await(15, TimeUnit.SECONDS)
            return JSONObject(SERIES).getJSONObject("item").put("saved", saved)
        }
        feedReply = { json(JSONObject().put("items", org.json.JSONArray().put(item())).toString()) }
        series7Reply = { json(JSONObject(SERIES).put("item", item()).toString()) }
        val feed = ResponseCache.feedKey("popular_tv")
        val series = ResponseCache.seriesKey(7)
        fun load() {
            command("""{"cmd":"load_feed","feed":"popular_tv","page":1,"append":false}""")
            command("""{"cmd":"load_series","tmdb_id":7,"media_id":"series:7"}""")
        }
        try {
            load()
            await("both reads before Saved change") { waiting.count == 0L }
            remoteWire("""{"type":"saved_changed","viewer_id":"profile:a","media_id":"series:7","saved":true}""")
        } finally {
            gate.countDown()
        }
        await("fresh feed and detail") { engine.feeds.isNotEmpty() && engine.series.isNotEmpty() }
        assertTrue(JSONObject(engine.feeds.single().first).getJSONArray("items").getJSONObject(0).getBoolean("saved"))
        assertTrue(JSONObject(engine.series.single()).getJSONObject("item").getBoolean("saved"))
        assertTrue(activity.hasCachedResponse(feed))
        assertTrue(activity.hasCachedResponse(series))
        remoteWire("""{"type":"saved_changed","viewer_id":"profile:a","media_id":"series:7","saved":false}""")
        assertFalse(activity.hasCachedResponse(feed))
        assertFalse(activity.hasCachedResponse(series))
        load()
        await("another cached feed and detail") { activity.hasCachedResponse(feed) && activity.hasCachedResponse(series) }
        command("""{"cmd":"set_radar","media_id":"series:7","title":"Show","kind":"series","mode":"season","season":1}""")
        await("Radar saves the title and invalidates both") {
            room.log.any { it.route == "POST /api/v1/radar" } && !activity.hasCachedResponse(feed) && !activity.hasCachedResponse(series)
        }
        command("""{"cmd":"set_radar","media_id":"series:7","title":"Show","kind":"series","mode":"dismiss",
            "season":1,"revision":"00091"}""")
        await("dismiss") { room.log.count { it.route == "POST /api/v1/radar" } == 2 }
        val dismiss = JSONObject(room.log.last { it.route == "POST /api/v1/radar" }.body)
        assertEquals("00091", dismiss.getString("revision"))
    }

    @Test
    fun queuedPhonePlayIsCancelledByPhysicalStopWhileRosterIsPending() {
        val room = withProfiles("household")
        val reading = CountDownLatch(1)
        val gate = CountDownLatch(1)
        room.intercept = { call ->
            if (call.route == "GET /api/v1/profiles") {
                reading.countDown()
                gate.await(15, TimeUnit.SECONDS)
            }
            null
        }
        room.active = "profile:a"
        try {
            remoteWire("""{"type":"device_list","devices":[{"device_id":"fixture-tv",
                "audience":{"kind":"viewer","profile_id":"profile:a"}}]}""")
            await("announced viewer's roster") { reading.count == 0L }
            remoteWire("""{"type":"play_media","target_device_id":"fixture-tv","media_id":"series:1",
                "season":3,"episode":5,"start_secs":23,"viewer_id":"profile:a"}""")
            assertTrue(activity.dispatchKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_MEDIA_STOP)))
        } finally {
            gate.countDown()
        }
        awaitViewer("profile:a")
        settle()
        assertTrue(room.log.none { it.route.endsWith("/streams/resolve") || it.route == playRequest })
        assertNull(playback.session)
    }

    @Test
    fun queuedPhonePlayWaitsForAnnouncedViewerBeforeRegisteringADirectSource() {
        val room = withProfiles("household")
        val device = activity.currentProfile.deviceId
        val gate = CountDownLatch(1)
        val reading = CountDownLatch(1)
        room.intercept = { call ->
            if (call.route == "GET /api/v1/profiles") {
                reading.countDown()
                gate.await(15, TimeUnit.SECONDS)
            }
            null
        }
        val socket = requireNotNull(serverSocket)
        room.active = "profile:a"
        resolveReply = ::playableResolve
        playStreamReply = {
            json("""{"url":"${server.url("/movie.mp4")}","playback_id":"registered","lease_id":"reserve"}""")
        }
        try {
            assertTrue(socket.send("""{"type":"device_list","devices":[{"device_id":"$device",
                "audience":{"kind":"viewer","profile_id":"profile:a"}}]}"""))
            assertTrue(socket.send("""{"type":"play_media","target_device_id":"$device","media_id":"series:1",
                "season":3,"episode":5,"start_secs":23,"viewer_id":"profile:a"}"""))
            assertTrue(socket.send("""{"type":"playback_prefs","viewer_id":"household","rev":2,"audio_lang":"en"}"""))
            await("Play received while roster is blocked") {
                reading.count == 0L && engine.settingsJsons.last().optString("audio_lang") == "en"
            }
            assertTrue(room.log.none { it.route.endsWith("/streams/resolve") || it.route == playRequest })
        } finally {
            gate.countDown()
        }
        awaitViewer("profile:a")
        await("registered under confirmed viewer") { playback.session?.brainPlaybackId == "registered" }
        val registration = room.log.single { it.route == playRequest }
        assertEquals("profile:a", registration.viewer)
        assertEquals(23.0, JSONObject(registration.body).getDouble("start_secs"), 0.0)
        val session = requireNotNull(playback.session)
        activity.onMediaClosing(session, 100.0, 300.0, ended = false)
        await("registered report") { room.log.any { it.route.endsWith("/progress") } }
        val report = JSONObject(room.log.first { it.route.endsWith("/progress") }.body)
        assertEquals("registered", report.getString("playback_id"))
        assertEquals("profile:a", report.getString("viewer_id"))
        assertEquals(0.0, report.getDouble("watched_secs"), 0.0)
    }

    private fun renameOtherViewer(room: Household, name: String) {
        room.roster = room.roster.map { if (it.first == "profile:b") it.first to name else it }
        remoteWire("""{"type":"profiles_changed"}""")
        await("updated roster with $name") {
            engine.historyActions.lastOrNull { it.optString("action") == "profiles" }?.getJSONArray("profiles")
                ?.objects()?.any { it.getString("name") == name } == true
        }
    }

    private fun namedPick() = remoteWire("""{"type":"play_media","target_device_id":"fixture-tv","viewer_id":"profile:a",
        "media_id":"series:1","season":3,"episode":5,"stream_id":"chosen","start_secs":23}""")

    private fun explicitPick() {
        command("""{"cmd":"fetch_streams","media_id":"series:1","season":3,"episode":5,"request_id":1}""")
        await("manual picker") { engine.streams.isNotEmpty() }
        val id = engine.streams.last().getLong("resolve_id")
        command("""{"cmd":"play_stream","stream_id":"chosen","resolve_id":$id}""")
    }

    private fun duringPlayRegistration(start: (Household) -> Unit, change: (Household) -> Unit): JSONObject {
        val room = withProfiles()
        val gate = CountDownLatch(1)
        resolveReply = {
            val auto = """{"id":"automatic","cached":true,"score":900}"""
            json("""{"auto_play":$auto,"candidates":[$auto,{"id":"chosen","cached":true,"score":700}]}""")
        }
        playStreamReply = {
            gate.await(15, TimeUnit.SECONDS)
            json("""{"url":"${server.url("/movie.mp4")}","playback_id":"registered","lease_id":"launch"}""")
        }
        try {
            start(room)
            await("pending source registration") { room.log.any { it.route == playRequest } }
            change(room)
        } finally {
            gate.countDown()
        }
        val request = room.log.single { it.route == playRequest }
        assertEquals("profile:a", request.viewer)
        return JSONObject(request.body)
    }

    @Test
    fun sameViewerRenamePreservesNamedPickThroughAttachedPrepareAndRegistration() {
        val body = duringPlayRegistration({ room ->
            val gate = CountDownLatch(1)
            room.intercept = { call ->
                if (call.route == "POST /api/v1/streams/resolve") gate.await(15, TimeUnit.SECONDS)
                null
            }
            try {
                command("""{"cmd":"prepare_play","media_id":"series:1","season":3,"episode":5}""")
                await("Prepare Play in flight") { room.log.any { it.route.endsWith("/streams/resolve") } }
                namedPick()
                renameOtherViewer(room, "Robin")
            } finally {
                gate.countDown()
            }
        }) { renameOtherViewer(it, "Bob") }
        await("phone selection starts") { playback.session?.brainPlaybackId == "registered" }
        assertEquals(1, resolveBodies().size)
        assertEquals("chosen", body.getString("stream_id"))
        assertTrue(body.getBoolean("manual_choice"))
        assertEquals(23.0, playback.snapshot().positionSecs, 0.5)
        assertEquals(0, released("launch"))
    }

    @Test
    fun sameViewerRenamePreservesExplicitPickerLaunch() {
        val body = duringPlayRegistration({ explicitPick() }) { renameOtherViewer(it, "Robin") }
        await("TV selection starts") { playback.session?.brainPlaybackId == "registered" }
        assertEquals("chosen", body.getString("stream_id"))
        assertTrue(body.getBoolean("manual_choice"))
        assertEquals(0, released("launch"))
    }

    @Test
    fun sameViewerPolicyChangeStillCancelsAutomaticRegistration() {
        val body = duringPlayRegistration({
            command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5}""")
        }) { remoteWire("""{"type":"profiles_changed"}""") }
        assertFalse(body.has("manual_choice"))
        await("abandoned automatic lease") { released("launch") == 1 }
        assertNull(playback.session)
    }

    @Test
    fun householdSwitchStillCancelsPendingNamedPick() {
        duringPlayRegistration({ namedPick() }) { room ->
            room.active = "profile:b"
            remoteWire("""{"type":"profiles_changed"}""")
            awaitViewer("profile:b")
        }
        await("previous viewer's lease released") { released("launch") == 1 }
        assertNull(playback.session)
    }

    @Test
    fun householdPhysicalStopStillCancelsExplicitPick() {
        duringPlayRegistration({ explicitPick() }) {
            assertTrue(activity.dispatchKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_MEDIA_STOP)))
        }
        await("stopped source lease released") { released("launch") == 1 }
        assertNull(playback.session)
    }

    @Test
    fun sameViewerPolicyAndLanguageChangesInvalidatePreparedAutomaticChoices() {
        val room = withProfiles()
        resolveReply = ::playableResolve
        fun prepare() {
            command("""{"cmd":"prepare_play","media_id":"series:1","season":3,"episode":5}""")
            await("prepared title") { activity.hasPreparedPlay }
        }
        prepare()
        room.intercept = { call ->
            if (call.route == "GET /api/v1/profiles") {
                json("""{"profiles":[{"id":"profile:a","name":"Ada","source_matching":"exact","audio_mode":"dual"}],
                    "active_id":"profile:a","default_id":"profile:a"}""")
            } else null
        }
        remoteWire("""{"type":"device_list","devices":[{"device_id":"fixture-tv",
            "audience":{"kind":"viewer","profile_id":"profile:a"}}]}""")
        await("same id and updated matching") { !activity.hasPreparedPlay }
        prepare()
        remoteWire("""{"type":"playback_prefs","viewer_id":"profile:a","rev":2,"audio_lang":"device_default"}""")
        assertFalse(activity.hasPreparedPlay)
        prepare()
        val locale = java.util.Locale.getDefault().language
        assertEquals(locale, resolveBodies().last().getString("preferred_audio_lang"))
        assertFalse(resolveBodies().last().has("audio_mode"))
        remoteWire("""{"type":"playback_prefs","viewer_id":"profile:a","rev":3,"audio_lang":"original"}""")
        assertFalse(activity.hasPreparedPlay)
        prepare()
        assertFalse(resolveBodies().last().has("preferred_audio_lang"))
        remoteWire("""{"type":"profiles_changed"}""")
        assertFalse(activity.hasPreparedPlay)
        assertEquals(4, resolveBodies().size)
    }

    @Test
    fun sameViewerPolicyChangeDiscardsAnInFlightAutomaticResolve() {
        val room = withProfiles()
        val gate = CountDownLatch(1)
        val entered = CountDownLatch(1)
        resolveReply = {
            entered.countDown()
            gate.await(15, TimeUnit.SECONDS)
            playableResolve()
        }
        try {
            command("""{"cmd":"prepare_play","media_id":"series:1","season":3,"episode":5}""")
            await("old request in flight") { entered.count == 0L }
            remoteWire("""{"type":"profiles_changed"}""")
        } finally {
            gate.countDown()
        }
        settle()
        assertFalse(activity.hasPreparedPlay)
        assertTrue(room.log.none { it.route == playRequest })
        command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5}""")
        await("fresh selection") { playback.session != null }
        assertEquals(2, resolveBodies().size)
    }

    @Test
    fun sameViewerWorkChangeReleasesStagedPlayNextWithoutStoppingTheCurrentEpisode() {
        withProfiles()
        val queue = pinQueue()
        val current = playback.session
        creditsTick(queue)
        awaitStage()
        remoteWire("""{"type":"profiles_changed"}""")
        await("old reservation released") { released("temporary") == 1 }
        assertNull(queue.getPreResolved("work:71", 1, 2))
        assertTrue(current === playback.session)
        resolveReply = ::playableResolve
        commitPin()
        await("new successor") { playback.session?.context?.episode == 2 }
        assertEquals(2, resolveBodies().size)
        assertFalse(JSONObject(requests.single { it.first == playRequest }.second).has("confirm_pre_resolved"))
    }

    @Test
    fun radarChangesAreQuietAndDeferHomeDuringPlayback() {
        val room = withProfiles()
        fun changed() = remoteWire("""{"type":"radar_changed","viewer_id":"profile:a"}""")
        fun fetches(path: String) = room.log.count { it.viewer == "profile:a" && it.route == "GET /api/v1/$path" }
        room.log.clear()
        changed()
        await("Radar and Home updated in browse") { fetches("home") == 1 && fetches("radar") == 1 }
        playEpisode()
        val session = playback.session
        room.log.clear()
        engine.historyActions.clear()
        changed()
        await("fresh Radar while playing") {
            engine.historyActions.lastOrNull()?.optString("action") == "radar" && fetches("radar") == 1
        }
        assertEquals(0, fetches("home"))
        assertTrue(playback.session === session)
        assertTrue(engine.playback?.playing == true)
        activity.onRemoteCommand(RemoteCommand.Control(PlaybackAction.STOP, null))
        await("Home catches up after playback") { fetches("home") > 0 }
    }

    @Test
    fun profileAndWorkLanguagesStayWithTheAllowedRetryButDoNotSurviveViewerSwitch() {
        val room = withProfiles()
        val first = """{"id":"first","cached":true,"score":900}"""
        val manual = """{"id":"manual","cached":true,"score":800}"""
        val allowed = """{"id":"allowed","cached":true,"score":700}"""
        val backup = """{"id":"backup","cached":true,"score":600}"""
        resolveReply = {
            json("""{"audio_mode":"dub","original_language":"ja","preferred_audio_lang":"en",
                "preferred_subtitle_lang":"fr","auto_play":$first,"auto_fallback_indices":[2,3],
                "candidates":[$first,$manual,$allowed,$backup]}""")
        }
        playStreamReply = { body ->
            if (JSONObject(body).getString("stream_id") == "first") MockResponse().setResponseCode(502)
            else json("""{"url":"${server.url("/movie.mp4")}"}""")
        }
        fun play() = command("""{"cmd":"play_media","media_id":"anime:7","season":1,"episode":1}""")
        play()
        await("Ada's permitted fallback") { playback.session != null }
        val old = requireNotNull(playback.session)
        val resolve = room.log.single { it.route == "POST /api/v1/streams/resolve" }
        assertEquals("profile:a", resolve.viewer)
        val request = JSONObject(resolve.body)
        for (key in listOf("audio_mode", "preferred_audio_lang", "preferred_subtitle_lang")) {
            assertFalse("Unexpected override of $key", request.has(key))
        }
        assertEquals("dub", old.context?.resolvedLanguages?.mode)
        assertEquals("en", old.context?.resolvedLanguages?.audio)
        assertEquals("fr", old.context?.resolvedLanguages?.subtitle)
        fun attempts() = room.log.filter { it.route == playRequest }.map { it.viewer to JSONObject(it.body).getString("stream_id") }
        val expected = listOf("profile:a" to "first", "profile:a" to "allowed")
        assertEquals(expected, attempts())
        selectProfile("profile:a", "profile:b", stop = true)
        awaitViewer("profile:b")
        assertFalse(activity.canFallbackFromMediaError())
        resolveReply = {
            val pick = """{"id":"new","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":700}"""
            json("""{"audio_mode":"sub","original_language":"ja","auto_play":$pick,"candidates":[$pick]}""")
        }
        play()
        await("Bo's own selection") { playback.session?.viewer?.viewerId == "profile:b" }
        activity.onPlaybackError(VelvetPlaybackController.Mode.MEDIA, "decoder", old, 4001)
        settle()
        assertEquals("sub", playback.session?.context?.resolvedLanguages?.mode)
        assertEquals(expected + ("profile:b" to "new"), attempts())
    }

    @Test
    fun householdTemporaryViewerKeepsHomeAndCannotUseRadarUntilImport() {
        val id = "viewer:pat smith"
        val room = withProfiles(id)
        val roster = engine.historyActions.last { it.optString("action") == "profiles" }.getJSONArray("profiles")
        assertEquals(id, roster.getJSONObject(roster.length() - 1).getString("id"))
        command("""{"cmd":"set_radar","media_id":"movie:1","mode":"copy","kind":"movie","title":"Movie"}""")
        assertFalse(engine.historyActions.last { it.optString("action") == "radar" }.getBoolean("ok"))
        assertTrue(room.log.none { it.route.endsWith("/radar") })
        selectProfile(id, "profile:a")
        awaitViewer("profile:a")
        assertEquals("profile:a", room.log.single { it.route.endsWith("/radar") }.viewer)
    }

    @Test
    fun householdRadarDiscardsEarlierReadsAndReturnsTargetedMutationResults() {
        val room = withProfiles()
        val gate = CountDownLatch(1)
        val reading = CountDownLatch(1)
        room.intercept = { call ->
            when (call.route) {
                "GET /api/v1/radar" -> if (reading.count > 0) {
                    reading.countDown()
                    gate.await(10, TimeUnit.SECONDS)
                    json("""{"items":[{"media_id":"movie:9","mode":"copy","summary":"stale"}]}""")
                } else null
                "POST /api/v1/radar" -> if (JSONObject(call.body).getString("mode") == "stop") {
                    MockResponse().setResponseCode(503)
                } else null
                else -> null
            }
        }
        engine.historyActions.clear()
        try {
            command("""{"cmd":"load_feed","feed":"saved_movies","page":1,"append":false}""")
            await("Saved Radar read started") { reading.count == 0L }
            command("""{"cmd":"set_radar","media_id":"series:7","mode":"season","kind":"series","season":2,"title":"Show"}""")
            command("""{"cmd":"set_radar","media_id":"movie:9","mode":"stop","kind":"movie","title":"Movie"}""")
            await("both Radar acknowledgements and a fresh read") { engine.historyActions.size >= 3 }
        } finally {
            gate.countDown()
        }
        settle()
        assertEquals(3, engine.historyActions.size)
        val acknowledgements = engine.historyActions.take(2)
        assertEquals(listOf("season", "stop"), acknowledgements.map { it.getString("mode") })
        assertEquals(listOf("series:7", "movie:9"), acknowledgements.map { it.getString("media_id") })
        assertEquals(listOf(true, false), acknowledgements.map { it.getBoolean("ok") })
        val refresh = engine.historyActions.last()
        assertFalse(refresh.has("mode"))
        assertEquals("profile:a", refresh.getJSONArray("items").getJSONObject(0).getString("summary"))
        val writes = room.log.filter { it.route == "POST /api/v1/radar" }
        assertEquals(2, writes.size)
        assertTrue(writes.all { it.viewer == "profile:a" && !JSONObject(it.body).has("cmd") })
        assertEquals(2, JSONObject(writes.first().body).getInt("season"))
    }

    @Test
    fun householdStaleDismissalReconcilesOnceAfterQueuedWritesAndDropsLateResponseAcrossSwitches() {
        val room = withProfiles()
        room.log.clear()
        engine.historyActions.clear()
        val reading = CountDownLatch(1)
        val gate = CountDownLatch(1)
        room.intercept = { call ->
            when {
                call.route == "POST /api/v1/radar" && JSONObject(call.body).getString("mode") == "dismiss" ->
                    json("""{"error":"this arrival has changed or was already dismissed"}""").setResponseCode(409)
                call.route == "GET /api/v1/radar" && reading.count > 0 -> {
                    reading.countDown()
                    gate.await(15, TimeUnit.SECONDS)
                    json("""{"items":[{"media_id":"movie:9","mode":"copy","summary":"stale"}]}""")
                }
                else -> null
            }
        }
        try {
            command("""{"cmd":"set_radar","media_id":"movie:9","mode":"dismiss","revision":"old","kind":"movie","title":"Movie"}""")
            command("""{"cmd":"set_radar","media_id":"movie:2","mode":"stop","kind":"movie","title":"Other movie"}""")
            await("reconciliation GET after stale dismissal and stop") { reading.count == 0L }
            val radar = room.log.filter { it.route.endsWith("/radar") }
            assertEquals(listOf("POST", "POST", "GET"), radar.map { it.route.substringBefore(' ') })
            assertTrue(radar.all { it.viewer == "profile:a" })
            assertEquals(listOf(false, true), engine.historyActions.map { it.getBoolean("ok") })
            selectProfile("profile:a", "profile:b")
            awaitViewer("profile:b")
            selectProfile("profile:b", "profile:a")
            awaitViewer("profile:a")
        } finally {
            gate.countDown()
        }
        settle()
        val snapshots = engine.historyActions.filter { it.optString("action") == "radar" && !it.has("mode") }
        assertEquals(listOf("profile:b", "profile:a"), snapshots.map {
            it.getJSONArray("items").getJSONObject(0).getString("summary")
        })
    }

    @Test
    fun householdSavedRefreshDuringRadarWriteFollowsItsAcknowledgement() {
        val room = withProfiles()
        val gate = CountDownLatch(1)
        room.intercept = { call ->
            if (call.route == "POST /api/v1/radar") gate.await(10, TimeUnit.SECONDS)
            null
        }
        room.log.clear()
        engine.historyActions.clear()
        try {
            command("""{"cmd":"set_radar","media_id":"movie:1","mode":"dismiss","kind":"movie","title":"Movie"}""")
            await("Radar write started") { room.log.any { it.route == "POST /api/v1/radar" } }
            remoteWire("""{"type":"saved_changed","media_id":"movie:1","viewer_id":"profile:a","saved":false}""")
            remoteWire("""{"type":"saved_changed","media_id":"movie:2","viewer_id":"profile:a","saved":true}""")
        } finally {
            gate.countDown()
        }
        await("a fresh Radar snapshot") { engine.historyActions.count { it.optString("action") == "radar" } == 2 }
        val answers = engine.historyActions.filter { it.optString("action") == "radar" }
        assertEquals("dismiss", answers.first().getString("mode"))
        assertFalse(answers.last().has("mode"))
        assertEquals(1, room.log.count { it.route == "GET /api/v1/radar" })
    }

    @Test
    fun householdSwitchStopsPlaybackAndLateReportsCannotCrossEvenAfterReturning() {
        val room = withProfiles()
        resolveReply = {
            val pick = """{"id":"one","direct_url":"${server.url("/movie.mp4")}","cached":true,"info_hash":"test","score":900}"""
            json("""{"auto_play":$pick,"candidates":[$pick]}""")
        }
        command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5}""")
        await("Ada's playback") { playback.session?.context?.episode == 5 }
        val old = requireNotNull(playback.session)
        assertEquals("profile:a", old.viewer?.viewerId)
        val gate = CountDownLatch(1)
        room.intercept = { call ->
            if (call.route == "POST /api/v1/progress") {
                gate.await(15, TimeUnit.SECONDS)
                json("""{"applied":true}""")
            } else null
        }
        try {
            activity.onMediaClosing(old, 120.0, 360.0, ended = false)
            activity.onPlaybackError(VelvetPlaybackController.Mode.MEDIA, "decoder", old, 4001)
            val reports = setOf("POST /api/v1/progress", "POST /api/v1/playback/outcome")
            await("fenced reports") { room.log.count { it.route in reports } == 2 }
            room.log.filter { it.route in reports }.forEach {
                assertEquals("profile:a", it.viewer)
                assertEquals("profile:a", JSONObject(it.body).getString("viewer_id"))
                assertEquals(activity.currentProfile.deviceId, it.device)
            }
            room.active = "profile:b"
            remoteWire("""{"type":"device_list","devices":[{"device_id":"fixture-tv","audience":{"kind":"viewer","profile_id":"profile:b"}}]}""")
            awaitViewer("profile:b")
            assertNull(playback.session)
            assertFalse(engine.playback!!.playing)
            assertFalse(engine.playbackQueues.last().optBoolean("active", false))
            room.log.clear()
            command("""{"cmd":"play_next_episode","media_id":"series:1","season":3,"episode":6,"mark_current_watched":true}""")
            activity.onMediaClosing(old, 360.0, 360.0, ended = true)
            settle()
            assertTrue(room.log.none { it.route in reports || it.route == "POST /api/v1/streams/resolve" })
            selectProfile("profile:b", "profile:a")
            awaitViewer("profile:a")
            room.log.clear()
            activity.onMediaClosing(old, 355.0, 360.0, ended = false)
            activity.onPlaybackError(VelvetPlaybackController.Mode.MEDIA, "decoder", old, 4001)
        } finally {
            gate.countDown()
        }
        settle()
        assertTrue(room.log.none { it.route.endsWith("/progress") || it.route.endsWith("/outcome") || it.route.endsWith("/home") })
    }

    @Test
    fun householdSwitchDropsDelayedHomeSettingsAndPlayButReleasesTheStaleLease() {
        val room = withProfiles()
        val pending = CountDownLatch(3)
        val gate = CountDownLatch(1)
        room.intercept = { call ->
            if (call.viewer == "profile:a" && call.route in setOf("GET /api/v1/home", "POST /api/v1/playback/prefs", "POST /api/v1/streams/play")) {
                pending.countDown()
                gate.await(15, TimeUnit.SECONDS)
                when (call.route) {
                    "GET /api/v1/home" -> json("""{"owner":"stale","rails":[]}""")
                    "POST /api/v1/playback/prefs" -> json("""{"rev":99,"audio_lang":"en"}""")
                    else -> json("""{"direct_url":"${server.url("/movie.mp4")}","lease_id":"late-viewer"}""")
                }
            } else null
        }
        resolveReply = { json("""{"auto_play":{"id":"chosen","cached":true,"score":400},"candidates":[]}""") }
        try {
            command("""{"cmd":"set_playback_settings","audio_lang":"en"}""")
            command("""{"cmd":"refresh_home"}""")
            command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5}""")
            await("Home, preferences and Play in flight") { pending.count == 0L }
            val patch = JSONObject(room.log.first { it.route == "POST /api/v1/playback/prefs" }.body)
            assertEquals("en", patch.getString("audio_lang"))
            assertFalse(patch.has("audio_output"))
            selectProfile("profile:a", "profile:b")
            awaitViewer("profile:b")
        } finally {
            gate.countDown()
        }
        await("discarded lease release") { released("late-viewer") == 1 }
        settle()
        assertNull(playback.session)
        assertTrue(engine.homes.none { it.optString("owner") == "stale" })
        assertEquals("profile:b", engine.homes.last().getString("owner"))
        assertEquals("fr", engine.settingsJsons.last().getString("audio_lang"))
        assertEquals(1, released("late-viewer"))
    }

    // ---- Source picker --------------------------------------------------------------------

    @Test
    fun sourcesDuringPlaybackAreForWhatIsPlaying() {
        playEpisode()
        // The engine's focus is stale: another title and another episode.
        command("""{"cmd":"fetch_streams","media_id":"movie:999","season":1,"episode":2,"request_id":7}""")
        await("streams") { engine.streams.isNotEmpty() }
        val body = resolveBodies().single()
        assertEquals("series:1", body.getString("media_id"))
        assertEquals("series", body.getString("kind"))
        assertEquals("Playing Show", body.getString("title"))
        assertEquals(3, body.getInt("season"))
        assertEquals(5, body.getInt("episode"))

        val reply = engine.streams.single()
        assertEquals(7, reply.getInt("request_id"))
        assertEquals(false, reply.getBoolean("unsolicited"))
        assertEquals("series:1", reply.getString("media_id"))
        assertEquals("Playing Show · S3 E5", reply.getString("title"))
        assertEquals(3, reply.getInt("season"))
        assertEquals(5, reply.getInt("episode"))
    }

    @Test
    fun traySourceLookupTargetsDifferentEpisodeOfPlayingShow() {
        playEpisode()
        command("""{"cmd":"fetch_streams","media_id":"series:1","season":3,"episode":6}""")
        await("streams") { engine.streams.isNotEmpty() }
        val body = resolveBodies().single()
        assertEquals("series:1", body.getString("media_id"))
        assertEquals("series", body.getString("kind"))
        assertEquals(3, body.getInt("season"))
        assertEquals(6, body.getInt("episode"))
    }

    @Test
    fun aFailedSourceLookupShowsAnEmptyPickerAndBackClosesOnlyThat() {
        playEpisode()
        resolveReply = { MockResponse().setResponseCode(500) }
        command("""{"cmd":"fetch_streams","media_id":"series:1"}""")
        await("streams") { engine.streams.isNotEmpty() }
        assertEquals(0, engine.streams.single().getJSONArray("candidates").length())
        assertEquals("series:1", engine.streams.single().getString("media_id"))

        remote(DpadAction.BACK)
        settle()
        assertEquals(listOf(DpadAction.BACK), engine.dpads.toList())
        assertEquals(true, engine.playback?.playing)

        // With the picker gone, Back is forwarded to the engine so it can dismiss the OSD first.
        remote(DpadAction.BACK)
        settle()
        assertEquals(listOf(DpadAction.BACK, DpadAction.BACK), engine.dpads.toList())
        assertEquals(true, engine.playback?.playing)

        // An explicit stop command from the engine stops playback.
        command("""{"cmd":"stop"}""")
        await("stop") { engine.playback?.playing == false }
    }

    @Test
    fun playbackPlayCommandResumesPausedPlayback() {
        playEpisode()
        activity.onRemoteCommand(RemoteCommand.Control(PlaybackAction.PAUSE, null))
        await("paused") { engine.playback?.paused == true }

        command("""{"cmd":"playback_play"}""")
        await("resumed") { engine.playback?.playing == true && engine.playback?.paused == false }
    }

    @Test
    fun fallbackPlaybackBackDismissesOsdAndResumesBeforeStopping() {
        playEpisode()
        activity.onRemoteCommand(RemoteCommand.Control(PlaybackAction.PAUSE, null))
        await("paused") { engine.playback?.paused == true }

        val fallback = findFallback(activity.window.decorView)
            ?: error("fallback canvas should exist under Robolectric")
        activity.engine = null

        // 1st Back while paused & OSD visible: dismisses OSD and resumes without stopping playback.
        remote(DpadAction.BACK)
        await("fallback resumed with OSD hidden") {
            fallback.state.playback?.mode == VelvetPlaybackController.Mode.MEDIA &&
                fallback.state.playback?.paused == false &&
                !fallback.state.osdVisible
        }

        // 2nd Back with OSD hidden: stops playback.
        remote(DpadAction.BACK)
        await("fallback stopped") {
            fallback.state.playback?.mode == VelvetPlaybackController.Mode.IDLE
        }
    }

    private fun findFallback(view: android.view.View): VelvetFallbackView? = when (view) {
        is VelvetFallbackView -> view
        is android.view.ViewGroup ->
            (0 until view.childCount).firstNotNullOfOrNull { findFallback(view.getChildAt(it)) }
        else -> null
    }

    @Test
    fun backWhileSourcesLoadMeansTheLateAnswerIsDropped() {
        resolveReply = { json("""{"candidates":[{"id":"a"}]}""").setHeadersDelay(80, TimeUnit.MILLISECONDS) }
        command("""{"cmd":"fetch_streams","media_id":"movie:7","request_id":1}""")
        await("resolve") { saw("POST /api/v1/streams/resolve") }
        remote(DpadAction.BACK)
        settle()
        assertEquals(1, engine.streams.size)
        assertEquals(true, engine.streams.single().optBoolean("close"))
        assertEquals(emptyList<DpadAction>(), engine.dpads.toList())
    }

    @Test
    fun anythingElseThatCancelsASourceLookupClosesThePickerFirst() {
        resolveReply = { json("""{"candidates":[]}""").setHeadersDelay(80, TimeUnit.MILLISECONDS) }
        command("""{"cmd":"fetch_streams","media_id":"movie:7","request_id":1}""")
        await("resolve") { saw("POST /api/v1/streams/resolve") }
        remote(DpadAction.HOME)
        settle()
        assertEquals(listOf(DpadAction.HOME), engine.dpads.toList())
        assertEquals(1, engine.streams.size)
        assertEquals(true, engine.streams.single().optBoolean("close"))
    }

    @Test
    fun stoppingPlaybackUnderALoadingPickerSendsNoExtraBack() {
        playEpisode()
        resolveReply = { json("""{"candidates":[]}""").setHeadersDelay(80, TimeUnit.MILLISECONDS) }
        command("""{"cmd":"fetch_streams","media_id":"series:1","request_id":2}""")
        await("resolve") { saw("POST /api/v1/streams/resolve") }
        activity.onRemoteCommand(RemoteCommand.Control(PlaybackAction.STOP, null))
        settle()
        // The engine closes that picker itself when playback stops under it.
        assertEquals(emptyList<DpadAction>(), engine.dpads.toList())
        assertEquals(emptyList<JSONObject>(), engine.streams.toList())
    }

    @Test
    fun playMediaFallbackCarriesSelfDescribingTargetAndResolveId() {
        resolveReply = {
            json("""{"auto_play":null,"candidates":[{"id":"wf1","direct_url":"${server.url("/movie.mp4")}"}]}""")
        }
        command("""{"cmd":"play_media","media_id":"series:1","season":2,"episode":4}""")
        await("fallback picker") { engine.streams.isNotEmpty() }
        val payload = engine.streams.single()
        assertEquals("series:1", payload.getString("media_id"))
        assertEquals("Playing Show · S2 E4", payload.getString("title"))
        assertEquals(2, payload.getInt("season"))
        assertEquals(4, payload.getInt("episode"))
        assertEquals(true, payload.getBoolean("unsolicited"))
        assertEquals(true, payload.isNull("request_id"))
        assertEquals(true, payload.optLong("resolve_id", 0L) > 0L)
    }

    @Test
    fun addonWithNoCacheEvidenceWaitsForManualSelectionEvenIfSuggestedForAutoPlay() {
        val id = "aio:play:${"a".repeat(32)}"
        val pick = """{"id":"$id","provider":"aio","score":900}"""
        resolveReply = { json("""{"auto_play":$pick,"candidates":[$pick]}""") }
        command("""{"cmd":"play_media","media_id":"series:1","season":1,"episode":2}""")
        await("manual source picker") { engine.streams.isNotEmpty() }
        val resolveId = engine.streams.single().getLong("resolve_id")
        assertFalse(saw(playRequest))
        command("""{"cmd":"play_stream","stream_id":"$id","resolve_id":$resolveId}""")
        await("explicit addon selection") { saw(playRequest) }
        val body = JSONObject(requests.single { it.first == playRequest }.second)
        assertEquals(id, body.getString("stream_id"))
    }

    @Test
    fun playStreamUsesAuthoritativeContextTitleAndRejectsStaleResolveId() {
        resolveReply = {
            json("""{"auto_play":null,"candidates":[{"id":"wf1","direct_url":"${server.url("/movie.mp4")}"}]}""")
        }
        command("""{"cmd":"play_media","media_id":"series:1","season":1,"episode":2}""")
        await("fallback picker") { engine.streams.isNotEmpty() }
        val resolveId = engine.streams.single().getLong("resolve_id")

        // Stale resolve_id is refused even if stream_id and URL are valid HTTP.
        command(
            """{"cmd":"play_stream","stream_id":"wf1","url":"${server.url("/movie.mp4")}","title":"Jujutsu Kaisen · S1 E59","badge":"4K","resolve_id":${resolveId + 99}}""",
        )
        settle()
        assertEquals(false, engine.playback?.playing == true)

        // Matching resolve_id plays with authoritative PlayContext title, ignoring stale engine title.
        command(
            """{"cmd":"play_stream","stream_id":"wf1","url":"${server.url("/movie.mp4")}","title":"Jujutsu Kaisen · S1 E59","badge":"4K","resolve_id":$resolveId}""",
        )
        await("playback") { engine.playback?.playing == true }
        assertEquals("Playing Show", engine.playback?.title)
    }

    @Test
    fun fetchStreamsCancelsInFlightPlayMedia() {
        resolveReply = {
            json("""{"auto_play":null,"candidates":[{"id":"a","direct_url":"${server.url("/movie.mp4")}"}]}""")
                .setHeadersDelay(350, TimeUnit.MILLISECONDS)
        }
        command("""{"cmd":"play_media","media_id":"movie:1"}""")
        await("first resolve") { saw("POST /api/v1/streams/resolve") }

        resolveReply = {
            json("""{"candidates":[{"id":"b","direct_url":"${server.url("/movie.mp4")}"}]}""")
        }
        command("""{"cmd":"fetch_streams","media_id":"series:1","season":1,"episode":1,"request_id":4}""")
        await("second resolve") { engine.streams.isNotEmpty() }
        settle()

        assertEquals(1, engine.streams.size)
        val reply = engine.streams.single()
        assertEquals("series:1", reply.getString("media_id"))
        assertEquals(4, reply.getInt("request_id"))
        assertEquals(false, engine.playback?.playing == true)
    }

    @Test
    fun remotePlayMediaClosesPopulatedPickerBeforeDeliveringNewChooser() {
        resolveReply = {
            json("""{"candidates":[{"id":"jjk1","direct_url":"${server.url("/movie.mp4")}"}]}""")
        }
        command("""{"cmd":"fetch_streams","media_id":"movie:1","request_id":1}""")
        await("first picker") { engine.streams.size == 1 }

        resolveReply = {
            json("""{"auto_play":null,"candidates":[{"id":"wf1","direct_url":"${server.url("/movie.mp4")}"}]}""")
        }
        activity.onRemoteCommand(RemoteCommand.PlayMedia("series:1", 2, 3, null))
        await("remote fallback picker") { engine.streams.size == 3 }

        assertEquals(true, engine.streams[1].optBoolean("close"))
        val next = engine.streams[2]
        assertEquals("series:1", next.getString("media_id"))
        assertEquals("Playing Show · S2 E3", next.getString("title"))
        assertEquals(true, next.getBoolean("unsolicited"))
    }

    @Test
    fun enginePlayMediaWhileSourcesLoadSendsNoSpuriousCloseOrBack() {
        resolveReply = { json("""{"candidates":[]}""").setHeadersDelay(300, TimeUnit.MILLISECONDS) }
        command("""{"cmd":"fetch_streams","media_id":"movie:7","request_id":1}""")
        await("first resolve") { saw("POST /api/v1/streams/resolve") }

        resolveReply = ::playableResolve
        command("""{"cmd":"play_media","media_id":"series:1","season":1,"episode":1}""")
        await("playback") { engine.playback?.playing == true }
        settle()

        assertEquals(emptyList<DpadAction>(), engine.dpads.toList())
        assertEquals(emptyList<JSONObject>(), engine.streams.toList())
    }

    // ---- Trailers -------------------------------------------------------------------------

    @Test
    fun aTrailerThatCannotBeFoundOrIsNotAllowedIsReportedStopped() {
        command("""{"cmd":"play_trailer","media_id":"movie:1","muted":true}""")
        await("trailer failure") { engine.trailerStops == 1 }

        command("""{"cmd":"play_trailer","url":"http://169.254.169.254/latest","muted":true}""")
        settle()
        assertEquals(2, engine.trailerStops)
    }

    @Test
    fun theEnginesOwnStopIsNotEchoedButPausingTheActivityIsReported() {
        val play = """{"cmd":"play_trailer","url":"${server.url("/movie.mp4")}","muted":false}"""
        command(play)
        command("""{"cmd":"stop_trailer"}""")
        settle()
        assertEquals(0, engine.trailerStops)

        command(play)
        settle()
        assertEquals(false, engine.playback?.playing)
        controller.pause()
        assertEquals(1, engine.trailerStops)

        // A command that arrives late must not start sound behind another window.
        command(play)
        settle()
        assertEquals(2, engine.trailerStops)
    }

    // ---- Playback URL guard ---------------------------------------------------------------

    @Test
    fun aPrivateStreamUrlNeverReachesThePlayer() {
        playEpisode()
        command("""{"cmd":"play_stream","url":"http://192.168.1.1/admin","title":"Router","badge":""}""")
        settle()
        // The feature that was already playing is untouched.
        assertEquals(true, engine.playback?.playing)
        assertEquals("Playing Show", engine.playback?.title)
    }

    @Test
    fun aBlockedAutoPlaySourceFallsBackToTheNextOne() {
        resolveReply = {
            json(
                """{"auto_play":{"id":"bad","cached":true,"score":200,"direct_url":"http://10.0.0.9/a.mkv"},
                    "candidates":[{"id":"good","cached":true,"score":100,"direct_url":"${server.url("/movie.mp4")}"}]}""",
            )
        }
        command("""{"cmd":"play_media","media_id":"movie:7"}""")
        await("fallback playback") { engine.playback?.playing == true }
    }

    // ---- Loading states and series --------------------------------------------------------

    @Test
    fun failedFeedSeriesAndSeasonRequestsStillAnswerTheEngine() {
        command("""{"cmd":"load_feed","feed":"popular_movies","page":2,"append":true}""")
        await("feed") { engine.feeds.isNotEmpty() }
        assertEquals(EnginePayloads.REQUEST_FAILED to true, engine.feeds.single())

        command("""{"cmd":"load_series","tmdb_id":500,"media_id":"anime:500"}""")
        await("series") { engine.series.size == 1 }
        command("""{"cmd":"load_season","tmdb_id":500,"season":4}""")
        await("season") { engine.series.size == 2 }
        assertEquals(List(2) { EnginePayloads.REQUEST_FAILED }, engine.series.toList())
    }

    @Test
    fun anAnimeIdResolvesFromTheSeriesTheBrainAnsweredWith() {
        command("""{"cmd":"load_series","tmdb_id":7,"media_id":"anime:7"}""")
        await("series") { engine.series.isNotEmpty() }
        requests.clear()
        command("""{"cmd":"play_media","media_id":"anime:7","season":1,"episode":1}""")
        await("resolve") { saw("POST /api/v1/streams/resolve") }
        assertEquals("The Show", resolveBodies().single().getString("title"))
        assertEquals("anime", resolveBodies().single().getString("kind"))
        assertEquals(false, requests.any { it.first.startsWith("GET /api/v1/media") })
    }

    @Test
    fun stoppingAnEpisodeRefreshesTheShownSeriesWithoutMovingOffItsSeason() {
        command("""{"cmd":"load_series","tmdb_id":7,"media_id":"series:7"}""")
        await("series") { engine.series.size == 1 }
        command("""{"cmd":"load_season","tmdb_id":7,"season":2}""")
        await("season") { engine.series.size == 2 }
        requests.clear()

        val context = PlayContext("series:7", "series", "The Show", 2, 1, null)
        val session = VelvetPlaybackController.Session("https://cdn.example/a.mkv", "The Show", "", context)
        activity.onMediaClosing(session, 600.0, 1200.0, ended = false)
        await("refresh") { engine.series.size == 3 }

        assertEquals(true, saw("POST /api/v1/progress"))
        val refreshed = JSONObject(engine.series.last())
        assertEquals(2, refreshed.getInt("active_season"))
        assertEquals("The Show", refreshed.getJSONObject("item").getString("title"))
        assertEquals("Second Season Opener", refreshed.getJSONArray("episodes").getJSONObject(0).getString("title"))

        // Another show stopping leaves this screen alone, and so does anything after Home.
        requests.clear()
        val other = session.copy(context = context.copy(mediaId = "series:8"))
        activity.onMediaClosing(other, 600.0, 1200.0, ended = false)
        settle()
        remote(DpadAction.HOME)
        activity.onMediaClosing(session, 700.0, 1200.0, ended = false)
        settle()
        assertEquals(false, requests.any { it.first.startsWith("GET /api/v1/series/") })
        assertEquals(3, engine.series.size)
    }

    // ---- Lost GL context ------------------------------------------------------------------

    @Test
    fun aSavedHomeStaysMarkedUntilTheBrainAnswers() {
        // The Brain's own Home from boot is out of the way: this is a viewer with only a saved one.
        activity.onViewerLeaving()
        assertEquals("the blank that clears the last viewer is no answer", true, engine.homesCached.last())

        engine.homesCached.clear()
        activity.onHome(HOME, JSONObject(HOME), cached = true)
        activity.onEngineRecreated() // publishes the same Home again
        assertEquals(listOf(true, true), engine.homesCached.toList())

        activity.onHome(HOME, JSONObject(HOME), cached = false)
        activity.onEngineRecreated()
        assertEquals(listOf(true, true, false, false), engine.homesCached.toList())
    }

    @Test
    fun searchPaintsLocalRecallFirstThenAppendsTheBrainsSearch() {
        activity.onHome(HOME, JSONObject(HOME), false)
        recallReply = {
            json(
                """{"query":"villeneuve","elapsed_us":900,
                "works":[{"id":"movie:329865","kind":"movie","title":"Arrival"},{"id":"movie:438631","kind":"movie","title":"Dune"}],
                "entities":[{"role":"directed_by","kind":"person","id":"tmdb:person:137427","name":"Denis Villeneuve","titles":6}]}""",
            )
        }
        searchReply = {
            json("""[{"id":"movie:438631","kind":"movie","title":"Dune"},{"id":"movie:2","kind":"movie","title":"Two"}]""")
                .setBodyDelay(400, java.util.concurrent.TimeUnit.MILLISECONDS)
        }
        activity.onRemoteCommand(RemoteCommand.SearchText("villeneuve"))
        fun searchRail(home: JSONObject) = home.getJSONArray("rails").getJSONObject(0).takeIf { it.getString("id") == "search" }
        await("local recall first") { engine.homes.any { searchRail(it)?.getJSONArray("items")?.length() == 2 } }
        val local = engine.homes.first { searchRail(it) != null }.let(::searchRail)!!
        assertEquals("Denis Villeneuve", local.getJSONArray("entities").getJSONObject(0).getString("name"))
        await("remote merged behind") { searchRail(engine.homes.last())?.getJSONArray("items")?.length() == 3 }
        val merged = searchRail(engine.homes.last())!!
        val ids = (0 until merged.getJSONArray("items").length()).map { merged.getJSONArray("items").getJSONObject(it).getString("id") }
        assertEquals(listOf("movie:329865", "movie:438631", "movie:2"), ids)
        assertTrue(merged.has("entities"))
    }

    @Test
    fun connectionCommandsFetchTheStripBothWallAnswersAndPersistLightsOut() {
        command("""{"cmd":"load_connections","media_id":"movie:693134"}""")
        await("strip") { engine.connections.isNotEmpty() }
        val strip = engine.connections.last()
        assertEquals("movie:693134", strip.getString("media_id"))
        assertEquals("Hans Zimmer", strip.getJSONArray("connections").getJSONObject(1).getString("name"))

        command("""{"cmd":"open_connection","kind":"person","id":"tmdb:person:947","role":"scored_by","name":"Hans Zimmer"}""")
        await("local then enriched wall") { engine.walls.size >= 2 }
        assertFalse(engine.walls[0].getBoolean("enriched"))
        assertTrue(engine.walls[1].getBoolean("enriched"))
        val wallRequests = requests.map { it.first }.filter { it.contains("/api/v1/connections/") }
        assertTrue(wallRequests.first().contains("local=1"))
        assertTrue(wallRequests.first().contains("role=scored_by"))

        // Midnight on the wire as 1440 is minute 0; the choice goes to the household's Brain.
        command("""{"cmd":"set_lights_out","mins":1440}""")
        await("lights out hydrated") {
            engine.settingsJsons.lastOrNull()?.let { it.has("lights_out_mins") && !it.isNull("lights_out_mins") && it.getInt("lights_out_mins") == 0 } == true
        }
        fun prefsPosts() = requests.filter { it.first == "POST /api/v1/household/prefs" }.map { JSONObject(it.second) }
        await("midnight shared") { prefsPosts().any { !it.isNull("lights_out_mins") && it.getInt("lights_out_mins") == 0 } }

        // Off is an explicit null all the way through.
        command("""{"cmd":"set_lights_out","mins":null}""")
        await("lights out off") { engine.settingsJsons.lastOrNull()?.isNull("lights_out_mins") == true }
        await("off shared") { prefsPosts().lastOrNull()?.let { it.has("lights_out_mins") && it.isNull("lights_out_mins") } == true }
        assertFalse(prefsPosts().last().has("only_if_default"))
    }

    @Test
    fun householdLightsOutBroadcastAdoptsNewerRevsAndIgnoresStaleEchoes() {
        engine.settingsJsons.clear()
        activity.onRemoteCommand(RemoteCommand.HouseholdPrefs(20 * 60, rev = 50))
        await("household value adopted") {
            engine.settingsJsons.lastOrNull()?.let { !it.isNull("lights_out_mins") && it.getInt("lights_out_mins") == 1200 } == true
        }
        // An older rev (an echo that crossed a newer change) never moves the evening back.
        engine.settingsJsons.clear()
        activity.onRemoteCommand(RemoteCommand.HouseholdPrefs(22 * 60, rev = 49))
        settle()
        assertTrue(engine.settingsJsons.none { !it.isNull("lights_out_mins") && it.getInt("lights_out_mins") == 1320 })
        // A newer Off lands as an explicit null.
        activity.onRemoteCommand(RemoteCommand.HouseholdPrefs(null, rev = 51))
        await("household off adopted") { engine.settingsJsons.lastOrNull()?.isNull("lights_out_mins") == true }
    }

    @Test
    fun republishingAfterALostContextDoesNotPutSearchInFront() {
        activity.onHome(HOME, JSONObject(HOME), false)
        activity.onRemoteCommand(RemoteCommand.SearchText("dune"))
        await("search") { engine.homes.last().getJSONArray("rails").getJSONObject(0).getString("id") == "search" }

        engine.homes.clear()
        activity.onEngineRecreated()
        val rails = engine.homes.single().getJSONArray("rails")
        assertEquals("popular", rails.getJSONObject(0).getString("id"))
    }

    @Test
    fun fetchPairingCommandFetchesBrainEndpointAndForwardsJsonToEngine() {
        engine.pairings.clear()
        activity.onEngineCommand("""{"cmd":"fetch_pairing"}""")
        await("pairing payload") { engine.pairings.isNotEmpty() }
        val payload = JSONObject(engine.pairings.last())
        assertEquals("482913", payload.getString("pair_code"))
        assertEquals("http://192.168.1.50:7420/remote", payload.getString("remote_url"))
    }

    @Test
    fun failedPairingFetchNotifiesEngineWithEmptyFailurePayload() {
        engine.pairings.clear()
        pairingReply = { MockResponse().setResponseCode(500) }
        activity.onEngineCommand("""{"cmd":"fetch_pairing"}""")
        await("pairing failure") { engine.pairings.isNotEmpty() }
        assertEquals(EnginePayloads.REQUEST_FAILED, engine.pairings.last())
    }

    // ---- Subtitle settings & safe-rect ----------------------------------------------------

    @Test
    fun subtitleSettingsPersistAcrossRebuildsAndSafeRectForwardsToSubtitleView() {
        assertEquals(CaptionStyle.MINIMAL, activity.subtitleView.currentSettings.style)
        assertEquals(CaptionColor.WHITE, activity.subtitleView.currentSettings.color)

        command("""{"cmd":"set_subtitle_settings","style":"glass","color":"gold","size":"large","stream_styling":"as_authored","reduced_motion":true}""")
        assertEquals(CaptionStyle.GLASS, activity.subtitleView.currentSettings.style)
        assertEquals(CaptionColor.GOLD, activity.subtitleView.currentSettings.color)
        assertEquals(CaptionSize.LARGE, activity.subtitleView.currentSettings.size)
        assertEquals(StreamStyling.AS_AUTHORED, activity.subtitleView.currentSettings.streamStyling)
        assertEquals(true, activity.subtitleView.currentSettings.reducedMotion)

        command("""{"cmd":"caption_safe_rect","left":0,"top":196,"right":1920,"bottom":868,"osd_visible":true,"hidden":false}""")
        assertEquals(CaptionSafeRect.OSD_OPEN, activity.subtitleView.currentSafeRect)

        // Hydrate engine after recreate
        engine.subtitleSettings.clear()
        activity.onEngineRecreated()
        assertEquals(listOf(Triple("glass", "large", "as_authored")), engine.subtitleSettings.toList())

        // Fresh Activity boot restores persisted preferences
        val rebooted = Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
        ).setup()
        try {
            assertEquals(CaptionStyle.GLASS, rebooted.get().subtitleView.currentSettings.style)
            assertEquals(CaptionColor.GOLD, rebooted.get().subtitleView.currentSettings.color)
            assertEquals(CaptionSize.LARGE, rebooted.get().subtitleView.currentSettings.size)
            assertEquals(StreamStyling.AS_AUTHORED, rebooted.get().subtitleView.currentSettings.streamStyling)
        } finally {
            runCatching { rebooted.pause().stop().destroy() }
        }
    }

    @Test
    fun librarySortPersistsAcrossRestartsHydratesTheEngineAndResetsToRecent() {
        assertEquals(LibrarySort.RECENT, activity.currentLibrarySort)
        engine.settingsJsons.clear()
        activity.onEngineRecreated()
        assertEquals("recent", engine.settingsJsons.last().getString("library_sort"))

        command("""{"cmd":"set_library_sort","sort":"az"}""")
        assertEquals(LibrarySort.AZ, activity.currentLibrarySort)
        // An unknown sort never overwrites the stored one.
        command("""{"cmd":"set_library_sort","sort":"sideways"}""")
        assertEquals(LibrarySort.AZ, activity.currentLibrarySort)

        // EGL recreate replays the stored sort to the engine.
        engine.settingsJsons.clear()
        activity.onEngineRecreated()
        assertEquals("az", engine.settingsJsons.last().getString("library_sort"))

        // A cold start restores it (issue #156: it used to fall back to Recent on every launch).
        val rebooted = Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
        ).setup()
        try {
            assertEquals(LibrarySort.AZ, rebooted.get().currentLibrarySort)
        } finally {
            runCatching { rebooted.pause().stop().destroy() }
        }

        // Reset settings clears the stored sort back to Recent.
        command("""{"cmd":"reset_settings"}""")
        assertEquals(LibrarySort.RECENT, activity.currentLibrarySort)
        assertEquals(
            false,
            RuntimeEnvironment.getApplication()
                .getSharedPreferences(MainActivity.PREFS, android.content.Context.MODE_PRIVATE)
                .contains("library_sort"),
        )
        engine.settingsJsons.clear()
        activity.onEngineRecreated()
        assertEquals("recent", engine.settingsJsons.last().getString("library_sort"))
    }

    @Test
    fun navSoundDefaultsToVelvetFeltPersistsAcrossRebuildsAndForwardsCues() {
        assertEquals(NavSound.VELVET_FELT, activity.currentNavSound)

        val played = CopyOnWriteArrayList<NavSound>()
        activity.navSounds?.release()
        activity.navSounds = object : NavSoundSink {
            override fun play(sound: NavSound) {
                played += sound
            }

            override fun release() = Unit
        }

        activity.onNavSound(NavSound.VELVET_FELT)
        assertEquals(listOf(NavSound.VELVET_FELT), played.toList())

        command("""{"cmd":"set_nav_sound","sound":"oxblood_kalimba"}""")
        assertEquals(NavSound.OXBLOOD_KALIMBA, activity.currentNavSound)

        // Hydrate engine after EGL recreate
        engine.navSounds.clear()
        activity.onEngineRecreated()
        assertEquals(listOf("oxblood_kalimba"), engine.navSounds.toList())

        // Fresh Activity boot restores persisted nav sound
        val rebooted = Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
        ).setup()
        try {
            assertEquals(NavSound.OXBLOOD_KALIMBA, rebooted.get().currentNavSound)
        } finally {
            runCatching { rebooted.pause().stop().destroy() }
        }
    }

    @Test
    fun playbackSettingsSyncAudioProfileToBrainPersistAcrossRestartsAndResetCleanly() {
        requests.clear()
        engine.settingsJsons.clear()

        // Changing audio_output updates profile, re-registers with Brain, and persists all playback toggles.
        command(
            """{"cmd":"set_playback_settings","audio_output":"hdmi_earc","volume_leveling":true,"audio_lang":"device_default","seek_step_secs":30,"instant_trailer":true,"trailer_sound":false,"auto_play_next":false,"reduced_motion":true,"default_felt":"bottle","adaptive_color":true,"poster_size":"compact","hide_watched":true,"blur_unwatched_episodes":true}""",
        )
        assertEquals(AudioOutput.HDMI_EARC, activity.currentProfile.audioOutput)
        assertEquals(true, activity.currentPlaybackSettings.volumeLeveling)
        assertEquals(AudioLanguagePref.DEVICE_DEFAULT, activity.currentPlaybackSettings.audioLang)
        assertEquals(SeekStep.S30, activity.currentPlaybackSettings.seekStep)
        assertEquals(true, activity.currentPlaybackSettings.instantTrailer)
        assertEquals(false, activity.currentPlaybackSettings.trailerSound)
        assertEquals(false, activity.currentPlaybackSettings.autoPlayNext)
        assertEquals(true, activity.currentPlaybackSettings.reducedMotion)
        assertEquals(FeltDye.BOTTLE, activity.currentPlaybackSettings.defaultFelt)
        assertEquals(true, activity.currentPlaybackSettings.adaptiveColor)
        assertEquals(PosterSize.COMPACT, activity.currentPlaybackSettings.posterSize)
        assertEquals(true, activity.currentPlaybackSettings.hideWatched)
        assertEquals(true, activity.currentPlaybackSettings.blurUnwatchedEpisodes)
        assertEquals(true, activity.subtitleView.currentSettings.reducedMotion)

        await("device re-register") {
            requests.any { (path, body) ->
                path == "POST /api/v1/devices/register" && body.contains("\"hdmi_earc\"")
            }
        }
        val hydrated = engine.settingsJsons.last()
        assertEquals("hdmi_earc", hydrated.getString("audio_output"))
        assertEquals("hdmi_earc", hydrated.getString("resolved_audio_output"))
        assertEquals(true, hydrated.getBoolean("volume_leveling"))
        assertEquals(true, hydrated.getBoolean("reduced_motion"))
        assertEquals(true, hydrated.getBoolean("instant_trailer"))
        assertEquals(false, hydrated.getBoolean("trailer_sound"))
        assertEquals(false, hydrated.getBoolean("auto_play_next"))
        assertEquals(30, hydrated.getInt("seek_step_secs"))
        assertEquals(false, hydrated.getBoolean("chapters_enabled"))
        assertEquals("bottle", hydrated.getString("default_felt"))
        assertEquals(true, hydrated.getBoolean("adaptive_color"))
        assertEquals("compact", hydrated.getString("poster_size"))
        assertEquals(true, hydrated.getBoolean("hide_watched"))
        assertEquals(true, hydrated.getBoolean("blur_unwatched_episodes"))

        // EGL recreate replays full settings JSON including volume_leveling, reduced_motion & instant_trailer.
        engine.settingsJsons.clear()
        activity.onEngineRecreated()
        assertEquals(true, engine.settingsJsons.last().getBoolean("volume_leveling"))
        assertEquals(true, engine.settingsJsons.last().getBoolean("reduced_motion"))
        assertEquals(true, engine.settingsJsons.last().getBoolean("instant_trailer"))
        assertEquals(false, engine.settingsJsons.last().getBoolean("trailer_sound"))
        assertEquals(false, engine.settingsJsons.last().getBoolean("auto_play_next"))
        assertEquals("bottle", engine.settingsJsons.last().getString("default_felt"))
        assertEquals(true, engine.settingsJsons.last().getBoolean("adaptive_color"))

        // Cold restart restores persisted audio_output, volume_leveling, audio_lang, seek_step, instant_trailer, reduced_motion, felt & adaptive color.
        val rebooted = Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
        ).setup()
        try {
            val prefs = rebooted.get().currentPlaybackSettings
            assertEquals(AudioOutputSetting.HDMI_EARC, prefs.audioOutput)
            assertEquals(true, prefs.volumeLeveling)
            assertEquals(AudioLanguagePref.DEVICE_DEFAULT, prefs.audioLang)
            assertEquals(SeekStep.S30, prefs.seekStep)
            assertEquals(true, prefs.instantTrailer)
            assertEquals(false, prefs.trailerSound)
            assertEquals(false, prefs.autoPlayNext)
            assertEquals(true, prefs.reducedMotion)
            assertEquals(FeltDye.BOTTLE, prefs.defaultFelt)
            assertEquals(true, prefs.adaptiveColor)
            assertEquals(PosterSize.COMPACT, prefs.posterSize)
            assertEquals(true, prefs.hideWatched)
            assertEquals(true, prefs.blurUnwatchedEpisodes)
        } finally {
            runCatching { rebooted.pause().stop().destroy() }
        }

        // Reset restores all defaults cleanly (native Original audio language, Adaptive Color Off, Trailer Sound On).
        command("""{"cmd":"reset_settings"}""")
        assertEquals(AudioOutputSetting.AUTO, activity.currentPlaybackSettings.audioOutput)
        assertEquals(false, activity.currentPlaybackSettings.volumeLeveling)
        assertEquals(FeltDye.OXBLOOD, activity.currentPlaybackSettings.defaultFelt)
        assertEquals(false, activity.currentPlaybackSettings.adaptiveColor)
        assertEquals(PosterSize.REGULAR, activity.currentPlaybackSettings.posterSize)
        assertEquals(false, activity.currentPlaybackSettings.hideWatched)
        assertEquals(false, activity.currentPlaybackSettings.blurUnwatchedEpisodes)
        assertEquals(AudioLanguagePref.ORIGINAL, activity.currentPlaybackSettings.audioLang)
        assertEquals(SeekStep.S15, activity.currentPlaybackSettings.seekStep)
        assertEquals(false, activity.currentPlaybackSettings.instantTrailer)
        assertEquals(true, activity.currentPlaybackSettings.trailerSound)
        assertEquals(true, activity.currentPlaybackSettings.autoPlayNext)
        assertEquals(false, activity.currentPlaybackSettings.reducedMotion)
        assertEquals(NavSound.VELVET_FELT, activity.currentNavSound)
        assertEquals(CaptionStyle.MINIMAL, activity.subtitleView.currentSettings.style)
        assertEquals(CaptionColor.WHITE, activity.subtitleView.currentSettings.color)
    }

    @Test
    fun legacyDeviceDefaultAudioLangMigratesOnceToOriginal() {
        val prefs = RuntimeEnvironment.getApplication()
            .getSharedPreferences(MainActivity.PREFS, android.content.Context.MODE_PRIVATE)
        prefs.edit()
            .putString("audio_lang", "device_default")
            .remove(MainActivity.PREF_AUDIO_LANG_DEFAULT_V2)
            .commit()

        val upgraded = Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
        ).setup()
        try {
            assertEquals(AudioLanguagePref.ORIGINAL, upgraded.get().currentPlaybackSettings.audioLang)
        } finally {
            runCatching { upgraded.pause().stop().destroy() }
        }
    }

    @Test
    fun legacyAdaptiveColorMigratesOnceToOff() {
        val prefs = RuntimeEnvironment.getApplication()
            .getSharedPreferences(MainActivity.PREFS, android.content.Context.MODE_PRIVATE)
        prefs.edit()
            .putBoolean("adaptive_color", true)
            .remove(MainActivity.PREF_ADAPTIVE_COLOR_DEFAULT_V2)
            .commit()

        val upgraded = Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
        ).setup()
        try {
            assertEquals(false, upgraded.get().currentPlaybackSettings.adaptiveColor)
        } finally {
            runCatching { upgraded.pause().stop().destroy() }
        }
    }

    @Test
    fun chaptersSettingDefaultsOffPersistsSyncsToEngineAndResets() {
        engine.settingsJsons.clear()
        activity.onEngineRecreated() // replays the full settings JSON
        assertEquals(false, engine.settingsJsons.last().getBoolean("chapters_enabled"))
        assertEquals(false, activity.currentPlaybackSettings.chaptersEnabled)

        command(
            """{"cmd":"set_playback_settings","audio_output":"auto","audio_lang":"original","seek_step_secs":15,"instant_trailer":false,"reduced_motion":false,"skip_segments":"auto_intros","chapters_enabled":true}""",
        )
        assertEquals(true, activity.currentPlaybackSettings.chaptersEnabled)
        assertEquals(true, engine.settingsJsons.last().getBoolean("chapters_enabled"))
        // Chapters is independent of skip segments.
        assertEquals(SkipSegmentsMode.AUTO_INTROS, activity.currentPlaybackSettings.skipSegments)

        // An older engine build that omits the key keeps the stored value.
        command(
            """{"cmd":"set_playback_settings","audio_output":"auto","audio_lang":"original","seek_step_secs":15,"instant_trailer":false,"reduced_motion":false}""",
        )
        assertEquals(true, activity.currentPlaybackSettings.chaptersEnabled)

        val rebooted = Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
        ).setup()
        try {
            assertEquals(true, rebooted.get().currentPlaybackSettings.chaptersEnabled)
        } finally {
            runCatching { rebooted.pause().stop().destroy() }
        }

        command("""{"cmd":"reset_settings"}""")
        assertEquals(false, activity.currentPlaybackSettings.chaptersEnabled)
        assertEquals(false, engine.settingsJsons.last().getBoolean("chapters_enabled"))
    }

    @Test
    fun skipSegmentsSettingPersistsSyncsToEngineAndResets() {
        engine.settingsJsons.clear()
        activity.onEngineRecreated() // replays the full settings JSON
        assertEquals("ask", engine.settingsJsons.last().getString("skip_segments"))
        command(
            """{"cmd":"set_playback_settings","audio_output":"auto","audio_lang":"device_default","seek_step_secs":15,"instant_trailer":false,"reduced_motion":false,"skip_segments":"auto_intros"}""",
        )
        assertEquals(SkipSegmentsMode.AUTO_INTROS, activity.currentPlaybackSettings.skipSegments)
        assertEquals("auto_intros", engine.settingsJsons.last().getString("skip_segments"))

        val rebooted = Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
        ).setup()
        try {
            assertEquals(SkipSegmentsMode.AUTO_INTROS, rebooted.get().currentPlaybackSettings.skipSegments)
        } finally {
            runCatching { rebooted.pause().stop().destroy() }
        }

        command("""{"cmd":"reset_settings"}""")
        assertEquals(SkipSegmentsMode.ASK, activity.currentPlaybackSettings.skipSegments)
        assertEquals("ask", engine.settingsJsons.last().getString("skip_segments"))
    }

    @Test
    fun episodePlaybackLooksUpSegmentsAndSettlesEvenWhenTheBrainLacksTheEndpoint() {
        resolveReply = ::playableResolve
        command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5}""")
        await("playback") { engine.playback?.playing == true }
        await("segment lookup") { saw("GET /api/v1/series/1/season/3/episode/5/segments") }
        // A 404 from an older Brain plus a non-MKV stream: both sources settle without the timeout.
        await("segments settled") {
            engine.playbackQueues.lastOrNull()?.optBoolean("segments_settled", false) == true
        }
        val queue = engine.playbackQueues.last()
        assertEquals(0, queue.getJSONArray("segments").length())
        assertEquals(true, queue.getBoolean("seekable"))
        assertEquals(false, queue.getBoolean("suppress_auto_skip")) // started from the beginning

        // A tap on an offer this TV never made (or made for another playback) is ignored.
        val before = playback.snapshot().positionSecs
        activity.onRemoteCommand(RemoteCommand.SkipSegment("not-this-playback", "seg:intro:0:90000"))
        settle()
        assertEquals(before, playback.snapshot().positionSecs, 0.5)
        assertEquals(true, engine.playback?.playing)
    }

    @Test
    fun episodicOverlayCommandsHydrateSeasonAndMarkEndedQueueBeforeIdle() {
        val ctx = PlayContext("series:7", "series", "The Show", 1, 1, null)
        // Start episodic playback via PlayMedia resolves streams -> verify queue hydration + overlay state + ending
        resolveReply = {
            json("""{"elapsed_ms":5,"candidates":[{"id":"s1","provider":"t","raw_title":"S1.E1.mkv","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}],"auto_play":{"id":"s1","provider":"t","raw_title":"S1.E1.mkv","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}}""")
        }
        command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":1}""")
        await("series queue hydrated") {
            engine.playbackQueues.any { it.optBoolean("active", false) && it.optInt("loaded_season") == 1 && it.optJSONArray("episodes")?.length() == 1 }
        }

        // Overlay state toggles setPlaybackOverlayNeedsArt and persists tray_hint_uses up to 2
        engine.overlayNeedsArt.clear()
        engine.settingsJsons.clear()
        command("""{"cmd":"playback_overlay_state","tray_open":true,"up_next_visible":false,"post_episode_active":false}""")
        assertEquals(true, engine.overlayNeedsArt.last())
        assertEquals(1, engine.settingsJsons.last().getInt("tray_hint_uses"))
        command("""{"cmd":"playback_overlay_state","tray_open":false,"up_next_visible":false,"post_episode_active":false}""")
        assertEquals(false, engine.overlayNeedsArt.last())
        command("""{"cmd":"playback_overlay_state","tray_open":true,"up_next_visible":false,"post_episode_active":false}""")
        assertEquals(2, engine.settingsJsons.last().getInt("tray_hint_uses"))
        command("""{"cmd":"playback_overlay_state","tray_open":false,"up_next_visible":false,"post_episode_active":false}""")
        command("""{"cmd":"reset_settings"}""")
        assertEquals(0, engine.settingsJsons.last().getInt("tray_hint_uses"))

        // LoadPlaybackSeason fetches season 2 and pushes updated queue JSON
        command("""{"cmd":"load_playback_season","media_id":"series:7","season":2}""")
        await("season 2 loaded into tray") {
            engine.playbackQueues.any { it.optInt("loaded_season") == 2 }
        }

        // Natural closing pushes ended=true BEFORE syncPlayback IDLE sets playing=false
        engine.playbackQueues.clear()
        activity.onMediaClosing(
            VelvetPlaybackController.Session(server.url("/movie.mp4").toString(), "The Show", "", ctx),
            1200.0, 1200.0, ended = true,
        )
        assertTrue(engine.playbackQueues.any { it.optBoolean("ended", false) })
        assertTrue(engine.overlayNeedsArt.last())
    }

    @Test
    fun externalSubtitleSearchSendsCandidateFilenameAndOmitsWhenAbsent() {
        resolveReply = {
            json(
                """{"elapsed_ms":5,"candidates":[{"id":"s1","provider":"t","filename":"The.Show.S01E01.2160p.WEB-DL.mkv","raw_title":"The Show S01E01","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}],"auto_play":{"id":"s1","provider":"t","filename":"The.Show.S01E01.2160p.WEB-DL.mkv","raw_title":"The Show S01E01","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}}""",
            )
        }
        command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":1}""")
        await("playback active with candidate") {
            activity.playbackMode == VelvetPlaybackController.Mode.MEDIA
        }

        requests.clear()
        command("""{"cmd":"fetch_external_subtitles"}""")
        await("subtitle search with filename") {
            requests.any { it.first == "POST /api/v1/subtitles/search" }
        }
        val withFilenameBody = JSONObject(requests.last { it.first == "POST /api/v1/subtitles/search" }.second)
        assertEquals("The.Show.S01E01.2160p.WEB-DL.mkv", withFilenameBody.getString("filename"))

        // Playing a candidate with no filename and no raw_title omits "filename" from the request.
        command("""{"cmd":"stop"}""")
        await("playback stopped") {
            activity.playbackMode == VelvetPlaybackController.Mode.IDLE
        }
        resolveReply = {
            json(
                """{"elapsed_ms":5,"candidates":[{"id":"s2","provider":"t","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}],"auto_play":{"id":"s2","provider":"t","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}}""",
            )
        }
        command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":1}""")
        await("second playback active without candidate filename") {
            activity.playbackMode == VelvetPlaybackController.Mode.MEDIA
        }
        requests.clear()
        command("""{"cmd":"fetch_external_subtitles"}""")
        await("subtitle search without filename") {
            requests.any { it.first == "POST /api/v1/subtitles/search" }
        }
        val withoutFilenameBody = JSONObject(requests.last { it.first == "POST /api/v1/subtitles/search" }.second)
        assertTrue("filename must be omitted when candidate has none", !withoutFilenameBody.has("filename"))
    }

    @Test
    fun phoneQuickPlayWithProgressAutoResumesWithoutStrandingATvOnlyResumeModal() {
        // A movie with saved progress, quick-played from a phone card that never asked Resume /
        // Start over (`startSecs == null`): the TV must not raise its own Resume modal, which
        // only the TV remote could answer. It resumes from the bookmark with a single resolve.
        val homeWithProgress = """{"brain_name":"b","rails":[{"id":"continue_watching","section":"movies","title":"Continue Watching","items":[
            {"id":"movie:9001","ids":{"tmdb":9001},"kind":"movie","title":"Constantine","runtime_mins":121,
             "progress":{"position_secs":1846.0,"duration_secs":7260.0,"percent":25.4,"watched":false}}
        ]}]}"""
        activity.onHome(homeWithProgress, JSONObject(homeWithProgress), false)
        resolveReply = {
            json("""{"candidates":[{"id":"st-remote","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}]}""")
        }
        requests.clear()
        engine.resumePrompts.clear()

        activity.onRemoteCommand(RemoteCommand.PlayMedia("movie:9001", null, null, "st-remote"))
        await("phone quick-play starts playback") {
            activity.playbackMode == VelvetPlaybackController.Mode.MEDIA
        }
        assertTrue("no TV-only Resume modal", engine.resumePrompts.none { !it.optBoolean("close", false) })
        assertEquals(1, requests.count { it.first == "POST /api/v1/streams/resolve" })
        assertEquals(1846.0, playback.snapshot().positionSecs, 0.5)
    }

    @Test
    fun phoneChosenStartSkipsTheTvResumeModalAndStartsExactlyThere() {
        val homeWithProgress = """{"brain_name":"b","rails":[{"id":"continue_watching","section":"movies","title":"Continue Watching","items":[
            {"id":"movie:9001","ids":{"tmdb":9001},"kind":"movie","title":"Constantine","runtime_mins":121,
             "progress":{"position_secs":1846.0,"duration_secs":7260.0,"percent":25.4,"watched":false}}
        ]}]}"""
        activity.onHome(homeWithProgress, JSONObject(homeWithProgress), false)
        resolveReply = {
            json("""{"candidates":[{"id":"st-remote","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}]}""")
        }
        engine.resumePrompts.clear()

        // Start over chosen on the phone.
        activity.onRemoteCommand(RemoteCommand.PlayMedia("movie:9001", null, null, "st-remote", startSecs = 0.0))
        await("phone Start over plays") { activity.playbackMode == VelvetPlaybackController.Mode.MEDIA }
        assertTrue(engine.resumePrompts.none { !it.optBoolean("close", false) })
        assertEquals(0.0, playback.snapshot().positionSecs, 0.5)
    }

    @Test
    fun preparePlayPreResolvesForCueConfirmAndCancelPreparePlayDiscardsIt() {
        val homeWithProgress = """{"brain_name":"b","rails":[{"id":"continue_watching","section":"movies","title":"Continue Watching","items":[
            {"id":"movie:9001","ids":{"tmdb":9001},"kind":"movie","title":"Constantine","runtime_mins":121,
             "progress":{"position_secs":1846.0,"duration_secs":7260.0,"percent":25.4,"watched":false}}
        ]}]}"""
        activity.onHome(homeWithProgress, JSONObject(homeWithProgress), false)
        resolveReply = {
            json("""{"elapsed_ms":10,"candidates":[{"id":"st-1","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}],"auto_play":{"id":"st-1","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}}""")
        }
        requests.clear()

        // Engine opens The Cue -> emits prepare_play -> shell pre-resolves in background.
        command("""{"cmd":"prepare_play","media_id":"movie:9001"}""")
        await("prepare_play resolved") {
            requests.count { it.first == "POST /api/v1/streams/resolve" } == 1
        }
        assertEquals(VelvetPlaybackController.Mode.IDLE, activity.playbackMode)

        // Back cancels the prepared result; a later play_media resolves fresh.
        command("""{"cmd":"cancel_prepare_play"}""")
        command("""{"cmd":"play_media","media_id":"movie:9001","resume_confirmed":true}""")
        await("fresh resolve after cancel") {
            activity.playbackMode == VelvetPlaybackController.Mode.MEDIA &&
                requests.count { it.first == "POST /api/v1/streams/resolve" } == 2
        }
    }

    @Test
    fun prefetchFocusSendsHeaderWarmsSeriesCacheAndTreats204Quietly() {
        requests.clear()
        prefetchHeaders.clear()
        engine.series.clear()

        command("""{"cmd":"prefetch_focus","media_id":"series:7","kind":"series","tmdb_id":7}""")
        await("prefetch_focus series warmed") {
            requests.count { it.first == "GET /api/v1/series/7" } == 1
        }
        assertEquals(
            "1",
            prefetchHeaders.last { it.first == "GET /api/v1/series/7" }.second,
        )
        // Wait for the prefetch response to land in ResponseCache on the main looper.
        await("prefetch response cached") {
            activity.hasCachedResponse(ResponseCache.seriesKey(7L))
        }
        command("""{"cmd":"load_series","media_id":"series:7","tmdb_id":7}""")
        await("series delivered from cache") { engine.series.isNotEmpty() }
        // Opening the series screen hit the prefetched ResponseCache with zero second network request.
        assertEquals(1, requests.count { it.first == "GET /api/v1/series/7" })

        // A 204 No Content shed from Brain is silently ignored without touching notices or reachability.
        command("""{"cmd":"prefetch_focus","media_id":"series:204","kind":"series","tmdb_id":204}""")
        await("204 prefetch shed recorded") {
            requests.any { it.first == "GET /api/v1/series/204" }
        }
        settle()
        assertEquals(
            "1",
            prefetchHeaders.last { it.first == "GET /api/v1/series/204" }.second,
        )
        assertNull(activity.visibleNoticeText)
    }

    @Test
    fun freshMovieDetailPlayReusesPreparedResolveWithoutSecondRequest() {
        val freshHome = """{"brain_name":"b","rails":[{"id":"trending","section":"movies","title":"Trending","items":[
            {"id":"movie:9002","ids":{"tmdb":9002},"kind":"movie","title":"Arrival","runtime_mins":116}
        ]}]}"""
        activity.onHome(freshHome, JSONObject(freshHome), false)
        resolveReply = {
            json("""{"elapsed_ms":10,"candidates":[{"id":"st-1","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}],"auto_play":{"id":"st-1","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}}""")
        }
        requests.clear()
        prefetchHeaders.clear()

        // Detail open warms the default Play resolve with X-Velvet-Prefetch: 1.
        command("""{"cmd":"prepare_play","media_id":"movie:9002"}""")
        await("prepare_play cached") { activity.hasPreparedPlay }
        assertEquals(1, requests.count { it.first == "POST /api/v1/streams/resolve" })
        assertEquals(
            "1",
            prefetchHeaders.last { it.first == "POST /api/v1/streams/resolve" }.second,
        )

        // Clicking Play on the fresh movie Detail screen reuses preparedPlay with no second resolve.
        command("""{"cmd":"play_media","media_id":"movie:9002"}""")
        await("fresh movie playing from prepared resolve") {
            activity.playbackMode == VelvetPlaybackController.Mode.MEDIA
        }
        assertEquals(1, requests.count { it.first == "POST /api/v1/streams/resolve" })
    }

    @Test
    fun resolveFailureClosesResolvingCueOverlay() {
        val homeWithProgress = """{"brain_name":"b","rails":[{"id":"continue_watching","section":"movies","title":"Continue Watching","items":[
            {"id":"movie:9001","ids":{"tmdb":9001},"kind":"movie","title":"Constantine","runtime_mins":121,
             "progress":{"position_secs":1846.0,"duration_secs":7260.0,"percent":25.4,"watched":false}}
        ]}]}"""
        activity.onHome(homeWithProgress, JSONObject(homeWithProgress), false)
        resolveReply = { MockResponse().setResponseCode(500).setBody("boom") }
        engine.resumePrompts.clear()

        // Mark The Cue open on the shell side (as the engine does via playback_overlay_state), then confirm play_media.
        command("""{"cmd":"playback_overlay_state","tray_open":false,"up_next_visible":false,"post_episode_active":false,"resume_prompt_open":true}""")
        command("""{"cmd":"play_media","media_id":"movie:9001","resume_confirmed":true}""")
        await("close_resume_prompt sent on failure") {
            engine.resumePrompts.any { it.optBoolean("close", false) }
        }
    }

    @Test
    fun upNextPlaysTargetEpisodeFromZeroWithAStaleBookmark() {
        val home = """{"rails":[{"id":"continue-tv","section":"tv","items":[
            {"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"The Show",
             "progress":{"season":1,"episode":3,"position_secs":900,"duration_secs":900,"watched":true},
             "up_next":{"season":1,"episode":4}}
        ]}]}"""
        homeReply = { json(home) }
        val stale = PlayContext("series:7", "series", "The Show", 1, 4, null)
        activity.onMediaClosing(
            VelvetPlaybackController.Session("https://cdn.example/old.mkv", "The Show", "", stale),
            300.0, 900.0, ended = false,
        )
        await("stale bookmark seeded") { saw("POST /api/v1/progress") }
        activity.onHome(home, JSONObject(home), false)
        resolveReply = ::playableResolve

        command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":4,"start_from_beginning":true}""")
        await("Up Next episode playing") { playback.session != null }
        val resolve = resolveBodies().single()
        assertEquals(1, resolve.getInt("season"))
        assertEquals(4, resolve.getInt("episode"))
        assertEquals(300.0, playback.session!!.protectedBookmarkSecs, 0.001)
        assertEquals(0.0, playback.snapshot().positionSecs, 0.001)
        assertTrue(engine.resumePrompts.isEmpty())
    }

    private fun showArrivals(cleared: Boolean = false) {
        val bookmark = if (cleared) "null" else """{"season":2,"episode":2,"position_secs":315,"duration_secs":1200}"""
        val home = """{"rails":[
            {"id":"continue-tv","items":[{"id":"series:7","kind":"series","title":"The Show",
             "progress":{"season":1,"episode":5,"position_secs":800,"duration_secs":1200}}]},
            {"id":"newly_ready_tv","items":[
             {"id":"series:7","kind":"series","title":"The Show","up_next":{"season":2,"episode":2},"progress":$bookmark},
             {"id":"series:7","kind":"series","title":"The Show","up_next":{"season":2,"episode":3},"progress":null}]}
        ]}"""
        activity.onHome(home, JSONObject(home), false)
        resolveReply = ::playableResolve
        series7Reply = { json("{}") }
    }

    @Test
    fun newlyReadyResumesItsOwnEpisodeBeforeAnySeriesRead() {
        showArrivals()
        command("""{"cmd":"play_media","media_id":"series:7","season":2,"episode":2}""")
        val cue = engine.resumePrompts.single()
        assertEquals(315.0, cue.getDouble("position_secs"), 0.0)
        assertEquals(2, cue.getInt("season"))
        assertEquals(2, cue.getInt("episode"))
        assertFalse(saw("GET /api/v1/series/7"))
        command("""{"cmd":"play_media","media_id":"series:7","season":2,"episode":2,"resume_confirmed":true}""")
        await("arrival playing") { playback.session != null }
        val resolve = resolveBodies().single()
        assertEquals(2, resolve.getInt("season"))
        assertEquals(2, resolve.getInt("episode"))
        assertEquals(315.0, playback.snapshot().positionSecs, 0.5)
    }

    @Test
    fun newlyReadyResumesTheRestoredEpisodeAfterRemoveAndUndo() {
        // Undo restores the original play times, both older than the intervening Home clear.
        val latest = """{"season":1,"episode":5,"position_secs":800,"duration_secs":1200,"last_played":"2026-11-01T10:20:00Z"}"""
        val earlier = """{"season":2,"episode":2,"position_secs":315,"duration_secs":1200,"last_played":"2026-11-01T10:00:00Z"}"""
        fun home(time: String, removed: Boolean = false): String {
            val continuing = if (removed) "" else
                """{"id":"continue-tv","items":[{"id":"series:7","kind":"series","progress":$latest}]},"""
            val progress = if (removed) "null" else earlier
            return """{"generated_at":"$time","rails":[$continuing
                {"id":"newly_ready_tv","items":[{"id":"series:7","kind":"series","title":"The Show",
                 "up_next":{"season":2,"episode":2},"progress":$progress}]}]}"""
        }
        val original = home("2026-11-01T11:00:00Z")
        activity.onHome(original, JSONObject(original), false)
        resolveReply = ::playableResolve
        series7Reply = { json("{}") }
        val removedAt = "2026-11-01T11:01:00Z"
        homeReply = { json(home(removedAt, removed = true)) }
        command("""{"cmd":"remove_history","media_id":"series:7"}""")
        await("Home without the removed bookmark") { engine.homes.lastOrNull()?.str("generated_at") == removedAt }

        val restoredAt = "2026-11-01T11:02:00Z"
        homeReply = { json(home(restoredAt)) }
        historyRestoreReply = {
            json("""{"removal_id":"rem-1","media_id":"series:7","restored_rows":2,"latest_progress":$latest}""")
        }
        command("""{"cmd":"restore_history","media_id":"series:7","removal_id":"rem-1"}""")
        await("Home after Undo") { engine.homes.lastOrNull()?.str("generated_at") == restoredAt }
        command("""{"cmd":"play_media","media_id":"series:7","season":2,"episode":2,"resume_confirmed":true}""")
        await("restored arrival playing") { playback.session != null }
        assertEquals(315.0, playback.snapshot().positionSecs, 0.5)
        command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":5}""")
        assertEquals(800.0, engine.resumePrompts.single().getDouble("position_secs"), 0.0)
    }

    @Test
    fun newlyReadyUsesLocalStopEvenWhenTheTvClockIsBehindBrain() {
        val generated = java.time.Instant.now().plusSeconds(60)
        val home = """{"generated_at":"$generated","rails":[{"id":"newly_ready_tv","items":[
            {"id":"series:7","kind":"series","up_next":{"season":2,"episode":2},"progress":null}]}]}"""
        activity.onHome(home, JSONObject(home), false)
        val release = CountDownLatch(1)
        progressReply = {
            release.await(15, TimeUnit.SECONDS)
            json("""{"applied":true}""")
        }
        resolveReply = ::playableResolve
        series7Reply = { json("{}") }
        try {
            activity.onMediaClosing(
                VelvetPlaybackController.Session(
                    "https://cdn.example/episode.mkv", "The Show", "",
                    PlayContext("series:7", "series", "The Show", 2, 2, null),
                ),
                40.0, 1200.0, ended = false,
            )
            await("Stop posting") { saw("POST /api/v1/progress") }
            val body = JSONObject(requests.first { it.first == "POST /api/v1/progress" }.second)
            assertTrue(java.time.Instant.parse(body.getString("last_played")).isBefore(generated))
            // A refresh that started before the write must not turn the local position back into zero.
            activity.onHome(home, JSONObject(home), false)
            command("""{"cmd":"play_media","media_id":"series:7","season":2,"episode":2,"resume_confirmed":true}""")
            await("immediate replay") { playback.session != null }
            assertEquals(40.0, playback.snapshot().positionSecs, 0.5)
        } finally {
            release.countDown()
        }
    }

    @Test
    fun newlyReadyHonorsUndoBeforeTheNextHomeArrives() {
        val cleared = """{"generated_at":"2026-11-01T11:01:00Z","rails":[{"id":"newly_ready_tv","items":[
            {"id":"series:7","kind":"series","up_next":{"season":2,"episode":2},"progress":null}]}]}"""
        activity.onHome(cleared, JSONObject(cleared), false)
        historyRestoreReply = {
            json("""{"removal_id":"rem-1","media_id":"series:7","restored_rows":1,
                 "latest_progress":{"season":2,"episode":2,"position_secs":315,"duration_secs":1200,
                 "last_played":"2026-11-01T10:00:00Z"}}""")
        }
        val release = CountDownLatch(1)
        homeReply = {
            release.await(15, TimeUnit.SECONDS)
            json(HOME)
        }
        resolveReply = ::playableResolve
        series7Reply = { json("{}") }
        try {
            command("""{"cmd":"restore_history","media_id":"series:7","removal_id":"rem-1"}""")
            await("Undo acknowledged") { engine.historyActions.any { it.optString("action") == "restore" && it.optBoolean("ok") } }
            command("""{"cmd":"play_media","media_id":"series:7","season":2,"episode":2,"resume_confirmed":true}""")
            await("restored episode starts before Home refresh") { playback.session != null }
            assertEquals(315.0, playback.snapshot().positionSecs, 0.5)
        } finally {
            release.countDown()
        }
    }

    @Test
    fun refreshedArrivalClearWinsOverAPreparedResolveAndLeavesContinueWatchingAlone() {
        showArrivals()
        command("""{"cmd":"prepare_play","media_id":"series:7","season":2,"episode":2}""")
        await("arrival prepared") { activity.hasPreparedPlay }
        showArrivals(cleared = true)
        command("""{"cmd":"play_media","media_id":"series:7","season":2,"episode":2}""")
        await("cleared episode playing") { playback.session != null }
        assertTrue(engine.resumePrompts.isEmpty())
        assertEquals(0.0, playback.snapshot().positionSecs, 0.0)
        assertEquals(1, resolveBodies().size)

        command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":5}""")
        assertEquals(800.0, engine.resumePrompts.single().getDouble("position_secs"), 0.0)
    }

    @Test
    fun unstartedArrivalDoesNotBorrowAnotherEpisodesBookmark() {
        showArrivals()
        command("""{"cmd":"play_media","media_id":"series:7","season":2,"episode":3}""")
        await("unstarted arrival playing") { playback.session != null }
        assertEquals(3, resolveBodies().single().getInt("episode"))
        assertTrue(engine.resumePrompts.isEmpty())
        assertEquals(0.0, playback.snapshot().positionSecs, 0.0)
    }

    @Test
    fun newlyReadyAnimeUsesTheMonitoredWorkEvenWithTheSameTmdbAlias() {
        val home = """{"rails":[
            {"id":"continue-anime","items":[
             {"id":"al:70001","kind":"anime","work_id":72,"ids":{"tmdb":7},"progress":{"season":1,"episode":5,"position_secs":800}},
             {"id":"work:71","kind":"anime","work_id":71,"ids":{"tmdb":7},"progress":{"season":1,"episode":2,"position_secs":510}}]},
            {"id":"newly_ready_anime","items":[
             {"id":"al:70001","kind":"anime","work_id":72,"ids":{"tmdb":7},"up_next":{"season":1,"episode":2},
              "progress":{"season":1,"episode":2,"position_secs":315}}]}
        ]}"""
        activity.onHome(home, JSONObject(home), false)
        resolveReply = ::playableResolve
        command("""{"cmd":"play_media","media_id":"al:70001","season":1,"episode":2,"resume_confirmed":true}""")
        await("arrival work playing") { playback.session != null }
        val resolve = resolveBodies().single()
        assertEquals("al:70001", resolve.getString("media_id"))
        assertEquals(72L, resolve.getLong("work_id"))
        assertEquals(1, resolve.getInt("season"))
        assertEquals(2, resolve.getInt("unit"))
        assertEquals(315.0, playback.snapshot().positionSecs, 0.5)
        command("""{"cmd":"play_media","media_id":"work:71","season":1,"episode":2}""")
        assertEquals(510.0, engine.resumePrompts.single().getDouble("position_secs"), 0.0)
    }

    @Test
    fun switchingViewersDropsNewlyReadyBookmarks() {
        withProfiles()
        showArrivals()
        selectProfile("profile:a", "profile:b")
        awaitViewer("profile:b")
        command("""{"cmd":"play_media","media_id":"series:7","season":2,"episode":2}""")
        await("other viewer starts fresh") { playback.session != null }
        assertTrue(engine.resumePrompts.none { it.has("position_secs") })
        assertEquals(0.0, playback.snapshot().positionSecs, 0.0)
    }

    @Test
    fun startFromBeginningProtectsPriorBookmarkForTwoMinutes() {
        val homeWithProgress = """{"brain_name":"b","rails":[{"id":"continue_watching","section":"movies","title":"Continue Watching","items":[
            {"id":"movie:9001","ids":{"tmdb":9001},"kind":"movie","title":"Constantine","runtime_mins":121,
             "progress":{"position_secs":1846.0,"duration_secs":7260.0,"percent":25.4,"watched":false}}
        ]}]}"""
        activity.onHome(homeWithProgress, JSONObject(homeWithProgress), false)
        resolveReply = {
            json("""{"elapsed_ms":10,"candidates":[{"id":"st-1","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}],"auto_play":{"id":"st-1","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}}""")
        }
        requests.clear()

        // Start From Beginning on a movie with a 30:46 (1846s) bookmark.
        command("""{"cmd":"play_media","media_id":"movie:9001","start_from_beginning":true}""")
        await("playback started from beginning") { activity.playbackMode == VelvetPlaybackController.Mode.MEDIA }

        val activeSession = playback.session!!
        assertEquals(1846.0, activeSession.protectedBookmarkSecs, 0.001)

        // Backing out at 15s (< 120s protection window) must NOT overwrite progress in brain or mediaIndex.
        requests.clear()
        activity.onMediaClosing(activeSession, 15.0, 7260.0, ended = false)
        settle()
        assertEquals(false, saw("POST /api/v1/progress"))

        // Once the viewer watches past 2 minutes (130s >= 120s), progress updates normally!
        activity.onMediaClosing(activeSession, 130.0, 7260.0, ended = false)
        await("progress reported past protection window") { saw("POST /api/v1/progress") }
        val reportedBody = JSONObject(requests.last { it.first == "POST /api/v1/progress" }.second)
        assertEquals(130.0, reportedBody.getDouble("position_secs"), 0.001)
        assertEquals(0.0, reportedBody.getDouble("watched_secs"), 0.0)
        assertFalse(reportedBody.has("playback_id"))
        assertFalse(reportedBody.has("event_seq"))
    }

    @Test
    fun fetchStreamsStampsResumeMetadataForPickerAndPlayStreamHonorsStartFromBeginning() {
        val homeWithProgress = """{"brain_name":"b","rails":[{"id":"continue_watching","section":"movies","title":"Continue Watching","items":[
            {"id":"movie:9001","ids":{"tmdb":9001},"kind":"movie","title":"Constantine","runtime_mins":121,
             "progress":{"position_secs":1846.0,"duration_secs":7260.0,"percent":25.4,"watched":false}}
        ]}]}"""
        activity.onHome(homeWithProgress, JSONObject(homeWithProgress), false)
        resolveReply = {
            json("""{"elapsed_ms":10,"candidates":[{"id":"st-1","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}]}""")
        }
        engine.streams.clear()
        command("""{"cmd":"fetch_streams","media_id":"movie:9001","request_id":5}""")
        await("streams delivered") { engine.streams.isNotEmpty() }
        val payload = engine.streams.last()
        assertEquals(1846.0, payload.getDouble("resume_secs"), 0.001)
        assertEquals(7260.0, payload.getDouble("duration_secs"), 0.001)
        val resolveId = payload.getLong("resolve_id")

        // Playing the picked stream with start_from_beginning=true starts playback without re-prompting.
        engine.resumePrompts.clear()
        command("""{"cmd":"play_stream","stream_id":"st-1","url":"${server.url("/movie.mp4")}","title":"Constantine","badge":"4K","resolve_id":$resolveId,"start_from_beginning":true}""")
        await("playback started") { activity.playbackMode == VelvetPlaybackController.Mode.MEDIA }
        assertEquals(0, engine.resumePrompts.size)
    }

    private fun openCue() {
        command(
            """{"cmd":"playback_overlay_state","tray_open":false,"up_next_visible":false,"post_episode_active":false,"resume_prompt_open":true}""",
        )
    }

    private fun playableResolve(): MockResponse {
        val pick = """{"id":"one","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}"""
        return json("""{"auto_play":$pick,"candidates":[$pick]}""")
    }

    @Test
    fun manualSameEpisodeSwitchKeepsProtectedBookmarkForDirectAndBrainSources() {
        val home = """{"rails":[{"id":"continue_watching","items":[
            {"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"The Show",
             "progress":{"season":1,"episode":1,"position_secs":300,"duration_secs":900,"watched":false}}
        ]}]}"""
        activity.onHome(home, JSONObject(home), false)
        resolveReply = ::playableResolve
        command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":1,"start_from_beginning":true}""")
        await("start fresh") { playback.session != null }
        val initial = playback.session!!
        assertEquals(300.0, initial.protectedBookmarkSecs, 0.001)

        command("""{"cmd":"play_stream","url":"${server.url("/movie.mp4?alternate")}","title":"The Show"}""")
        await("direct source switch") { playback.session?.url?.endsWith("?alternate") == true }
        assertEquals(300.0, playback.session!!.protectedBookmarkSecs, 0.001)

        resolveReply = { json("""{"candidates":[{"id":"via-brain","provider":"test"}]}""") }
        command("""{"cmd":"fetch_streams","media_id":"series:7","request_id":2}""")
        await("source picker") { engine.streams.isNotEmpty() }
        val resolveId = engine.streams.last().getLong("resolve_id")
        command("""{"cmd":"play_stream","stream_id":"via-brain","resolve_id":$resolveId}""")
        await("brain source switch") {
            saw("POST /api/v1/streams/play") && playback.session?.url == initial.url
        }
        assertEquals(300.0, playback.session!!.protectedBookmarkSecs, 0.001)
    }

    @Test
    fun backWhileCueIsIdleClosesItAndDiscardsItsPrepare() {
        resolveReply = ::playableResolve
        openCue()
        command("""{"cmd":"prepare_play","media_id":"movie:9001"}""")
        await("speculative resolve") { resolveBodies().size == 1 }

        remote(DpadAction.BACK)
        assertEquals(listOf(DpadAction.BACK), engine.dpads.toList())
        command("""{"cmd":"play_media","media_id":"movie:9001","resume_confirmed":true}""")
        await("fresh resolve starts playback") { playback.session != null }
        assertEquals(2, resolveBodies().size)
    }

    @Test
    fun backDuringCueConfirmationOverVideoCancelsThePlay() {
        playEpisode()
        val original = playback.session!!
        val release = CountDownLatch(1)
        resolveReply = {
            release.await(5, TimeUnit.SECONDS)
            playableResolve()
        }
        try {
            openCue()
            command("""{"cmd":"play_media","media_id":"movie:9001","resume_confirmed":true}""")
            await("confirmed resolve") { resolveBodies().size == 1 }
            remote(DpadAction.BACK)
            assertTrue(engine.resumePrompts.single().getBoolean("close"))
        } finally {
            release.countDown()
        }
        settle()
        assertTrue(playback.session === original)
    }

    @Test
    fun onStopDuringCueConfirmationClosesTheCue() {
        val release = CountDownLatch(1)
        resolveReply = {
            release.await(5, TimeUnit.SECONDS)
            playableResolve()
        }
        try {
            openCue()
            command("""{"cmd":"prepare_play","media_id":"movie:9001"}""")
            await("speculative resolve") { resolveBodies().size == 1 }
            command("""{"cmd":"play_media","media_id":"movie:9001","resume_confirmed":true}""")
            controller.pause().stop()
            assertTrue(engine.resumePrompts.single().getBoolean("close"))
        } finally {
            release.countDown()
        }
        settle()
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
    }

    @Test
    fun duplicatePlayNextSubmissionsAfterEofShareOneAdvanceAndFailureAllowsRetry() {
        playEpisode()
        val release = CountDownLatch(1)
        resolveReply = {
            release.await(5, TimeUnit.SECONDS)
            MockResponse().setResponseCode(500)
        }
        val next = """{"cmd":"play_next_episode","media_id":"series:1","season":3,"episode":6,"mark_current_watched":true}"""
        try {
            command(next)
            await("first advance resolve") { resolveBodies().size == 1 }
            // Match the controller's EOF ordering: report the ended queue before the idle state.
            activity.onMediaClosing(playback.session!!, 1800.0, 1800.0, ended = true)
            command(next)
            settle()
            assertEquals(1, resolveBodies().size)
        } finally {
            release.countDown()
        }
        openCue()
        await("failed advance handled") { engine.resumePrompts.any { it.optBoolean("close") } }

        resolveReply = ::playableResolve
        command(next)
        await("advance retry starts episode six") { playback.session?.context?.episode == 6 }
        assertEquals(2, resolveBodies().size)
    }

    @Test
    fun pickingAnotherEpisodeSupersedesAnAdvanceStillResolving() {
        playEpisode()
        val release = CountDownLatch(1)
        resolveReply = {
            release.await(5, TimeUnit.SECONDS)
            playableResolve()
        }
        try {
            command("""{"cmd":"play_next_episode","media_id":"series:1","season":3,"episode":6,"mark_current_watched":true}""")
            await("auto advance resolve") { resolveBodies().size == 1 }
            resolveReply = ::playableResolve
            command("""{"cmd":"play_next_episode","media_id":"series:1","season":3,"episode":8,"mark_current_watched":false}""")
            await("picked episode starts") { playback.session?.context?.episode == 8 }
        } finally {
            release.countDown()
        }
        settle()
        assertEquals(8, playback.session?.context?.episode)
    }

    private val playerListener: Player.Listener
        get() = VelvetPlaybackController::class.java.getDeclaredField("playerListener").run {
            isAccessible = true
            get(playback) as Player.Listener
        }

    private val exoPlayer: androidx.media3.exoplayer.ExoPlayer
        get() = VelvetPlaybackController::class.java.getDeclaredField("player").run {
            isAccessible = true
            get(playback) as androidx.media3.exoplayer.ExoPlayer
        }

    /** The playback id the engine stamps on a Play Next / countdown binge (Android's own). */
    private val playingId: String
        get() = MainActivity::class.java.getDeclaredField("playbackSessionId").run {
            isAccessible = true
            get(activity) as String
        }

    private fun bingeNext(episode: Int, playbackId: String = playingId) =
        """{"cmd":"play_next_episode","media_id":"series:1","season":3,"episode":$episode,"mark_current_watched":true,""" +
            """"binge":true,"playback_id":"$playbackId"}"""

    /** Gives series:1 a queue that knows S3E6 follows the playing S3E5. */
    private fun knownSuccessor() {
        series1Reply = { json(SERIES_ONE) }
        series1SeasonThreeReply = { json(SERIES_ONE_SEASON_THREE) }
    }

    private fun awaitKnownSuccessor() = await("queue knows episode six is next") {
        engine.playbackQueues.lastOrNull()?.optJSONObject("next_episode")?.optInt("episode") == 6
    }

    private fun watchedReports() = requests.count {
        it.first == "POST /api/v1/progress" && JSONObject(it.second).optBoolean("watched")
    }

    private val pinHash = "a".repeat(40)
    private val pinPath = "Pack/E02.mkv"
    private val stageRequest = "POST /api/v1/pins/71/resolve?stage_for_play=true"
    private val playRequest = "POST /api/v1/streams/play"

    private fun pinStage(): JSONObject {
        val now = java.time.Instant.now()
        return JSONObject("""{"stage_id":"stage-a","lease_id":"temporary","resolved_at":"$now",
            "primary":{"direct_url":"https://example.invalid/provisional","provider_id":"premiumize",
                       "expires_at":"${now.plusSeconds(90)}","headers":[["X-Test","provisional"]]},
            "pin_hit":{"pin":{"pin_id":8,"revision":0,"work_id":71,"cut":"default","scope":"work",
                "numbering_scheme":"cour_relative","curation_tier":"none","pinned_at":"$now","last_used_at":"$now",
                "provider_id":"premiumize","info_hash":"$pinHash"},
                "unit":{"unit_kind":"episode","unit":2},
                "file":{"file_idx":1,"file_path":"$pinPath","byte_length":999,"state":"verified",
                    "confidence":1.0,"span":{"unit_kind":"episode","unit_start":2,"unit_end":2}}}}""")
    }

    private fun withPlan(response: JSONObject): JSONObject {
        val candidate = response.getJSONArray("candidates").getJSONObject(0)
        candidate.remove("file_idx")
        return response.put("season_plan", JSONObject("""{"work_id":71,"remembered":{"pin_id":8,"revision":0},
            "sources":[{"index":0,"line":"Remembered · E2–5","remembered":true,
                "choice":"scoped-choice","pick_id":"season:bound"}]}"""))
    }

    @Test
    fun phonePickUsesTheCurrentOfferAndRejectsADifferentFileWithTheSameBasename() {
        val response = withPlan(JSONObject("""{"candidates":[
            {"id":"dup","provider":"test","debrid_provider":"premiumize","filename":"$pinPath",
             "info_hash":"$pinHash","size_bytes":999,"cached":true,"score":100},
            {"id":"dup","provider":"other","debrid_provider":"premiumize","filename":"Other/E02.mkv",
             "info_hash":"$pinHash","size_bytes":999,"cached":true,"score":100}
        ]}"""))
        response.put("auto_play", response.getJSONArray("candidates").getJSONObject(1))
        resolveReply = { json(response.toString()) }
        val hit = pinStage().getJSONObject("pin_hit")
        hit.getJSONObject("unit").put("season_num", 1)
        val file = hit.getJSONObject("file").put("path_only", true).put("file_path", "Other/E02.mkv")
        playStreamReply = {
            json(JSONObject().put("direct_url", server.url("/supplier.mp4").toString()).put("lease_id", "rejected")
                .put("playback_id", "0102").put("pin_playback_id", "01-02").put("pin_hit", hit).toString())
        }
        fun pick(id: String) = command("""{"cmd":"play_media","media_id":"series:1","season":1,
            "episode":2,"stream_id":"season:$id"}""")
        pick("expired")
        await("stale pick goes to Sources") { engine.streams.isNotEmpty() }
        assertFalse(saw(playRequest))
        pick("bound")
        await("reject conflicting file") { released("rejected") == 1 }
        assertFalse(engine.playback?.playing == true)
        val body = JSONObject(requests.single { it.first == playRequest }.second)
        assertEquals("dup", body.getString("stream_id"))
        assertEquals("scoped-choice", body.getString("season_choice"))
        assertTrue(body.getBoolean("manual_choice"))
        assertEquals(pinPath, body.getJSONObject("candidate").getString("filename"))
        file.put("file_path", pinPath)
        playStreamReply = {
            json(JSONObject().put("direct_url", server.url("/supplier.mp4").toString()).put("lease_id", "accepted")
                .put("playback_id", "0304").put("pin_playback_id", "03-04").put("pin_hit", hit).toString())
        }
        pick("bound")
        await("adopt exact file") { playback.session?.brainPlaybackId == "0304" }
        assertEquals(2, requests.count { it.first == playRequest })
    }

    @Test
    fun forgetThePrintShownByThisPickerOnceAndKeepThePlaybackOfferOffZig() {
        val picker = withPlan(JSONObject("""{"candidates":[{"id":"test:1","info_hash":"$pinHash",
            "filename":"$pinPath","debrid_provider":"premiumize","score":25,"cached":true}]}"""))
        resolveReply = { json(picker.toString()) }
        command("""{"cmd":"play_media","media_id":"series:1","season":1,"episode":2}""")
        await("choice") { engine.streams.isNotEmpty() }
        val response = engine.streams.single()
        assertEquals("Remembered · E2–5", response.getJSONArray("candidates").getJSONObject(0).getString("season_line"))
        assertTrue(response.getBoolean("can_forget_print"))
        assertFalse(response.toString().contains("scoped-choice"))
        val id = response.getLong("resolve_id")
        val path = "POST /api/v1/pins/71/clear"
        command("""{"cmd":"forget_print","resolve_id":${id + 1}}""")
        settle()
        assertFalse(saw(path))
        repeat(2) { command("""{"cmd":"forget_print","resolve_id":$id}""") }
        await("forget") { saw(path) }
        settle()
        val body = JSONObject(requests.single { it.first == path }.second)
        assertEquals("default", body.getString("cut"))
        assertEquals(8L, body.getJSONObject("expected").getLong("pin_id"))
        assertEquals(0L, body.getJSONObject("expected").getLong("revision"))
        assertFalse(saw(playRequest))
    }

    private fun pinQueue(pathOnly: Boolean = false, configure: (JSONObject) -> Unit = {}): PlaybackSeriesQueue {
        val home = """{"rails":[{"id":"popular","items":[
            {"id":"work:71","work_id":71,"kind":"anime","title":"Show"}]}]}"""
        activity.onHome(home, JSONObject(home), false)
        resolveReply = ::playableResolve
        command("""{"cmd":"play_media","media_id":"work:71","season":1,"episode":1}""")
        await("native queue") { engine.playbackQueues.lastOrNull()?.optJSONObject("next_episode")?.optInt("episode") == 2 }
        val queue = MainActivity::class.java.getDeclaredField("playbackQueue").run {
            isAccessible = true
            get(activity) as PlaybackSeriesQueue
        }
        val candidate = JSONObject("""{"id":"test:1","provider":"test","debrid_provider":"premiumize",
            "raw_title":"Test","filename":"$pinPath","size_bytes":999,"file_idx":1,"info_hash":"$pinHash",
            "seeders":1,"cached":true,"score":100,"optical_badge":"unknown","parsed":{"resolution":1080,
            "codec":"HEVC","audio":"AAC","channels":"2.0","hdr":"SDR","is_remux":false,"is_webdl":true,"is_cam":false}}""")
        val response = JSONObject().put("elapsed_ms", 5).put("auto_play", candidate)
            .put("candidates", org.json.JSONArray().put(candidate))
        if (pathOnly) withPlan(response)
        configure(response)
        requests.clear()
        resolveReply = { json(response.toString()) }
        creditsTick(queue, 1000.0 - queue.creditsWindowSecs(1000.0) - 10.0)
        await("ordinary pre-resolve") { queue.getPreResolved("work:71", 1, 2) != null }
        assertFalse(saw(stageRequest))
        return queue
    }

    @Test
    fun playNextUsesThePromotedProfileOfferAndItsResolvedLanguage() {
        val room = withProfiles()
        val queue = pinQueue(pathOnly = true) { response ->
            val rows = response.getJSONArray("candidates")
            rows.put(rows.getJSONObject(0))
            rows.put(0, JSONObject("""{"id":"manual","cached":true,"score":110}"""))
            response.getJSONObject("season_plan").getJSONArray("sources").getJSONObject(0).put("index", 1)
            response.put("audio_mode", "dual").put("preferred_audio_lang", "en").put("preferred_subtitle_lang", "fr")
        }
        val pre = requireNotNull(queue.getPreResolved("work:71", 1, 2))
        assertTrue(SeasonPlayback.bound(pre.resolved.json.getJSONObject("auto_play")))
        val hint = room.log.last { it.route == "POST /api/v1/streams/resolve" }
        assertEquals("profile:a", hint.viewer)
        val request = JSONObject(hint.body)
        assertEquals(2, request.getInt("unit"))
        assertFalse(request.has("audio_mode"))
        assertFalse(request.has("preferred_audio_lang"))
        assertFalse(request.has("preferred_subtitle_lang"))
        val hit = pinStage().getJSONObject("pin_hit")
        hit.getJSONObject("file").put("path_only", true)
        playStreamReply = {
            json(JSONObject().put("direct_url", server.url("/supplier.mp4").toString()).put("lease_id", "next")
                .put("playback_id", "0102").put("pin_playback_id", "01-02").put("pin_hit", hit).toString())
        }
        commitPin()
        await("promoted successor") { playback.session?.brainPlaybackId == "0102" }
        assertEquals(1, resolveBodies().size)
        val body = JSONObject(requests.single { it.first == playRequest }.second)
        assertEquals("scoped-choice", body.getString("season_choice"))
        assertEquals("test:1", body.getString("stream_id"))
        assertEquals(ResolvedLanguages("dual", "en", "fr"), playback.session?.context?.resolvedLanguages)
    }

    private fun creditsTick(queue: PlaybackSeriesQueue, position: Double = 990.0) {
        val snapshot = playback.snapshot().copy(positionSecs = position, durationSecs = 1000.0)
        MainActivity::class.java.getDeclaredMethod("maybePreResolveNext", PlaybackSeriesQueue::class.java,
            VelvetPlaybackController.Snapshot::class.java, String::class.java).apply {
            isAccessible = true
        }.invoke(activity, queue, snapshot, "2026-12-11")
    }

    private fun commitPin() = command("""{"cmd":"play_next_episode","media_id":"work:71","season":1,
        "episode":2,"mark_current_watched":true,"binge":true,"playback_id":"$playingId"}""")

    private fun released(id: String) = requests.count {
        it.first == "POST /api/v1/streams/release" && JSONObject(it.second).optString("lease_id") == id
    }

    private fun awaitStage() = await("stage ready") {
        MainActivity::class.java.getDeclaredField("stagedPin").run {
            isAccessible = true
            get(activity) != null
        }
    }

    @Test
    fun playNextRefreshesAnExpiredSeasonOfferWithoutRepeatedBackgroundLookups() {
        val queue = pinQueue(pathOnly = true)
        val count = resolveBodies().size
        org.robolectric.shadows.ShadowSystemClock.advanceBy(java.time.Duration.ofMinutes(6))
        assertNull(queue.getPreResolved("work:71", 1, 2))
        assertNull(queue.shouldPreResolve(990.0, 1000.0, "2026-12-11"))
        resolveReply = ::playableResolve
        commitPin()
        await("fresh successor") { playback.session?.context?.episode == 2 }
        assertEquals(count + 1, resolveBodies().size)
        assertFalse(saw(playRequest))
    }

    @Test
    fun rejectedLearningOfferCannotSpendAnAddonGrabFromTheSameList() {
        val pack = """{"id":"pack","provider":"fixture","debrid_provider":"premiumize",
            "info_hash":"$pinHash","filename":"$pinPath","size_bytes":999,"score":104,"cached":true}"""
        val addon = """{"id":"aio:play:${"1".repeat(32)}","provider":"aio","cached":true,"score":101}"""
        resolveReply = {
            json("""{"auto_play":$pack,"candidates":[$pack,$addon],"season_plan":{"work_id":71,
                "sources":[{"index":0,"choice":"learn:old","remembered":false}]}}""")
        }
        playStreamReply = {
            resolveReply = ::playableResolve
            json("""{"code":"PIN_CONFLICT"}""").setResponseCode(409)
        }
        command("""{"cmd":"play_media","media_id":"series:1","season":1,"episode":2}""")
        await("conflict decided") {
            engine.streams.any { it.has("candidates") } || requests.count { it.first == playRequest } > 1
        }
        val only = JSONObject(requests.single { it.first == playRequest }.second)
        assertEquals("learn:old", only.getString("season_choice"))
        assertFalse(engine.streams.last().has("auto_play"))
        assertEquals("one", engine.streams.last().getJSONArray("candidates").getJSONObject(0).getString("id"))
        assertFalse(engine.playback?.playing == true)
    }

    @Test
    fun aRejectedOfferRefreshesOnlyThePickerWithoutAutoplayingItsReplacement() {
        val queue = pinQueue(pathOnly = true)
        val count = resolveBodies().size
        resolveReply = ::playableResolve
        playStreamReply = { json("""{"code":"PIN_CONFLICT"}""").setResponseCode(409) }
        commitPin()
        await("source choice after restart") { engine.streams.any { it.has("candidates") } }
        val picker = engine.streams.last()
        assertEquals(count + 1, resolveBodies().size)
        assertEquals("one", picker.getJSONArray("candidates").getJSONObject(0).getString("id"))
        assertEquals(2, picker.getInt("episode"))
        assertTrue(picker.getBoolean("unsolicited"))
        assertFalse(picker.has("auto_play"))
        assertNull(queue.getPreResolved("work:71", 1, 2))
        assertEquals(1, requests.count { it.first == playRequest })
        assertEquals(1, playback.session?.context?.episode)
    }

    @Test
    fun backCancelsTheFreshPickerAfterARejectedOffer() {
        val queue = pinQueue(pathOnly = true)
        val count = resolveBodies().size
        val gate = CountDownLatch(1)
        resolveReply = {
            gate.await(5, TimeUnit.SECONDS)
            playableResolve()
        }
        playStreamReply = { json("""{"code":"PIN_CONFLICT"}""").setResponseCode(409) }
        commitPin()
        await("picker refresh") { resolveBodies().size > count }
        creditsTick(queue)
        remote(DpadAction.BACK)
        gate.countDown()
        settle()
        assertEquals(count + 1, resolveBodies().size)
        assertFalse(engine.streams.any { it.has("candidates") })
        assertEquals(1, requests.count { it.first == playRequest })
        assertEquals(1, playback.session?.context?.episode)
    }

    @Test
    fun pausedDuringPickerRefreshReleasesThePendingLookupWithoutStartingAnything() {
        pinQueue(pathOnly = true)
        val count = resolveBodies().size
        val gate = CountDownLatch(1)
        resolveReply = {
            gate.await(5, TimeUnit.SECONDS)
            playableResolve()
        }
        playStreamReply = { json("""{"code":"PIN_CONFLICT"}""").setResponseCode(409) }
        commitPin()
        await("refresh begins") { resolveBodies().size > count }
        val pending = MainActivity::class.java.getDeclaredField("sourcesPending").apply { isAccessible = true }
        assertTrue(pending.getBoolean(activity))
        controller.pause()
        gate.countDown()
        await("paused refresh cleared pending lookup") { !pending.getBoolean(activity) }
        controller.resume()
        assertFalse(engine.streams.any { it.has("candidates") })
        assertEquals(1, requests.count { it.first == playRequest })
        assertEquals(1, playback.session?.context?.episode)
    }

    @Test
    fun creditsForPathOnlyInventoryKeepTheLocalKeyInsideTheConfirmation() {
        val queue = pinQueue(pathOnly = true)
        fun staged() = pinStage().apply {
            getJSONObject("pin_hit").getJSONObject("file").put("path_only", true).put("file_idx", 44)
        }
        stageReply = { json(staged().toString()) }
        creditsTick(queue)
        awaitStage()
        playStreamReply = {
            json(JSONObject().put("direct_url", server.url("/supplier.mp4").toString()).put("lease_id", "active")
                .put("playback_id", "next").put("pin_hit", staged().getJSONObject("pin_hit")).toString())
        }
        commitPin()
        await("bound") { playback.session?.brainPlaybackId == "next" }
        val body = JSONObject(requests.single { it.first == playRequest }.second)
        assertTrue(body.isNull("file_idx"))
        assertEquals("scoped-choice", body.getString("season_choice"))
        assertTrue(body.getJSONObject("candidate").isNull("file_idx"))
        assertEquals(44L, body.getJSONObject("confirm_pre_resolved").getJSONObject("selection").getLong("file_idx"))
    }

    @Test
    fun sameFileFromANewerPinCannotReplaceThePreResolvedNextEpisode() {
        val queue = pinQueue(pathOnly = true)
        stageReply = {
            json(pinStage().apply {
                getJSONObject("pin_hit").getJSONObject("file").put("path_only", true).put("file_idx", 44)
                getJSONObject("pin_hit").getJSONObject("pin").put("revision", 2)
            }.toString())
        }
        creditsTick(queue)
        await("release changed stage") { released("temporary") == 1 }
        assertFalse(saw(playRequest))
        assertNull(MainActivity::class.java.getDeclaredField("stagedPin").run {
            isAccessible = true
            get(activity)
        })
    }

    @Test
    fun creditsPinConfirmsOnlyOnBingeAndAdoptsOrdinaryPlay() {
        val queue = pinQueue()
        creditsTick(queue, 500.0)
        assertFalse(saw(stageRequest))
        creditsTick(queue)
        creditsTick(queue)
        await("credits pin stage") { saw(stageRequest) }
        awaitStage()
        val body = JSONObject(requests.single { it.first == stageRequest }.second)
        assertEquals("credits_window", body.getString("intent"))
        assertEquals("default", body.getString("cut"))
        assertTrue(body.getJSONObject("target").isNull("season_num"))
        assertTrue(prefetchHeaders.contains(stageRequest to "1"))
        assertEquals(2, body.getJSONObject("target").getInt("unit"))
        assertFalse(saw(playRequest))
        assertEquals(1, exoPlayer.mediaItemCount)
        playStreamReply = {
            json(JSONObject().put("direct_url", server.url("/supplier.mp4").toString()).put("lease_id", "active")
                .put("headers", org.json.JSONArray("""[["X-Test","committed"]]"""))
                .put("playback_id", "new-play").put("pin_hit", pinStage().getJSONObject("pin_hit")).toString())
        }
        commitPin()
        await("confirmed successor") { playback.session?.brainPlaybackId == "new-play" && released("temporary") == 1 }
        val play = JSONObject(requests.single { it.first == playRequest }.second)
        val confirm = play.getJSONObject("confirm_pre_resolved")
        assertEquals("stage-a", confirm.getString("stage_id"))
        assertEquals(0L, confirm.getJSONObject("selection").getLong("revision"))
        assertEquals(pinPath, confirm.getJSONObject("selection").getString("file_path"))
        assertFalse(play.toString().contains("provisional"))
        assertEquals("active", playback.session?.lease?.id)
        assertEquals(1, playback.adoptedItems)
        await("provider redirect") { supplierRequests.any { it.first == "/supplier-hop.mp4" } }
        assertTrue(supplierRequests.contains("/supplier.mp4" to "committed"))
        assertTrue(supplierRequests.filter { it.first == "/supplier-hop.mp4" }.all { it.second == null })
        assertEquals(0, released("active"))
        command("""{"cmd":"stop"}""")
        await("active release") { released("active") == 1 }
    }

    @Test
    fun creditsPinLateAfterStopOnlyReleasesItsLease() {
        val gate = CountDownLatch(1)
        stageReply = {
            gate.await(5, TimeUnit.SECONDS)
            json(pinStage().toString())
        }
        creditsTick(pinQueue())
        await("stage requested") { saw(stageRequest) }
        command("""{"cmd":"stop"}""")
        gate.countDown()
        await("late stage released") { released("temporary") == 1 }
        assertFalse(saw(playRequest))
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
    }

    @Test
    fun creditsPinReentryIgnoresReorderedResponseAndConflictRequiresChoice() {
        val gate = CountDownLatch(1)
        stageReply = {
            gate.await(5, TimeUnit.SECONDS)
            json(pinStage().toString())
        }
        val queue = pinQueue()
        creditsTick(queue)
        await("first stage") { saw(stageRequest) }
        creditsTick(queue, 400.0)
        stageReply = { json(pinStage().put("stage_id", "new").put("lease_id", "second").toString()) }
        creditsTick(queue)
        await("second stage") { requests.count { it.first == stageRequest } == 2 }
        awaitStage()
        gate.countDown()
        await("old stage released") { released("temporary") == 1 }
        playStreamReply = { MockResponse().setResponseCode(409) }
        commitPin()
        await("choice after conflict") { released("second") == 1 && engine.streams.any { it.has("candidates") } }
        val play = JSONObject(requests.single { it.first == playRequest }.second)
        assertEquals("new", play.getJSONObject("confirm_pre_resolved").getString("stage_id"))
        assertFalse(engine.streams.last().has("auto_play"))
        assertEquals(1, playback.session?.context?.episode)
    }

    @Test
    fun creditsPinChangedRevisionCannotBeAdopted() {
        creditsTick(pinQueue())
        await("stage") { saw(stageRequest) }
        awaitStage()
        playStreamReply = {
            val hit = pinStage().getJSONObject("pin_hit")
            hit.getJSONObject("pin").put("revision", 4)
            json(JSONObject().put("direct_url", server.url("/movie.mp4").toString()).put("lease_id", "rejected")
                .put("playback_id", "another-play").put("pin_hit", hit).toString())
        }
        commitPin()
        await("mismatched lease released") { released("rejected") == 1 && released("temporary") == 1 }
        assertEquals(1, requests.count { it.first == playRequest })
        assertEquals(0, playback.adoptedItems)
    }

    @Test
    fun creditsPinTraySelectionReleasesWithoutConfirming() {
        creditsTick(pinQueue())
        awaitStage()
        command("""{"cmd":"play_next_episode","media_id":"work:71","season":1,"episode":2}""")
        await("tray play") { playback.session?.context?.episode == 2 && released("temporary") == 1 }
        assertFalse(JSONObject(requests.single { it.first == playRequest }.second).has("confirm_pre_resolved"))
        assertEquals(0, playback.adoptedItems)
    }

    @Test
    fun creditsPinExpiredAtCommitFallsBackToOriginalCandidate() {
        creditsTick(pinQueue())
        awaitStage()
        org.robolectric.shadows.ShadowSystemClock.advanceBy(java.time.Duration.ofSeconds(30))
        commitPin()
        await("normal play") { playback.session?.context?.episode == 2 && released("temporary") == 1 }
        val request = JSONObject(requests.single { it.first == playRequest }.second)
        assertFalse(request.has("confirm_pre_resolved"))
        assertEquals("test:1", request.getString("stream_id"))
    }

    @Test
    fun creditsPinLegacyReplyReleasesAndUsesNormalPlay() {
        stageReply = { json(pinStage().apply { remove("stage_id") }.toString()) }
        creditsTick(pinQueue())
        await("unusable stage released") { released("temporary") == 1 }
        commitPin()
        await("ordinary play") { playback.session?.context?.episode == 2 }
        assertFalse(JSONObject(requests.single { it.first == playRequest }.second).has("confirm_pre_resolved"))
        assertEquals(1, playback.adoptedItems)
    }

    @Test
    fun creditsPinRequiresPositiveIdAndNonnegativeRevision() {
        val scope = PinScope("outgoing", 1, 42, PinTarget(71, 2, "work:71", 1),
            PinFileKey("premiumize", pinHash, 1, pinPath, 999))
        fun read(id: Long, revision: Long?): CreditsPin? {
            val response = pinStage()
            response.getJSONObject("pin_hit").getJSONObject("pin").put("pin_id", id).put("revision", revision)
            return CreditsPin.read(scope, response, android.os.SystemClock.elapsedRealtime())
        }
        assertNull(read(8, -1))
        assertNull(read(8, null))
        assertNull(read(0, 0))
        assertNull(read(-1, 0))
        assertNotNull(read(8, 3))
        assertNotNull(read(8, 0))
    }

    @Test
    fun creditsPinRejectsStaleTimeExpiredLinkAndIncompleteFileEvidence() {
        val now = java.time.Instant.parse("2026-12-10T12:00:00Z")
        val started = android.os.SystemClock.elapsedRealtime()
        val key = PinFileKey("premiumize", pinHash, 1, pinPath, 999)
        val scope = PinScope("outgoing", 1, 42, PinTarget(71, 2, "work:71", 1), key)
        fun read(age: Long, expiry: String = now.plusSeconds(60).toString()) = CreditsPin.read(
            scope, pinStage().put("resolved_at", now.minusMillis(age).toString()).apply {
                getJSONObject("primary").put("expires_at", expiry)
            }, started, now,
        )
        assertNull(read(30_000))
        assertNull(read(-1))
        assertNull(read(0, now.toString()))
        assertNull(read(0, "bad"))
        val valid = read(29_999)!!
        assertEquals(1L, valid.remainingMs(now, started))
        assertEquals(0L, valid.remainingMs(now.plusMillis(1), started))
        assertEquals(0L, read(0)!!.remainingMs(now, started + 30_000))
        val hit = pinStage().getJSONObject("pin_hit")
        assertTrue(scope.matches(hit))
        assertFalse(scope.copy(target = scope.target.copy(work = 72)).matches(hit))
        assertFalse(scope.copy(target = scope.target.copy(episode = 3)).matches(hit))
        assertFalse(scope.copy(file = key.copy(path = "E02.mkv")).matches(hit))
        assertFalse(scope.copy(file = key.copy(bytes = 998)).matches(hit))
        assertFalse(scope.copy(file = key.copy(index = 2)).matches(hit))
        assertFalse(scope.copy(file = key.copy(hash = "b".repeat(40))).matches(hit))
        assertFalse(scope.copy(file = key.copy(supplier = "other")).matches(hit))
        hit.getJSONObject("file").put("state", "quarantined")
        assertFalse(scope.matches(hit))
    }

    @Test
    fun creditsPinQueueTransitionDuringPlayRejectsLateBinding() {
        val queue = pinQueue()
        creditsTick(queue)
        awaitStage()
        val gate = CountDownLatch(1)
        playStreamReply = {
            gate.await(5, TimeUnit.SECONDS)
            json(JSONObject().put("direct_url", server.url("/movie.mp4").toString()).put("lease_id", "late")
                .put("playback_id", "late-play").put("pin_hit", pinStage().getJSONObject("pin_hit")).toString())
        }
        commitPin()
        await("play started") { saw(playRequest) }
        queue.advanceTo(queue.buildContextFor(1, 2))
        gate.countDown()
        await("stale play released") { released("late") == 1 && released("temporary") == 1 }
        assertEquals(0, playback.adoptedItems)
        assertEquals(1, requests.count { it.first == playRequest })
    }

    @Test
    fun creditsPinAutoPlayEvidenceAndSuppressionGateStage() {
        val queue = pinQueue()
        val candidate = queue.getPreResolved("work:71", 1, 2)!!.resolved.json.getJSONObject("auto_play")
        assertNotNull(PinFileKey.automatic(candidate))
        for ((field, value) in listOf("cached" to false, "score" to 0, "veto" to 1,
            "filename" to "../E02.mkv", "direct_url" to "https://example.invalid/movie",
            "file_idx" to -1, "size_bytes" to 0, "debrid_provider" to "", "info_hash" to "short")) {
            assertNull(field, PinFileKey.automatic(JSONObject(candidate.toString()).put(field, value)))
        }
        queue.setExternalSegments(VelvetBrainClient.EpisodeSegments(emptyList(), null, suppressUpNext = true))
        creditsTick(queue)
        settle()
        assertFalse(saw(stageRequest))
    }

    @Test
    fun creditsPinNoAcknowledgementUsesOnlyOrdinaryResponse() {
        creditsTick(pinQueue())
        awaitStage()
        commitPin()
        await("legacy play") { playback.session?.context?.episode == 2 && released("temporary") == 1 }
        assertEquals(server.url("/movie.mp4").toString(), playback.session?.url)
        assertNull(playback.session?.supplierHeaders)
        assertEquals(1, requests.count { it.first == playRequest })
    }

    @Test
    fun playNextWhileTheEpisodePlaysAdoptsTheSuccessorIntoTheSamePlayer() {
        knownSuccessor()
        playEpisode()
        awaitKnownSuccessor()
        val player = exoPlayer
        val outgoingItem = player.currentMediaItem!!.mediaId
        val outgoing = requireNotNull(playback.session)
        outgoing.watch.sample(0, 75_000, playing = true, expected = true)
        outgoing.watch.sample(3_000, 78_000, playing = true, expected = true)
        engine.playbackStates.clear()
        engine.playbackInfos.clear()
        resolveReply = ::playableResolve

        assertTrue(playingId.isNotEmpty())
        command(bingeNext(6))
        await("episode six adopted") { playback.session?.context?.episode == 6 }

        assertEquals(1, playback.adoptedItems)
        assertTrue("same ExoPlayer instance", player === exoPlayer)
        assertEquals("predecessor pruned by id", 1, player.mediaItemCount)
        assertTrue(player.currentMediaItem!!.mediaId != outgoingItem)
        assertEquals(3.0, outgoing.watch.watchedSecs, 0.0)
        assertEquals(0.0, requireNotNull(playback.session).watch.watchedSecs, 0.0)
        assertEquals(VelvetPlaybackController.Mode.MEDIA, playback.mode)
        assertTrue("the engine never left playback", engine.playbackStates.none { !it.playing })
        // Item boundary: the engine forgot the previous episode's chapters and Print.
        assertTrue(engine.playbackInfos.first().getJSONArray("chapters").length() == 0)
    }

    @Test
    fun anEpisodeTrayPickWhileTheEpisodePlaysStartsFresh() {
        playEpisode()
        resolveReply = ::playableResolve
        // No binge origin: a tray pick (even of the very next episode) is never adopted.
        command("""{"cmd":"play_next_episode","media_id":"series:1","season":3,"episode":6,"mark_current_watched":false}""")
        await("picked episode starts") { playback.session?.context?.episode == 6 }
        assertEquals(0, playback.adoptedItems)
        assertEquals(1, exoPlayer.mediaItemCount)
    }

    @Test
    fun aStaleBingeIsDroppedWithoutMarkingOrRestartingWhatPlays() {
        knownSuccessor()
        playEpisode()
        awaitKnownSuccessor()
        val playing = playback.session
        resolveReply = ::playableResolve
        // A queued duplicate Play Next from an item that is no longer the live one (or one with
        // no playback id at all) is dropped: no resolve, no watch mark, no restart.
        command(bingeNext(6, playbackId = "stale-playback"))
        command("""{"cmd":"play_next_episode","media_id":"series:1","season":3,"episode":6,"mark_current_watched":true,"binge":true}""")
        settle()
        assertTrue("same session", playback.session === playing)
        assertEquals(5, playback.session?.context?.episode)
        assertEquals(0, resolveBodies().size)
        assertEquals(0, watchedReports())
        assertEquals(0, playback.adoptedItems)
    }

    @Test
    fun aQueuedBingeAfterStopDoesNotRestartFromIdle() {
        knownSuccessor()
        playEpisode()
        awaitKnownSuccessor()
        val stoppedId = playingId
        resolveReply = ::playableResolve
        command("""{"cmd":"stop"}""")
        settle()
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)

        // A binge queued before Stop arrives after Stop: playbackSessionId was cleared, so drop it.
        command(bingeNext(6, playbackId = stoppedId))
        settle()
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
        assertEquals(0, resolveBodies().size)
        assertEquals(0, watchedReports())
    }

    @Test
    fun aBingeWithNoKnownSuccessorStartsFresh() {
        // series:1 here has no queue data: the next episode is unknown, so never "a match".
        playEpisode()
        resolveReply = ::playableResolve
        command(bingeNext(6))
        await("episode six starts") { playback.session?.context?.episode == 6 }
        assertEquals(0, playback.adoptedItems)
        assertEquals(1, exoPlayer.mediaItemCount)
    }

    @Test
    fun aviHintsPreferTheContainerOverEmbeddedMp3AndPreserveTheBoundedMkvFallback() {
        val factory = playback.velvetExtractors(VelvetSubtitleParserFactory())
        fun order(path: String, mime: String): List<Class<*>> =
            factory.createExtractors(Uri.parse("https://example.test/$path"), mapOf("Content-Type" to listOf(mime)))
                .map { it.javaClass }

        val generic = order("stream", "application/octet-stream")
        assertEquals(factory.createExtractors().map { it.javaClass }, generic)
        assertEquals(1, generic.count { it == VelvetAviExtractor::class.java })
        assertFalse(AviExtractor::class.java in generic)
        val avi = factory.createExtractors().filterIsInstance<VelvetAviExtractor>().single()
        assertTrue(avi.underlyingImplementation is AviExtractor)
        assertTrue(Mp3Extractor::class.java in generic)
        assertEquals(1, generic.count { it == BoundedDtsMatroskaExtractor::class.java })
        assertFalse(MatroskaExtractor::class.java in generic)
        for (hinted in listOf(order("stream", "video/x-msvideo"), order("movie.avi", "application/octet-stream"))) {
            assertEquals(generic.groupingBy { it }.eachCount(), hinted.groupingBy { it }.eachCount())
            assertTrue(hinted.indexOf(VelvetAviExtractor::class.java) < hinted.indexOf(Mp3Extractor::class.java))
        }
    }

    @Test
    fun eofWithoutAPictureClosesTheQueueWithoutSavingProgress() {
        knownSuccessor()
        playEpisode()
        awaitKnownSuccessor()
        engine.playbackQueues.clear()
        withProgressClock(firstFrameRendered = false) { advance ->
            advance(80_000)
            playerListener.onPlaybackStateChanged(Player.STATE_ENDED)
        }
        settle()
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
        assertFalse(saw("POST /api/v1/progress"))
        assertFalse(engine.playbackQueues.any { it.optBoolean("ended") })
        assertFalse(engine.playbackQueues.last().getBoolean("active"))
        assertFalse(engine.overlayNeedsArt.last())
    }

    @Test
    fun guestEofWithoutAPictureStillStopsTheLeaseWithoutCompletingTheEpisode() {
        val room = withProfiles("guest")
        playStreamReply = { json("""{"url":"${server.url("/movie.mp4")}","lease_id":"transient"}""") }
        playEpisode()
        activity.onMediaClosing(playback.session!!, 0.5, 0.5, ended = true, firstFrameRendered = false)
        fun stop() = room.log.firstOrNull {
            it.route.endsWith("/progress") && JSONObject(it.body).optBoolean("playback_stopped")
        }
        await("guest lease stop") { stop() != null }
        val report = JSONObject(requireNotNull(stop()).body)
        assertEquals("transient", report.getString("lease_id"))
        assertFalse(report.getBoolean("watched"))
        assertFalse(engine.playbackQueues.any { it.optBoolean("ended") })
    }

    @Test
    fun eofAfterAPictureMarksWatchedAndShowsTheCompletedEpisode() {
        knownSuccessor()
        playEpisode()
        awaitKnownSuccessor()
        withProgressClock { playerListener.onPlaybackStateChanged(Player.STATE_ENDED) }
        await("watched report") { watchedReports() == 1 }
        assertTrue(engine.playbackQueues.last().getBoolean("ended"))
        assertTrue(engine.overlayNeedsArt.last())
    }

    private val splitPlays = CopyOnWriteArrayList<JSONObject>()

    /** The next lookup's [files], of which [auto] leads, and the split [copies] among them. */
    private fun offerFiles(auto: String?, files: String, vararg copies: String, resume: String = "") {
        fun file(id: String) = """{"id":"local:$id","provider":"local","cached":true,"score":900}"""
        val parts = copies.joinToString(",") { copy ->
            val ids = copy.split(" ")
            val rows = ids.withIndex().joinToString(",") { (i, id) -> """{"candidate_id":"local:$id","part":${i + 1}}""" }
            """{"total":${ids.size},"parts":[$rows]}"""
        }
        val reply = """{"auto_play":${auto?.let(::file)},"candidates":[${files.split(" ").joinToString(",", transform = ::file)}],
            "auto_fallback_indices":[1],"episode_parts":[$parts]$resume}"""
        resolveReply = { json(reply) }
    }

    /** S3E5 in three files, next to a single-file copy. */
    private fun playSplitEpisode() {
        offerFiles("p1", "p1 whole p2 p3", "p1 p2 p3")
        playStreamReply = { body ->
            splitPlays += JSONObject(body)
            val n = splitPlays.size
            json("""{"url":"${server.url("/split.mp4?play=$n")}","playback_id":"split-$n","lease_id":"lease-$n"}""")
        }
        knownSuccessor()
        command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5}""")
        awaitSplitPlay("local:p1")
        awaitKnownSuccessor()
    }

    private fun awaitSplitPlay(id: String) = await("$id on screen") {
        splitPlays.lastOrNull()?.optString("stream_id") == id && playback.session?.parts?.candidateId ==
            id.takeIf { it != "local:whole" } && playback.session?.brainPlaybackId == "split-${splitPlays.size}"
    }

    private fun endFile(firstFrameRendered: Boolean = true) =
        withProgressClock(firstFrameRendered) { advance ->
            advance(80_000)
            playerListener.onPlaybackStateChanged(Player.STATE_ENDED)
        }

    private fun progressReports() =
        requests.filter { it.first == "POST /api/v1/progress" }.map { JSONObject(it.second) }

    private fun pickSplit(id: String) {
        val seen = engine.streams.size
        command("""{"cmd":"fetch_streams","media_id":"series:1","season":3,"episode":5,"request_id":${seen + 1}}""")
        await("source list") { engine.streams.size > seen }
        command("""{"cmd":"play_stream","stream_id":"$id","resolve_id":${engine.streams.last().getLong("resolve_id")}}""")
        awaitSplitPlay(id)
    }

    @Test
    fun aSplitEpisodePlaysEveryPartAndIsWatchedOnlyAfterTheLast() {
        playSplitEpisode()
        for (next in listOf("local:p2", "local:p3")) {
            assertTrue(engine.playbackQueues.last().getBoolean("suppress_up_next"))
            assertEquals(0.0, engine.playbackQueues.last().getDouble("credits_window_secs"), 0.0)
            engine.playbackStates.clear()
            endFile()
            assertTrue("held on screen", playback.isHoldingMediaForFallback)
            awaitSplitPlay(next)
            settle()
            assertEquals(0.0, splitPlays.last().getDouble("start_secs"), 0.0)
            assertEquals("split-${splitPlays.size - 1}", splitPlays.last().getString("expected_playback_id"))
            assertTrue(splitPlays.last().getBoolean("strict_expected_playback_id"))
            assertEquals(5, playback.session?.context?.episode)
            assertTrue("never back to the series page", engine.playbackStates.all { it.playing })
        }
        assertEquals(0, watchedReports())
        assertTrue(progressReports().all { it.getDouble("percent") < 88.0 })
        assertEquals(listOf("split-1", "split-2"),
            progressReports().filter { it.optBoolean("playback_stopped") }.map { it.getString("playback_id") })
        assertFalse(engine.playbackQueues.any { it.optBoolean("ended") })
        assertEquals("no lookup of the next episode", 1, resolveBodies().size)
        assertTrue(splitPlays[2].getLong("switch_seq") > splitPlays[1].getLong("switch_seq"))
        assertTrue("Part 3 of 3" in playback.session!!.badge)

        assertFalse(engine.playbackQueues.last().getBoolean("suppress_up_next"))
        endFile()
        await("watched report") { watchedReports() == 1 }
        settle()
        assertEquals(3, splitPlays.size)
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
        assertTrue(engine.playbackQueues.last().getBoolean("ended"))
        assertTrue(engine.overlayNeedsArt.last())
    }

    @Test
    fun aPickedPartStartsAtItsBeginningAndContinuesFromThere() {
        playSplitEpisode()
        withProgressClock { pickSplit("local:p2") }
        assertEquals("a place in part 1 means nothing in part 2", 0.0, splitPlays.last().getDouble("start_secs"), 0.0)
        endFile()
        awaitSplitPlay("local:p3")
        assertTrue("the picked copy stays an explicit choice", splitPlays.last().getBoolean("manual_choice"))
        assertEquals(0, watchedReports())
    }

    @Test
    fun switchingBetweenSecondPartsOfDifferentCopiesStartsAtZero() {
        playSplitEpisode()
        endFile()
        awaitSplitPlay("local:p2")
        offerFiles("p1", "p1 q1 p2 q2", "p1 p2", "q1 q2")
        withProgressClock { pickSplit("local:q2") }
        assertEquals(0.0, splitPlays.last().getDouble("start_secs"), 0.0)
    }

    @Test
    fun aPickedSingleFileCopyEndsTheEpisodeAsUsual() {
        playSplitEpisode()
        withProgressClock { pickSplit("local:whole") }
        assertEquals("the place is kept", 40.0, splitPlays.last().getDouble("start_secs"), 0.01)
        assertNull(playback.session?.parts)
        await("its own queue") { !engine.playbackQueues.last().getBoolean("suppress_up_next") }
        endFile()
        await("watched report") { watchedReports() == 1 }
        settle()
        assertEquals(2, splitPlays.size)
        assertTrue(engine.playbackQueues.last().getBoolean("ended"))
    }

    @Test
    fun stoppingAPartOrTheWaitForTheNextOneEndsTheChain() {
        playSplitEpisode()
        withProgressClock { command("""{"cmd":"stop"}""") }
        settle()
        assertEquals(1, splitPlays.size)
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)

        command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5,"start_from_beginning":true}""")
        awaitSplitPlay("local:p1")
        val release = CountDownLatch(1)
        val reply = playStreamReply
        playStreamReply = { body -> release.await(5, TimeUnit.SECONDS); reply(body) }
        try {
            endFile()
            await("part 2 asked for") { requests.count { it.first == playRequest } == 3 }
            command("""{"cmd":"stop"}""")
            settle()
            assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
        } finally {
            release.countDown()
        }
        settle()
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
        assertFalse(engine.playbackQueues.last().getBoolean("active"))
        assertEquals(0, watchedReports())
    }

    @Test
    fun aPartWithoutAPictureNeitherAdvancesNorCounts() {
        playSplitEpisode()
        endFile(firstFrameRendered = false)
        settle()
        assertEquals(1, splitPlays.size)
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
        assertFalse(saw("POST /api/v1/progress"))
        assertFalse(engine.playbackQueues.any { it.optBoolean("ended") })
        assertFalse(engine.playbackQueues.last().getBoolean("active"))
    }

    @Test
    fun aNextPartThatCannotOpenLeavesPlaybackInsteadOfTryingAnotherCopy() {
        playSplitEpisode()
        playStreamReply = { body ->
            splitPlays += JSONObject(body)
            json("""{"code":"SOURCE_GONE","error":"gone"}""").setResponseCode(404)
        }
        endFile()
        await("playback closed") { playback.mode == VelvetPlaybackController.Mode.IDLE }
        settle()
        assertEquals(listOf("local:p1", "local:p2"), splitPlays.map { it.getString("stream_id") })
        assertEquals(0, watchedReports())
        assertFalse(engine.playbackQueues.last().getBoolean("active"))
    }

    /** Ends part 1, runs [interrupt] while the Brain still works on part 2, then lets it answer. */
    private fun whileThePartOpens(interrupt: () -> Unit) {
        playSplitEpisode()
        val release = CountDownLatch(1)
        val reply = playStreamReply
        playStreamReply = { body -> release.await(5, TimeUnit.SECONDS); reply(body) }
        try {
            endFile()
            await("part 2 asked for") { requests.count { it.first == playRequest } == 2 }
            interrupt()
            settle()
            assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
        } finally {
            release.countDown()
        }
        await("the late play is given back") {
            requests.any { it.first == "POST /api/v1/streams/release" && "lease-2" in it.second }
        }
        settle()
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
        assertFalse(engine.playbackQueues.last().getBoolean("active"))
        assertEquals(0, watchedReports())
    }

    private fun takenByAPhone() = activity.onRemoteCommand(
        RemoteCommand.PlayheadMoved("series:1", 3, 5, 70.0, "iPhone", "phone-1", 2L, "phone"),
    )

    @Test
    fun anotherScreensPlayBetweenTwoPartsEndsTheWait() = whileThePartOpens(::takenByAPhone)

    @Test
    fun openingSourcesBetweenTwoPartsEndsTheWait() = whileThePartOpens {
        command("""{"cmd":"fetch_streams","media_id":"series:1","season":3,"episode":5,"request_id":9}""")
    }

    @Test
    fun aNextPartTheBrainRefusesAsSupersededEndsPlayback() {
        playSplitEpisode()
        playStreamReply = { body ->
            splitPlays += JSONObject(body)
            json("""{"code":"SUPERSEDED","error":"moved","owner_name":"iPhone"}""").setResponseCode(409)
        }
        endFile()
        await("playback closed") { playback.mode == VelvetPlaybackController.Mode.IDLE }
        settle()
        assertEquals(2, splitPlays.size)
        assertFalse(engine.playbackQueues.last().getBoolean("active"))
    }

    @Test
    fun aPartTakenByAnotherScreenDoesNotContinueEvenWithoutAPlaybackId() {
        offerFiles("p1", "p1 whole p2 p3", "p1 p2 p3")
        playStreamReply = { body ->
            splitPlays += JSONObject(body)
            json("""{"url":"${server.url("/split.mp4")}"}""")
        }
        command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5}""")
        await("part 1") { playback.session?.parts?.number == 1 }
        takenByAPhone()
        settle()
        endFile()
        settle()
        assertEquals(1, splitPlays.size)
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
        assertEquals(0, watchedReports())
    }

    /** Stops at 40 s in part 2 of copy p. */
    private fun stopInPartTwo() {
        playSplitEpisode()
        endFile()
        awaitSplitPlay("local:p2")
        withProgressClock { command("""{"cmd":"stop"}""") }
        settle()
    }

    @Test
    fun anotherTvCanResumeBeforeThirtySecondsWithoutCopyingTheSeek() {
        playStreamReply = { body ->
            splitPlays += JSONObject(body)
            json("""{"url":"${server.url("/split.mp4")}","playback_id":"split-${splitPlays.size}"}""")
        }
        fun open(id: String, start: Double, resume: String, intent: String = "") {
            offerFiles("p1", "p1 whole p2", "p1 p2", resume = resume)
            command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5,"resume_confirmed":true$intent}""")
            awaitSplitPlay("local:$id")
            assertEquals(start, splitPlays.last().getDouble("start_secs"), 0.0)
            command("""{"cmd":"stop"}""")
            settle()
        }
        val early = ""","resume_part":{"candidate_id":"local:p2","start_secs":10,"bookmark_secs":10}"""
        open("p2", 10.0, early)
        open("p1", 0.0, early, ""","start_from_beginning":true""")
        open("whole", 0.0, early, ""","stream_id":"local:whole"""")
        open("p2", 0.0, ""","resume_part":{"candidate_id":"local:p2","start_secs":0,"bookmark_secs":115}""")
        open("p1", 0.0, ""","resume_from_start":true""")
    }

    @Test
    fun phoneResumeUsesTheBrainsNewerFileEvenWhenTheLocalPartHasTheSamePosition() {
        stopInPartTwo()
        fun phone(start: Double?, file: String, seek: Double, missing: Boolean = false) {
            val resume = if (missing) ""","resume_from_start":true""" else
                ""","resume_part":{"candidate_id":"local:p3","start_secs":7,"bookmark_secs":40}"""
            offerFiles("p1", "p1 p2 p3", "p1 p2 p3", resume = resume)
            activity.onRemoteCommand(RemoteCommand.PlayMedia("series:1", 3, 5, null, startSecs = start))
            awaitSplitPlay("local:$file")
            assertEquals(seek, splitPlays.last().getDouble("start_secs"), 0.0)
            command("""{"cmd":"stop"}""")
            settle()
        }
        phone(null, "p3", 7.0)
        phone(41.0, "p3", 7.0)
        phone(40.0, "p1", 0.0, missing = true)
        phone(0.0, "p1", 0.0)
        phone(42.0, "p1", 42.0)
    }

    @Test
    fun watchedChangedForEpisodeFourRetriesAdoptedEpisodeFive() {
        assertWatchedRetry("series:1", 3) {
            remoteWire("""{"type":"watched_changed","media_id":"series:1","kind":"series","scope":"episode","season":3,"episode":4,"watched":true}""")
        }
    }

    @Test
    fun localWatchedAckRetriesAdoptedEpisodeFive() {
        assertWatchedRetry("series:1", 3) {
            command("""{"cmd":"mark_watched","media_id":"series:1","kind":"series","scope":"episode","season":3,"episode":4,"watched":true}""")
        }
    }

    @Test
    fun courWireIdInvalidatesCachedAndAdoptedFranchisePrepares() {
        command("""{"cmd":"load_work","media_id":"work:71","work_id":71}""")
        await("franchise spine loaded") { engine.series.isNotEmpty() }
        fun markCour() = remoteWire(
            """{"type":"watched_changed","media_id":"work:72","kind":"anime","scope":"episode","season":1,"episode":4,"watched":true}""",
        )
        resolveReply = ::playableResolve
        command("""{"cmd":"prepare_play","media_id":"work:71","season":2,"season_is_spine":true,"episode":5}""")
        await("second cour prepared") { activity.hasPreparedPlay }
        assertEquals("work:72", resolveBodies().single().getString("media_id"))
        markCour()
        assertFalse(activity.hasPreparedPlay)

        assertWatchedRetry("work:71", 2, ::markCour)
        assertEquals("work:72", playback.session?.context?.effectiveWireMediaId)
    }

    private fun assertWatchedRetry(mediaId: String, season: Int, update: () -> Unit) {
        val target = """"media_id":"$mediaId","season":$season,"episode":5,"season_is_spine":true"""
        val entered = CountDownLatch(1)
        val release = CountDownLatch(1)
        val before = resolveBodies().size
        resolveReply = {
            entered.countDown()
            release.await(20, TimeUnit.SECONDS)
            playableResolve()
        }
        try {
            command("""{"cmd":"prepare_play",$target}""")
            await("episode 5 prepare in flight") { entered.count == 0L }
            command("""{"cmd":"play_media",$target,"resume_confirmed":true}""")
            resolveReply = ::playableResolve
            update()
            await("episode 5 starts from fresh resolve") { playback.session?.context?.episode == 5 }
            assertEquals(before + 2, resolveBodies().size)
            assertEquals(5, resolveBodies().last().getInt("episode"))
        } finally {
            release.countDown()
        }
    }

    @Test
    fun markingWatchedThenUnwatchedDiscardsPreparedPartBeforePlay() {
        offerFiles("p1", "p1 p2", "p1 p2", resume =
            ""","resume_part":{"candidate_id":"local:p2","start_secs":7,"bookmark_secs":40}""")
        command("""{"cmd":"prepare_play","media_id":"series:1","season":3,"episode":5}""")
        await("part 2 prepared") { activity.hasPreparedPlay }
        for (watched in listOf(true, false)) {
            command("""{"cmd":"mark_watched","media_id":"series:1","kind":"series","scope":"episode","season":3,"episode":5,"watched":$watched}""")
            await("watched=$watched saved") {
                engine.historyActions.any { it.optString("action") == "mark_watched" && it.optBoolean("ok") && it.optBoolean("watched") == watched }
            }
            assertFalse(activity.hasPreparedPlay)
        }
        offerFiles("p1", "p1 p2", "p1 p2")
        playStreamReply = { body ->
            splitPlays += JSONObject(body)
            json("""{"url":"${server.url("/split.mp4")}","playback_id":"split-1"}""")
        }
        command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5,"resume_confirmed":true}""")
        awaitSplitPlay("local:p1")
        assertEquals(0.0, splitPlays.single().getDouble("start_secs"), 0.0)
        assertEquals(2, resolveBodies().size)
    }

    @Test
    fun partReportsPairTheCappedEpisodePositionWithTheNextFileThenItsOwnSeek() {
        playSplitEpisode()
        endFile()
        awaitSplitPlay("local:p2")
        withProgressClock(atMs = 10_000L, durationMs = 1_200_000L) { command("""{"cmd":"stop"}""") }
        await("both parts reported") { progressReports().count { it.optBoolean("playback_stopped") } == 2 }
        val stops = progressReports().filter { it.optBoolean("playback_stopped") }
        assertEquals(2, stops.size)
        assertEquals(115.0, stops.first().getDouble("position_secs"), 0.0)
        assertEquals(10.0, stops.last().getDouble("position_secs"), 0.0)
        assertTrue(stops.last().getDouble("percent") > 1.0)
        for ((index, report) in stops.withIndex()) {
            val part = report.getJSONObject("part_bookmark")
            assertEquals("local:p2", part.getString("candidate_id"))
            assertEquals(if (index == 0) 0.0 else 10.0, part.getDouble("start_secs"), 0.0)
        }
    }

    @Test
    fun aPositionSavedInOnePartIsUsedForThatFileOnly() {
        stopInPartTwo()
        fun resumed(id: String, startSecs: Double) {
            command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5,"resume_confirmed":true}""")
            awaitSplitPlay("local:$id")
            assertEquals(id, startSecs, splitPlays.last().getDouble("start_secs"), 0.01)
            // No picture yet, so this stop saves nothing.
            command("""{"cmd":"stop"}""")
            settle()
        }
        offerFiles("q1", "q1 p1 q2 p2", "q1 q2", "p1 p2")
        resumed("p2", 40.0)
        offerFiles("whole", "whole p1 p2", "p1 p2")
        resumed("p2", 40.0)
        offerFiles("q1", "q1 q2", "q1 q2")
        resumed("q1", 0.0)
        offerFiles("whole", "whole")
        resumed("whole", 0.0)
    }

    @Test
    fun aFileChosenByHandStartsAtItsOwnPlaceUnlessATimeWasAskedFor() {
        stopInPartTwo()
        fun chosen(id: String, startSecs: Double, intent: String = "") {
            val play = """"cmd":"play_media","media_id":"series:1","season":3,"episode":5,"resume_confirmed":true$intent"""
            offerFiles("p1", "p1 whole p2 p3", "p1 p2 p3")
            command("""{$play,"stream_id":"local:$id"}""")
            awaitSplitPlay("local:$id")
            assertEquals("named $id", startSecs, splitPlays.last().getDouble("start_secs"), 0.01)
            command("""{"cmd":"stop"}""")
            settle()

            // No automatic pick opens the picker, which then owns the start.
            offerFiles(null, "p1 whole p2 p3", "p1 p2 p3")
            val seen = engine.streams.size
            val played = splitPlays.size
            command("""{$play}""")
            await("picker") { engine.streams.size > seen }
            command("""{"cmd":"play_stream","stream_id":"local:$id","resolve_id":${engine.streams.last().getLong("resolve_id")}}""")
            await("picked") { splitPlays.size > played }
            awaitSplitPlay("local:$id")
            assertEquals("picked $id", startSecs, splitPlays.last().getDouble("start_secs"), 0.01)
            command("""{"cmd":"stop"}""")
            settle()
        }
        chosen("p1", 0.0)
        chosen("p2", 40.0)
        chosen("p3", 0.0)
        chosen("whole", 0.0)
        chosen("p2", 0.0, ""","start_from_beginning":true""")
    }

    @Test
    fun resumingASplitEpisodeReturnsToThePartThatWasPlaying() {
        playSplitEpisode()
        endFile()
        awaitSplitPlay("local:p2")
        withProgressClock { command("""{"cmd":"stop"}""") }
        settle()
        val saved = progressReports().last()
        assertEquals(40.0, saved.getDouble("position_secs"), 0.01)

        command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5,"resume_confirmed":true}""")
        awaitSplitPlay("local:p2")
        assertEquals(3, splitPlays.size)
        assertEquals(40.0, splitPlays.last().getDouble("start_secs"), 0.01)
    }

    @Test
    fun playNextAfterEofStartsAFreshItem() {
        playEpisode()
        val pressedOn = playingId
        playerListener.onPlaybackStateChanged(Player.STATE_ENDED)
        settle()
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
        resolveReply = ::playableResolve

        command(bingeNext(6, playbackId = pressedOn))
        await("episode six starts") { playback.session?.context?.episode == 6 }
        assertEquals(0, playback.adoptedItems)
        assertEquals(1, exoPlayer.mediaItemCount)
    }

    @Test
    fun eofWhileTheNextEpisodeResolvesFallsBackToAFreshStart() {
        playEpisode()
        val release = CountDownLatch(1)
        resolveReply = {
            release.await(5, TimeUnit.SECONDS)
            playableResolve()
        }
        try {
            command(bingeNext(6))
            await("advance resolve") { resolveBodies().size == 1 }
            playerListener.onPlaybackStateChanged(Player.STATE_ENDED)
            settle()
            assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
        } finally {
            release.countDown()
        }
        await("episode six starts") { playback.session?.context?.episode == 6 }
        assertEquals(0, playback.adoptedItems)
        assertEquals(VelvetPlaybackController.Mode.MEDIA, playback.mode)
        assertEquals(1, exoPlayer.mediaItemCount)
    }

    @Test
    fun thePrintReachesPlaybackInfoAndTheOsdBadge() {
        val print = "4K · Dolby Vision P8 · TrueHD 7.1 · 62 Mbps · Remux"
        resolveReply = {
            json(
                """{"auto_play":{"id":"p1","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900,"print":"$print","why":3},
                    "candidates":[]}""",
            )
        }
        command("""{"cmd":"play_media","media_id":"movie:9001","resume_confirmed":true}""")
        await("movie playing") { engine.playback?.playing == true }
        assertTrue(engine.playbackInfos.first().isNull("print"))
        val info = engine.playbackInfos.last()
        assertEquals(print, info.getString("print"))
        assertTrue(info.getBoolean("print_verified"))
        assertEquals(0, info.getJSONArray("chapters").length())
        // Playing keeps the route badge (what reaches the room); only the paused OSD carries the Print.
        assertNotEquals(print, engine.playback?.badge)

        activity.onRemoteCommand(RemoteCommand.Control(PlaybackAction.PAUSE, null))
        await("paused with the Print") { engine.playback?.paused == true && engine.playback?.badge == print }

        command("""{"cmd":"stop"}""")
        settle()
        assertTrue(engine.playbackInfos.last().isNull("print"))
    }

    @Test
    fun mediaNextAndPreviousAreOneEngineHopPerPressDuringPlayback() {
        fun key(action: Int, code: Int, repeat: Int = 0) =
            activity.dispatchKeyEvent(KeyEvent(0L, 0L, action, code, repeat))
        playEpisode()
        engine.dpads.clear()
        assertTrue(key(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_MEDIA_NEXT))
        assertTrue(key(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_MEDIA_NEXT, repeat = 1))
        assertTrue(key(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_MEDIA_NEXT))
        assertTrue(key(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_MEDIA_SKIP_BACKWARD))
        assertTrue(key(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_MEDIA_SKIP_BACKWARD))
        assertEquals(listOf(DpadAction.MEDIA_NEXT, DpadAction.MEDIA_PREV), engine.dpads.toList())

        command("""{"cmd":"stop"}""")
        settle()
        engine.dpads.clear()
        key(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_MEDIA_NEXT)
        key(KeyEvent.ACTION_UP, KeyEvent.KEYCODE_MEDIA_NEXT)
        assertTrue("outside playback the key is not routed to the engine", engine.dpads.isEmpty())
    }

    @Test
    fun cueTimingOutWhileItsPlayResolvesBringsTheNoticeBack() {
        val release = CountDownLatch(1)
        resolveReply = {
            release.await(5, TimeUnit.SECONDS)
            playableResolve()
        }
        try {
            openCue()
            command("""{"cmd":"play_media","media_id":"movie:9001","resume_confirmed":true}""")
            await("confirmed resolve") { resolveBodies().size == 1 }
            assertNull(activity.noticeText)
            command(
                """{"cmd":"playback_overlay_state","tray_open":false,"up_next_visible":false,"post_episode_active":false,"resume_prompt_open":false}""",
            )
            assertEquals("Finding the best stream…", activity.noticeText)
        } finally {
            release.countDown()
        }
        await("playback starts") { playback.session != null }
    }

    @Test
    fun cancelPrepareDoesNotCancelConfirmedPhoneEpisodeWithImplicitPrepareKey() {
        val home = """{"rails":[{"id":"continue_watching","items":[
            {"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"The Show",
             "progress":{"season":2,"episode":4,"position_secs":300,"duration_secs":900,"watched":false}}
        ]}]}"""
        activity.onHome(home, JSONObject(home), false)
        val release = CountDownLatch(1)
        resolveReply = {
            release.await(5, TimeUnit.SECONDS)
            playableResolve()
        }
        try {
            // TV-originated play opens the Cue (a phone quick-play auto-resumes instead).
            command("""{"cmd":"play_media","media_id":"series:7"}""")
            await("Cue and implicit prepare") {
                engine.resumePrompts.singleOrNull()?.optInt("episode") == 4 && resolveBodies().size == 1
            }
            command("""{"cmd":"play_media","media_id":"series:7","season":2,"episode":4,"resume_confirmed":true}""")
            command("""{"cmd":"cancel_prepare_play"}""")
        } finally {
            release.countDown()
        }
        await("confirmed playback") { playback.session?.context?.episode == 4 }
        assertEquals(1, resolveBodies().size)
    }

    @Test
    fun cancelPrepareDoesNotCancelAnUnrelatedPhoneLaunch() {
        val release = CountDownLatch(1)
        resolveReply = {
            release.await(5, TimeUnit.SECONDS)
            playableResolve()
        }
        try {
            activity.onRemoteCommand(RemoteCommand.PlayMedia("movie:9002", null, null, null))
            await("phone resolve") { resolveBodies().size == 1 }
            command("""{"cmd":"cancel_prepare_play"}""")
        } finally {
            release.countDown()
        }
        await("unrelated playback") { playback.session?.context?.mediaId == "movie:9002" }
    }

    @Test
    fun cancelledPrepareCannotReplaceNewerMediaMetadata() {
        val release = CountDownLatch(1)
        staleMediaReply = {
            release.await(5, TimeUnit.SECONDS)
            json("""{"id":"movie:444","kind":"movie","title":"Stale title"}""")
        }
        try {
            command("""{"cmd":"prepare_play","media_id":"movie:444"}""")
            await("speculative metadata request") { saw("GET /api/v1/media/movie:444") }
            command("""{"cmd":"cancel_prepare_play"}""")
            val home = """{"rails":[{"id":"popular","items":[
                {"id":"movie:444","kind":"movie","title":"Current title"}
            ]}]}"""
            activity.onHome(home, JSONObject(home), false)
        } finally {
            release.countDown()
        }
        settle()

        resolveReply = ::playableResolve
        command("""{"cmd":"play_media","media_id":"movie:444","resume_confirmed":true}""")
        await("current metadata used for playback") { playback.session != null }
        assertEquals("Current title", resolveBodies().single().getString("title"))
    }

    @Test
    fun speculativeResolveFailureAfterConfirmationRetriesNormally() {
        assertPreparedRetry(MockResponse().setResponseCode(500))
    }

    @Test
    fun attachedDegradedPrepareRetriesInteractively() {
        assertPreparedRetry(json("""{"candidates":[],"degraded_providers":[{"provider":"torbox","reason":"timeout"}]}"""))
        assertEquals("1", prefetchHeaders.filter { it.first == "POST /api/v1/streams/resolve" }.first().second)
        assertNull(prefetchHeaders.last { it.first == "POST /api/v1/streams/resolve" }.second)
    }

    private fun assertPreparedRetry(reply: MockResponse) {
        val release = CountDownLatch(1)
        resolveReply = {
            release.await(5, TimeUnit.SECONDS)
            reply
        }
        try {
            openCue()
            command("""{"cmd":"prepare_play","media_id":"movie:9001"}""")
            await("speculative resolve") { resolveBodies().size == 1 }
            command("""{"cmd":"play_media","media_id":"movie:9001","resume_confirmed":true}""")
            resolveReply = ::playableResolve
        } finally {
            release.countDown()
        }
        await("successful retry") { playback.session != null }
        assertEquals(2, resolveBodies().size)
    }

    @Test
    fun confirmedPlaybackCannotStartAfterPause() {
        val release = CountDownLatch(1)
        resolveReply = {
            release.await(5, TimeUnit.SECONDS)
            playableResolve()
        }
        try {
            openCue()
            command("""{"cmd":"play_media","media_id":"movie:9001","resume_confirmed":true}""")
            await("confirmed resolve") { resolveBodies().size == 1 }
            controller.pause()
        } finally {
            release.countDown()
        }
        await("paused confirmation dismissed") { engine.resumePrompts.any { it.optBoolean("close") } }
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
    }

    @Test
    fun phoneSeekPublishesPositionWhileBufferingWithoutReportingPause() {
        playEpisode()
        await("video buffering") { playback.isBuffering }
        activity.onRemoteCommand(RemoteCommand.Control(PlaybackAction.SEEK, 65.0))
        assertEquals(65.0, engine.playback!!.posSecs.toDouble(), 0.01)
        assertEquals(false, engine.playback!!.paused)
    }

    @Test
    fun syncPlaybackPushesStateBeforeQueueOnBufferingTransition() {
        playEpisode()
        await("video buffering") { playback.isBuffering }
        await("initial queue loaded") {
            engine.playbackQueues.any { it.optBoolean("active") && it.optBoolean("buffering") }
        }
        // Simulate transitioning from playing (lastPushedQueueBuffering=false) into STATE_BUFFERING
        // through the real syncPlayback() path triggered by onPlaybackChanged().
        MainActivity::class.java.getDeclaredField("lastPushedQueueBuffering")
            .apply { isAccessible = true }.setBoolean(activity, false)
        engine.playbackQueues.clear()
        engine.playbackEvents.clear()

        activity.onPlaybackChanged()
        settle()

        val pushed = engine.playbackQueues.lastOrNull()
        assertNotNull("syncPlayback must push queue JSON when buffering toggles", pushed)
        assertEquals(true, pushed!!.getBoolean("buffering"))
        val queueIdx = engine.playbackEvents.indexOf("queue")
        val stateIdx = engine.playbackEvents.indexOf("state")
        assertTrue("setPlaybackState must precede setPlaybackQueueJson on buffering push", stateIdx in 0 until queueIdx)
    }

    @Test
    fun profileFallbackRestrictionSkipsManualOnlyRowsButKeepsThemInSources() {
        val primary = """{"id":"first","cached":true,"score":900}"""
        resolveReply = {
            json("""{"auto_play":$primary,"auto_fallback_indices":[2],"candidates":[
                $primary,{"id":"manual","cached":true,"score":800},{"id":"allowed","cached":true,"score":700}
            ]}""")
        }
        playStreamReply = { body ->
            when (JSONObject(body).getString("stream_id")) {
                "first" -> MockResponse().setResponseCode(502)
                else -> json("""{"url":"${server.url("/movie.mp4")}"}""")
            }
        }
        command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5}""")
        await("eligible retry") { playback.session != null }
        fun attempts() = requests.filter { it.first == playRequest }.map { JSONObject(it.second).getString("stream_id") }
        assertEquals(listOf("first", "allowed"), attempts())
        command("""{"cmd":"fetch_streams","media_id":"series:1","request_id":1}""")
        await("manual Sources") { engine.streams.isNotEmpty() }
        val picker = engine.streams.last()
        assertEquals(3, picker.getJSONArray("candidates").length())
        command("""{"cmd":"play_stream","stream_id":"manual","resolve_id":${picker.getLong("resolve_id")}}""")
        await("explicit manual pick") { attempts().last() == "manual" }
    }

    @Test
    fun emptyFallbackRestrictionStillStartsPrimaryAndDisablesMediaErrorRetry() {
        val primary = """{"id":"first","cached":true,"score":900,"direct_url":"${server.url("/movie.mp4")}"}"""
        resolveReply = {
            json("""{"auto_play":$primary,"auto_fallback_indices":[],"candidates":[
                $primary,{"id":"manual","cached":true,"score":800}
            ]}""")
        }
        command("""{"cmd":"play_media","media_id":"series:1","season":3,"episode":5}""")
        await("primary play") { playback.session != null }
        assertFalse(activity.canFallbackFromMediaError())
        assertFalse(saw(playRequest))
    }

    @Test
    fun autoPlayFallbackHoldsPlaybackActiveAndSkipsDuplicateHashes() {
        val playGate = CountDownLatch(1)
        val playArrived = CountDownLatch(1)
        resolveReply = {
            json(
                """{"elapsed_ms":5,
                    "auto_play":{"id":"torz:aaaa","info_hash":"aaaa","debrid_provider":"premiumize","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":1600},
                    "candidates":[
                        {"id":"torz:aaaa","info_hash":"aaaa","debrid_provider":"premiumize","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":1600},
                        {"id":"torrentio:aaaa:0","info_hash":"AAAA","file_idx":0,"debrid_provider":"premiumize","cached":true,"score":1580},
                        {"id":"torz:bbbb","info_hash":"bbbb","debrid_provider":"premiumize","cached":true,"score":1560}
                    ]}""",
            )
        }
        playStreamReply = {
            playArrived.countDown()
            playGate.await(5, TimeUnit.SECONDS)
            json("""{"direct_url":"${server.url("/movie.mp4")}"}""")
        }

        command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":1}""")
        await("primary playback active") {
            engine.playback?.playing == true && activity.playbackMode == VelvetPlaybackController.Mode.MEDIA
        }

        engine.playbackStates.clear()
        engine.playbackQueues.clear()
        requests.clear()

        // Trigger a real ExoPlayer startup error on candidate #1.
        val playbackController = MainActivity::class.java.getDeclaredField("playback")
            .apply { isAccessible = true }.get(activity) as VelvetPlaybackController
        val playerListener = VelvetPlaybackController::class.java.getDeclaredField("playerListener")
            .apply { isAccessible = true }.get(playbackController) as Player.Listener
        playerListener.onPlayerError(
            PlaybackException("corrupt container", null, PlaybackException.ERROR_CODE_PARSING_CONTAINER_MALFORMED),
        )
        settle()

        // While POST /api/v1/streams/play is in flight for the fallback:
        // 1. Duplicate hash torrentio:aaaa:0 was skipped; torz:bbbb was requested instead.
        assertTrue("fallback play request arrived", playArrived.await(5, TimeUnit.SECONDS))
        val playReq = JSONObject(requests.last { it.first == "POST /api/v1/streams/play" }.second)
        assertEquals("torz:bbbb", playReq.getString("stream_id"))

        // 2. The engine never received playing=false (no flash back to browse/landing page)
        //    and the episodic playback queue was not torn down.
        assertTrue("must keep playback active while fetching fallback", playbackController.isHoldingMediaForFallback)
        assertTrue("engine must never drop playing=false during fallback", engine.playbackStates.none { !it.playing })
        assertEquals(true, engine.playback?.playing)
        assertTrue(
            "playback queue must stay active during fallback",
            engine.playbackQueues.none { !it.optBoolean("active", true) },
        )

        // Release the fallback URL and confirm playback resumes seamlessly without ever dropping to IDLE.
        playGate.countDown()
        await("fallback playback resumed") { !playbackController.isHoldingMediaForFallback && playbackController.session != null }
        assertTrue("engine still never dropped playing=false", engine.playbackStates.none { !it.playing })
        assertEquals(VelvetPlaybackController.Mode.MEDIA, activity.playbackMode)
    }

    @Test
    fun autoPlayFallbackExitsCleanlyWhenExhaustedOrCancelledWithBack() {
        // Case 1: Exhausting the held fallback via a 502 play_stream exits Mode.MEDIA back to IDLE.
        resolveReply = {
            json(
                """{"elapsed_ms":5,
                    "auto_play":{"id":"torz:1111","info_hash":"1111","debrid_provider":"premiumize","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":1600},
                    "candidates":[
                        {"id":"torz:1111","info_hash":"1111","debrid_provider":"premiumize","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":1600},
                        {"id":"torz:2222","info_hash":"2222","debrid_provider":"premiumize","cached":true,"score":1500}
                    ]}""",
            )
        }
        playStreamReply = { MockResponse().setResponseCode(502).setBody("""{"error":"upstream failed"}""") }

        command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":1}""")
        await("primary active") { engine.playback?.playing == true }

        val playbackController = MainActivity::class.java.getDeclaredField("playback")
            .apply { isAccessible = true }.get(activity) as VelvetPlaybackController
        val playerListener = VelvetPlaybackController::class.java.getDeclaredField("playerListener")
            .apply { isAccessible = true }.get(playbackController) as Player.Listener
        playerListener.onPlayerError(
            PlaybackException("bad stream", null, PlaybackException.ERROR_CODE_DECODING_FAILED),
        )
        await("exhausted fallback exits cleanly") {
            activity.playbackMode == VelvetPlaybackController.Mode.IDLE &&
                engine.playback?.playing == false &&
                !playbackController.isHoldingMediaForFallback
        }

        // Case 2: Pressing BACK while a held fallback request is in flight cancels immediately and exits to IDLE.
        val cancelGate = CountDownLatch(1)
        val cancelArrived = CountDownLatch(1)
        playStreamReply = {
            cancelArrived.countDown()
            cancelGate.await(5, TimeUnit.SECONDS)
            json("""{"direct_url":"${server.url("/movie.mp4")}"}""")
        }
        command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":1}""")
        await("second primary active") { engine.playback?.playing == true }
        playerListener.onPlayerError(
            PlaybackException("bad stream", null, PlaybackException.ERROR_CODE_DECODING_FAILED),
        )
        assertTrue("fallback in flight", cancelArrived.await(5, TimeUnit.SECONDS))
        assertTrue(playbackController.isHoldingMediaForFallback)

        remote(DpadAction.BACK)
        await("back cancels held fallback") {
            activity.playbackMode == VelvetPlaybackController.Mode.IDLE &&
                engine.playback?.playing == false &&
                !playbackController.isHoldingMediaForFallback
        }
        cancelGate.countDown()
        settle()
        // Late response must not resurrect cancelled playback.
        assertEquals(VelvetPlaybackController.Mode.IDLE, activity.playbackMode)
        assertEquals(false, engine.playback?.playing)
    }

    // ---- Quick Library filters ------------------------------------------------------------

    @Test
    fun libraryFacetsAreAskedForAsThisViewerAndOnlyTheNewestAnswerReachesTheEngine() {
        val room = withProfiles("profile:a")
        val gate = CountDownLatch(1)
        val arrived = CountDownLatch(1)
        facetsReply = { section ->
            if (section == "all") {
                arrived.countDown()
                gate.await(5, TimeUnit.SECONDS)
            }
            json("""{"section":"$section","genres":["Noir"]}""")
        }
        command("""{"cmd":"fetch_library_facets","section":"all"}""")
        assertTrue("first tab asked", arrived.await(5, TimeUnit.SECONDS))
        command("""{"cmd":"fetch_library_facets","section":"movies"}""")
        await("second tab answered") { engine.libraryFacets.isNotEmpty() }
        gate.countDown()
        settle()
        assertEquals(listOf("""{"section":"movies","genres":["Noir"]}"""), engine.libraryFacets.toList())
        val asked = room.log.filter { it.route == "GET /api/v1/library/facets" }
        assertEquals(2, asked.size)
        assertTrue(asked.all { it.viewer == "profile:a" && it.device == activity.currentProfile.deviceId })

        // A failed request still ends the engine's wait.
        facetsReply = { MockResponse().setResponseCode(500) }
        command("""{"cmd":"fetch_library_facets","section":"tv"}""")
        await("failure answered") { engine.libraryFacets.size == 2 }
        assertEquals(EnginePayloads.REQUEST_FAILED, engine.libraryFacets.last())
    }

    @Test
    fun libraryFacetsOfThePreviousViewerNeverReachTheNextOne() {
        withProfiles("profile:a")
        val gate = CountDownLatch(1)
        val arrived = CountDownLatch(1)
        facetsReply = {
            arrived.countDown()
            gate.await(5, TimeUnit.SECONDS)
            json("""{"section":"all","tags":["Private"]}""")
        }
        command("""{"cmd":"fetch_library_facets","section":"all"}""")
        assertTrue("asked as profile a", arrived.await(5, TimeUnit.SECONDS))
        selectProfile("profile:a", "profile:b")
        awaitViewer("profile:b")
        gate.countDown()
        settle()
        assertTrue(engine.libraryFacets.isEmpty())
    }

    @Test
    fun aNewLibraryFilterOrphansTheUnfilteredPageAndBypassesTheResponseCache() {
        val gate = CountDownLatch(1)
        val arrived = CountDownLatch(1)
        val first = java.util.concurrent.atomic.AtomicBoolean(true)
        feedReply = {
            if (first.getAndSet(false)) {
                arrived.countDown()
                gate.await(5, TimeUnit.SECONDS)
            }
            json("""{"feed":"library:all","title":"L","section":"library","page":1,"has_more":false,"items":[]}""")
        }
        engine.feeds.clear()
        requests.clear()
        command("""{"cmd":"load_feed","feed":"library:all","page":1,"append":false}""")
        assertTrue("unfiltered page in flight", arrived.await(5, TimeUnit.SECONDS))
        command("""{"cmd":"load_feed","feed":"library:all","page":1,"append":false,"genre":"Film noir"}""")
        await("filtered page") { engine.feeds.size == 1 }
        gate.countDown()
        settle()
        assertEquals(1, engine.feeds.size)
        command("""{"cmd":"load_feed","feed":"library:all","page":1,"append":false,"genre":"Film noir"}""")
        await("asked again") { engine.feeds.size == 2 }
        assertEquals(2, requests.count { it.first == "GET /api/v1/feed/library:all?page=1&genre=Film%20noir" })
    }

    @Test
    fun aWatchFilteredLibraryPageWaitsForTheProgressOfTheFilmThatJustStopped() {
        val gate = CountDownLatch(1)
        val arrived = CountDownLatch(1)
        val saved = java.util.concurrent.atomic.AtomicBoolean(false)
        val sawSaved = java.util.concurrent.atomic.AtomicBoolean(false)
        progressReply = {
            arrived.countDown()
            gate.await(5, TimeUnit.SECONDS)
            saved.set(true)
            json("{}")
        }
        feedReply = {
            sawSaved.set(saved.get())
            json("""{"feed":"library:all","title":"L","section":"library","page":1,"has_more":false,"items":[]}""")
        }
        val context = PlayContext("movie:9", "movie", "Nine", null, null, null)
        activity.onMediaClosing(VelvetPlaybackController.Session("https://cdn.example/a.mkv", "Nine", "", context), 600.0, 1200.0, ended = false)
        assertTrue("progress POST started", arrived.await(5, TimeUnit.SECONDS))
        engine.feeds.clear()
        command("""{"cmd":"load_feed","feed":"library:all","page":1,"append":false,"watch":"in_progress"}""")
        gate.countDown()
        await("page after progress") { engine.feeds.isNotEmpty() }
        assertTrue(sawSaved.get())
    }

    @Test
    fun aSmartPlaylistAndItsFiltersWaitForTheProgressOfTheFilmThatJustStopped() {
        val gate = CountDownLatch(1)
        val arrived = CountDownLatch(1)
        progressReply = {
            arrived.countDown()
            gate.await(5, TimeUnit.SECONDS)
            json("{}")
        }
        feedReply = { json("""{"feed":"library:shelf:new","section":"library","page":1,"has_more":false,"items":[]}""") }
        facetsReply = { json("""{"section":"$it"}""") }
        val context = PlayContext("movie:9", "movie", "Nine", null, null, null)
        activity.onMediaClosing(VelvetPlaybackController.Session("https://cdn.example/a.mkv", "Nine", "", context), 600.0, 1200.0, ended = false)
        assertTrue("progress POST started", arrived.await(5, TimeUnit.SECONDS))
        engine.feeds.clear()
        requests.clear()
        // The end of playback and the Brain's word on it each ask for the playlists.
        repeat(3) { command("""{"cmd":"load_discovery","after_watching":true}""") }
        command("""{"cmd":"load_feed","feed":"library:shelf:new","page":1,"append":false}""")
        command("""{"cmd":"fetch_library_facets","section":"shelf:new"}""")
        settle()
        val waiting = listOf("GET /api/v1/discovery", "GET /api/v1/feed/library:shelf:new?page=1", "GET /api/v1/library/facets?section=shelf%3Anew")
        assertEquals(emptyList<String>(), waiting.filter { path -> requests.any { it.first == path } })
        gate.countDown()
        await("all three") { waiting.all { path -> requests.any { it.first == path } } }
        // In its own order, which only the Brain knows.
        assertTrue(requests.none { "sort" in it.first })
        await("page and lists") { engine.feeds.isNotEmpty() && engine.libraryFacets.isNotEmpty() }
        settle()
        assertEquals("one read does for all of them", 1, requests.count { it.first == waiting[0] })
    }

    @Test
    fun everyFeedAnswerCarriesTheGenerationOfItsRequestPageAndFailureAlike() {
        engine.feeds.clear()
        engine.feedGens.clear()
        feedReply = { json("""{"feed":"library:all","title":"L","section":"library","page":1,"has_more":true,"items":[]}""") }
        command("""{"cmd":"load_feed","feed":"library:all","page":1,"append":false,"gen":7}""")
        await("first page") { engine.feeds.size == 1 }
        command("""{"cmd":"load_feed","feed":"library:all","page":2,"append":true,"gen":7}""")
        await("next page") { engine.feeds.size == 2 }
        feedReply = { MockResponse().setResponseCode(500) }
        command("""{"cmd":"load_feed","feed":"library:all","page":1,"append":false,"gen":8,"genre":"Noir"}""")
        await("failure") { engine.feeds.size == 3 }
        assertEquals(EnginePayloads.REQUEST_FAILED to false, engine.feeds.last())
        assertEquals(listOf(7, 7, 8), engine.feedGens.toList())
    }

    @Test
    fun libraryFacetsAskedForBeforeAPolicyChangeAreReadAgain() {
        withProfiles("profile:a")
        val gate = CountDownLatch(1)
        val arrived = CountDownLatch(1)
        val asked = AtomicInteger()
        facetsReply = {
            if (asked.incrementAndGet() == 1) {
                arrived.countDown()
                gate.await(5, TimeUnit.SECONDS)
                json("""{"section":"all","tags":["Blocked"]}""")
            } else {
                json("""{"section":"all","tags":["Allowed"]}""")
            }
        }
        engine.libraryFacets.clear()
        command("""{"cmd":"fetch_library_facets","section":"all"}""")
        assertTrue("asked", arrived.await(5, TimeUnit.SECONDS))
        val brain = MainActivity::class.java.getDeclaredField("brain").run {
            isAccessible = true
            get(activity) as VelvetBrainClient
        }
        val before = brain.savedRevision
        remoteWire("""{"type":"saved_changed","viewer_id":"profile:a","media_id":"movie:1","saved":true}""")
        await("revision moved") { brain.savedRevision != before }
        gate.countDown()
        await("read again") { engine.libraryFacets.isNotEmpty() }
        settle()
        assertEquals(listOf("""{"section":"all","tags":["Allowed"]}"""), engine.libraryFacets.toList())
        assertEquals(2, asked.get())
    }

    // ---- Folder cards and extras ------------------------------------------------------------

    private val openFolder = """{"cmd":"load_collection","id":"collection:local:trips","gen":%d}"""

    @Test
    fun aFolderOpensForThisViewerAndItsVideoResumesUnderItsOwnId() {
        val room = withProfiles("profile:a")
        command(openFolder.format(4))
        await("folder answered") { engine.collections.size == 1 }
        assertEquals(FOLDER to 4, engine.collections.single())
        val asked = room.log.single { it.route == "GET /api/v1/library/collection/collection:local:trips" }
        assertEquals("profile:a", asked.viewer)
        assertEquals(activity.currentProfile.deviceId, asked.device)

        resolveReply = ::playableResolve
        requests.clear()
        command("""{"cmd":"play_media","media_id":"local:a","resume_confirmed":true}""")
        await("video playing") { playback.session != null }
        assertEquals("Alps", playback.session!!.context!!.title)
        assertEquals(315.0, playback.snapshot().positionSecs, 0.5)
        val resolve = resolveBodies().single()
        assertEquals("local:a", resolve.getString("media_id"))
        assertEquals("movie", resolve.getString("kind"))
        // Known from the folder, so there is nothing to look up.
        assertFalse(saw("GET /api/v1/media/local:a"))
    }

    @Test
    fun aMissingFolderAndAFailedOneAreToldApart() {
        folderReply = { json("""{"error":"collection not found"}""").setResponseCode(404) }
        command(openFolder.format(1))
        await("missing") { engine.collections.size == 1 }
        folderReply = { MockResponse().setResponseCode(500) }
        command(openFolder.format(2))
        await("failed") { engine.collections.size == 2 }
        assertEquals(
            listOf(EnginePayloads.COLLECTION_MISSING to 1, EnginePayloads.REQUEST_FAILED to 2),
            engine.collections.toList(),
        )
    }

    @Test
    fun aFolderOrExtrasOfThePreviousViewerNeverReachTheNextOne() {
        withProfiles("profile:a")
        val gate = CountDownLatch(1)
        val arrived = CountDownLatch(2)
        fun held(body: String): () -> MockResponse = {
            arrived.countDown()
            gate.await(5, TimeUnit.SECONDS)
            json(body)
        }
        folderReply = held(FOLDER)
        filmReply = held("""{"extras":[{"id":"local:x","title":"Private"}]}""")
        command(openFolder.format(1))
        command("""{"cmd":"load_extras","media_id":"movie:77","gen":1}""")
        assertTrue("asked as profile a", arrived.await(5, TimeUnit.SECONDS))
        selectProfile("profile:a", "profile:b")
        awaitViewer("profile:b")
        gate.countDown()
        settle()
        assertTrue(engine.collections.isEmpty())
        assertTrue(engine.extras.isEmpty())
    }

    @Test
    fun aFolderReadAgainAfterPlaybackWaitsForTheProgressOfItsVideo() {
        command(openFolder.format(1))
        await("first read") { engine.collections.size == 1 }
        val gate = CountDownLatch(1)
        val arrived = CountDownLatch(1)
        val saved = java.util.concurrent.atomic.AtomicBoolean(false)
        val sawSaved = java.util.concurrent.atomic.AtomicBoolean(false)
        progressReply = {
            arrived.countDown()
            gate.await(5, TimeUnit.SECONDS)
            saved.set(true)
            json("{}")
        }
        folderReply = {
            sawSaved.set(saved.get())
            json(FOLDER.replace("315.0", "700.0"))
        }
        val context = PlayContext("local:a", "movie", "Alps", null, null, null)
        activity.onMediaClosing(VelvetPlaybackController.Session("https://cdn.example/a.mp4", "Alps", "", context), 700.0, 1190.0, ended = false)
        assertTrue("progress POST started", arrived.await(5, TimeUnit.SECONDS))
        command(openFolder.format(2))
        settle()
        assertEquals(1, engine.collections.size)
        gate.countDown()
        await("read after progress") { engine.collections.size == 2 }
        assertTrue(sawSaved.get())
        assertEquals(2, engine.collections.last().second)
    }

    @Test
    fun extrasOfAFilmCarryOnlyTheExtrasAndAFailureStaysSilent() {
        val extras = """[{"id":"local:x","title":"Making Of","kind":"behind_the_scenes","duration_secs":480}]"""
        filmReply = { json("""{"item":{"id":"movie:77","kind":"movie","title":"Film"},"extras":$extras}""") }
        command("""{"cmd":"load_extras","media_id":"movie:77","gen":3}""")
        await("extras") { engine.extras.size == 1 }
        val (body, gen) = engine.extras.single()
        assertEquals(3, gen)
        assertEquals(listOf("extras"), JSONObject(body).keys().asSequence().toList())
        assertEquals("Making Of", JSONObject(body).getJSONArray("extras").getJSONObject(0).getString("title"))

        resolveReply = ::playableResolve
        command("""{"cmd":"play_media","media_id":"local:x"}""")
        await("extra playing") { playback.session != null }
        assertEquals("Making Of", playback.session!!.context!!.title)
        assertFalse(saw("GET /api/v1/media/local:x"))

        filmReply = { MockResponse().setResponseCode(500) }
        command("""{"cmd":"load_extras","media_id":"movie:77","gen":4}""")
        settle()
        assertEquals(1, engine.extras.size)
    }

    @Test
    fun aShowKeptInTheResponseCacheIsReadAgainOnceOneOfItsExtrasWasWatched() {
        fun show(progress: String) = JSONObject(SERIES)
            .put("extras", JSONArray("""[{"id":"local:x","title":"Bloopers","kind":"other"$progress}]""")).toString()
        series7Reply = { json(show("")) }
        val open = """{"cmd":"load_series","tmdb_id":7,"media_id":"series:7"}"""
        fun reads() = requests.count { it.first == "GET /api/v1/series/7" }
        requests.clear()
        engine.series.clear()
        command(open)
        await("first open") { engine.series.size == 1 }
        command(open)
        await("second open") { engine.series.size == 2 }
        assertEquals("the second came from the cache", 1, reads())

        series7Reply = { json(show(""","progress":{"position_secs":90.0,"percent":50.0,"watched":false}""")) }
        val context = PlayContext("local:x", "movie", "Bloopers", null, null, null)
        activity.onMediaClosing(VelvetPlaybackController.Session("https://cdn.example/x.mp4", "Bloopers", "", context), 90.0, 180.0, ended = false)
        await("progress saved") { saw("POST /api/v1/progress") }
        settle()
        command(open)
        await("third open") { engine.series.size == 3 }
        assertEquals(2, reads())
        assertTrue(engine.series.last().contains("90"))
    }

    @Test
    fun aFolderOrExtrasThatAreGoneOrBlockedLeaveTheScreen() {
        fun blocked() = json("""{"code":"CONTENT_BLOCKED","error":"Not available on this profile."}""").setResponseCode(403)
        folderReply = ::blocked
        command(openFolder.format(1))
        await("blocked folder") { engine.collections.size == 1 }
        assertEquals(EnginePayloads.COLLECTION_MISSING to 1, engine.collections.single())

        val extras = """{"cmd":"load_extras","media_id":"movie:77","gen":%d}"""
        filmReply = ::blocked
        command(extras.format(2))
        await("blocked extras") { engine.extras.size == 1 }
        filmReply = { json("""{"error":"not found"}""").setResponseCode(404) }
        command(extras.format(3))
        await("extras that are gone") { engine.extras.size == 2 }
        assertEquals(listOf(EnginePayloads.NO_EXTRAS to 2, EnginePayloads.NO_EXTRAS to 3), engine.extras.toList())
    }

    private fun clipReport(media: String, position: Double, second: Int = 0) = remoteWire(
        """{"type":"watch_progress","progress":{"media_id":"$media","kind":"movie","position_secs":$position,""" +
            """"duration_secs":1200.0,"percent":${position / 12},"watched":false,"last_played":"2026-12-01T20:00:0${second}Z"}}""",
    )

    @Test
    fun anotherScreensPlaceInAnOpenClipReachesTheEngineWithEveryReport() {
        command(openFolder.format(1))
        await("folder") { engine.collections.size == 1 }
        engine.historyActions.clear()
        clipReport("local:a", 400.0, 1)
        clipReport("local:a", 720.0, 2)
        clipReport("movie:9", 400.0, 3)
        clipReport("movie:9", 720.0, 4)
        settle()
        val moved = engine.historyActions.filter { it.getString("action") == "clip_progress" }
        assertEquals(listOf("local:a", "local:a"), moved.map { it.getString("media_id") })
        assertEquals(listOf(400.0, 720.0), moved.map { it.getJSONObject("latest_progress").getDouble("position_secs") })

        resolveReply = ::playableResolve
        command("""{"cmd":"play_media","media_id":"local:a","resume_confirmed":true}""")
        await("video playing") { playback.session != null }
        assertEquals(720.0, playback.snapshot().positionSecs, 0.5)
    }

    @Test
    fun aShowKeptInTheResponseCacheIsReadAgainOnceAnotherScreenMovedOneOfItsExtras() {
        fun show(position: Double) = JSONObject(SERIES).put(
            "extras",
            JSONArray("""[{"id":"local:x","title":"Bloopers","progress":{"position_secs":$position,"percent":20.0,"watched":false}}]"""),
        ).toString()
        series7Reply = { json(show(240.0)) }
        val open = """{"cmd":"load_series","tmdb_id":7,"media_id":"series:7"}"""
        fun reads() = requests.count { it.first == "GET /api/v1/series/7" }
        clipReport("local:x", 240.0)
        requests.clear()
        engine.series.clear()
        command(open)
        await("first open") { engine.series.size == 1 }
        command(open)
        await("second open") { engine.series.size == 2 }
        assertEquals("the second came from the cache", 1, reads())

        clipReport("local:x", 720.0, 1)
        series7Reply = { json(show(720.0)) }
        command(open)
        await("third open") { engine.series.size == 3 }
        assertEquals(2, reads())
        assertTrue(engine.series.last().contains("720"))
    }

    @Test
    fun anAnswerOnItsWayDoesNotPutBackAnOlderPlaceThanAnotherScreenReported() {
        val gate = CountDownLatch(2)
        val arrived = CountDownLatch(2)
        // Neither knows anything of the clip yet: the Brain leaves out what was never started.
        fun held(body: String): () -> MockResponse = {
            arrived.countDown()
            gate.await(5, TimeUnit.SECONDS)
            json(body)
        }
        val extras = """[{"id":"local:x","title":"Bloopers"}]"""
        series7Reply = held(JSONObject(SERIES).put("extras", JSONArray(extras)).toString())
        filmReply = held("""{"extras":$extras}""")
        engine.series.clear()
        command("""{"cmd":"load_series","tmdb_id":7,"media_id":"series:7"}""")
        command("""{"cmd":"load_extras","media_id":"movie:77","gen":1}""")
        assertTrue("both asked", arrived.await(5, TimeUnit.SECONDS))
        clipReport("local:x", 720.0, 1)
        settle()
        gate.countDown()
        gate.countDown()
        await("both answered") { engine.series.size == 1 && engine.extras.size == 1 }
        for (body in listOf(engine.series.single(), engine.extras.single().first)) {
            val clip = JSONObject(body).getJSONArray("extras").getJSONObject(0)
            assertEquals(720.0, clip.getJSONObject("progress").getDouble("position_secs"), 0.0)
        }
        // What is asked for afterwards is the Brain's word again, cleared bookmarks included.
        filmReply = { json("""{"extras":$extras}""") }
        command("""{"cmd":"load_extras","media_id":"movie:77","gen":2}""")
        await("asked again") { engine.extras.size == 2 }
        assertFalse(engine.extras.last().first.contains("progress"))
    }

    @Test
    fun aRefreshThatReadsAnotherSeasonKeepsThePlaceReportedMeanwhile() {
        series7Reply = {
            json(JSONObject(SERIES).put("extras", JSONArray("""[{"id":"local:x","title":"Bloopers"}]""")).toString())
        }
        engine.series.clear()
        command("""{"cmd":"load_series","tmdb_id":7,"media_id":"series:7"}""")
        await("show") { engine.series.size == 1 }
        command("""{"cmd":"load_season","tmdb_id":7,"season":2}""")
        await("season 2") { engine.series.size == 2 }

        val gate = CountDownLatch(1)
        val arrived = CountDownLatch(1)
        seasonTwoReply = {
            arrived.countDown()
            gate.await(15, TimeUnit.SECONDS)
            json(SEASON_TWO)
        }
        try {
            remoteWire("""{"type":"watched_changed","media_id":"series:7","kind":"series","scope":"episode","season":2,"episode":1,"watched":true}""")
            await("season 2 asked for again") { arrived.count == 0L }
            clipReport("local:x", 720.0, 1)
        } finally {
            gate.countDown()
        }
        await("refresh") { engine.series.size == 3 }
        val shown = JSONObject(engine.series.last())
        assertEquals(2, shown.getInt("active_season"))
        val clip = shown.getJSONArray("extras").getJSONObject(0)
        assertEquals(720.0, clip.getJSONObject("progress").getDouble("position_secs"), 0.0)
    }

    @Test
    fun aClipReportSentBeforeTheLastOneChangesNothing() {
        command(openFolder.format(1))
        await("folder") { engine.collections.size == 1 }
        clipReport("local:a", 720.0, 5)
        settle()
        engine.historyActions.clear()
        clipReport("local:a", 6.0, 3)
        settle()
        assertEquals(emptyList<String>(), engine.historyActions.map { it.getString("action") })

        // Nor is it what a list already on its way is brought up to.
        val gate = CountDownLatch(1)
        val arrived = CountDownLatch(1)
        folderReply = {
            arrived.countDown()
            gate.await(15, TimeUnit.SECONDS)
            json(FOLDER)
        }
        try {
            command(openFolder.format(2))
            await("folder asked for again") { arrived.count == 0L }
            clipReport("local:a", 840.0, 7)
            clipReport("local:a", 400.0, 6)
        } finally {
            gate.countDown()
        }
        await("folder again") { engine.collections.size == 2 }
        val clip = JSONObject(engine.collections.last().first).getJSONArray("items").getJSONObject(0)
        assertEquals(840.0, clip.getJSONObject("progress").getDouble("position_secs"), 0.0)

        resolveReply = ::playableResolve
        command("""{"cmd":"play_media","media_id":"local:a","resume_confirmed":true}""")
        await("video playing") { playback.session != null }
        assertEquals(840.0, playback.snapshot().positionSecs, 0.5)
    }

    @Test
    fun aFilmPlayingElsewhereDoesNotKeepAnswersOutOfTheResponseCache() {
        val gate = CountDownLatch(1)
        val arrived = CountDownLatch(2)
        fun held(body: String): MockResponse {
            arrived.countDown()
            gate.await(15, TimeUnit.SECONDS)
            return json(body)
        }
        val show = JSONObject(SERIES).put("extras", JSONArray("""[{"id":"local:x","title":"Bloopers"}]""")).toString()
        feedReply = { held("""{"items":[{"id":"series:7","kind":"series","title":"The Show","ids":{"tmdb":7}}]}""") }
        series7Reply = { held(show) }
        val open = """{"cmd":"load_series","tmdb_id":7,"media_id":"series:7"}"""
        engine.series.clear()
        requests.clear()
        try {
            command("""{"cmd":"load_feed","feed":"popular_tv","page":1,"append":false}""")
            command(open)
            await("both asked") { arrived.count == 0L }
            clipReport("local:film", 400.0, 1)
            clipReport("adapter:film", 400.0, 2)
            // No list has named this one yet, so it could be a film too.
            clipReport("local:x", 720.0, 3)
        } finally {
            gate.countDown()
        }
        await("both answered") { engine.feeds.isNotEmpty() && engine.series.size == 1 }
        assertTrue(activity.hasCachedResponse(ResponseCache.feedKey("popular_tv")))
        assertTrue(activity.hasCachedResponse(ResponseCache.seriesKey(7)))

        // What was kept has the place reported while it was on its way.
        command(open)
        await("opened from the cache") { engine.series.size == 2 }
        assertEquals(1, requests.count { it.first == "GET /api/v1/series/7" })
        for (body in engine.series) {
            val clip = JSONObject(body).getJSONArray("extras").getJSONObject(0)
            assertEquals(720.0, clip.getJSONObject("progress").getDouble("position_secs"), 0.0)
        }

        clipReport("local:film", 500.0, 4)
        assertTrue(activity.hasCachedResponse(ResponseCache.seriesKey(7)))
        clipReport("local:x", 840.0, 5)
        assertFalse(activity.hasCachedResponse(ResponseCache.seriesKey(7)))
    }

    @Test
    fun customTabsReachTheEngineAsTheBrainSentThem() {
        val library = """{"enabled":true,"sections":["movies"],"has_collections":true,"custom_tabs":[{"id":"kids","label":"Kids"}]}"""
        val anime = JSONArray("""[{"id":"anime_season:now","section":"anime","group":"anime_season","label":"This Season"}]""")
        val merged = WrestlingSync.mergeDiscovery(
            AnimeDiscovery.mergeDiscovery(JSONObject("""{"categories":[],"library":$library}"""), anime).toString(),
            JSONArray(),
        )
        assertEquals(JSONObject(library).toString(), JSONObject(merged).getJSONObject("library").toString())
    }

    @Test
    fun anotherScreensProgressTellsTheEngineOnlyWhenTheTitleChangesWatchState() {
        engine.historyActions.clear()
        fun report(media: String, percent: Double, watched: Boolean = false, unit: String = "") = remoteWire(
            """{"type":"watch_progress","progress":{"media_id":"$media","position_secs":${percent * 60},""" +
                """"duration_secs":6000.0,"percent":$percent,"watched":$watched$unit}}""",
        )
        report("movie:9", 20.0)
        report("movie:9", 21.0)
        report("movie:9", 99.0, watched = true)
        report("series:7", 30.0, unit = ""","season":1,"episode":1""")
        report("series:7", 40.0, unit = ""","season":1,"episode":1""")
        report("series:7", 5.0, unit = ""","season":1,"episode":2""")
        settle()
        assertEquals(
            listOf("movie:9", "movie:9", "series:7", "series:7"),
            engine.historyActions.filter { it.getString("action") == "watch_changed" }.map { it.getString("media_id") },
        )

        // Removed from history, the same place is news again.
        remoteWire("""{"type":"history_removed","media_id":"series:7"}""")
        engine.historyActions.clear()
        report("series:7", 6.0, unit = ""","season":1,"episode":2""")
        settle()
        assertEquals(listOf("watch_changed"), engine.historyActions.map { it.getString("action") })
    }

    @Test
    fun aResumePointStartsWhereTheBrainsDoes() {
        val states = RemoteWatchStates()
        fun changed(fields: String) = states.changedBy("movie:1", JSONObject("{$fields}"))
        assertTrue(changed(""""position_secs":1,"duration_secs":6000,"percent":0.1"""))
        assertFalse(changed(""""position_secs":59,"duration_secs":6000,"percent":1.0"""))
        assertTrue(changed(""""position_secs":66,"duration_secs":6000,"percent":1.1"""))
        // An older lease has a position and no runtime.
        assertFalse(changed(""""position_secs":5,"percent":0"""))
        assertTrue(changed(""""watched":true,"percent":100"""))
        states.forget("movie:1")
        assertTrue(changed(""""watched":true,"percent":100"""))
    }

    @Test
    fun everyWatchedChangeTellsTheEngineOnce() {
        engine.historyActions.clear()
        remoteWire("""{"type":"watched_changed","media_id":"series:7","kind":"series","scope":"episode","season":1,"episode":2,"watched":true}""")
        remoteWire("""{"type":"watched_changed","media_id":"movie:9","kind":"movie","scope":"title","watched":true}""")
        await("both changes") { engine.historyActions.size >= 2 }
        settle()
        assertEquals(
            listOf("watch_changed" to "series:7", "external_watched" to "movie:9"),
            engine.historyActions.map { it.getString("action") to it.getString("media_id") },
        )
    }

    // ---- Watch history --------------------------------------------------------------------

    @Test
    fun historyFeedsBypassResponseCacheWhileRegularFeedsCachePageOne() {
        feedReply = { path ->
            json("""{"feed":"$path","title":"History","section":"movies","page":1,"has_more":false,"items":[{"id":"movie:9","kind":"movie","title":"Nine","ids":{"tmdb":9}}]}""")
        }
        requests.clear()
        engine.feeds.clear()

        command("""{"cmd":"load_feed","feed":"history_movies","page":1,"append":false}""")
        await("first history_movies fetch") { engine.feeds.size == 1 }
        command("""{"cmd":"load_feed","feed":"history_movies","page":1,"append":false}""")
        await("second history_movies fetch") { engine.feeds.size == 2 }
        assertEquals(2, requests.count { it.first == "GET /api/v1/feed/history_movies?page=1" })

        command("""{"cmd":"load_feed","feed":"popular_movies","page":1,"append":false}""")
        await("first popular_movies fetch") { engine.feeds.size == 3 }
        command("""{"cmd":"load_feed","feed":"popular_movies","page":1,"append":false}""")
        assertEquals(4, engine.feeds.size)
        settle()
        assertEquals(1, requests.count { it.first == "GET /api/v1/feed/popular_movies?page=1" })
    }

    @Test
    fun removeHistoryPurgesAliasesPreventsResurrectionAndRefreshesShownSeries() {
        val showProgress = """{"season":2,"episode":4,"position_secs":640,"watched":false,"last_played":"2026-11-01T10:00:00Z"}"""
        val seriesWithProgress = """{"item":{"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"The Show","progress":$showProgress},
          "seasons":[],"active_season":1,"episodes":[{"season":1,"episode":1,"title":"Pilot"}],"next_up":null}"""
        val seasonTwoWithProgress = """{"media_id":"series:7","tmdb_id":7,"season":2,"name":"Season 2",
          "episodes":[{"season":2,"episode":4,"title":"Fourth","progress":$showProgress}]}"""
        val homeWithProgress = """{"brain_name":"b","rails":[{"id":"cw","section":"tv","title":"Continue Watching","items":[{"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"The Show","progress":$showProgress}]}]}"""

        series7Reply = { json(seriesWithProgress) }
        seasonTwoReply = { json(seasonTwoWithProgress) }
        homeReply = { json(homeWithProgress) }

        activity.onHome(homeWithProgress, JSONObject(homeWithProgress), false)
        command("""{"cmd":"load_series","tmdb_id":7,"media_id":"anime:7"}""")
        await("series loaded") { engine.series.size == 1 }
        command("""{"cmd":"load_season","tmdb_id":7,"season":2}""")
        await("season 2 loaded") { engine.series.size == 2 }

        // Brain now returns clean data without progress after removal.
        val homeClean = """{"brain_name":"b","rails":[{"id":"popular","section":"tv","title":"Popular","items":[{"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"The Show","progress":null}]}]}"""
        homeReply = { json(homeClean) }
        series7Reply = { json(SERIES) }
        seasonTwoReply = { json(SEASON_TWO) }
        historyRemoveReply = { json("""{"removal_id":"rem-77","media_id":"series:7","removed_rows":23}""") }

        requests.clear()
        engine.historyActions.clear()
        engine.series.clear()
        engine.homes.clear()

        command("""{"cmd":"remove_history","media_id":"anime:7"}""")
        await("remove_history action, home refresh, and series refresh") {
            engine.historyActions.isNotEmpty() &&
                engine.homes.isNotEmpty() &&
                engine.series.isNotEmpty()
        }

        val removeReq = JSONObject(requests.first { it.first == "POST /api/v1/history/remove" }.second)
        assertEquals("anime:7", removeReq.getString("media_id"))

        val action = engine.historyActions.single()
        assertEquals("remove", action.getString("action"))
        assertEquals(true, action.getBoolean("ok"))
        assertEquals("anime:7", action.getString("media_id"))
        assertEquals("rem-77", action.getString("removal_id"))
        assertEquals(23, action.getInt("removed_rows"))

        val refreshedSeries = JSONObject(engine.series.last())
        assertEquals(2, refreshedSeries.getInt("active_season"))

        // Subsequent play_media for anime:7 must NOT resurrect S2E4 from browsedItems / onHome / EpisodeProgress.
        requests.clear()
        command("""{"cmd":"play_media","media_id":"anime:7"}""")
        await("resolve after removal") { saw("POST /api/v1/streams/resolve") }
        val resolveBody = resolveBodies().single()
        assertEquals(1, resolveBody.getInt("season"))
        assertEquals(1, resolveBody.getInt("episode"))
    }

    @Test
    fun restoreHistoryReattachesLatestProgressAndReportsFailure() {
        val restoredProgress = """{"season":2,"episode":4,"position_secs":640,"watched":false,"last_played":"2026-11-01T10:00:00Z"}"""
        command("""{"cmd":"load_series","tmdb_id":7,"media_id":"anime:7"}""")
        await("series loaded") { engine.series.size == 1 }

        // Delay home refresh so we prove latest_progress attaches immediately before home lands.
        homeReply = { json(HOME).setHeadersDelay(500, TimeUnit.MILLISECONDS) }
        historyRestoreReply = {
            json("""{"removal_id":"rem-77","media_id":"series:7","restored_rows":23,"latest_progress":$restoredProgress}""")
        }

        requests.clear()
        engine.historyActions.clear()
        command("""{"cmd":"restore_history","removal_id":"rem-77","media_id":"anime:7"}""")
        await("restore action") { engine.historyActions.isNotEmpty() }

        val restoreReq = JSONObject(requests.first { it.first == "POST /api/v1/history/restore" }.second)
        assertEquals("rem-77", restoreReq.getString("removal_id"))

        val okAction = engine.historyActions.single()
        assertEquals("restore", okAction.getString("action"))
        assertEquals(true, okAction.getBoolean("ok"))
        assertEquals("anime:7", okAction.getString("media_id"))
        assertEquals("rem-77", okAction.getString("removal_id"))
        assertEquals(23, okAction.getInt("restored_rows"))
        assertEquals(4, okAction.getJSONObject("latest_progress").getInt("episode"))

        // Immediate Play before home refresh lands resolves the restored episode (S2E4).
        command("""{"cmd":"play_media","media_id":"anime:7"}""")
        await("resolve after restore") { saw("POST /api/v1/streams/resolve") }
        val resolveBody = resolveBodies().single()
        assertEquals(2, resolveBody.getInt("season"))
        assertEquals(4, resolveBody.getInt("episode"))

        // Restore failure forwards ok=false with removal_id and media_id.
        engine.historyActions.clear()
        historyRestoreReply = { MockResponse().setResponseCode(500) }
        command("""{"cmd":"restore_history","removal_id":"rem-99","media_id":"anime:7"}""")
        await("restore failure") { engine.historyActions.isNotEmpty() }
        val failAction = engine.historyActions.single()
        assertEquals("restore", failAction.getString("action"))
        assertEquals(false, failAction.getBoolean("ok"))
        assertEquals("anime:7", failAction.getString("media_id"))
        assertEquals("rem-99", failAction.getString("removal_id"))
    }

    @Test
    fun removeHistorySerializesBehindInFlightProgressAndRollsBackOnFailure() {
        val progressFinished = java.util.concurrent.atomic.AtomicBoolean(false)
        val removeSawProgressFinished = java.util.concurrent.atomic.AtomicBoolean(false)

        command("""{"cmd":"load_series","tmdb_id":7,"media_id":"series:7"}""")
        await("series loaded") { engine.series.size == 1 }

        progressReply = {
            Thread.sleep(150)
            progressFinished.set(true)
            json("{}")
        }
        historyRemoveReply = {
            removeSawProgressFinished.set(progressFinished.get())
            MockResponse().setResponseCode(500)
        }

        requests.clear()
        engine.historyActions.clear()

        val context = PlayContext("series:7", "series", "The Show", 2, 3, null)
        val session = VelvetPlaybackController.Session("https://cdn.example/a.mkv", "The Show", "", context)
        activity.onMediaClosing(session, 600.0, 1200.0, ended = false)

        // Immediately request removal for the anime alias while POST /api/v1/progress is in flight,
        // then back out of Detail so the failure triggers the native notice.
        command("""{"cmd":"remove_history","media_id":"anime:7"}""")
        remote(DpadAction.BACK)

        await("failed remove_history action") { engine.historyActions.isNotEmpty() }
        assertTrue("POST /api/v1/history/remove must wait for in-flight POST /api/v1/progress", removeSawProgressFinished.get())

        val failAction = engine.historyActions.single()
        assertEquals("remove", failAction.getString("action"))
        assertEquals(false, failAction.getBoolean("ok"))
        assertEquals("anime:7", failAction.getString("media_id"))
        assertEquals("Couldn’t remove “The Show” from history", activity.visibleNoticeText)

        // Failure must NOT clear local progress: immediate Play still resolves S2E3.
        requests.clear()
        command("""{"cmd":"play_media","media_id":"series:7"}""")
        await("resolve preserves progress on failed remove") { saw("POST /api/v1/streams/resolve") }
        val resolveBody = resolveBodies().single()
        assertEquals(2, resolveBody.getInt("season"))
        assertEquals(3, resolveBody.getInt("episode"))
    }

    @Test
    fun externalHistoryRemovedWebSocketEventPurgesLocalProgressAndRefreshesHome() {
        await("websocket open") { serverSocket != null }
        val showProgress = """{"season":2,"episode":4,"position_secs":640,"watched":false,"last_played":"2026-11-01T10:00:00Z"}"""
        val homeWithProgress = """{"brain_name":"b","rails":[{"id":"cw","section":"tv","title":"Continue Watching","items":[{"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"The Show","progress":$showProgress}]}]}"""
        activity.onHome(homeWithProgress, JSONObject(homeWithProgress), false)

        homeReply = { json(HOME) }
        requests.clear()
        engine.historyActions.clear()

        serverSocket!!.send("""{"type":"history_removed","media_id":"series:7"}""")
        await("external_remove action and home refresh") {
            engine.historyActions.isNotEmpty() && saw("GET /api/v1/home")
        }

        val action = engine.historyActions.single()
        assertEquals("external_remove", action.getString("action"))
        assertEquals(true, action.getBoolean("ok"))
        assertEquals("series:7", action.getString("media_id"))

        // Local progress was purged so Play starts at S1E1.
        requests.clear()
        command("""{"cmd":"play_media","media_id":"series:7"}""")
        await("resolve after external remove") { saw("POST /api/v1/streams/resolve") }
        val resolveBody = resolveBodies().single()
        assertEquals(1, resolveBody.getInt("season"))
        assertEquals(1, resolveBody.getInt("episode"))
    }

    @Test
    fun skipSegmentAfterStartFreshExtendsTwoMinuteBookmarkProtection() {
        val homeWithProgress = """{"brain_name":"b","rails":[{"id":"continue_watching","section":"movies","title":"Continue Watching","items":[
            {"id":"movie:9001","ids":{"tmdb":9001},"kind":"movie","title":"Constantine","runtime_mins":121,
             "progress":{"position_secs":1846.0,"duration_secs":7260.0,"percent":25.4,"watched":false}}
        ]}]}"""
        activity.onHome(homeWithProgress, JSONObject(homeWithProgress), false)
        resolveReply = {
            json("""{"elapsed_ms":10,"candidates":[{"id":"st-1","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}],"auto_play":{"id":"st-1","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":900}}""")
        }
        command("""{"cmd":"play_media","media_id":"movie:9001","start_from_beginning":true}""")
        await("playback started from beginning") { activity.playbackMode == VelvetPlaybackController.Mode.MEDIA }

        // Engine emits an intro skip seek from ~0s -> 140s (past the raw 120s playhead gate).
        command("""{"cmd":"seek","secs":140.0,"relative":false,"source":"skip_segment"}""")
        val activeSession = playback.session!!
        assertTrue("skip offset recorded", activeSession.protectedSkipOffsetSecs >= 135.0)

        // Closing at 150s (only ~10s of real viewing after skipping intro) must NOT overwrite the 30:46 bookmark.
        requests.clear()
        activity.onMediaClosing(activeSession, 150.0, 7260.0, ended = false)
        settle()
        assertFalse("bookmark must stay protected after intro skip", saw("POST /api/v1/progress"))

        // Watching past 120s + 140s = 260s saves normally.
        activity.onMediaClosing(activeSession, 270.0, 7260.0, ended = false)
        await("progress reported once 2m watched post-skip") { saw("POST /api/v1/progress") }
    }

    @Test
    fun historyFeedReloadWaitsForInFlightProgressPostAndReconnectUnblocksRemovals() {
        val progressGateLatch = CountDownLatch(1)
        val progressArrived = CountDownLatch(1)
        val historySawProgressDone = java.util.concurrent.atomic.AtomicBoolean(false)
        val progressDone = java.util.concurrent.atomic.AtomicBoolean(false)

        progressReply = {
            progressArrived.countDown()
            progressGateLatch.await(5, TimeUnit.SECONDS)
            progressDone.set(true)
            json("{}")
        }
        feedReply = { path ->
            historySawProgressDone.set(progressDone.get())
            json("""{"feed":"$path","title":"History","section":"movies","page":1,"has_more":false,"items":[]}""")
        }

        val context = PlayContext("movie:9", "movie", "Nine", null, null, null)
        val session = VelvetPlaybackController.Session("https://cdn.example/a.mkv", "Nine", "", context)
        activity.onMediaClosing(session, 600.0, 1200.0, ended = false)
        assertTrue("progress POST started", progressArrived.await(5, TimeUnit.SECONDS))

        // Immediately request history_movies (as Zig does on stopPlayback): must wait for POST /progress.
        engine.feeds.clear()
        command("""{"cmd":"load_feed","feed":"history_movies","page":1,"append":false}""")
        progressGateLatch.countDown()
        await("history feed arrived after progress") { engine.feeds.isNotEmpty() }
        assertTrue("GET /feed/history_movies must wait for in-flight POST /progress", historySawProgressDone.get())

        // Now stall a progress POST, trigger reconnect_brain, and verify remove_history is NOT deadlocked.
        val hungProgress = CountDownLatch(1)
        val hungArrived = CountDownLatch(1)
        progressReply = {
            hungArrived.countDown()
            hungProgress.await(5, TimeUnit.SECONDS)
            json("{}")
        }
        historyRemoveReply = { json("""{"removal_id":"rem-9","media_id":"movie:9","removed_rows":1}""") }
        activity.onMediaClosing(session, 700.0, 1200.0, ended = false)
        assertTrue("second progress POST in flight", hungArrived.await(5, TimeUnit.SECONDS))

        requests.clear()
        command("""{"cmd":"reconnect_brain"}""")
        await("reconnected Brain verified") { saw("GET /api/v1/home") }
        engine.historyActions.clear()
        command("""{"cmd":"remove_history","media_id":"movie:9"}""")
        await("remove_history proceeds after reconnect") { engine.historyActions.isNotEmpty() }
        assertEquals(true, engine.historyActions.single().getBoolean("ok"))
        hungProgress.countDown()
    }

    @Test
    fun delayedHistoryFeedResponseIsDroppedAfterExternalRemoval() {
        await("websocket open") { serverSocket != null }
        val feedGate = CountDownLatch(1)
        val feedArrived = CountDownLatch(1)
        val callCount = java.util.concurrent.atomic.AtomicInteger(0)
        feedReply = { path ->
            if (callCount.incrementAndGet() == 1) {
                feedArrived.countDown()
                feedGate.await(5, TimeUnit.SECONDS)
                json("""{"feed":"$path","title":"History","section":"movies","page":1,"has_more":false,"items":[{"id":"movie:9","kind":"movie","title":"Nine","ids":{"tmdb":9}}]}""")
            } else {
                json("""{"feed":"$path","title":"History","section":"movies","page":1,"has_more":false,"items":[]}""")
            }
        }
        engine.feeds.clear()
        engine.historyActions.clear()

        command("""{"cmd":"load_feed","feed":"history_movies","page":1,"append":false}""")
        assertTrue("history_movies request in flight", feedArrived.await(5, TimeUnit.SECONDS))

        // External removal arrives BEFORE the delayed GET response finishes: it invalidates the stale
        // page AND immediately re-fetches fresh page 1 so the engine never hangs on feed_loading.
        serverSocket!!.send("""{"type":"history_removed","media_id":"movie:9"}""")
        await("fresh post-removal history feed delivered") {
            engine.historyActions.isNotEmpty() && engine.feeds.size == 1
        }
        assertEquals(0, JSONObject(engine.feeds.single().first).getJSONArray("items").length())

        // Releasing the stale first GET response MUST NOT overwrite the fresh post-removal feed.
        feedGate.countDown()
        settle()
        assertEquals(1, engine.feeds.size)
        assertEquals(0, JSONObject(engine.feeds.single().first).getJSONArray("items").length())
    }

    @Test
    fun externalHistoryRemovedForwardsScopedRemovalWithoutUnscopedCueClose() {
        await("websocket open") { serverSocket != null }
        val homeWithTwo = """{"brain_name":"b","rails":[{"id":"continue_watching","section":"movies","title":"Continue Watching","items":[
            {"id":"movie:9001","ids":{"tmdb":9001,"imdb":"tt0009001"},"kind":"movie","title":"First","runtime_mins":120,
             "progress":{"position_secs":900.0,"duration_secs":7200.0,"percent":12.5,"watched":false}},
            {"id":"movie:9002","ids":{"tmdb":9002,"imdb":"tt0009002"},"kind":"movie","title":"Second","runtime_mins":120,
             "progress":{"position_secs":1200.0,"duration_secs":7200.0,"percent":16.6,"watched":false}}
        ]}]}"""
        activity.onHome(homeWithTwo, JSONObject(homeWithTwo), false)
        resolveReply = { MockResponse().setResponseCode(500).setBody("""{"error":"upstream failed"}""") }
        engine.resumePrompts.clear()
        engine.historyActions.clear()

        // Open Cue A, close Cue A via engine state, then receive history_removed for A.
        // Kotlin must NOT emit an unscoped CLOSE_RESUME_PROMPT (which could race and dismiss a newly
        // opened Cue B on the GL thread); instead it forwards scoped external_remove for Zig to match
        // atomically against resume_prompt.mediaId().
        requests.clear()
        command("""{"cmd":"play_media","media_id":"movie:9001"}""")
        await("Cue A opened") {
            engine.resumePrompts.any { it.optString("media_id") == "movie:9001" } &&
                requests.any { it.first == "POST /api/v1/streams/resolve" }
        }
        command("""{"cmd":"playback_overlay_state","tray_open":false,"up_next_visible":false,"post_episode_active":false,"resume_prompt_open":false}""")
        engine.resumePrompts.clear()
        engine.historyActions.clear()

        serverSocket!!.send("""{"type":"history_removed","media_id":"movie:9001"}""")
        await("scoped external_remove forwarded for movie:9001") {
            engine.historyActions.any { it.optString("action") == "external_remove" && it.optString("media_id") == "movie:9001" }
        }
        settle()
        assertTrue(
            "handleExternalHistoryRemoved must not send an unscoped CLOSE_RESUME_PROMPT",
            engine.resumePrompts.none { it.optBoolean("close", false) },
        )
    }

    @Test
    fun staleMediaErrorDoesNotHoldOldSessionWhileNewPlayIsPending() {
        val secondPlayGate = CountDownLatch(1)
        val secondPlayArrived = CountDownLatch(1)
        var resolveCount = 0
        resolveReply = {
            resolveCount++
            if (resolveCount == 1) {
                json(
                    """{"elapsed_ms":5,
                        "auto_play":{"id":"old-1","info_hash":"1111","debrid_provider":"premiumize","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":1600},
                        "candidates":[
                            {"id":"old-1","info_hash":"1111","debrid_provider":"premiumize","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":1600},
                            {"id":"old-2","info_hash":"2222","debrid_provider":"premiumize","cached":true,"score":1500}
                        ]}""",
                )
            } else {
                // Newer play request resolves immediately to a candidate whose /streams/play is in flight
                // (so playPending == true AND autoPlayFallbacks is populated for the newer request).
                json(
                    """{"elapsed_ms":5,
                        "auto_play":{"id":"new-1","info_hash":"3333","debrid_provider":"premiumize","cached":true,"score":1600},
                        "candidates":[
                            {"id":"new-1","info_hash":"3333","debrid_provider":"premiumize","cached":true,"score":1600},
                            {"id":"new-2","info_hash":"4444","debrid_provider":"premiumize","cached":true,"score":1500}
                        ]}""",
                )
            }
        }
        playStreamReply = {
            secondPlayArrived.countDown()
            secondPlayGate.await(5, TimeUnit.SECONDS)
            json("""{"direct_url":"${server.url("/movie.mp4")}"}""")
        }

        // Start old playback.
        command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":1}""")
        await("old playback active") { engine.playback?.playing == true }

        // Start a newer play request; wait until its /streams/play is in flight (playPending=true,
        // autoPlayFallbacks populated with new-2, while old stream is still active in ExoPlayer).
        command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":2}""")
        await("newer play_stream arrived") { secondPlayArrived.count == 0L }
        settle()

        // Old stream errors while newer play request is still pending: canFallbackFromMediaError()
        // MUST return false so the old item closes cleanly instead of holding with the newer queue.
        val playbackController = MainActivity::class.java.getDeclaredField("playback")
            .apply { isAccessible = true }.get(activity) as VelvetPlaybackController
        val playerListener = VelvetPlaybackController::class.java.getDeclaredField("playerListener")
            .apply { isAccessible = true }.get(playbackController) as Player.Listener
        playerListener.onPlayerError(
            PlaybackException("old stream died", null, PlaybackException.ERROR_CODE_IO_UNSPECIFIED),
        )
        settle()
        assertTrue(
            "must not hold old media while a newer play request is pending",
            !playbackController.isHoldingMediaForFallback,
        )

        // Newer play request completes and starts normally without being clobbered.
        secondPlayGate.countDown()
        await("newer playback started") {
            activity.playbackMode == VelvetPlaybackController.Mode.MEDIA && playbackController.session != null
        }
    }

    private fun remoteWire(wire: String) {
        activity.onRemoteCommand(requireNotNull(RemoteCommand.parse(wire, "fixture-tv")))
    }

    @Test
    fun namedSourceHonorsHandoffStart() {
        resolveReply = {
            json("""{"auto_play":null,"candidates":[{"id":"alternative","direct_url":"${server.url("/movie.mp4")}"}]}""")
        }
        remoteWire("""{"target_device_id":"fixture-tv","type":"play_media","media_id":"movie:9001","stream_id":"alternative","start_secs":600}""")
        await("named source started") { playback.session != null }
        assertEquals(600.0, playback.snapshot().positionSecs, 0.5)
    }

    @Test
    fun phoneStartOverPreservesBookmarkOnEarlyExit() = checkPhoneRestart(false)

    @Test
    fun phoneStartOverSurvivesPickerWithBookmark() = checkPhoneRestart(true)

    private fun checkPhoneRestart(picker: Boolean) {
        val home = """{"rails":[{"id":"continue_watching","section":"movies","items":[
            {"id":"movie:9001","ids":{"tmdb":9001},"kind":"movie","title":"Feature",
             "progress":{"position_secs":1846.0,"duration_secs":7260.0,"percent":25.4,"watched":false}}
        ]}]}"""
        activity.onHome(home, JSONObject(home), false)
        resolveReply = if (picker) {
            { json("""{"candidates":[{"id":"manual","direct_url":"${server.url("/movie.mp4")}"}]}""") }
        } else ::playableResolve
        remoteWire("""{"target_device_id":"fixture-tv","type":"play_media","media_id":"movie:9001","start_secs":0}""")
        if (picker) {
            await("source chooser") { engine.streams.isNotEmpty() }
            val id = engine.streams.single().getLong("resolve_id")
            command("""{"cmd":"play_stream","stream_id":"manual","resolve_id":$id}""")
        }
        await("phone restart") { playback.session != null }
        assertEquals(0.0, playback.snapshot().positionSecs, 0.5)
        val session = playback.session!!
        assertEquals(1846.0, session.protectedBookmarkSecs, 0.001)
        requests.clear()
        activity.onMediaClosing(session, 15.0, 7260.0, ended = false)
        settle()
        val reports = requests.filter { it.first == "POST /api/v1/progress" }
            .map { JSONObject(it.second).getDouble("position_secs") }
        assertTrue("unexpected progress reports $reports", reports.isEmpty())
    }

    @Test
    fun noAutomaticRetryOfUncachedPrintAfterDecoderFailure() {
        resolveReply = {
            json("""{"auto_play":{"id":"primary","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":400},
                "candidates":[{"id":"primary","direct_url":"${server.url("/movie.mp4")}","cached":true,"score":400},
                {"id":"cold","info_hash":"bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb","cached":false,"score":300}]}""")
        }
        command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":1}""")
        await("playing") { playback.session != null && engine.playback?.playing == true }
        requests.clear()
        playerListener.onPlayerError(PlaybackException("decode", null, PlaybackException.ERROR_CODE_DECODING_FAILED))
        await("decoder failure ends playback") { playback.mode == VelvetPlaybackController.Mode.IDLE }
        val retries = requests.filter { it.first == "POST /api/v1/streams/play" }
            .map { JSONObject(it.second).optString("stream_id") }
        assertEquals(emptyList<String>(), retries)
        remoteWire("""{"target_device_id":"fixture-tv","type":"play_media","media_id":"series:7","season":1,"episode":1,"stream_id":"cold"}""")
        await("manual selection") { saw("POST /api/v1/streams/play") }
        val play = requests.single { it.first == "POST /api/v1/streams/play" }
        assertEquals("cold", JSONObject(play.second).getString("stream_id"))
    }

    @Test
    fun remoteStopCancelsAnOutstandingResolve() {
        val gate = CountDownLatch(1)
        val returned = CountDownLatch(1)
        resolveReply = {
            check(gate.await(30, TimeUnit.SECONDS))
            returned.countDown()
            playableResolve()
        }
        try {
            remoteWire("""{"target_device_id":"fixture-tv","type":"play_media","media_id":"series:7","season":1,"episode":1,"start_secs":600}""")
            await("pending resolve") { saw("POST /api/v1/streams/resolve") }
            remoteWire("""{"target_device_id":"fixture-tv","type":"playback_control","action":"stop"}""")
        } finally {
            gate.countDown()
        }
        await("reply") { returned.count == 0L }
        settle()
        assertNull(playback.session)
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
        assertTrue(engine.playbackStates.none { it.playing })
    }

    @Test
    fun lateSeasonCannotReplaceNewerSelection() = checkSeasonOrder("series:7", 3)

    @Test
    fun latePartCannotReplaceNewerWorkSelection() = checkSeasonOrder("work:71", 3)

    @Test
    fun returningToCachedSeasonSupersedesPendingLoad() = checkSeasonOrder("series:7", 1)

    @Test
    fun returningToCachedWorkPartSupersedesPendingLoad() = checkSeasonOrder("work:71", 1)

    private fun checkSeasonOrder(mediaId: String, last: Int) {
        val work = mediaId == "work:71"
        val home = """{"rails":[{"id":"popular","items":[
            {"id":"work:71","work_id":71,"kind":"anime","title":"Show"}]}]}"""
        activity.onHome(home, JSONObject(home), false)
        series7Reply = { json("""{"item":{"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"Show"},
            "seasons":[{"season_number":1,"episode_count":2},{"season_number":2,"episode_count":1},
            {"season_number":3,"episode_count":1}],"active_season":1,
            "episodes":[{"season":1,"episode":1},{"season":1,"episode":2}]}""") }
        resolveReply = ::playableResolve
        command("""{"cmd":"play_media","media_id":"$mediaId","season":1,"episode":1}""")
        await("queue populated") { engine.playbackQueues.any { it.optJSONArray("episodes")?.length() == 2 } }
        val queue = MainActivity::class.java.getDeclaredField("playbackQueue").run {
            isAccessible = true
            get(activity) as PlaybackSeriesQueue
        }
        fun select(season: Int) = command(
            """{"cmd":"load_playback_season","media_id":"$mediaId","season":$season}""",
        )
        val gate = CountDownLatch(1)
        if (last == 1) {
            select(3)
            await("away from initial season") { queue.loadedSeason == 3 }
        }
        val started = CountDownLatch(1)
        seasonTwoReply = {
            started.countDown()
            check(gate.await(30, TimeUnit.SECONDS))
            json(if (work) """{"units":[{"unit":1}]}""" else SEASON_TWO)
        }
        try {
            select(2)
            await("pending season two") { started.count == 0L }
            select(last)
            await("latest selection") { engine.playbackQueues.last().optInt("loaded_season") == last }
        } finally {
            gate.countDown()
        }
        await("late reply cached") { queue.episodesFor(2).isNotEmpty() }
        assertEquals(last, engine.playbackQueues.last().getInt("loaded_season"))
        select(2)
        assertEquals(2, engine.playbackQueues.last().getInt("loaded_season"))
        val route = if (work) "/works/72/units" else "/series/7/season/2"
        assertEquals(1, requests.count { route in it.first })
    }

    /** Works 7 and 9 of one franchise each have an S00E01, and work 7 has an S01E01 too. Work 12 is no part of the page. */
    private fun openSpecials() {
        worksReply = { path ->
            when (path) {
                "/api/v1/works/7" -> json(
                    """{"work_id":7,"active_work_id":7,"item":{"id":"al:1","kind":"anime","title":"Ippo"},
                        "spine":[{"work_id":7,"media_id":"al:1","entity_kind":"cour"},{"work_id":9,"media_id":"al:5","entity_kind":"cour"}],
                        "units":[{"work_id":7,"unit":1,"title":"One"}],"total_units":1,"specials_count":4}""",
                )
                "/api/v1/works/7/units?scope=specials&from=1&limit=100" -> json(
                    """{"total":4,"units":[{"work_id":7,"unit":1,"unit_kind":"special","title":"Trailer"},
                        {"work_id":7,"unit":10001,"unit_kind":"special","title":"Other show"},
                        {"work_id":9,"unit":1,"unit_kind":"special","title":"Champion Road"},
                        {"work_id":12,"unit":4,"unit_kind":"special","title":"Elsewhere"}]}""",
                )
                else -> MockResponse().setResponseCode(404)
            }
        }
        command("""{"cmd":"load_work","media_id":"al:1","work_id":7}""")
        await("franchise") { engine.series.isNotEmpty() }
        command("""{"cmd":"load_work_season","media_id":"al:1","season":0}""")
        await("specials") { engine.series.any { JSONObject(it).optInt("season", -1) == 0 } }
    }

    private fun specialsReads() = requests.count { "scope=specials" in it.first }

    @Test
    fun animeSpecialsPlayAndAreMarkedAsTheirOwnWork() {
        openSpecials()
        resolveReply = { json("""{"candidates":[{"id":"one","provider":"test"}]}""") }
        for ((work, media, unit) in listOf(Triple(7, "al:1", 10001), Triple(7, "al:1", 1), Triple(9, "al:5", 1))) {
            val picked = """"media_id":"al:1","season":0,"episode":$unit,"display_season":0,"work_id":$work"""
            val resolves = resolveBodies().size
            command("""{"cmd":"play_media",$picked,"season_is_spine":true}""")
            await("resolve of $work/$unit") { resolveBodies().size > resolves }
            val resolve = resolveBodies().last()
            assertEquals(media, resolve.getString("media_id"))
            assertEquals(listOf(work, 0, unit, unit), listOf("work_id", "season", "episode", "unit").map(resolve::getInt))

            val marks = requests.count { it.first == "POST /api/v1/watched" }
            command("""{"cmd":"mark_watched","kind":"anime","title":"Ippo","scope":"episode","watched":true,$picked}""")
            await("mark of $work/$unit") { requests.count { it.first == "POST /api/v1/watched" } > marks }
            val mark = JSONObject(requests.last { it.first == "POST /api/v1/watched" }.second)
            assertEquals(media, mark.getString("media_id"))
            assertEquals(listOf(work, 0, unit), listOf("work_id", "season", "episode").map(mark::getInt))
        }
    }

    private fun special(work: Int) =
        """"media_id":"al:1","season":0,"episode":1,"display_season":0,"work_id":$work,"season_is_spine":true"""

    private fun playSpecial(work: Int, rest: String = ""","resume_confirmed":true""") {
        val before = playback.session
        command("""{"cmd":"play_media",${special(work)}$rest}""")
        await("special of $work") { playback.session != null && playback.session !== before }
    }

    @Test
    fun theSpecialOfAnotherWorkStartsFromItsOwnPlace() {
        openSpecials()
        resolveReply = ::playableResolve
        playSpecial(9)
        withProgressClock(atMs = 300_000L, durationMs = 1_200_000L) { command("""{"cmd":"stop"}""") }
        await("place saved") { saw("POST /api/v1/progress") }
        val saved = JSONObject(requests.last { it.first == "POST /api/v1/progress" }.second)
        assertEquals(listOf("al:5", 0, 1), listOf(saved.getString("media_id"), saved.getInt("season"), saved.getInt("episode")))
        settle()

        // Work 7's was never started: nothing to ask about, and nothing to skip.
        playSpecial(7, rest = "")
        assertEquals("al:1", playback.session!!.context!!.effectiveWireMediaId)
        assertEquals(0.0, playback.snapshot().positionSecs, 0.5)
        command("""{"cmd":"stop"}""")
        settle()
        playSpecial(9)
        assertEquals(300.0, playback.snapshot().positionSecs, 0.5)
    }

    @Test
    fun aSourceForTheSpecialOfAnotherWorkIsNotASwitch() {
        openSpecials()
        resolveReply = ::playableResolve
        playSpecial(9)
        playback.seekTo(725.0)
        command("""{"cmd":"fetch_streams",${special(7)},"request_id":3}""")
        await("sources") { engine.streams.isNotEmpty() }
        val before = playback.session
        command("""{"cmd":"play_stream","stream_id":"one","resolve_id":${engine.streams.last().getLong("resolve_id")}}""")
        await("the picked special") { playback.session !== before && playback.session != null }
        assertEquals(7L, playback.session!!.context!!.effectiveWireWorkId)
        assertEquals(0.0, playback.snapshot().positionSecs, 0.5)
    }

    @Test
    fun onlyTheSpecialOfTheSameWorkIsTakenByAnotherScreen() {
        openSpecials()
        resolveReply = ::playableResolve
        playSpecial(9)
        fun taken(media: String) = activity.onRemoteCommand(
            RemoteCommand.PlayheadMoved(media, 0, 1, 70.0, "iPhone", "phone-1", 2L, "phone"),
        )
        fun isYielded() = MainActivity::class.java.getDeclaredField("yielded").run {
            isAccessible = true
            (get(activity) as YieldedPlayhead).playbackId != null
        }
        taken("al:1")
        assertFalse(isYielded())
        taken("al:5")
        assertTrue(isYielded())
    }

    @Test
    fun theRemotesNextEpisodeGoesOnToTheSpecialOfAnotherWork() {
        openSpecials()
        resolveReply = ::playableResolve
        command("""{"cmd":"play_media","media_id":"al:1","season":0,"episode":10001,"display_season":0,"work_id":7,"season_is_spine":true}""")
        await("work 7's second special") { playback.session != null }
        await("the Specials queue") { engine.playbackQueues.lastOrNull()?.optJSONObject("next_episode")?.optInt("work_id") == 9 }
        val before = playback.session
        val resolves = resolveBodies().size
        activity.onRemoteCommand(RemoteCommand.Control(PlaybackAction.NEXT_EPISODE, null))
        await("work 9's S00E01") { playback.session != null && playback.session !== before }

        val context = playback.session!!.context!!
        assertEquals(listOf<Any?>("al:5", 9L, 0, 1, 0), context.run {
            listOf<Any?>(effectiveWireMediaId, effectiveWireWorkId, season, episode, displaySeason)
        })
        for (resolve in resolveBodies().drop(resolves)) {
            assertEquals("al:5", resolve.getString("media_id"))
            assertEquals(listOf(9, 0, 1), listOf("work_id", "season", "episode").map(resolve::getInt))
        }
    }

    @Test
    fun aHiddenWorksSpecialMarkedDuringAnEpisodeIsReadOnTheWayBack() {
        openSpecials()
        resolveReply = ::playableResolve
        settle()
        val reads = specialsReads()
        fun hidden(episode: Int) = remoteWire(
            """{"type":"watched_changed","media_id":"al:120","work_id":12,"kind":"anime","watched":true,"scope":"episode","season":0,"episode":$episode}""",
        )
        fun playEpisode() {
            command("""{"cmd":"play_media","media_id":"al:1","season":1,"episode":1,"season_is_spine":true,"resume_confirmed":true}""")
            await("the episode") { playback.session != null }
            settle()
        }

        // What is not in the list leaves nothing to read.
        playEpisode()
        hidden(9)
        command("""{"cmd":"stop"}""")
        settle()
        assertEquals(reads, specialsReads())

        playEpisode()
        hidden(4)
        settle()
        assertEquals("the list waits behind the player", reads, specialsReads())
        command("""{"cmd":"stop"}""")
        await("Specials on the way back") { specialsReads() == reads + 1 }
        settle()
        assertEquals(0, JSONObject(engine.series.last()).getInt("season"))

        // Read once, not after every later play.
        playEpisode()
        command("""{"cmd":"stop"}""")
        settle()
        assertEquals(reads + 1, specialsReads())

        // Another list was opened in the meantime: the mark has nothing to do with it.
        playEpisode()
        hidden(4)
        command("""{"cmd":"load_work_season","media_id":"al:1","season":0}""")
        await("Specials asked for anew") { specialsReads() == reads + 2 }
        command("""{"cmd":"stop"}""")
        settle()
        assertEquals(reads + 2, specialsReads())
    }

    @Test
    fun aShowMarkedDuringAFilmIsReadOnTheWayBackWhateverElseIsMarkedAfterIt() {
        resolveReply = ::playableResolve
        command("""{"cmd":"load_series","tmdb_id":7,"media_id":"series:7"}""")
        await("the show") { engine.series.isNotEmpty() }
        settle()
        fun reads() = requests.count { it.first.startsWith("GET /api/v1/series/7") }
        fun marked(show: Int) = remoteWire(
            """{"type":"watched_changed","media_id":"series:$show","kind":"series","watched":true,"scope":"episode","season":1,"episode":1}""",
        )
        val before = reads()
        command("""{"cmd":"play_media","media_id":"movie:9001","resume_confirmed":true}""")
        await("the film") { playback.session != null }
        marked(7)
        marked(8)
        settle()
        assertEquals(before, reads())
        command("""{"cmd":"stop"}""")
        await("the show on the way back") { reads() > before }
    }

    @Test
    fun onlySpecialsReloadTheSpecialsList() {
        openSpecials()
        settle()
        val reads = specialsReads()
        fun watched(rest: String) = remoteWire(
            """{"type":"watched_changed","media_id":"al:1","work_id":7,"kind":"anime","watched":true,$rest}""",
        )
        watched(""""scope":"season","season":1""")
        watched(""""scope":"episode","season":1,"episode":1""")
        settle()
        assertEquals(reads, specialsReads())
        watched(""""scope":"episode","season":0,"episode":1""")
        await("specials again") { specialsReads() == reads + 1 }
        settle()

        // The work of a listed special need not be a part of the page.
        fun hidden(episode: Int, work: Int = 12) = remoteWire(
            """{"type":"watched_changed","media_id":"al:120","work_id":$work,"kind":"anime","watched":true,"scope":"episode","season":0,"episode":$episode}""",
        )
        hidden(9)
        hidden(4, work = 13)
        settle()
        assertEquals(reads + 1, specialsReads())
        hidden(4)
        await("the hidden work's special") { specialsReads() == reads + 2 }
        settle()

        // No special is placed among the episodes, so a special changes nothing there.
        worksReply = worksReply!!.let { old ->
            { path -> if (path.startsWith("/api/v1/works/7/units?inline")) json("""{"total":1,"units":[{"work_id":7,"unit":1}]}""") else old(path) }
        }
        command("""{"cmd":"load_work_season","media_id":"al:1","season":1}""")
        await("episodes") { JSONObject(engine.series.last()).optInt("season", -1) == 1 }
        settle()
        val before = requests.count { it.first.startsWith("GET /api/v1/works/") }
        watched(""""scope":"episode","season":0,"episode":1""")
        settle()
        assertEquals(before, requests.count { it.first.startsWith("GET /api/v1/works/") })
        watched(""""scope":"episode","season":1,"episode":1""")
        await("episodes again") { requests.count { it.first.startsWith("GET /api/v1/works/") } > before }
    }

    @Test
    fun specialsAndExplicitHandoffSurvivePlaybackLaunch() {
        resolveReply = { json("""{"candidates":[{"id":"one","provider":"test"}]}""") }
        remoteWire("""{"target_device_id":"fixture-tv","type":"play_media","media_id":"series:7","season":0,"episode":1,"stream_id":"one","start_secs":600}""")
        await("playing special") { playback.session != null }
        assertEquals(0, resolveBodies().single().getInt("season"))
        val play = JSONObject(requests.single { it.first == "POST /api/v1/streams/play" }.second)
        assertEquals(0, play.getInt("season"))
        assertEquals(1, play.getInt("episode"))
        assertEquals(600.0, play.getDouble("start_secs"), 0.001)
        assertEquals(0, playback.session!!.context!!.season)
        assertEquals(600.0, playback.snapshot().positionSecs, 0.5)
    }

    @Test
    fun handoffStartSurvivesTheFallbackPicker() {
        resolveReply = {
            json("""{"auto_play":null,"candidates":[{"id":"alternative","direct_url":"${server.url("/movie.mp4")}"},{"id":"next","direct_url":"${server.url("/movie.mp4?next")}"}]}""")
        }
        remoteWire("""{"target_device_id":"fixture-tv","type":"play_media","media_id":"movie:9001","start_secs":600}""")
        await("source chooser") { engine.streams.isNotEmpty() }
        val resolveId = engine.streams.single().getLong("resolve_id")
        command(
            """{"cmd":"play_stream","stream_id":"alternative","url":"${server.url("/movie.mp4")}","title":"Film","badge":"HD","resolve_id":$resolveId}""",
        )
        await("manual choice started") { playback.session != null }
        assertEquals(600.0, playback.snapshot().positionSecs, 0.5)
        playback.seekTo(725.0)
        command("""{"cmd":"play_stream","stream_id":"next","resolve_id":$resolveId}""")
        await("live switch") { playback.session?.url?.endsWith("?next") == true }
        assertEquals(725.0, playback.snapshot().positionSecs, 0.5)
    }

    @Test
    fun stopAfterResolveReleasesLatePlayExactlyOnce() {
        resolveReply = {
            json("""{"auto_play":{"id":"chosen","cached":true,"score":400},"candidates":[]}""")
        }
        val gate = CountDownLatch(1)
        playStreamReply = {
            check(gate.await(30, TimeUnit.SECONDS))
            json("""{"direct_url":"${server.url("/movie.mp4")}","lease_id":"late-lease"}""")
        }
        try {
            remoteWire("""{"target_device_id":"fixture-tv","type":"play_media","media_id":"movie:9001","start_secs":600}""")
            await("play in flight") { saw("POST /api/v1/streams/play") }
            remoteWire("""{"target_device_id":"fixture-tv","type":"playback_control","action":"stop"}""")
        } finally {
            gate.countDown()
        }
        await("lease released") { saw("POST /api/v1/streams/release") }
        settle()
        val releases = requests.filter { it.first == "POST /api/v1/streams/release" }
            .map { JSONObject(it.second).getString("lease_id") }
        assertEquals(listOf("late-lease"), releases)
        assertNull(playback.session)
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
        assertTrue(engine.playbackStates.none { it.playing })
    }

    @Test
    fun olderBrainBlurFallbackScopesPerViewerAcrossHouseholdAndGuestWithoutLeakingOrLosing() {
        val room = withProfiles(active = "profile:a")
        // Simulate an older profile-aware Brain whose GET/POST replies omit blur_unwatched_episodes.
        room.intercept = { call ->
            when (call.route) {
                "GET /api/v1/playback/prefs" -> {
                    val lang = if (call.viewer == "profile:a") "ja" else "fr"
                    json("""{"rev":1,"audio_lang":"$lang","subtitle_lang":"es"}""")
                }
                "POST /api/v1/playback/prefs" -> {
                    val lang = if (call.viewer == "profile:a") "ja" else "fr"
                    json("""{"rev":2,"audio_lang":"$lang","subtitle_lang":"es"}""")
                }
                else -> null
            }
        }
        val prefsStore = RuntimeEnvironment.getApplication()
            .getSharedPreferences(MainActivity.PREFS, android.content.Context.MODE_PRIVATE)

        // Enable blur on profile:a and verify it sticks despite the rev-only reply.
        command("""{"cmd":"set_playback_settings","blur_unwatched_episodes":true}""")
        await("profile:a blur post") {
            room.log.any { it.viewer == "profile:a" && it.route == "POST /api/v1/playback/prefs" }
        }
        settle()
        assertEquals(true, activity.currentPlaybackSettings.blurUnwatchedEpisodes)

        // Switch profile:a -> household: household must NOT inherit profile:a's blur toggle.
        selectProfile(from = "profile:a", to = "household")
        awaitViewer("household")
        assertEquals(false, activity.currentPlaybackSettings.blurUnwatchedEpisodes)

        // Switch household -> profile:a: profile:a must restore its own blur toggle.
        selectProfile(from = "household", to = "profile:a")
        awaitViewer("profile:a")
        assertEquals(true, activity.currentPlaybackSettings.blurUnwatchedEpisodes)

        // Guest toggle stays in-memory only and never persists to SharedPreferences.
        val keysBeforeGuest = prefsStore.all.keys.filter { it.startsWith("blur_unwatched_episodes_fallback_") }.toSet()
        selectProfile(from = "profile:a", to = "guest")
        awaitViewer("guest")
        assertEquals(false, activity.currentPlaybackSettings.blurUnwatchedEpisodes)
        command("""{"cmd":"set_playback_settings","blur_unwatched_episodes":true}""")
        settle()
        assertEquals(true, activity.currentPlaybackSettings.blurUnwatchedEpisodes)
        val keysAfterGuest = prefsStore.all.keys.filter { it.startsWith("blur_unwatched_episodes_fallback_") }.toSet()
        assertEquals(keysBeforeGuest, keysAfterGuest)

        // Enable blur on household too, then reset profile:a: only profile:a's fallback clears.
        selectProfile(from = "guest", to = "household")
        awaitViewer("household")
        assertEquals(false, activity.currentPlaybackSettings.blurUnwatchedEpisodes)
        command("""{"cmd":"set_playback_settings","blur_unwatched_episodes":true}""")
        await("household blur post") {
            room.log.any { it.viewer == "household" && it.route == "POST /api/v1/playback/prefs" }
        }
        settle()
        assertEquals(true, activity.currentPlaybackSettings.blurUnwatchedEpisodes)

        selectProfile(from = "household", to = "profile:a")
        awaitViewer("profile:a")
        assertEquals(true, activity.currentPlaybackSettings.blurUnwatchedEpisodes)
        command("""{"cmd":"reset_settings"}""")
        settle()
        assertEquals(false, activity.currentPlaybackSettings.blurUnwatchedEpisodes)

        selectProfile(from = "profile:a", to = "household")
        awaitViewer("household")
        assertEquals(true, activity.currentPlaybackSettings.blurUnwatchedEpisodes)
    }

    @Test
    fun watchedChangedDuringActivePlaybackUpdatesQueueNextAndEpisodeRowsWithoutReloadOrRestart() {
        val room = withProfiles(active = "profile:a")
        series7Reply = {
            json(
                """{"item":{"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"Show"},
                "seasons":[{"season_number":1,"episode_count":2}],"active_season":1,
                "episodes":[
                  {"season":1,"episode":1,"title":"Pilot","still_path":"/s1e1.jpg","air_date":"2020-01-01"},
                  {"season":1,"episode":2,"title":"Twist","still_path":"/s1e2.jpg","air_date":"2020-01-08"}
                ]}""",
            )
        }
        resolveReply = ::playableResolve
        command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":1}""")
        await("active playback with populated queue") {
            playback.mode == VelvetPlaybackController.Mode.MEDIA &&
                engine.playbackQueues.lastOrNull()?.optJSONObject("next_episode")?.optInt("episode") == 2
        }
        assertEquals(false, engine.playbackQueues.last().getJSONObject("next_episode").getBoolean("watched"))
        val sessionBefore = playback.session
        val homeCountBefore = room.log.count { it.route == "GET /api/v1/home" }
        val queueCountBefore = engine.playbackQueues.size

        // Mismatched viewer must be ignored.
        remoteWire("""{"type":"watched_changed","viewer_id":"household","media_id":"series:7","kind":"series","scope":"episode","season":1,"episode":2,"watched":true}""")
        settle()
        assertEquals(queueCountBefore, engine.playbackQueues.size)
        assertEquals(false, engine.playbackQueues.last().getJSONObject("next_episode").getBoolean("watched"))

        // Matching viewer marks next episode watched: updates both next_episode and loaded episode row live.
        remoteWire("""{"type":"watched_changed","viewer_id":"profile:a","media_id":"series:7","kind":"series","scope":"episode","season":1,"episode":2,"watched":true}""")
        await("next episode marked watched in queue") {
            engine.playbackQueues.lastOrNull()?.optJSONObject("next_episode")?.optBoolean("watched") == true
        }
        val marked = engine.playbackQueues.last()
        assertEquals(true, marked.getJSONArray("episodes").getJSONObject(1).getJSONObject("progress").getBoolean("watched"))
        assertEquals(homeCountBefore, room.log.count { it.route == "GET /api/v1/home" })
        assertTrue(sessionBefore === playback.session)

        // Matching viewer unmarks next episode: flips next_episode.watched back to false and clears episode progress.
        remoteWire("""{"type":"watched_changed","viewer_id":"profile:a","media_id":"series:7","kind":"series","scope":"episode","season":1,"episode":2,"watched":false}""")
        await("next episode unmarked in queue") {
            engine.playbackQueues.lastOrNull()?.optJSONObject("next_episode")?.optBoolean("watched") == false
        }
        val unmarked = engine.playbackQueues.last()
        assertTrue(unmarked.getJSONArray("episodes").getJSONObject(1).isNull("progress"))
        assertEquals(homeCountBefore, room.log.count { it.route == "GET /api/v1/home" })
        assertTrue(sessionBefore === playback.session)
    }

    @Test
    fun sameViewerPolicyRevEditRetriesInFlightFeedWorkSeasonAndWallWhileViewerSwitchRetiresOldJobs() {
        val room = withProfiles("profile:a")
        val policyRev = AtomicInteger(1)
        val profileReads = AtomicInteger(0)
        val feedHits = AtomicInteger(0)
        val workSeasonHits = AtomicInteger(0)
        val wallLocalHits = AtomicInteger(0)
        val wallFullHits = AtomicInteger(0)
        val switchSeriesHits = AtomicInteger(0)
        val feedGate = CountDownLatch(1)
        val workSeasonGate = CountDownLatch(1)
        val wallGate = CountDownLatch(1)
        val switchGate = CountDownLatch(1)

        room.intercept = { call ->
            when {
                call.route == "GET /api/v1/profiles" -> {
                    profileReads.incrementAndGet()
                    val rows = room.roster.joinToString(",") { (id, name) ->
                        val rev = if (id == "profile:a") policyRev.get() else 0
                        """{"id":"$id","name":"$name","avatar":"moon","policy_rev":$rev}"""
                    }
                    json("""{"profiles":[$rows],"active_id":"${room.active}","default_id":"household"}""")
                }
                call.route == "GET /api/v1/feed/movies_trending" -> {
                    val hit = feedHits.incrementAndGet()
                    if (hit == 1) {
                        check(feedGate.await(15, TimeUnit.SECONDS))
                        json("""{"items":[{"id":"movie:stale","kind":"movie","title":"Stale Movie"}],"has_more":false}""")
                    } else {
                        json("""{"items":[{"id":"movie:fresh","kind":"movie","title":"Fresh Movie"}],"has_more":false}""")
                    }
                }
                call.route == "GET /api/v1/works/72/units" -> {
                    val hit = workSeasonHits.incrementAndGet()
                    if (hit == 1) {
                        check(workSeasonGate.await(15, TimeUnit.SECONDS))
                        json("""{"units":[{"unit":1,"title":"Stale Part"}]}""")
                    } else {
                        MockResponse().setResponseCode(403)
                            .setHeader("Content-Type", "application/json")
                            .setBody("""{"code":"CONTENT_BLOCKED","error":"Not on this profile."}""")
                    }
                }
                call.route == "GET /api/v1/connections/person/tmdb:person:947" -> null
                call.route == "GET /api/v1/series/7" -> {
                    val hit = switchSeriesHits.incrementAndGet()
                    if (hit == 1) {
                        check(switchGate.await(15, TimeUnit.SECONDS))
                    }
                    json(SERIES)
                }
                else -> null
            }
        }
        // Intercept connection wall via the main dispatcher by capturing local vs full query params.
        // First prime policy_rev=1 on the client and populate work:71 spine for load_work_season.
        val initProfiles = profileReads.get()
        remoteWire("""{"type":"profiles_changed"}""")
        await("initial policy_rev=1 sync") { profileReads.get() > initProfiles }
        settle()

        command("""{"cmd":"load_work","media_id":"work:71","work_id":71}""")
        await("work spine loaded") { engine.series.isNotEmpty() }
        engine.series.clear()
        engine.feeds.clear()
        engine.walls.clear()

        try {
            // 1. In-flight cachedFetch feed retries on same-viewer policy_rev edit and delivers fresh data.
            command("""{"cmd":"load_feed","feed":"movies_trending","page":1,"append":false}""")
            await("feed request in flight") { feedHits.get() == 1 }
            val readsBeforeFeedBump = profileReads.get()
            policyRev.set(2)
            remoteWire("""{"type":"profiles_changed"}""")
            await("policy_rev=2 synced") { profileReads.get() > readsBeforeFeedBump }
            settle()
            feedGate.countDown()
            await("fresh feed delivered to engine") {
                engine.feeds.any { it.first.contains("movie:fresh") }
            }
            assertTrue(engine.feeds.none { it.first.contains("movie:stale") })
            assertEquals(2, feedHits.get())

            // 2. Non-cached load_work_season retries on same-viewer policy_rev edit and settles 403 immediately.
            command("""{"cmd":"load_work_season","media_id":"work:71","season":2}""")
            await("work season in flight") { workSeasonHits.get() == 1 }
            val readsBeforeWorkBump = profileReads.get()
            policyRev.set(3)
            remoteWire("""{"type":"profiles_changed"}""")
            await("policy_rev=3 synced") { profileReads.get() > readsBeforeWorkBump }
            settle()
            workSeasonGate.countDown()
            await("work season failure delivered immediately") {
                engine.series.contains(EnginePayloads.REQUEST_FAILED)
            }
            assertTrue(engine.series.none { it.contains("Stale Part") })
            assertEquals(2, workSeasonHits.get())

            // 3. Non-cached open_connection retries on same-viewer policy_rev edit and delivers fresh wall.
            room.intercept = { call ->
                when (call.route) {
                    "GET /api/v1/profiles" -> {
                        profileReads.incrementAndGet()
                        val rows = room.roster.joinToString(",") { (id, name) ->
                            val rev = if (id == "profile:a") policyRev.get() else 0
                            """{"id":"$id","name":"$name","avatar":"moon","policy_rev":$rev}"""
                        }
                        json("""{"profiles":[$rows],"active_id":"${room.active}","default_id":"household"}""")
                    }
                    "GET /api/v1/connections/person/tmdb:person:947" -> {
                        val hit = wallLocalHits.incrementAndGet()
                        if (hit == 1) {
                            check(wallGate.await(15, TimeUnit.SECONDS))
                            json("""{"role":"scored_by","kind":"person","id":"tmdb:person:947","name":"Hans Zimmer","enriched":false,"total":1,"watched":0,"items":[{"id":"movie:old","kind":"movie","title":"Stale Wall Film"}]}""")
                        } else {
                            wallFullHits.incrementAndGet()
                            json("""{"role":"scored_by","kind":"person","id":"tmdb:person:947","name":"Hans Zimmer","enriched":true,"total":1,"watched":0,"items":[{"id":"movie:new","kind":"movie","title":"Fresh Wall Film"}]}""")
                        }
                    }
                    "GET /api/v1/series/7" -> {
                        val hit = switchSeriesHits.incrementAndGet()
                        if (hit == 1) check(switchGate.await(15, TimeUnit.SECONDS))
                        json(SERIES)
                    }
                    else -> null
                }
            }
            command("""{"cmd":"open_connection","kind":"person","id":"tmdb:person:947","role":"scored_by","name":"Hans Zimmer"}""")
            await("wall local in flight") { wallLocalHits.get() == 1 }
            val readsBeforeWallBump = profileReads.get()
            policyRev.set(4)
            remoteWire("""{"type":"profiles_changed"}""")
            await("policy_rev=4 synced") { profileReads.get() > readsBeforeWallBump }
            settle()
            wallGate.countDown()
            await("fresh wall delivered to engine") {
                engine.walls.any { it.toString().contains("Fresh Wall Film") }
            }
            assertTrue(engine.walls.none { it.toString().contains("Stale Wall Film") })

            // 4. Switching viewers still retires an in-flight series job without retry or delivery.
            engine.series.clear()
            command("""{"cmd":"load_series","tmdb_id":7,"media_id":"series:7"}""")
            await("series in flight before switch") { switchSeriesHits.get() == 1 }
            selectProfile("profile:a", "profile:b")
            awaitViewer("profile:b")
            engine.series.clear()
            switchGate.countDown()
            settle()
            assertEquals(1, switchSeriesHits.get())
            assertTrue(engine.series.isEmpty())
        } finally {
            feedGate.countDown()
            workSeasonGate.countDown()
            wallGate.countDown()
            switchGate.countDown()
        }
    }

    @Test
    fun sameViewerPolicyRevEditRetiresInFlightPostPlaybackSeriesRefresh() {
        val room = withProfiles("profile:a")
        val policyRev = AtomicInteger(1)
        val profileReads = AtomicInteger(0)
        val seriesHits = AtomicInteger(0)
        val refreshGate = CountDownLatch(1)

        room.intercept = { call ->
            when (call.route) {
                "GET /api/v1/profiles" -> {
                    profileReads.incrementAndGet()
                    val rows = room.roster.joinToString(",") { (id, name) ->
                        val rev = if (id == "profile:a") policyRev.get() else 0
                        """{"id":"$id","name":"$name","avatar":"moon","policy_rev":$rev}"""
                    }
                    json("""{"profiles":[$rows],"active_id":"${room.active}","default_id":"household"}""")
                }
                "GET /api/v1/series/7" -> {
                    val hit = seriesHits.incrementAndGet()
                    if (hit == 1) {
                        json(SERIES)
                    } else {
                        check(refreshGate.await(15, TimeUnit.SECONDS))
                        json("""{"item":{"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"Stale Refresh Show"},"seasons":[],"active_season":1,"episodes":[{"season":1,"episode":1,"title":"Stale Ep"}],"next_up":null}""")
                    }
                }
                else -> null
            }
        }

        val initProfiles = profileReads.get()
        remoteWire("""{"type":"profiles_changed"}""")
        await("initial policy_rev=1 sync") { profileReads.get() > initProfiles }
        settle()

        command("""{"cmd":"load_series","tmdb_id":7,"media_id":"series:7"}""")
        await("initial series loaded") { engine.series.size == 1 }
        engine.series.clear()

        try {
            resolveReply = ::playableResolve
            command("""{"cmd":"play_media","media_id":"series:7","season":1,"episode":1}""")
            await("episode playing") { playback.mode == VelvetPlaybackController.Mode.MEDIA && playback.session != null }
            activity.onMediaClosing(playback.session!!, 600.0, 1200.0, ended = false)
            await("post-playback refresh in flight") { seriesHits.get() == 2 }

            val readsBeforeBump = profileReads.get()
            policyRev.set(2)
            remoteWire("""{"type":"profiles_changed"}""")
            await("policy_rev=2 synced") { profileReads.get() > readsBeforeBump }
            settle()

            refreshGate.countDown()
            settle()
            assertTrue(
                "stale post-playback refresh reply must be retired on same-viewer policy_rev change",
                engine.series.none { it.contains("Stale Refresh Show") },
            )
            assertEquals(2, seriesHits.get())
        } finally {
            refreshGate.countDown()
        }
    }

    private companion object {
        const val HOME = """{"brain_name":"b","rails":[{"id":"popular","section":"movies","title":"Popular","items":[]}]}"""
        const val FOLDER = """{"id":"collection:local:trips","title":"Trips","count":2,"items":[
            {"media_id":"local:a","title":"Alps","filename":"Alps.mp4","duration_secs":1190,"added_at":"2026-05-01T10:00:00Z",
             "progress":{"position_secs":315.0,"duration_secs":1190.0,"percent":26.5,"watched":false}},
            {"media_id":"local:b","title":"Beach","filename":"Beach.mp4","duration_secs":600,"added_at":"2026-07-01T10:00:00Z"}]}"""
        const val SERIES = """{"item":{"id":"series:7","ids":{"tmdb":7},"kind":"series","title":"The Show"},
          "seasons":[],"active_season":1,"episodes":[{"season":1,"episode":1,"title":"Pilot"}],"next_up":null}"""
        const val SEASON_TWO = """{"media_id":"series:7","tmdb_id":7,"season":2,"name":"Season 2",
          "episodes":[{"season":2,"episode":1,"title":"Second Season Opener"}]}"""
        const val SERIES_ONE = """{"item":{"id":"series:1","ids":{"tmdb":1},"kind":"series","title":"Playing Show"},
          "seasons":[{"season_number":3,"name":"Season 3","episode_count":8}],"active_season":3,"episodes":[],"next_up":null}"""
        const val SERIES_ONE_SEASON_THREE = """{"media_id":"series:1","tmdb_id":1,"season":3,"name":"Season 3",
          "episodes":[{"season":3,"episode":5,"title":"Five","air_date":"2020-01-01"},
            {"season":3,"episode":6,"title":"Six","air_date":"2020-01-08"}]}"""
    }
}
