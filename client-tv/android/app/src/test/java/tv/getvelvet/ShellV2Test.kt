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
import java.util.concurrent.TimeUnit

/** The v2 engine commands, driven through the real activity against a fake brain. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], qualifiers = "w960dp-h540dp-land-xhdpi")
class ShellV2Test {
    private val server = MockWebServer()
    private val identity = TestBrainIdentity()
    private val requests = CopyOnWriteArrayList<Pair<String, String>>()
    @Volatile private var discoveryBody = """{"categories":[]}"""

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
                val body = when (path) {
                    "/api/v1/discovery" -> discoveryBody
                    "/api/v1/series/105248" -> SERIES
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

    @Test
    fun feedAndSeriesCommandsHitTheBrainAndIndexWhatComesBack() {
        val controller = boot()
        val activity = controller.get()

        activity.onEngineCommand("""{"cmd":"load_feed","feed":"genre:movie:53","page":2,"append":true}""")
        activity.onEngineCommand("""{"cmd":"load_series","tmdb_id":105248,"media_id":"series:105248"}""")
        activity.onEngineCommand("""{"cmd":"load_season","tmdb_id":105248,"season":2}""")
        await("feed, series and season") {
            saw("GET /api/v1/feed/genre:movie:53?page=2") && saw("GET /api/v1/series/105248") &&
                saw("GET /api/v1/series/105248/season/2")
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
            override fun setFeedJson(json: String, append: Boolean) {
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
        assertEquals(1, fetches("/api/v1/series/105248"))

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
            saw("POST /api/v1/progress") && fetches("/api/v1/series/105248") >= 2
        }
        settle()
        val seriesFetchesBeforeRevisit = fetches("/api/v1/series/105248")
        show()
        await("series revisit after progress") {
            fetches("/api/v1/series/105248") == seriesFetchesBeforeRevisit + 1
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
    }
}
