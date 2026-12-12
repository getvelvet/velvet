@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.net.Uri
import androidx.media3.datasource.DataSourceUtil
import androidx.media3.datasource.DataSpec
import androidx.media3.datasource.HttpDataSource
import androidx.media3.datasource.okhttp.OkHttpDataSource
import okhttp3.Call
import okhttp3.Dns
import okhttp3.EventListener
import okhttp3.Request
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.net.Inet6Address
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.ProtocolException
import java.net.Proxy
import java.net.UnknownHostException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CopyOnWriteArrayList

/**
 * The player's HTTP stack, end to end: real OkHttp calls against local servers, with a fake
 * resolver standing in for DNS. Refusals must happen before any connection is attempted.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class PlaybackNetworkGuardTest {
    /**
     * Stands in for a public CDN. Its DNS identity is 127.0.0.2, which only these tests treat as
     * public: a real public address can't be served locally. Everything else uses real rules.
     */
    private val cdn = Server()

    /** Something on this TV or its LAN the player must never reach, on 127.0.0.1. */
    private val lan = Server()

    /**
     * The configured brain, on 127.0.0.1 under an ordinary-looking name, as a brain reached by
     * its tailnet name would be. Only its exact origin skips the checks.
     */
    private val brain = Server()

    private val cdnAddress = ip("127.0.0.2")
    private val loopback = ip("127.0.0.1")

    private val names = ConcurrentHashMap<String, List<InetAddress>>()
    private val lookups = CopyOnWriteArrayList<String>()
    private val connects = CopyOnWriteArrayList<InetSocketAddress>()

    @Volatile private var brainUrl = ""

    private val resolver = object : Dns {
        override fun lookup(hostname: String): List<InetAddress> {
            lookups += hostname
            return names[hostname] ?: throw UnknownHostException(hostname)
        }
    }

    // macOS does not bind unconfigured loopback aliases. Remap only the mock CDN socket,
    // preserving distinct DNS answers and the original connectStart observations.
    private val routes = mutableMapOf<Pair<InetAddress, Int>, InetSocketAddress>()
    private val calls = PlaybackHttp.callFactory(
        brainUrl = { brainUrl },
        base = PlaybackHttp.baseClient().newBuilder()
            .socketFactory(RemapSocketFactory(routes))
            .eventListener(object : EventListener() {
                override fun connectStart(call: Call, inetSocketAddress: InetSocketAddress, proxy: Proxy) {
                    connects += inetSocketAddress
                }
            })
            .build(),
        resolver = resolver,
        isPublic = { it == cdnAddress || PublicIp.isPublic(it) },
    )

    @Before
    fun start() {
        cdn.start(loopback)
        routes[cdnAddress to cdn.port] = InetSocketAddress(loopback, cdn.port)
        lan.start(loopback)
        brain.start(loopback)
        brainUrl = "http://brain.tailnet.example:${brain.port}"
        names["brain.tailnet.example"] = listOf(loopback)
        names["cdn.example"] = listOf(cdnAddress)
        names["cdn2.example"] = listOf(cdnAddress)
        names["localhost"] = listOf(loopback)
        names["lan.example"] = listOf(loopback)
        cdn.route("/video") { MockResponse().setBody("video") }
        brain.route("/api/v1/trailer/movie/1.mp4") { MockResponse().setBody("trailer") }
    }

    @After
    fun stop() {
        listOf(cdn, lan, brain).forEach { runCatching { it.shutdown() } }
    }

    private val cdnBase get() = "http://cdn.example:${cdn.port}"

    private fun fetch(url: String): String =
        calls.newCall(Request.Builder().url(url).build()).execute().use { response ->
            check(response.isSuccessful) { "HTTP ${response.code} for $url" }
            response.body!!.string()
        }

    /** Refused, with nothing sent to the LAN and no connection attempted except to [allowedConnects]. */
    private fun assertBlocked(url: String, vararg allowedConnects: InetAddress) {
        connects.clear()
        val lanRequests = lan.server.requestCount
        assertThrows(url, BlockedDestinationException::class.java) { fetch(url) }
        assertEquals("$url reached the LAN", lanRequests, lan.server.requestCount)
        val unexpected = connects.filter { it.address !in allowedConnects }
        assertTrue("$url connected to $unexpected", unexpected.isEmpty())
    }

    // ---- Address classification -----------------------------------------------------------

    @Test
    fun sharedSsrfVectorsMatchVelvetProto() {
        val file = java.io.File("../../../testdata/ssrf-vectors.json")
        assertTrue("Missing shared SSRF vectors at ${file.absolutePath}", file.isFile)
        val root = org.json.JSONObject(file.readText())
        val pub = root.getJSONArray("public")
        for (i in 0 until pub.length()) {
            val addr = pub.getString(i)
            assertTrue("expected public: $addr", PublicIp.isPublic(ip(addr)))
        }
        val nonPub = root.getJSONArray("non_public")
        for (i in 0 until nonPub.length()) {
            val addr = nonPub.getString(i)
            assertFalse("expected non-public: $addr", PublicIp.isPublic(ip(addr)))
        }
    }

    @Test
    fun everyNonPublicRangeIsRejected() {
        val rejected = listOf(
            "0.0.0.0", "0.1.2.3", "10.0.0.1", "10.255.255.255", "100.64.0.1", "100.100.100.100",
            "100.127.255.254", "127.0.0.1", "127.255.255.255", "169.254.169.254", "172.16.5.4",
            "172.31.255.255", "192.0.0.8", "192.0.2.1", "192.168.1.1", "198.18.0.1", "198.19.255.255",
            "198.51.100.7", "203.0.113.9", "224.0.0.251", "239.255.255.250", "240.0.0.1",
            "255.255.255.255",
            "::", "::1", "::127.0.0.1", "::ffff:10.0.0.1", "::ffff:100.64.0.1", "::ffff:127.0.0.1",
            "::ffff:169.254.169.254", "fe80::1", "febf::1", "fec0::1", "fc00::1", "fd12::1",
            "fd7a:115c:a1e0::1", "ff02::1", "ff05::fb", "ff0e::1", "64:ff9b::1", "64:ff9b::a9fe:a9fe",
            "64:ff9b:1::1", "2001:db8::1", "2001:2::1", "100::1",
        )
        for (address in rejected) assertFalse(address, PublicIp.isPublic(ip(address)))

        // A resolver can hand back an IPv4-mapped address as a 16-byte Inet6Address.
        for (v4 in listOf("127.0.0.1", "10.1.2.3", "192.168.0.10", "100.64.0.1", "169.254.169.254")) {
            assertFalse(v4, PublicIp.isPublic(mapped(v4)))
        }
        assertFalse(PublicIp.isPublic(ByteArray(5)))
    }

    @Test
    fun publicAddressesAreAllowed() {
        val allowed = listOf(
            "1.1.1.1", "8.8.8.8", "104.16.0.1", "151.101.1.1", "100.63.255.255", "100.128.0.1",
            "172.15.255.255", "172.32.0.1", "192.0.1.1", "192.169.0.1", "198.17.255.255", "198.20.0.1",
            "223.255.255.255", "2606:4700::1111", "2a00:1450:4001::1", "2001:4860:4860::8888",
        )
        for (address in allowed) assertTrue(address, PublicIp.isPublic(ip(address)))
        assertTrue(PublicIp.isPublic(mapped("8.8.8.8")))
    }

    // ---- DNS ------------------------------------------------------------------------------

    @Test
    fun namesThatResolveToNonPublicAddressesAreRefusedBeforeConnecting() {
        val answers = mapOf(
            "rebind.example" to listOf(loopback), // where `lan` is listening
            "router.example" to listOf(ip("192.168.1.1")),
            "nas.example" to listOf(ip("10.0.0.8")),
            "docker.example" to listOf(ip("172.20.0.1")),
            "cgnat.example" to listOf(ip("100.64.0.1")),
            "tailnet.example" to listOf(ip("100.101.102.103")),
            "metadata.example" to listOf(ip("169.254.169.254")),
            "ula.example" to listOf(ip("fd7a:115c:a1e0::1")),
            "linklocal.example" to listOf(ip("fe80::1")),
            "multicast.example" to listOf(ip("ff02::1")),
            "multicast4.example" to listOf(ip("239.255.255.250")),
            "mapped.example" to listOf(mapped("127.0.0.1")),
            "nat64.example" to listOf(ip("64:ff9b::7f00:1")),
            // One bad address spoils the answer, even next to a good one.
            "mixed.example" to listOf(cdnAddress, ip("192.168.1.1")),
        )
        names.putAll(answers)
        for (host in answers.keys) {
            lookups.clear()
            assertBlocked("http://$host:${lan.port}/video")
            assertEquals(listOf(host), lookups)
        }
        assertTrue(connects.isEmpty())
    }

    @Test
    fun publicNamesStillPlay() {
        assertEquals("video", fetch("$cdnBase/video"))
        assertEquals(listOf("cdn.example"), lookups)
        assertEquals(listOf(InetSocketAddress(cdnAddress, cdn.port)), connects.toList())
    }

    // ---- Redirects ------------------------------------------------------------------------

    @Test
    fun redirectsFromAPublicUrlToTheLocalNetworkAreRefused() {
        names["lan.example"] = listOf(loopback)
        names["tailnet.example"] = listOf(ip("100.101.102.103"))
        names["router.example"] = listOf(ip("192.168.1.1"))
        names["ula.example"] = listOf(ip("fd12::1"))
        val targets = listOf(
            "http://127.0.0.1:${lan.port}/x", "http://lan.example:${lan.port}/x",
            "http://localhost:${lan.port}/x", "http://[::1]:${lan.port}/x", "http://[::ffff:7f00:1]:${lan.port}/x",
            "http://2130706433:${lan.port}/x", "http://127.1:${lan.port}/x",
            "http://100.64.0.1/x", "http://100.101.102.103:41641/x", "http://tailnet.example/x",
            "http://[fd7a:115c:a1e0::1]/x", "http://192.168.1.1/admin", "http://router.example/admin",
            "http://10.0.0.1/x", "http://169.254.169.254/latest/meta-data", "http://ula.example/x",
            "http://[ff02::1]/x", "http://224.0.0.251/x", "http://nas.local/x", "http://router/x",
            // Changing scheme is refused even towards a public host.
            "https://cdn.example:${cdn.port}/video",
            "file:///sdcard/video.mkv",
        )
        for (target in targets) {
            cdn.route("/go") { MockResponse().setResponseCode(302).setHeader("Location", target) }
            assertBlocked("$cdnBase/go", cdnAddress)
        }
        // Every status OkHttp would follow is covered.
        for (code in listOf(300, 301, 303, 307, 308)) {
            cdn.route("/go") { MockResponse().setResponseCode(code).setHeader("Location", "http://lan.example:${lan.port}/x") }
            assertBlocked("$cdnBase/go", cdnAddress)
        }
    }

    @Test
    fun redirectsBetweenPublicHostsAreFollowedUpToTheLimit() {
        // An absolute hop to another public name, then relative hops.
        cdn.route("/hop0") { MockResponse().setResponseCode(302).setHeader("Location", "http://cdn2.example:${cdn.port}/hop1") }
        for (n in 1 until 10) {
            cdn.route("/hop$n") { MockResponse().setResponseCode(301).setHeader("Location", "/hop${n + 1}") }
        }
        cdn.route("/hop${PlaybackHttp.MAX_REDIRECTS}") { MockResponse().setBody("arrived") }
        assertEquals("arrived", fetch("$cdnBase/hop0"))
        assertEquals(listOf("cdn.example", "cdn2.example"), lookups.distinct())

        cdn.route("/hop${PlaybackHttp.MAX_REDIRECTS}") {
            MockResponse().setResponseCode(302).setHeader("Location", "/hop${PlaybackHttp.MAX_REDIRECTS + 1}")
        }
        cdn.route("/hop${PlaybackHttp.MAX_REDIRECTS + 1}") { MockResponse().setBody("too far") }
        val before = cdn.server.requestCount
        assertThrows(ProtocolException::class.java) { fetch("$cdnBase/hop0") }
        assertEquals(PlaybackHttp.MAX_REDIRECTS + 1, cdn.server.requestCount - before)
    }

    @Test
    fun aRedirectWithoutALocationIsJustAResponse() {
        cdn.route("/choices") { MockResponse().setResponseCode(300).setBody("pick one") }
        calls.newCall(Request.Builder().url("$cdnBase/choices").build()).execute().use {
            assertEquals(300, it.code)
        }
    }

    // ---- The brain ------------------------------------------------------------------------

    @Test
    fun theBrainsExactOriginMayBeLocalButNothingElseOnItsHost() {
        assertEquals("trailer", fetch("$brainUrl/api/v1/trailer/movie/1.mp4"))
        // Within its own origin, and out to a public host, the brain may redirect.
        brain.route("/a") { MockResponse().setResponseCode(302).setHeader("Location", "/api/v1/trailer/movie/1.mp4") }
        assertEquals("trailer", fetch("$brainUrl/a"))
        brain.route("/out") { MockResponse().setResponseCode(302).setHeader("Location", "$cdnBase/video") }
        assertEquals("video", fetch("$brainUrl/out"))

        // `lan` is on the brain's host, on another port. The brain's name resolves to loopback,
        // so only the origin check stands between these and the LAN.
        assertBlocked("http://brain.tailnet.example:${lan.port}/x")
        assertBlocked("http://brain.tailnet.example/x")
        assertBlocked("https://brain.tailnet.example:${brain.port}/x")
        assertBlocked("http://brain.tailnet.example.:${brain.port}/x")
        // The brain's address under other names, or written out.
        assertBlocked("http://127.0.0.1:${brain.port}/x")
        assertBlocked("http://localhost:${brain.port}/x")
        assertBlocked("http://lan.example:${brain.port}/x")
        brain.route("/sideways") {
            MockResponse().setResponseCode(302).setHeader("Location", "http://brain.tailnet.example:${lan.port}/x")
        }
        assertBlocked("$brainUrl/sideways", loopback)

        // A public URL can't bounce the player into the brain either.
        val brainRequests = brain.server.requestCount
        cdn.route("/to-brain") {
            MockResponse().setResponseCode(302).setHeader("Location", "$brainUrl/api/v1/trailer/movie/1.mp4")
        }
        assertBlocked("$cdnBase/to-brain", cdnAddress)
        assertEquals(brainRequests, brain.server.requestCount)
    }

    @Test
    fun theExemptionMovesWithTheBrain() {
        lan.route("/x") { MockResponse().setBody("new brain") }
        brainUrl = "http://localhost:${lan.port}"
        assertEquals("new brain", fetch("http://localhost:${lan.port}/x"))
        val before = brain.server.requestCount
        connects.clear()
        assertThrows(BlockedDestinationException::class.java) {
            fetch("http://brain.tailnet.example:${brain.port}/api/v1/trailer/movie/1.mp4")
        }
        assertEquals(before, brain.server.requestCount)
        assertTrue(connects.isEmpty())

        brainUrl = ""
        assertBlocked("http://localhost:${lan.port}/x")
    }

    /**
     * A Brain typed by hand on the TV: its host no longer skips the DNS check, it resolves
     * through [ManualBrainDns], so sidecars and chapters obey the dialog's policy at connect time.
     */
    @Test
    fun aManualBrainIsHeldToTheManualAddressPolicy() {
        val lanAddress = ip("10.77.0.3")
        var answer = listOf(lanAddress)
        var manual = true
        val manualCalls = PlaybackHttp.callFactory(
            brainUrl = { brainUrl },
            base = PlaybackHttp.baseClient().newBuilder()
                // No idle connections, so every request resolves (and is policed) again.
                .connectionPool(okhttp3.ConnectionPool(0, 1, java.util.concurrent.TimeUnit.MILLISECONDS))
                .socketFactory(RemapSocketFactory(mapOf((lanAddress to brain.port) to InetSocketAddress(loopback, brain.port))))
                .eventListener(object : EventListener() {
                    override fun connectStart(call: Call, inetSocketAddress: InetSocketAddress, proxy: Proxy) {
                        connects += inetSocketAddress
                        assertEquals("never through a proxy", Proxy.NO_PROXY, proxy)
                    }
                })
                .build(),
            resolver = resolver,
            isPublic = { it == cdnAddress || PublicIp.isPublic(it) },
            manualBrain = { it == brainUrl && manual },
            manualResolver = { answer },
        )
        fun get(url: String) = manualCalls.newCall(Request.Builder().url(url).build()).execute().use { it.body!!.string() }
        fun refusal(url: String): ManualBrainUrl.Reason? {
            connects.clear()
            val before = brain.server.requestCount
            val error = assertThrows(UnknownHostException::class.java) { get(url) }
            assertEquals("$url reached the Brain", before, brain.server.requestCount)
            assertTrue("$url connected to $connects", connects.isEmpty())
            return ManualBrainDns.rejectionIn(error)?.reason
        }
        val trailer = "$brainUrl/api/v1/trailer/movie/1.mp4"

        // A LAN answer passes the policy and plays.
        assertEquals("trailer", get(trailer))
        assertFalse("the plain resolver no longer answers for the Brain", "brain.tailnet.example" in lookups)

        // The same name rebinding to this TV, or to a public host over cleartext, is refused.
        answer = listOf(loopback)
        assertEquals(ManualBrainUrl.Reason.LOOPBACK, refusal("$brainUrl/api/v1/trailer/movie/2.mp4"))
        answer = listOf(ip("8.8.8.8"))
        assertEquals(ManualBrainUrl.Reason.CLEARTEXT_PUBLIC, refusal("$brainUrl/api/v1/trailer/movie/3.mp4"))

        // Control: the same loopback Brain, not set by hand, keeps its exact-origin exemption.
        manual = false
        assertEquals("trailer", get(trailer))
    }

    @Test
    fun sharedBaseClientReusesConnectionPoolAndPlaybackBufferStartsFast() {
        val a = PlaybackHttp.sharedBaseClient
        val b = PlaybackHttp.sharedBaseClient
        val derived = a.newBuilder().connectTimeout(5, java.util.concurrent.TimeUnit.SECONDS).build()
        assertTrue("PlaybackHttp.sharedBaseClient must be a singleton", a === b)
        assertTrue("Derived chapter client must share OkHttp connectionPool", derived.connectionPool === a.connectionPool)
        assertTrue("Derived chapter client must share OkHttp dispatcher", derived.dispatcher === a.dispatcher)
        assertTrue(
            "Initial start buffer should stay under 1s while rebuffer recovery remains conservative",
            VelvetPlaybackController.BUFFER_FOR_PLAYBACK_MS in 250..1_000 &&
                VelvetPlaybackController.BUFFER_FOR_PLAYBACK_AFTER_REBUFFER_MS >= 2_500,
        )
        assertEquals(
            "http://192.168.1.50:7420/api/v1/streams/lan/abc/movie.mkv",
            StreamPayloads.playableUrl(
                org.json.JSONObject()
                    .put("direct_url", "https://cdn.example/movie.mkv")
                    .put("lan_stream_url", "http://192.168.1.50:7420/api/v1/streams/lan/abc/movie.mkv"),
            ),
        )
        assertEquals(
            "https://cdn.example/movie.mkv",
            StreamPayloads.playableUrl(
                org.json.JSONObject().put("direct_url", "https://cdn.example/movie.mkv"),
            ),
        )
        assertFalse(MkvChapterReader.isProbeEligibleUrl("https://cdn.example/movie.mp4?token=1"))
        assertFalse(MkvChapterReader.isProbeEligibleUrl("https://cdn.example/master.m3u8"))
        assertTrue(MkvChapterReader.isProbeEligibleUrl("https://cdn.example/movie.mkv?token=1"))
        assertTrue(MkvChapterReader.isProbeEligibleUrl("https://cdn.example/download/abc123"))
    }

    // ---- Media3 ---------------------------------------------------------------------------

    /** What VelvetPlaybackController builds: Media3 must surface refusals as playback errors. */
    @Test
    fun media3StreamsOnlyThroughTheGuards() {
        val factory = OkHttpDataSource.Factory(calls)

        val source = factory.createDataSource()
        source.open(DataSpec(Uri.parse("$brainUrl/api/v1/trailer/movie/1.mp4")))
        assertEquals("trailer", String(DataSourceUtil.readToEnd(source)))
        source.close()

        cdn.route("/play") { MockResponse().setResponseCode(302).setHeader("Location", "http://lan.example:${lan.port}/x") }
        val blocked = factory.createDataSource()
        val error = assertThrows(HttpDataSource.HttpDataSourceException::class.java) {
            blocked.open(DataSpec(Uri.parse("$cdnBase/play")))
        }
        assertTrue(error.toString(), generateSequence<Throwable>(error) { it.cause }.any { it is BlockedDestinationException })
        blocked.close()
        assertEquals(0, lan.server.requestCount)
    }

    // ---- Helpers --------------------------------------------------------------------------

    private class Server {
        val server = MockWebServer()
        private val routes = ConcurrentHashMap<String, () -> MockResponse>()
        val port get() = server.port

        fun route(path: String, reply: () -> MockResponse) {
            routes[path] = reply
        }

        fun start(address: InetAddress) {
            server.dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse =
                    routes[request.requestUrl?.encodedPath]?.invoke() ?: MockResponse().setResponseCode(404)
            }
            server.start(address, 0)
        }

        fun shutdown() = server.shutdown()
    }

    private fun ip(literal: String): InetAddress = InetAddress.getByName(literal)

    private fun mapped(v4: String): InetAddress =
        Inet6Address.getByAddress(null, ByteArray(10) + byteArrayOf(-1, -1) + ip(v4).address, -1)
}
