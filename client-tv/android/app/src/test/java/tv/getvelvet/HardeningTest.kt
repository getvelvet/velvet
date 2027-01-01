package tv.getvelvet

import android.os.Looper
import okhttp3.HttpUrl.Companion.toHttpUrl
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okio.Buffer
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Assert.assertNull
import org.junit.Assert.assertThrows
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/** Response limits, the playback URL guard, artwork failure handling and id aliases. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class HardeningTest {
    private val server = MockWebServer()
    private val paths = CopyOnWriteArrayList<String>()
    private val identity = TestBrainIdentity()

    @Volatile private var reply: (String) -> MockResponse = { MockResponse().setBody("not an image") }

    @Before
    fun start() {
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                paths += request.path.orEmpty()
                return if (request.path == "/api/v1/identity/challenge") {
                    identity.challenge(request.body.readUtf8(), requireAuth = false)
                } else {
                    reply(request.path.orEmpty())
                }
            }
        }
        server.start()
    }

    @After
    fun stop() {
        runCatching { server.shutdown() }
    }

    private fun base() = server.url("/").toString().trimEnd('/')

    private fun payload(size: Long) = Buffer().apply { write(ByteArray(size.toInt()) { 'a'.code.toByte() }) }

    private fun readBounded(limit: Long): ByteArray =
        OkHttpClient().newCall(Request.Builder().url(server.url("/body")).build()).execute().use {
            BoundedBody.bytes(it.body!!, limit)
        }

    // ---- Bounded bodies -------------------------------------------------------------------

    @Test
    fun theBoundedReaderAllowsTheLimitAndRejectsOneByteMore() {
        reply = { MockResponse().setBody("12345678") }
        assertArrayEquals("12345678".toByteArray(), readBounded(8))

        // Declared length, then no declared length at all.
        for (response in listOf(MockResponse().setBody("123456789"), MockResponse().setChunkedBody("123456789", 2))) {
            reply = { response }
            val error = assertThrows(ResponseTooLargeException::class.java) { readBounded(8) }
            assertEquals("Response exceeded size limit", error.message)
        }
    }

    @Test
    fun theBrainClientRefusesAnOversizedJsonResponse() {
        reply = { path ->
            when {
                path.startsWith("/api/v1/media/") ->
                    MockResponse().setChunkedBody(payload(BoundedBody.MAX_JSON_BYTES + 1), 64 * 1024)
                path == "/api/v1/devices/register" -> MockResponse().setBody("{}")
                path == "/api/v1/home" -> MockResponse().setBody("{}")
                path == "/ws/remote" -> websocketResponse()
                else -> MockResponse().setResponseCode(404)
            }
        }
        val app = RuntimeEnvironment.getApplication()
        val profile = DeviceProfiles.resolve("m", "d", "tv-1", { CodecSupport(false, false, false, false) }, null)
        var ready = false
        val client = VelvetBrainClient(
            app.cacheDir, app.filesDir, profile,
            object : VelvetBrainClient.Listener {
                override fun onHome(json: String, home: JSONObject, cached: Boolean) = Unit
                override fun onStatus(status: VelvetBrainClient.Status) = Unit
                override fun onPairing(info: JSONObject) = Unit
                override fun onRemoteCommand(command: RemoteCommand) = Unit
                override fun onRemoteConnected() { ready = true }
            },
        )
        client.start(base())
        await { ready }
        var result: Result<JSONObject>? = null
        client.fetchMedia("movie:1") { result = it }
        await { result != null }
        client.shutdown()
        assertEquals("Response exceeded size limit", result!!.exceptionOrNull()?.message)
    }

    @Test
    fun timingCallsReachTheVerifiedBrainWithoutMovingItsStatus() {
        val statuses = ArrayList<VelvetBrainClient.Status>()
        reply = { path ->
            when {
                path.contains("/subs/") -> MockResponse().setBody("WEBVTT\nNOTE velvet from=0.000 until=90.000 complete=0\n")
                path.contains("/tracks") -> MockResponse().setSocketPolicy(okhttp3.mockwebserver.SocketPolicy.DISCONNECT_AT_START)
                path == "/api/v1/devices/register" || path == "/api/v1/home" -> MockResponse().setBody("{}")
                path == "/ws/remote" -> websocketResponse()
                else -> MockResponse().setResponseCode(404)
            }
        }
        val app = RuntimeEnvironment.getApplication()
        val profile = DeviceProfiles.resolve("m", "d", "tv-1", { CodecSupport(false, false, false, false) }, null)
        var ready = false
        val client = VelvetBrainClient(
            app.cacheDir, app.filesDir, profile,
            object : VelvetBrainClient.Listener {
                override fun onHome(json: String, home: JSONObject, cached: Boolean) = Unit
                override fun onStatus(status: VelvetBrainClient.Status) { statuses += status }
                override fun onPairing(info: JSONObject) = Unit
                override fun onRemoteCommand(command: RemoteCommand) = Unit
                override fun onRemoteConnected() { ready = true }
            },
        )
        val lease = "lease-0123456789"
        var early: Result<*>? = null
        client.subtitleInventory("play-1", 0) { early = it }
        assertTrue("nothing leaves before the Brain is verified", early!!.isFailure)
        client.start(base())
        await { ready }
        val before = statuses.size

        var inventory: Result<JSONObject>? = null
        client.subtitleInventory("play-1", 1) { inventory = it }
        await { inventory != null }
        assertTrue(inventory!!.isFailure)
        // Start-up calls may still report in, but none of them failed to connect.
        assertTrue("a dropped timing call is not an unreachable Brain", statuses.drop(before).all { it.reachable })

        var captions: Result<SpeechCaptions>? = null
        client.timedCaptions("/api/v1/streams/play-1/subs/0.vtt", lease, 1_500, companion = true) { captions = it }
        await { captions != null }
        assertEquals(90_000L, captions!!.getOrThrow().until)
        val path = paths.last { it.contains("/subs/") }
        assertTrue(path, path.startsWith("/api/v1/streams/play-1/subs/0.vtt"))

        // The bearer never follows an absolute URL.
        var elsewhere: Result<SpeechCaptions>? = null
        client.timedCaptions("http://203.0.113.9/api/v1/x.vtt", lease, 0, companion = false) { elsewhere = it }
        assertTrue(elsewhere!!.isFailure)
        client.shutdown()
    }

    @Test
    fun studioAndNetworkShelfKeysStayOnePathSegment() {
        reply = { path ->
            when {
                path.startsWith("/api/v1/feed/") ->
                    MockResponse().setBody("""{"feed":"x","title":"Shelf","section":"movies","page":1,"has_more":false,"items":[]}""")
                path == "/api/v1/devices/register" -> MockResponse().setBody("{}")
                path == "/api/v1/home" -> MockResponse().setBody("{}")
                path == "/ws/remote" -> websocketResponse()
                else -> MockResponse().setResponseCode(404)
            }
        }
        val app = RuntimeEnvironment.getApplication()
        val profile = DeviceProfiles.resolve("m", "d", "tv-1", { CodecSupport(false, false, false, false) }, null)
        var ready = false
        val client = VelvetBrainClient(
            app.cacheDir, app.filesDir, profile,
            object : VelvetBrainClient.Listener {
                override fun onHome(json: String, home: JSONObject, cached: Boolean) = Unit
                override fun onStatus(status: VelvetBrainClient.Status) = Unit
                override fun onPairing(info: JSONObject) = Unit
                override fun onRemoteCommand(command: RemoteCommand) = Unit
                override fun onRemoteConnected() { ready = true }
            },
        )
        client.start(base())
        await { ready }
        fun fetch(feed: String, page: Int, filter: LibraryFilter = LibraryFilter.NONE): String {
            var done = false
            client.fetchFeed(feed, page, filter) { done = true }
            await { done }
            return paths.last { it.startsWith("/api/v1/feed/") }
        }
        // TMDb's OR-union `|` is percent-encoded and the `:` separators stay readable.
        assertEquals("/api/v1/feed/studio:movie:127929%7C43?page=2", fetch("studio:movie:127929|43", 2))
        assertEquals("/api/v1/feed/network:tv:4%7C332%7C3%7C100?page=1", fetch("network:tv:4|332|3|100", 1))
        // A hostile key can never smuggle a query string or a second path segment.
        assertEquals("/api/v1/feed/studio:movie:1%3Fpage=9&x=%2F..?page=1", fetch("studio:movie:1?page=9&x=/..", 1))
        // Nor can a genre or tag from someone's .nfo add a parameter of its own.
        val picks = LibraryFilter("in_progress", "Sci-Fi & Fantasy", "50% näher=#1", "adapter:jf/1")
        val url = "http://brain${fetch("library:all:az", 2, picks)}".toHttpUrl()
        assertEquals(setOf("page", "watch", "genre", "tag", "source"), url.queryParameterNames)
        assertEquals(
            listOf("2", "in_progress", "Sci-Fi & Fantasy", "50% näher=#1", "adapter:jf/1"),
            listOf("page", "watch", "genre", "tag", "source").map(url::queryParameter),
        )
        assertEquals("/api/v1/feed/library:all?page=1", fetch("library:all", 1))
        client.shutdown()
    }

    @Test
    fun tvEnrollmentSendsTheBearerOnlyAfterVerifyingThePinnedBrainAtItsNewAddress() {
        val token = "a".repeat(64)
        val app = RuntimeEnvironment.getApplication()
        val profile = DeviceProfiles.resolve("m", "d", "tv-1", { CodecSupport(false, false, false, false) }, null)
        var prompt: String? = null
        var error: String? = null
        var connections = 0
        val client = VelvetBrainClient(
            app.cacheDir, app.filesDir, profile,
            object : VelvetBrainClient.Listener {
                override fun onHome(json: String, home: JSONObject, cached: Boolean) = Unit
                override fun onStatus(status: VelvetBrainClient.Status) { error = status.error }
                override fun onPairing(info: JSONObject) = Unit
                override fun onEnrollmentRequired(fingerprint: String) { prompt = fingerprint }
                override fun onRemoteCommand(command: RemoteCommand) = Unit
                override fun onRemoteConnected() { connections++ }
            },
        )
        val enrollmentBodies = CopyOnWriteArrayList<JSONObject>()
        val authorized = CopyOnWriteArrayList<String>()
        val mismatched = MockWebServer()
        val moved = MockWebServer()

        fun brain(key: TestBrainIdentity) = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                paths += path
                if (request.getHeader("Authorization") == "Bearer $token") authorized += path
                return when {
                    path == "/api/v1/identity/challenge" ->
                        key.challenge(request.body.readUtf8(), requireAuth = true)
                    path == "/api/v1/pairing/exchange" -> {
                        enrollmentBodies += JSONObject(request.body.readUtf8())
                        MockResponse().setBody(JSONObject().put("token", token).toString())
                    }
                    request.getHeader("Authorization") != "Bearer $token" ->
                        MockResponse().setResponseCode(401)
                    path.startsWith("/api/v1/profiles?") -> MockResponse().setResponseCode(404)
                    path == "/ws/remote" -> websocketResponse()
                    else -> MockResponse().setBody("{}")
                }
            }
        }

        try {
            server.dispatcher = brain(identity)
            client.start(base())
            await { prompt != null }
            assertEquals(listOf("/api/v1/identity/challenge"), paths.toList())
            var enrolled = false
            client.enroll("12345678") {
                it.getOrThrow()
                enrolled = true
            }
            await { enrolled && connections == 1 }
            assertEquals("tv", enrollmentBodies.single().getString("role"))
            assertEquals("tv-1", enrollmentBodies.single().getString("device_id"))
            assertTrue(authorized.containsAll(listOf("/ws/remote", "/api/v1/devices/register")))

            moved.dispatcher = brain(identity)
            moved.start()
            authorized.clear()
            client.start(moved.url("/").toString().trimEnd('/'))
            await { connections == 2 }
            assertTrue(authorized.containsAll(listOf("/ws/remote", "/api/v1/devices/register")))
            assertEquals(1, enrollmentBodies.size)

            mismatched.dispatcher = brain(TestBrainIdentity())
            mismatched.start()
            authorized.clear()
            client.start(mismatched.url("/").toString().trimEnd('/'))
            await { error?.contains("identity changed") == true }
            assertTrue(authorized.isEmpty())
            assertEquals(1, mismatched.requestCount)
        } finally {
            client.shutdown()
            moved.close()
            mismatched.close()
        }
    }

    // ---- Artwork --------------------------------------------------------------------------

    private class Sink {
        val keys = CopyOnWriteArrayList<String>()
    }

    private fun loader(sink: Sink = Sink(), decoder: (ByteArray, Int) -> DecodedArt?) =
        ArtworkLoader(OkHttpClient(), decoder) { key, _, _ -> sink.keys += key }.apply { reset(base()) }

    private fun ArtworkLoader.drain() {
        await { isIdle }
        Thread.sleep(30)
        await { isIdle }
    }

    @Test
    fun anUndecodableImageStopsBeingDownloaded() {
        val loader = loader { _, _ -> null }
        val broken = ArtRequest("/art/broken.webp", ArtVariant.POSTER)
        repeat(10) {
            loader.request(broken)
            loader.drain()
        }
        loader.prefetch(listOf(broken))
        loader.prefetchNext(listOf(broken))
        loader.drain()
        assertEquals(ArtworkFailures.DEFAULT_ATTEMPTS, paths.size)

        // A lost GL context keeps what was learned; another brain starts over.
        loader.reset(base())
        loader.request(broken)
        loader.drain()
        assertEquals(ArtworkFailures.DEFAULT_ATTEMPTS, paths.size)

        loader.reset(base() + "/other")
        loader.request(broken)
        loader.drain()
        assertEquals(ArtworkFailures.DEFAULT_ATTEMPTS + 1, paths.size)
        loader.shutdown()
    }

    @Test
    fun svgIsNeverFetchedAndOversizedArtIsNeverRetriedOrDecoded() {
        var decodes = 0
        val loader = loader { _, _ ->
            decodes++
            null
        }
        loader.request(ArtRequest("${base()}/t/p/w500/logo.SVG?v=1", ArtVariant.CLEARLOGO))
        loader.drain()
        assertEquals(0, paths.size)

        reply = { MockResponse().setBody(payload(BoundedBody.MAX_ARTWORK_BYTES + 1)) }
        repeat(3) {
            loader.request(ArtRequest("/art/huge.webp", ArtVariant.BACKDROP))
            loader.drain()
        }
        assertEquals(1, paths.size)
        assertEquals(0, decodes)
        loader.shutdown()
    }

    @Test
    fun transientHttp404And503RecoverAfterBackoffOrClearWhilePermanentBlocksStick() {
        var nowMs = 1_000L
        val sink = Sink()
        val serverBase = base()
        val loader = ArtworkLoader(
            http = OkHttpClient(),
            decoder = { _, _ -> DecodedArt(1, 1, ByteArray(4)) },
            clockMs = { nowMs },
        ) { key, _, _ -> sink.keys += key }.apply { reset(serverBase) }

        val cold = ArtRequest("/api/v1/artwork/poster/cold.webp", ArtVariant.POSTER)

        // 1. Cold 404 backs off for 2s instead of permanently blocking after 3 strikes.
        reply = { MockResponse().setResponseCode(404) }
        loader.request(cold)
        loader.drain()
        assertEquals(1, paths.size)

        // Inside backoff window: skipped.
        loader.request(cold)
        loader.drain()
        assertEquals(1, paths.size)

        // Advance past 2s backoff -> retries, still 404 -> next backoff 10s.
        nowMs += 2_500L
        loader.request(cold)
        loader.drain()
        assertEquals(2, paths.size)

        // Advance past 10s backoff -> 3rd 404 (previously permanently blocked!).
        nowMs += 10_500L
        loader.request(cold)
        loader.drain()
        assertEquals(3, paths.size)

        // Now Brain warms up: after clearTransientFailures, recovers immediately!
        reply = { MockResponse().setBody("ok") }
        loader.clearTransientFailures(listOf(cold.key))
        loader.request(cold)
        loader.drain()
        assertEquals(4, paths.size)
        assertEquals(listOf(cold.key), sink.keys)

        // 2. HTTP 503 with Retry-After honors cooldown without advancing strikes.
        val busy = ArtRequest("/api/v1/artwork/poster/busy.webp", ArtVariant.POSTER)
        reply = { MockResponse().setResponseCode(503).addHeader("Retry-After", "3") }
        loader.request(busy)
        loader.drain()
        val countAfter503 = paths.size
        nowMs += 1_000L
        loader.request(busy)
        loader.drain()
        assertEquals(countAfter503, paths.size)

        reply = { MockResponse().setBody("ok") }
        nowMs += 2_500L
        loader.request(busy)
        loader.drain()
        assertEquals(countAfter503 + 1, paths.size)
        assertTrue(busy.key in sink.keys)

        loader.shutdown()
    }

    @Test
    fun aNewScreenCancelsQueuedArtButKeepsWhatItShares() {
        val started = CountDownLatch(4)
        val release = CountDownLatch(1)
        val sink = Sink()
        val loader = loader(sink) { _, _ ->
            started.countDown()
            release.await(10, TimeUnit.SECONDS)
            DecodedArt(1, 1, ByteArray(4))
        }
        fun art(name: String) = ArtRequest("/art/$name", ArtVariant.POSTER)

        // Occupy every worker first, so everything below is still queued when screens change.
        val busy = listOf("busy1", "busy2", "busy3", "busy4")
        busy.forEach { loader.request(art(it)) }
        check(started.await(10, TimeUnit.SECONDS))
        loader.request(art("asked"))
        loader.prefetchNext(listOf("a1", "a2", "shared", "asked").map(::art))
        loader.prefetchNext(listOf("b1", "shared").map(::art))
        // The next page of the same screen cancels nothing.
        loader.prefetchNext(listOf(art("b2")), newScreen = false)
        release.countDown()
        loader.drain()

        assertEquals(
            (listOf("asked", "b1", "b2", "shared") + busy).map { "/art/$it" }.sorted(),
            paths.sorted(),
        )
        assertEquals(8, sink.keys.size)
        loader.shutdown()
    }

    private fun await(condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 15_000
        while (!condition()) {
            check(System.currentTimeMillis() < deadline) { "Timed out; saw $paths" }
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(10)
        }
    }
}

/** Pure-JVM playback URL guard & media-ID alias checks (no Robolectric). */
class NetworkAndIdsJvmTest {
    @Test
    fun localNamesAlternateSpellingsAndNonHttpSchemesAreRefused() {
        val brain = "http://brain.tailnet.example:7420"
        val refused = listOf(
            "http://localhost/a", "http://LOCALHOST./a", "http://tv.localhost/a",
            "http://router/a", "http://nas.local/a", "http://printer.lan/a",
            "http://hub.home.arpa/a", "http://svc.internal/a", "http://box.localdomain/a",
            "http://2130706433/a", "http://127.1/a", "http://0x7f.0.0.1/a", "http://0177.0.0.1/a",
            "http://%31%32%37.0.0.1/a",
            "file:///sdcard/a.mkv", "rtsp://example.com/a", "http://",
        )
        for (url in refused) assertNull(url, PlaybackUrlGuard.sanitize(url, brain))
    }

    @Test
    fun publicCdnUrlsAndExactBrainOriginPassWhileOtherPortsAndSpellingsFail() {
        assertEquals(
            "https://real-debrid.example/d/ABC123/Movie.2024.2160p.mkv?token=a%2Fb&exp=1",
            PlaybackUrlGuard.sanitize("https://real-debrid.example/d/ABC123/Movie.2024.2160p.mkv?token=a%2Fb&exp=1", "http://192.168.1.50:7420"),
        )
        for (host in listOf("192.168.1.1", "127.0.0.1", "10.0.0.2", "100.100.1.1", "localhost", "nas.lan", "[fd00::7]", "brain.tailnet.example")) {
            val brain = "http://$host:7420"
            assertEquals("$brain/api/v1/trailer/1.mp4", PlaybackUrlGuard.sanitize("$brain/api/v1/trailer/1.mp4", brain))
            assertNull(PlaybackUrlGuard.sanitize("http://$host:9000/stream/1", brain))
            assertNull(PlaybackUrlGuard.sanitize("https://$host:7420/stream/1", brain))
            assertNull(PlaybackUrlGuard.sanitize("http://$host/stream/1", brain))
        }
        assertEquals("http://nas.lan/a", PlaybackUrlGuard.sanitize("http://nas.lan:80/a", "http://nas.lan"))
        assertNull(PlaybackUrlGuard.sanitize("http://127.0.0.1:7420/a", "http://localhost:7420"))
        assertNull(PlaybackUrlGuard.sanitize("http://localhost.:7420/a", "http://localhost:7420"))
        assertNull(PlaybackUrlGuard.sanitize("http://192.168.1.1/a", "http://192.168.1.2:7420"))
    }

    @Test
    fun theReturnedUrlCannotBeReadAsAnotherHost() {
        val sneaky = "http://public.example.com\\@127.0.0.1/a"
        val safe = PlaybackUrlGuard.sanitize(sneaky, "http://brain.example:7420")!!
        assertEquals("public.example.com", java.net.URL(safe).host)
    }

    @Test
    fun animeAndTvIdsNameTheSameShowAsSeries() {
        assertEquals(MediaRef("series", 105248), MediaRef.parse("tv:105248"))
        assertEquals(MediaRef("anime", 105248), MediaRef.parse("anime:105248"))

        val item = JSONObject("""{"id":"series:105248","kind":"series","title":"The Show","ids":{"tmdb":105248}}""")
        val alias = MediaIds.seriesAlias("anime:105248", item)!!
        assertEquals("anime:105248", alias.getString("id"))
        assertEquals("anime", alias.getString("kind"))
        assertEquals("The Show", alias.getString("title"))
        assertEquals("series:105248", item.getString("id"))

        assertEquals("series", MediaIds.seriesAlias("tv:105248", item)!!.getString("kind"))
        assertNull(MediaIds.seriesAlias("series:105248", item))
        assertNull(MediaIds.seriesAlias(null, item))
        assertNull(MediaIds.seriesAlias("movie:105248", item))

        assertEquals(item, MediaIds.lookup(mapOf("series:105248" to item), "tv:105248"))
    }
}
