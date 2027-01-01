package tv.getvelvet

import android.content.Intent
import android.os.Looper
import android.view.View
import android.view.ViewGroup
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.widget.FrameLayout
import androidx.media3.ui.AspectRatioFrameLayout
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/** The v2 engine commands, driven through the real activity against a fake brain. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], qualifiers = "w960dp-h540dp-land-xhdpi")
class ShellV2Test {
    private val server = MockWebServer()
    private val identity = TestBrainIdentity()
    private val requests = CopyOnWriteArrayList<Pair<String, String>>()
    @Volatile private var discoveryBody = """{"categories":[]}"""
    @Volatile private var animeBody = "{}"
    /** Holds back the answer to the next catalog read. Null again once that read has its body. */
    @Volatile private var discoveryHold: CountDownLatch? = null

    @Before
    fun startBrain() {
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                if (path.substringBefore('?').endsWith("/api/v1/profiles")) return MockResponse().setResponseCode(404)
                if (path.endsWith("/ws/remote")) return websocketResponse()
                if (path.endsWith("/api/v1/identity/challenge")) {
                    return identity.challenge(request.body.readUtf8(), requireAuth = false)
                }
                requests += "${request.method} $path" to request.body.readUtf8()
                if (path == "/api/v1/works/by-media/anime:tt0944947?inline_specials=1&split_specials=1") return MockResponse().setResponseCode(404)
                val body = when (path) {
                    "/api/v1/works/by-media/anime:105248?inline_specials=1&split_specials=1&owned_only=1",
                    "/api/v1/works/by-media/anime:tt0944947?inline_specials=1&split_specials=1&owned_only=1",
                    "/api/v1/works/42?inline_specials=1&split_specials=1&owned_only=1" ->
                        """{"work_id":42,"total_units":1,"units":[],"item":{"id":"al:42","kind":"anime","title":"Show"}}"""
                    "/api/v1/works/42/units?inline_specials=1&split_specials=1&owned_only=1&from=1&limit=100" ->
                        """{"units":[{"unit":1}],"total":1}"""
                    "/api/v1/discovery" -> discoveryBody.also {
                        discoveryHold?.also { discoveryHold = null }?.await(5, TimeUnit.SECONDS)
                    }
                    "/api/v1/anime/discovery" -> animeBody
                    "/api/v1/series/105248?inline_specials=1" -> SERIES
                    "/api/v1/series/tt0944947?inline_specials=1" -> IMDB_SERIES
                    "/api/v1/series/tt0000001?inline_specials=1" -> UNMATCHED_SERIES
                    "/api/v1/feed/genre:movie:53?page=2" -> FEED
                    "/api/v1/streams/resolve" -> """{"candidates":[]}"""
                    else -> "{}"
                }
                val response = MockResponse().setHeader("Content-Type", "application/json")
                val feed = Regex("/api/v1/feed/(slow|fast)\\?page=\\d").matchEntire(path)?.groupValues?.get(1)
                if (feed != null) {
                    val id = "movie:${path.substringAfter("/feed/").filter { it.isLetterOrDigit() }}"
                    if (feed == "slow") response.setHeadersDelay(80, TimeUnit.MILLISECONDS)
                    return response.setBody("""{"items":[{"id":"$id","kind":"movie","title":"$id"}]}""")
                }
                return response.setBody(body)
            }
        }
        server.start()
    }

    @After
    fun stopBrain() {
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

    private fun saw(request: String) = requests.any { it.first == request }

    private fun boot() = Robolectric.buildActivity(
        MainActivity::class.java,
        Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
            .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
    ).setup().also { await("discovery") { saw("GET /api/v1/discovery") } }

    /** Lets the fake brain's answer reach the main thread. */
    private fun settle() {
        repeat(12) {
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(10)
        }
    }

    @Test
    fun aVerifiedReconnectRevalidatesDiscoveryAndAppliesOnlyAChangedCatalog() {
        val activity = boot().get()
        settle()
        fun count(request: String) = requests.count { it.first == request }
        val discovery = count("GET /api/v1/discovery")
        val anime = count("GET /api/v1/anime/discovery")
        assertTrue("first load merges the anime catalog", anime >= 1)

        // Same catalog on reconnect: re-checked, but nothing is re-applied or re-merged.
        activity.onBrainVerified()
        await("revalidation") { count("GET /api/v1/discovery") == discovery + 1 }
        settle()
        assertEquals(anime, count("GET /api/v1/anime/discovery"))

        // TMDb was configured meanwhile: the catalog now carries Studios, so it is applied.
        discoveryBody = """{"categories":[{"id":"studio:movie:41077","label":"A24","group":"studio","section":"movies"}]}"""
        activity.onBrainVerified()
        await("changed catalog applied") {
            count("GET /api/v1/discovery") == discovery + 2 && count("GET /api/v1/anime/discovery") == anime + 1
        }
    }

    private class Recorder : EngineLink {
        val discovery = mutableListOf<String>()
        val series = mutableListOf<String>()
        override fun sendDpad(action: DpadAction) = Unit
        override fun setHomeJson(json: String) = Unit
        override fun setStreamsJson(json: String) = Unit
        override fun setFeedJson(json: String, append: Boolean, gen: Int) = Unit
        override fun setDiscoveryJson(json: String) {
            discovery += json
        }
        override fun setDiscoveryAfterWatching(json: String) = setDiscoveryJson(EnginePayloads.afterWatching(json))
        override fun setSeriesJson(json: String) {
            series += json
        }
        override fun setPairingJson(json: String) = Unit
        override fun setPlaybackState(state: VelvetEngineView.PlaybackState) = Unit
        override fun notifyTrailerStopped() = Unit
        override fun uploadTexture(key: String, art: DecodedArt, priority: Boolean) = emptyList<String>()
    }

    private fun discoveryReads() = requests.count { it.first == "GET /api/v1/discovery" }

    /** Runs the clock past one retry, without letting the next one come due. */
    private fun passRetry() {
        shadowOf(Looper.getMainLooper()).idleFor(2_600, TimeUnit.MILLISECONDS)
        settle()
    }

    @Test
    fun coldAddonShelvesArriveWithoutAReconnect() {
        discoveryBody = """{"categories":[{"id":"trending_movies"}],"addon_catalogs_warming":true}"""
        animeBody = """{"categories":[{"id":"lens:season","section":"anime"}]}"""
        val controller = boot()
        val engine = Recorder().also { controller.get().engine = it }
        await("the first merge") { engine.discovery.any { "lens:season" in it } }
        engine.discovery.clear()
        val before = discoveryReads()

        // Still warming: read again, but nothing on screen changes.
        passRetry()
        assertEquals(before + 1, discoveryReads())
        assertEquals(emptyList<String>(), engine.discovery)

        // The shelf arrives merged with the Anime tabs, in a single update.
        discoveryBody = """{"categories":[{"id":"trending_movies"},{"id":"addoncat:lists:movie:top"}]}"""
        passRetry()
        await("the shelf") { engine.discovery.isNotEmpty() }
        assertEquals(1, engine.discovery.size)
        assertTrue(engine.discovery[0], "addoncat:lists:movie:top" in engine.discovery[0])
        assertTrue(engine.discovery[0], "lens:season" in engine.discovery[0])

        // Warm now, so that was the last read.
        val after = discoveryReads()
        repeat(4) { passRetry() }
        assertEquals(after, discoveryReads())
        controller.pause().stop().destroy()
    }

    @Test
    fun watchingSomethingBringsOnlyTheSmartPlaylistsThatChanged() {
        fun body(categories: String, vararg shelves: String) =
            """{"categories":[$categories],"library":{"enabled":true,"has_collections":true,"shelves":[""" +
                shelves.joinToString(",") { """{"id":"$it","label":"$it","feed":"library:shelf:$it"}""" } + "]}}"
        fun shelves(json: String) =
            JSONObject(json).getJSONObject("library").getJSONArray("shelves").let { list -> List(list.length()) { list.getJSONObject(it).getString("id") } }
        val movies = """{"id":"trending_movies"}"""
        discoveryBody = body(movies, "new", "noir")
        animeBody = """{"categories":[{"id":"lens:season","section":"anime"}]}"""
        val controller = boot()
        val activity = controller.get()
        val engine = Recorder().also { activity.engine = it }
        await("the first merge") { engine.discovery.any { "lens:season" in it } }
        engine.discovery.clear()
        fun animeReads() = requests.count { it.first == "GET /api/v1/anime/discovery" }
        val anime = animeReads()
        fun watched() {
            val before = discoveryReads()
            activity.onEngineCommand("""{"cmd":"load_discovery","after_watching":true}""")
            await("the playlists") { discoveryReads() == before + 1 }
            settle()
        }

        watched()
        assertEquals("nothing came or went", emptyList<String>(), engine.discovery)

        discoveryBody = body(movies, "noir")
        watched()
        val now = engine.discovery.single()
        assertEquals(listOf("noir"), shelves(now))
        assertTrue(now, JSONObject(now).getBoolean("after_watching"))
        assertTrue("the Anime tabs stay", "lens:season" in now)
        assertEquals(anime, animeReads())

        // An addon list arrived as well: that is a new catalog, and replaces the old one in one step.
        discoveryBody = body("$movies,{\"id\":\"addoncat:lists:movie:top\"}", "noir")
        watched()
        await("the merged catalog") { engine.discovery.size == 2 }
        assertTrue("addoncat:lists:movie:top" in engine.discovery[1] && "lens:season" in engine.discovery[1])
        assertFalse(JSONObject(engine.discovery[1]).has("after_watching"))
        controller.pause().stop().destroy()
    }

    @Test
    fun whatWasWatchedNeverTakesAWholeCatalogsPlaceWithLess() {
        fun body(vararg shelves: String) = """{"categories":[{"id":"trending_movies"}],"library":{"enabled":true,"shelves":[""" +
            shelves.joinToString(",") { """{"id":"$it","label":"$it","feed":"library:shelf:$it"}""" } + "]}}"
        discoveryBody = body("new", "noir")
        animeBody = """{"categories":[{"id":"lens:season","section":"anime"}]}"""
        val controller = boot()
        val activity = controller.get()
        val engine = Recorder().also { activity.engine = it }
        await("the first merge") { engine.discovery.any { "lens:season" in it } }
        settle()
        engine.discovery.clear()
        fun watched() = activity.onEngineCommand("""{"cmd":"load_discovery","after_watching":true}""")

        // A reconnect asks for all of it, and the film that just ended for the playlists, twice.
        val hold = CountDownLatch(1)
        discoveryHold = hold
        val before = discoveryReads()
        activity.onBrainVerified()
        await("the whole catalog is asked for") { discoveryReads() == before + 1 && discoveryHold == null }
        discoveryBody = body("noir")
        watched()
        watched()
        await("the newest catalog") { engine.discovery.isNotEmpty() }
        hold.countDown()
        settle()
        val now = engine.discovery.single()
        assertFalse(now, JSONObject(now).has("after_watching"))
        assertTrue("with the Anime tabs, in one step", "lens:season" in now)
        assertFalse("the older answer never comes back", "library:shelf:new" in now)

        // It has settled, so the next one is about the playlists alone again.
        discoveryBody = body("new")
        watched()
        await("the playlists") { engine.discovery.size == 2 }
        assertTrue(JSONObject(engine.discovery[1]).getBoolean("after_watching"))

        // Nor does one that was interrupted count as still on its way.
        val cut = CountDownLatch(1)
        discoveryHold = cut
        val reads = discoveryReads()
        activity.onBrainVerified()
        await("another whole catalog is asked for") { discoveryReads() == reads + 1 && discoveryHold == null }
        MainActivity::class.java.getDeclaredMethod("interruptPendingDiscovery").apply { isAccessible = true }.invoke(activity)
        discoveryBody = body("noir")
        watched()
        await("the playlists after that") { engine.discovery.size == 3 }
        cut.countDown()
        assertTrue(JSONObject(engine.discovery[2]).getBoolean("after_watching"))
        controller.pause().stop().destroy()
    }

    @Test
    fun warmingRetriesAreBoundedAndEndWithTheSession() {
        discoveryBody = """{"categories":[],"addon_catalogs_warming":true}"""
        val controller = boot()
        settle()
        val before = discoveryReads()
        repeat(6) { passRetry() }
        assertEquals("three retries for one load", before + 3, discoveryReads())

        // A viewer switch asks for the new viewer's shelves; the old retry is gone.
        controller.get().onBrainVerified()
        settle()
        controller.get().onViewerLeaving()
        settle()
        val switched = discoveryReads()
        repeat(2) { passRetry() }
        assertEquals("nothing retries for the previous viewer", switched, discoveryReads())

        controller.get().onBrainVerified()
        settle()
        controller.pause().stop()
        val stopped = discoveryReads()
        repeat(2) { passRetry() }
        assertEquals(stopped, discoveryReads())
        controller.destroy()
    }

    @Test
    fun anImdbOnlyShowOpensAndGoesOnUnderItsTmdbId() {
        val controller = boot()
        val activity = controller.get()
        val engine = Recorder().also { activity.engine = it }
        activity.onEngineCommand("""{"cmd":"load_series","imdb_id":"tt0944947","media_id":"series:tt0944947"}""")
        await("the show") { engine.series.isNotEmpty() }
        assertEquals("series:1399", JSONObject(engine.series[0]).getJSONObject("item").getString("id"))
        activity.onEngineCommand("""{"cmd":"load_season","tmdb_id":1399,"season":2}""")
        await("season two") { saw("GET /api/v1/series/1399/season/2?inline_specials=1") }

        // An episode played from it refreshes the show on screen.
        val context = PlayContext("series:1399", "series", "Thrones", 1, 1, null)
        activity.onMediaClosing(
            VelvetPlaybackController.Session("https://cdn.example/a.mkv", "Thrones", "", context),
            600.0, 1200.0, ended = false,
        )
        await("refresh") { saw("GET /api/v1/series/1399?inline_specials=1") }

        // Without TMDb the show keeps its IMDb id throughout.
        activity.onEngineCommand("""{"cmd":"load_series","imdb_id":"tt0000001","media_id":"series:tt0000001"}""")
        activity.onEngineCommand("""{"cmd":"load_season","imdb_id":"tt0000001","season":2}""")
        await("both") { saw("GET /api/v1/series/tt0000001?inline_specials=1") && saw("GET /api/v1/series/tt0000001/season/2?inline_specials=1") }

        // An anime card tries the franchise spine first.
        requests.clear()
        activity.onEngineCommand("""{"cmd":"load_work","media_id":"anime:tt0944947","imdb_id":"tt0944947"}""")
        await("the fallback") { saw("GET /api/v1/works/by-media/anime:tt0944947?inline_specials=1&split_specials=1") && engine.series.size >= 4 }
        controller.pause().stop().destroy()
    }

    @Test
    fun perTvEpisodeFilterReachesSeriesSeasonAndPagedWork() {
        discoveryBody = """{"categories":[],"library":{"enabled":true,"library_only":false}}"""
        val controller = boot()
        await("hybrid discovery") { saw("GET /api/v1/anime/discovery") }
        val activity = controller.get()
        activity.onEngineCommand("""{"cmd":"set_playback_settings","owned_only":true,"audio_delay_ms":-125,"frame_rate_delay_secs":8}""")
        activity.onEngineCommand("""{"cmd":"load_series","tmdb_id":105248,"media_id":"series:105248"}""")
        activity.onEngineCommand("""{"cmd":"load_season","tmdb_id":105248,"season":2}""")
        activity.onEngineCommand("""{"cmd":"load_work","media_id":"al:42","work_id":42}""")
        val prefs = activity.getSharedPreferences(MainActivity.PREFS, 0)
        assertEquals(-125, prefs.getInt("audio_delay_ms", 0))
        assertEquals(8, prefs.getInt("frame_rate_delay_secs", 0))
        assertTrue(prefs.getBoolean("owned_only", false))
        await("filtered episodes") {
            saw("GET /api/v1/series/105248?inline_specials=1&owned_only=1") &&
                saw("GET /api/v1/series/105248/season/2?inline_specials=1&owned_only=1") &&
                saw("GET /api/v1/works/42?inline_specials=1&split_specials=1&owned_only=1") &&
                saw("GET /api/v1/works/42/units?inline_specials=1&split_specials=1&owned_only=1&from=1&limit=100")
        }
        controller.pause().stop().destroy()
    }

    @Test
    fun ownedOnlyReplaysPendingAnimeLookupsBeforeTheSpineResolves() {
        discoveryBody = """{"categories":[],"library":{"enabled":true,"library_only":false}}"""
        val controller = boot()
        await("hybrid discovery") { saw("GET /api/v1/anime/discovery") }
        val activity = controller.get()
        val engine = Recorder().also { activity.engine = it }
        val commands = listOf(
            "105248" to """{"cmd":"load_work","media_id":"anime:105248","tmdb_id":105248}""",
            "tt0944947" to """{"cmd":"load_work","media_id":"anime:tt0944947","imdb_id":"tt0944947"}""",
        )
        for ((id, command) in commands) {
            activity.onEngineCommand("""{"cmd":"set_playback_settings","owned_only":false}""")
            engine.series.clear()
            activity.onEngineCommand(command)
            // Change the filter before the main looper can deliver the first answer.
            activity.onEngineCommand("""{"cmd":"set_playback_settings","owned_only":true}""")
            val lookup = "GET /api/v1/works/by-media/anime:$id?inline_specials=1&split_specials=1"
            await("filtered anime lookup") {
                saw(lookup) && saw("$lookup&owned_only=1") && engine.series.isNotEmpty()
            }
            assertEquals("al:42", JSONObject(engine.series.single()).getJSONObject("item").getString("id"))
        }
        controller.pause().stop().destroy()
    }

    @Test
    fun ownedOnlyReloadsTheOpenSeriesAndFollowsDiscoveryWithoutForgettingThePreference() {
        val controller = boot()
        val activity = controller.get()
        val engine = Recorder().also { activity.engine = it }
        val all = "GET /api/v1/series/105248?inline_specials=1"
        val filtered = "$all&owned_only=1"
        activity.onEngineCommand("""{"cmd":"set_playback_settings","owned_only":true}""")
        activity.onEngineCommand("""{"cmd":"load_series","tmdb_id":105248,"media_id":"series:105248"}""")
        await("no library") { saw(all) && engine.series.isNotEmpty() }
        fun discovery(only: Boolean) {
            requests.clear()
            discoveryBody = """{"categories":[],"library":{"enabled":true,"library_only":$only}}"""
            activity.onBrainVerified()
            await("filter refreshed") { saw(if (only) all else filtered) }
        }
        discovery(false)
        discovery(true)
        discovery(false)
        requests.clear()
        activity.onEngineCommand("""{"cmd":"set_playback_settings","owned_only":false}""")
        await("open series refreshed") { saw(all) }
        controller.pause().stop().destroy()
    }

    @Test
    fun feedAndSeriesCommandsHitTheBrainAndIndexWhatComesBack() {
        val controller = boot()
        val activity = controller.get()

        activity.onEngineCommand("""{"cmd":"load_feed","feed":"genre:movie:53","page":2,"append":true}""")
        activity.onEngineCommand("""{"cmd":"load_series","tmdb_id":105248,"media_id":"series:105248"}""")
        activity.onEngineCommand("""{"cmd":"load_season","tmdb_id":105248,"season":2}""")
        await("feed, series and season") {
            saw("GET /api/v1/feed/genre:movie:53?page=2") && saw("GET /api/v1/series/105248?inline_specials=1") &&
                saw("GET /api/v1/series/105248/season/2?inline_specials=1")
        }
        settle()
        // A home refresh rebuilds the index; browsed titles must survive it.
        activity.onHome("{}", JSONObject(), false)

        // Both titles resolve from the index: right names, and no /media lookup.
        for ((id, title) in listOf("movie:7" to "From The Feed", "series:105248" to "The Show")) {
            requests.clear()
            activity.onEngineCommand("""{"cmd":"play_media","media_id":"$id"}""")
            await("resolve $id") { saw("POST /api/v1/streams/resolve") }
            val resolve = JSONObject(requests.first { it.first == "POST /api/v1/streams/resolve" }.second)
            assertEquals(title, resolve.getString("title"))
            assertEquals(false, requests.any { it.first.startsWith("GET /api/v1/media") })
            settle()
        }
        controller.pause().stop().destroy()
    }

    @Test
    fun aTabSwitchDropsStalePagesButAScrollNeverDropsAFirstPage() {
        val controller = boot()
        val activity = controller.get()
        fun load(feed: String, page: Int, append: Boolean) =
            activity.onEngineCommand("""{"cmd":"load_feed","feed":"$feed","page":$page,"append":$append}""")

        /** Indexed titles resolve straight away; dropped ones need a /media lookup first. */
        fun wasDelivered(id: String): Boolean {
            requests.clear()
            activity.onEngineCommand("""{"cmd":"play_media","media_id":"$id"}""")
            await("resolve $id") { saw("POST /api/v1/streams/resolve") }
            return !saw("GET /api/v1/media/$id")
        }

        // The viewer leaves the slow tab, first page and next page both still loading.
        load("slow", 1, false)
        load("slow", 2, true)
        load("fast", 1, false)
        repeat(2) { settle() }
        assertEquals(false, wasDelivered("movie:slowpage1"))
        assertEquals(false, wasDelivered("movie:slowpage2"))
        assertEquals(true, wasDelivered("movie:fastpage1"))

        load("slow", 3, false)
        load("fast", 4, true)
        repeat(2) { settle() }
        assertEquals(true, wasDelivered("movie:slowpage3"))
        assertEquals(true, wasDelivered("movie:fastpage4"))
        controller.pause().stop().destroy()
    }

    @Test
    fun revisitsAreAnsweredFromMemoryUntilProgressOrTheBrainChanges() {
        val controller = boot()
        val activity = controller.get()
        val feeds = mutableListOf<String>()
        val series = mutableListOf<String>()
        activity.engine = object : EngineLink {
            override fun sendDpad(action: DpadAction) = Unit
            override fun setHomeJson(json: String) = Unit
            override fun setStreamsJson(json: String) = Unit
            override fun setFeedJson(json: String, append: Boolean, gen: Int) {
                feeds += json
            }
            override fun setDiscoveryJson(json: String) = Unit
            override fun setSeriesJson(json: String) {
                series += json
            }
            override fun setPairingJson(json: String) = Unit
            override fun setPlaybackState(state: VelvetEngineView.PlaybackState) = Unit
            override fun notifyTrailerStopped() = Unit
            override fun uploadTexture(key: String, art: DecodedArt, priority: Boolean) = emptyList<String>()
        }
        fun fetches(path: String) = requests.count { it.first == "GET $path" }
        fun feed(id: String, page: Int = 1) =
            activity.onEngineCommand("""{"cmd":"load_feed","feed":"$id","page":$page,"append":${page > 1}}""")
        fun show() = activity.onEngineCommand("""{"cmd":"load_series","tmdb_id":105248}""")

        feed("fast")
        await("first feed") { feeds.size == 1 }
        show()
        await("first series") { series.size == 1 }

        // Both again: answered at once, without the brain.
        feed("fast")
        show()
        assertEquals(2, feeds.size)
        assertEquals(feeds[0], feeds[1])
        assertEquals(2, series.size)
        assertEquals(series[0], series[1])
        settle()
        assertEquals(1, fetches("/api/v1/feed/fast?page=1"))
        assertEquals(1, fetches("/api/v1/series/105248?inline_specials=1"))

        // Later pages always go to the brain.
        repeat(2) {
            feed("fast", page = 2)
            await("page two") { fetches("/api/v1/feed/fast?page=2") == it + 1 && feeds.size == it + 3 }
        }

        // Progress on the show forgets the show, and nothing else.
        val context = PlayContext("series:105248", "series", "The Show", 1, 1, null)
        activity.onMediaClosing(
            VelvetPlaybackController.Session("https://cdn.example/a.mkv", "The Show", "", context),
            600.0, 1200.0, ended = false,
        )
        await("progress posted and shown series refreshed") {
            saw("POST /api/v1/progress") && fetches("/api/v1/series/105248?inline_specials=1") >= 2
        }
        settle()
        val seriesFetchesBeforeRevisit = fetches("/api/v1/series/105248?inline_specials=1")
        show()
        await("series revisit after progress") {
            fetches("/api/v1/series/105248?inline_specials=1") == seriesFetchesBeforeRevisit + 1
        }
        settle()
        feed("fast")
        settle()
        assertEquals(1, fetches("/api/v1/feed/fast?page=1"))

        // A changed Brain address starts with an empty feed cache.
        controller.newIntent(Intent().putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/other").toString()))
        await("discovery at the new address") { saw("GET /other/api/v1/discovery") }
        feed("fast")
        await("feed from the new brain") { saw("GET /other/api/v1/feed/fast?page=1") }
        controller.pause().stop().destroy()
    }

    @Test
    fun aBoxedTrailerGoesBackToFullscreenForStopAndForPlay() {
        val controller = boot()
        val activity = controller.get()
        shadowOf(Looper.getMainLooper()).idle()
        val video = find(activity.window.decorView) ?: error("no video frame")
        val parent = video.parent as View
        parent.layout(0, 0, 1280, 720)

        fun trailer() = activity.onEngineCommand(
            """{"cmd":"play_trailer","url":"${server.url("/t.mp4")}","muted":true,"rect":[750,150,1080,608]}""",
        )

        fun assertBoxed() {
            val params = video.layoutParams as FrameLayout.LayoutParams
            assertEquals(listOf(500, 100, 720, 405), listOf(params.leftMargin, params.topMargin, params.width, params.height))
        }

        fun assertFullscreen() {
            val params = video.layoutParams as FrameLayout.LayoutParams
            assertEquals(
                listOf(0, 0, MATCH_PARENT, MATCH_PARENT),
                listOf(params.leftMargin, params.topMargin, params.width, params.height),
            )
            assertEquals(0f, video.translationX, 0f)
            assertEquals(0f, video.translationY, 0f)
        }

        trailer()
        assertBoxed()
        activity.onEngineCommand("""{"cmd":"set_trailer_muted","muted":false}""")
        activity.onEngineCommand("""{"cmd":"stop_trailer"}""")
        assertFullscreen()

        trailer()
        assertBoxed()
        activity.onEngineCommand("""{"cmd":"play_media","media_id":"movie:7","start_from_beginning":true}""")
        assertFullscreen()
        controller.pause().stop().destroy()
    }

    private fun find(view: View): AspectRatioFrameLayout? = when (view) {
        is AspectRatioFrameLayout -> view
        is ViewGroup -> (0 until view.childCount).firstNotNullOfOrNull { find(view.getChildAt(it)) }
        else -> null
    }

    private companion object {
        const val FEED = """{"feed":"genre:movie:53","title":"Thriller","section":"movies","page":2,"has_more":false,
          "items":[{"id":"movie:7","ids":{"tmdb":7},"kind":"movie","title":"From The Feed","progress":null}]}"""
        const val SERIES = """{"item":{"id":"series:105248","ids":{"tmdb":105248},"kind":"series","title":"The Show",
          "progress":null},"seasons":[],"active_season":1,"episodes":[],"next_up":null}"""
        const val IMDB_SERIES = """{"item":{"id":"series:1399","ids":{"tmdb":1399,"imdb":"tt0944947"},"kind":"series",
          "title":"Thrones","progress":null},"seasons":[],"active_season":1,"episodes":[],"next_up":null}"""
        const val UNMATCHED_SERIES = """{"item":{"id":"series:tt0000001","ids":{"tmdb":null,"imdb":"tt0000001"},
          "kind":"series","title":"Rare","progress":null},"seasons":[],"active_season":1,"episodes":[],"next_up":null}"""
    }
}
