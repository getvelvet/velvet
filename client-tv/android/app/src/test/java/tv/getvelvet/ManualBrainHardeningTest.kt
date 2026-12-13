package tv.getvelvet

import android.os.Looper
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.fail
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.io.File
import java.io.IOException
import java.net.InetAddress
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.ProxySelector
import java.net.Socket
import java.net.SocketAddress
import java.net.URI
import java.net.UnknownHostException
import java.nio.file.Files
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.ExecutorService
import java.util.concurrent.TimeUnit
import javax.net.SocketFactory

/**
 * Routes sockets for chosen (address, port) pairs to a local server, so a test can stand a
 * MockWebServer in for a LAN Brain at a private address the manual address policy accepts.
 * Everything else connects where OkHttp asked.
 */
internal class RemapSocketFactory(private val routes: Map<Pair<InetAddress, Int>, InetSocketAddress>) : SocketFactory() {
    override fun createSocket(): Socket = object : Socket() {
        override fun connect(endpoint: SocketAddress, timeout: Int) {
            val target = (endpoint as? InetSocketAddress)?.let { routes[it.address to it.port] } ?: endpoint
            super.connect(target, timeout)
        }
    }

    override fun createSocket(host: String?, port: Int): Socket = throw UnsupportedOperationException()
    override fun createSocket(host: String?, port: Int, localHost: InetAddress?, localPort: Int): Socket =
        throw UnsupportedOperationException()
    override fun createSocket(host: InetAddress?, port: Int): Socket = throw UnsupportedOperationException()
    override fun createSocket(address: InetAddress?, port: Int, localAddress: InetAddress?, localPort: Int): Socket =
        throw UnsupportedOperationException()
}

/**
 * Stage 3A review fixes: connect-time enforcement of the manual address policy
 * ([ManualBrainDns], P1-3), trust writes fenced by the session epoch (P1-4), a withdrawn ADB
 * repin in the client (P1-2), and the Translate toggle's narrowed sidecar reload (P2-1).
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class ManualBrainHardeningTest {
    private fun addr(s: String) = InetAddress.getByName(s) // literals only: no DNS

    private fun rejection(block: () -> Unit): ManualBrainDns.Rejected {
        try {
            block()
        } catch (e: ManualBrainDns.Rejected) {
            return e
        }
        fail("expected a Rejected lookup")
        throw AssertionError()
    }

    // ---- P1-3: the policy runs when the socket connects -----------------------------------

    @Test
    fun manualDnsRejectsLoopbackAndCleartextPublicAtResolveTime() {
        val loopback = rejection { ManualBrainDns("http", null) { listOf(addr("127.0.0.1")) }.lookup("brain.lan") }
        assertEquals(ManualBrainUrl.Reason.LOOPBACK, loopback.reason)
        assertTrue("OkHttp treats it as a failed lookup", loopback is UnknownHostException)
        assertFalse("the typed name never reaches the message", loopback.message!!.contains("brain.lan"))

        assertEquals(
            ManualBrainUrl.Reason.LOOPBACK,
            rejection { ManualBrainDns("http", null) { listOf(addr("::1")) }.lookup("brain.lan") }.reason,
        )
        // One bad address among good ones still refuses the name.
        assertEquals(
            ManualBrainUrl.Reason.CLEARTEXT_PUBLIC,
            rejection { ManualBrainDns("http", null) { listOf(addr("192.168.1.20"), addr("8.8.8.8")) }.lookup("brain.lan") }.reason,
        )
        assertEquals(
            ManualBrainUrl.Reason.UNREACHABLE_KIND,
            rejection { ManualBrainDns("https", null) { listOf(addr("0.0.0.0")) }.lookup("brain.lan") }.reason,
        )
        assertEquals(
            ManualBrainUrl.Reason.UNRESOLVED,
            rejection { ManualBrainDns("http", null) { throw UnknownHostException("brain.lan") }.lookup("brain.lan") }.reason,
        )
        assertEquals(
            ManualBrainUrl.Reason.UNRESOLVED,
            rejection { ManualBrainDns("http", null) { emptyList() }.lookup("brain.lan") }.reason,
        )

        assertEquals(listOf(addr("192.168.1.20")), ManualBrainDns("http", null) { listOf(addr("192.168.1.20")) }.lookup("brain.lan"))
        assertEquals(listOf(addr("8.8.8.8")), ManualBrainDns("https", null) { listOf(addr("8.8.8.8")) }.lookup("brain.example"))
    }

    @Test
    fun aScopedManualDnsOnlyPolicesTheBrainHost() {
        val dns = ManualBrainDns.forBrain("http://Brain.LAN.:7420") { listOf(addr("127.0.0.1")) }!!
        assertEquals(ManualBrainUrl.Reason.LOOPBACK, rejection { dns.lookup("brain.lan") }.reason)
        // Other hosts (artwork CDNs) go through the system resolver, unpoliced.
        assertTrue(dns.lookup("localhost").all { it.isLoopbackAddress })
        assertNull(ManualBrainDns.forBrain("not a url"))
    }

    @Test
    fun aRebindingHostnameIsRefusedWhenTheNextSocketOpens() {
        val server = MockWebServer().apply { start() }
        try {
            val lan = addr("10.77.0.2")
            var answer = listOf(lan)
            val client = OkHttpClient.Builder()
                .dns(ManualBrainDns("http", null) { answer })
                .socketFactory(RemapSocketFactory(mapOf((lan to 7420) to InetSocketAddress(server.hostName, server.port))))
                .build()
            server.enqueue(MockResponse().setBody("ok"))
            client.newCall(Request.Builder().url("http://brain.lan:7420/health").build()).execute().use {
                assertEquals("the vetted LAN address connects", "ok", it.body!!.string())
            }
            assertEquals(1, server.requestCount)

            answer = listOf(addr("127.0.0.1")) // the name now rebinds to this TV
            client.connectionPool.evictAll()
            val error = try {
                client.newCall(Request.Builder().url("http://brain.lan:7420/health").build()).execute().close()
                null
            } catch (e: IOException) {
                e
            }
            assertEquals(ManualBrainUrl.Reason.LOOPBACK, ManualBrainDns.rejectionIn(error)?.reason)
            assertEquals("nothing was sent to the rebound address", 1, server.requestCount)
        } finally {
            server.shutdown()
        }
    }

    // ---- P1-4 / P1-2: trust writes ---------------------------------------------------------

    private val servers = mutableListOf<MockWebServer>()
    private lateinit var stateDir: File

    @Before
    fun setUp() {
        stateDir = Files.createTempDirectory("velvet-trust").toFile()
    }

    @After
    fun tearDown() {
        servers.forEach { runCatching { it.shutdown() } }
        stateDir.deleteRecursively()
    }

    private fun brainServer(identity: TestBrainIdentity, paths: MutableList<String> = CopyOnWriteArrayList()): MockWebServer =
        MockWebServer().apply {
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    paths += request.path.orEmpty()
                    return when (request.requestUrl?.encodedPath) {
                        "/api/v1/identity/challenge" -> identity.challenge(request.body.readUtf8(), requireAuth = false)
                        "/api/v1/profiles" -> MockResponse().setResponseCode(404)
                        "/ws/remote" -> MockResponse().setResponseCode(404)
                        else -> MockResponse().setBody("{}")
                    }
                }
            }
            start()
            servers += this
        }

    private fun client(onVerified: () -> Unit = {}): VelvetBrainClient {
        val app = RuntimeEnvironment.getApplication()
        val profile = DeviceProfiles.resolve("m", "d", "tv-1", { CodecSupport(false, false, false, false) }, null)
        return VelvetBrainClient(
            app.cacheDir, stateDir, profile,
            object : VelvetBrainClient.Listener {
                override fun onHome(json: String, home: JSONObject, cached: Boolean) = Unit
                override fun onStatus(status: VelvetBrainClient.Status) = Unit
                override fun onPairing(info: JSONObject) = Unit
                override fun onBrainVerified() = onVerified()
                override fun onRemoteCommand(command: RemoteCommand) = Unit
                override fun onRemoteConnected() = Unit
            },
        )
    }

    private fun disk(client: VelvetBrainClient): ExecutorService =
        VelvetBrainClient::class.java.getDeclaredField("disk").apply { isAccessible = true }.get(client) as ExecutorService

    /** Holds the client's disk thread until the returned latch opens. */
    private fun blockDisk(client: VelvetBrainClient): CountDownLatch {
        val gate = CountDownLatch(1)
        val parked = CountDownLatch(1)
        disk(client).execute {
            parked.countDown()
            gate.await(10, TimeUnit.SECONDS)
        }
        assertTrue(parked.await(5, TimeUnit.SECONDS))
        return gate
    }

    private fun drainDisk(client: VelvetBrainClient) {
        disk(client).submit {}.get(10, TimeUnit.SECONDS)
        shadowOf(Looper.getMainLooper()).idle()
    }

    private fun await(what: String, condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 10_000
        while (!condition()) {
            check(System.currentTimeMillis() < deadline) { "Timed out waiting for $what" }
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(10)
        }
    }

    private val trustFile get() = File(stateDir, "brain-trust.json")

    private fun pinnedFingerprint(): String? =
        trustFile.takeIf { it.exists() }?.let { JSONObject(it.readText()).getString("fingerprint") }

    private fun fingerprintOf(identity: TestBrainIdentity): String {
        val nonce = BrainIdentity.nonce()
        return BrainIdentity.verify(nonce, identity.proof(nonce, false)).fingerprint
    }

    /** Lets the identity proof reach the main thread, which queues the pin behind the parked disk. */
    private fun awaitProofQueued(paths: List<String>) {
        await("identity challenge") { "/api/v1/identity/challenge" in paths }
        repeat(20) {
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(10)
        }
    }

    @Test
    fun aSupersededConnectionCanNeverWriteTrust() {
        val paths = CopyOnWriteArrayList<String>()
        val identity = TestBrainIdentity()
        val server = brainServer(identity, paths)
        val brain = client()
        val gate = blockDisk(brain)
        brain.start(server.url("/").toString().trimEnd('/'))
        awaitProofQueued(paths)
        brain.stop() // superseded before its pin reaches the disk
        gate.countDown()
        drainDisk(brain)
        assertFalse("a stale session left no pin behind", trustFile.exists())

        // Control: the same Brain, not superseded, is pinned.
        var verified = false
        val live = client { verified = true }
        live.start(server.url("/").toString().trimEnd('/'))
        await("verification") { verified }
        assertEquals(fingerprintOf(identity), pinnedFingerprint())
        live.shutdown()
        brain.shutdown()
    }

    @Test
    fun aRevokedAdbRepinCannotReplaceThePin() {
        val first = TestBrainIdentity()
        val firstServer = brainServer(first)
        var verified = false
        val brain = client { verified = true }
        brain.start(firstServer.url("/").toString().trimEnd('/'))
        await("first pin") { verified }
        val pinned = fingerprintOf(first)
        assertEquals(pinned, pinnedFingerprint())

        val paths = CopyOnWriteArrayList<String>()
        val other = brainServer(TestBrainIdentity(), paths)
        val gate = blockDisk(brain)
        brain.start(other.url("/").toString().trimEnd('/'), allowRepin = true)
        awaitProofQueued(paths)
        brain.revokeRepin() // the TV's own dialog withdrew the operator's release
        gate.countDown()
        drainDisk(brain)
        assertEquals("the old pin stands", pinned, pinnedFingerprint())
        brain.shutdown()
    }

    @Test
    fun aCandidateWithAnotherKeyIsRefusedAgainstThePin() {
        val trusted = TestBrainIdentity()
        var verified = false
        val brain = client { verified = true }
        brain.start(brainServer(trusted).url("/").toString().trimEnd('/'))
        await("pin") { verified }

        fun candidate(identity: TestBrainIdentity, brainId: String) = MockWebServer().apply {
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse = when (request.path) {
                    "/health" -> MockResponse().setBody("""{"status":"ok","brain_id":"$brainId"}""")
                    "/api/v1/identity/challenge" -> identity.challenge(request.body.readUtf8(), requireAuth = false)
                    else -> MockResponse().setResponseCode(404)
                }
            }
            start()
            servers += this
        }
        val lan = addr("10.77.0.9")
        val impostor = candidate(TestBrainIdentity(), "brain-a")
        val sameKey = candidate(trusted, "brain-a")
        val routes = mutableMapOf<Pair<InetAddress, Int>, InetSocketAddress>()
        VelvetBrainClient.httpCustomizer = { it.socketFactory(RemapSocketFactory(routes)) }
        try {
            val routed = client() // same state dir: it reads the pin [brain] wrote
            routes[lan to 7420] = InetSocketAddress(impostor.hostName, impostor.port)
            val refused = routed.checkManualCandidate("http://brain.lan:7420", null) { listOf(lan) }
            assertEquals(VelvetBrainClient.CandidateProblem.DIFFERENT_BRAIN.message, (refused as VelvetBrainClient.ManualCandidate.Rejected).message)

            routes[lan to 7420] = InetSocketAddress(sameKey.hostName, sameKey.port)
            val accepted = routed.checkManualCandidate("http://brain.lan:7420", null) { listOf(lan) }
            assertEquals("brain-a", (accepted as VelvetBrainClient.ManualCandidate.Accepted).brainId)
            assertEquals(fingerprintOf(trusted), accepted.fingerprint)
            // A remembered brain_id that differs refuses even the trusted key.
            val otherId = routed.checkManualCandidate("http://brain.lan:7420", "brain-z") { listOf(lan) }
            assertEquals(VelvetBrainClient.CandidateProblem.DIFFERENT_BRAIN.message, (otherId as VelvetBrainClient.ManualCandidate.Rejected).message)
            // The probe itself is policed at connect time.
            val loop = routed.checkManualCandidate("http://brain.lan:7420", null) { listOf(addr("127.0.0.1")) }
            assertEquals(ManualBrainUrl.Reason.LOOPBACK.message, (loop as VelvetBrainClient.ManualCandidate.Rejected).message)
            routed.shutdown()
        } finally {
            VelvetBrainClient.httpCustomizer = { it }
        }
        brain.shutdown()
    }

    // ---- Re-check P1-1: the dialog's verified key is the only first pin --------------------

    private fun settleSession(client: VelvetBrainClient, paths: List<String>) {
        awaitProofQueued(paths)
        drainDisk(client)
        repeat(20) {
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(10)
        }
    }

    @Test
    fun anUnpinnedTvPinsOnlyTheKeyTheDialogVerified() {
        val checked = TestBrainIdentity() // what the address dialog's probe verified
        val swappedPaths = CopyOnWriteArrayList<String>()
        val swapped = brainServer(TestBrainIdentity(), swappedPaths) // another key now answers there
        var verified = false
        val brain = client { verified = true }
        brain.start(swapped.url("/").toString().trimEnd('/'), manualPin = fingerprintOf(checked))
        settleSession(brain, swappedPaths)
        assertFalse("a different first key is refused, not pinned", trustFile.exists())
        assertFalse(verified)
        assertFalse("/api/v1/devices/register" in swappedPaths)

        // Control: the verified key itself is pinned as usual.
        brain.start(brainServer(checked).url("/").toString().trimEnd('/'), manualPin = fingerprintOf(checked))
        await("verified Brain pinned") { verified }
        assertEquals(fingerprintOf(checked), pinnedFingerprint())
        brain.shutdown()
    }

    // ---- Re-check P1-2: no system proxy around ManualBrainDns ------------------------------

    /** A system proxy that records anything sent through it and answers 502. */
    private fun systemProxy(): Pair<MockWebServer, List<Proxy>> {
        val proxy = MockWebServer().apply {
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest) = MockResponse().setResponseCode(502)
            }
            start()
            servers += this
        }
        val route = listOf(Proxy(Proxy.Type.HTTP, InetSocketAddress(proxy.hostName, proxy.port)))
        ProxySelector.setDefault(object : ProxySelector() {
            override fun select(uri: URI?): List<Proxy> = route
            override fun connectFailed(uri: URI?, sa: SocketAddress?, ioe: IOException?) = Unit
        })
        return proxy to route
    }

    private fun withSystemProxy(routes: Map<Pair<InetAddress, Int>, InetSocketAddress>, block: (MockWebServer, List<Proxy>) -> Unit) {
        val original = ProxySelector.getDefault()
        VelvetBrainClient.httpCustomizer = { it.socketFactory(RemapSocketFactory(routes)) }
        try {
            val (proxy, route) = systemProxy()
            block(proxy, route)
        } finally {
            ProxySelector.setDefault(original)
            VelvetBrainClient.httpCustomizer = { it }
        }
    }

    @Test
    fun theAddressDialogsProbeNeverUsesASystemProxy() {
        val identity = TestBrainIdentity()
        val candidate = MockWebServer().apply {
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse = when (request.path) {
                    "/health" -> MockResponse().setBody("""{"status":"ok","brain_id":"brain-a"}""")
                    "/api/v1/identity/challenge" -> identity.challenge(request.body.readUtf8(), requireAuth = false)
                    else -> MockResponse().setResponseCode(404)
                }
            }
            start()
            servers += this
        }
        val lan = addr("10.77.0.9")
        withSystemProxy(mapOf((lan to 7420) to InetSocketAddress(candidate.hostName, candidate.port))) { proxy, _ ->
            val brain = client() // built while the system proxy is set
            assertEquals(Proxy.NO_PROXY, brain.manualProbeClient("http") { listOf(lan) }.proxy)

            val verdict = brain.checkManualCandidate("http://brain.lan:7420", null) { listOf(lan) }
            assertEquals(fingerprintOf(identity), (verdict as VelvetBrainClient.ManualCandidate.Accepted).fingerprint)
            // A proxy can't stand in for the policy either: loopback is still refused.
            val loop = brain.checkManualCandidate("http://brain.lan:7420", null) { listOf(addr("127.0.0.1")) }
            assertEquals(ManualBrainUrl.Reason.LOOPBACK.message, (loop as VelvetBrainClient.ManualCandidate.Rejected).message)
            assertEquals("nothing went through the system proxy", 0, proxy.requestCount)
            brain.shutdown()
        }
    }

    @Test
    fun aHandTypedLiveBrainGoesDirectWhileOtherHostsKeepTheSystemProxy() {
        val paths = CopyOnWriteArrayList<String>()
        val server = brainServer(TestBrainIdentity(), paths)
        val lan = addr("10.77.0.9")
        withSystemProxy(mapOf((lan to 7420) to InetSocketAddress(server.hostName, server.port))) { proxy, route ->
            var verified = false
            val brain = client { verified = true }
            brain.start("http://brain.lan:7420", manualGuard = ManualBrainDns.forBrain("http://brain.lan:7420") { listOf(lan) })
            await("the manual Brain verified, direct") { verified }
            assertTrue("/api/v1/devices/register" in paths)
            assertEquals("nothing went through the system proxy", 0, proxy.requestCount)

            val selector = brain.http.proxySelector
            assertEquals(listOf(Proxy.NO_PROXY), selector.select(URI("http://brain.lan:7420/api/v1/home")))
            assertEquals(listOf(Proxy.NO_PROXY), selector.select(URI("http://Brain.LAN.:7420/ws/remote")))
            assertEquals("artwork CDNs keep the system proxy", route, selector.select(URI("https://cdn.example/a.jpg")))

            brain.stop()
            brain.start("http://brain.lan:7420") // not typed by hand: the system's choice again
            assertEquals(route, selector.select(URI("http://brain.lan:7420/api/v1/home")))
            brain.shutdown()
        }
    }

    // ---- P2-1: Translate toggle reloads only the affected sidecar --------------------------

    private fun track(id: String, url: String, forced: Boolean = false, language: String = "en") = TrackCatalog.ExternalTrack(
        id = id, provider = "p", language = language, languageName = "English", label = id, format = "srt",
        mimeType = "application/x-subrip", url = url, hearingImpaired = false, forced = forced,
    )

    @Test
    fun theTranslateToggleReattachesOnlyASelectedBrainFileBuiltWithTheOtherSetting() {
        val brainFile = track("1", "http://brain.lan:7420/api/v1/subtitles/file/abc")
        val online = track("2", "https://subs.example/2.srt")
        val forcedBrain = track("3", "http://brain.lan:7420/api/v1/subtitles/file/def", forced = true)
        val needs = VelvetPlaybackController.Companion::sidecarNeedsReattach

        assertTrue(needs(brainFile, true, false))
        assertTrue(needs(brainFile, false, true))
        assertFalse("already built with this setting", needs(brainFile, false, false))
        assertFalse("a plain online file has no companion merge", needs(online, true, false))
        assertFalse("forced tracks never carry the merge", needs(forcedBrain, true, false))
        assertFalse("embedded captions (no sidecar selected) are left alone", needs(null, true, false))
        assertTrue("never attached: choosing it attaches it fresh", needs(brainFile, null, true))
    }
}
