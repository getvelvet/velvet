package dev.bread.velvet

import android.content.Context
import android.content.Intent
import android.os.Handler
import android.os.Looper
import android.view.View
import android.view.ViewGroup
import android.widget.TextView
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okhttp3.mockwebserver.SocketPolicy
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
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
import org.robolectric.shadows.ShadowLog
import java.net.Inet6Address
import java.net.InetAddress
import java.time.Duration
import java.util.concurrent.CopyOnWriteArrayList

/**
 * The platform-free half of LAN discovery: address choice, URLs, TXT records, and the scan
 * state machine driven by a fake NsdManager, multicast lock and clock. The activity wiring
 * is covered by [BrainAutoConnectTest].
 */
class BrainDiscoveryTest {

    // ---- Fakes --------------------------------------------------------------------------

    /** Records what discovery asks of NsdManager; tests play the network's part. */
    class FakePlatform : BrainDiscovery.Platform {
        var browseSink: BrainDiscovery.BrowseSink? = null
        var browseStarts = 0
        var browseStops = 0
        var throwOnStart = false
        val resolves = mutableListOf<Pair<BrainDiscovery.FoundService, BrainDiscovery.ResolveSink>>()
        var resolveCancels = 0
        var released = false

        val browsing get() = browseSink != null

        override fun startBrowse(serviceType: String, sink: BrainDiscovery.BrowseSink) {
            assertEquals(BrainDiscovery.SERVICE_TYPE, serviceType)
            browseStarts++
            if (throwOnStart) throw IllegalStateException("no nsd")
            browseSink = sink
        }

        override fun stopBrowse() {
            if (browseSink != null) browseStops++
            browseSink = null
        }

        override fun resolve(service: BrainDiscovery.FoundService, sink: BrainDiscovery.ResolveSink) {
            resolves += service to sink
        }

        override fun cancelResolve() {
            resolveCancels++
        }

        override fun release() {
            released = true
        }

        fun found(name: String, type: String = "_velvet._tcp.") =
            browseSink!!.onFound(BrainDiscovery.FoundService(name, type))

        fun answer(index: Int, vararg addresses: String, port: Int = 7420, txt: Map<String, String?> = emptyMap()) {
            val (service, sink) = resolves[index]
            sink.onResolved(resolved(service.name, port, txt, *addresses))
        }
    }

    /**
     * Counts acquire/release. Discovery swallows lock exceptions (a real under-locked release
     * throws), so an unbalanced release is counted rather than thrown, and checked after each test.
     */
    class FakeLock(private val refuse: Boolean = false) : BrainDiscovery.MulticastLockHandle {
        var acquires = 0
        var releases = 0
        var unbalancedReleases = 0
        val held get() = acquires > releases

        override fun acquire(): Boolean {
            if (refuse) return false
            acquires++
            return true
        }

        override fun release() {
            if (held) releases++ else unbalancedReleases++
        }
    }

    /** A manual clock. */
    class FakeScheduler : BrainDiscovery.Scheduler {
        var now = 0L
        private val tasks = mutableListOf<Pair<Long, Runnable>>()

        override fun postDelayed(task: Runnable, delayMs: Long) {
            tasks += (now + delayMs) to task
        }

        override fun cancel(task: Runnable) {
            tasks.removeAll { it.second === task }
        }

        fun advance(ms: Long) {
            val until = now + ms
            while (true) {
                val next = tasks.filter { it.first <= until }.minByOrNull { it.first } ?: break
                tasks.remove(next)
                now = next.first
                next.second.run()
            }
            now = until
        }

        val pending get() = tasks.size
    }

    class RecordingListener : BrainDiscovery.Listener {
        val brains = mutableListOf<DiscoveredBrain>()
        val finished = mutableListOf<Pair<BrainDiscovery.ScanOutcome, Int>>()
        var onDiscovered: (DiscoveredBrain) -> Unit = {}

        override fun onBrainDiscovered(brain: DiscoveredBrain) {
            brains += brain
            onDiscovered(brain)
        }

        override fun onScanFinished(outcome: BrainDiscovery.ScanOutcome, brainsFound: Int) {
            finished += outcome to brainsFound
        }
    }

    private val platform = FakePlatform()
    private val lock = FakeLock()
    private val clock = FakeScheduler()
    private val listener = RecordingListener()
    private val discovery = BrainDiscovery(platform, lock, clock, listener)

    @After
    fun locksAreAlwaysBalanced() {
        assertEquals("unbalanced multicast lock releases", 0, lock.unbalancedReleases)
    }

    // ---- Addresses and URLs ---------------------------------------------------------------

    @Test
    fun ipv4UrlsAreNormalisedWithoutATrailingSlash() {
        assertEquals("http://192.168.1.50:7420", DiscoveredBrains.urlFor(ip("192.168.1.50"), 7420))
        assertEquals("http://10.0.0.7:8080", DiscoveredBrains.urlFor(ip("10.0.0.7"), 8080))
    }

    @Test
    fun ipv6UrlsAreBracketedCompressedAndLoseTheirZone() {
        assertEquals("http://[fd00::5]:7420", DiscoveredBrains.urlFor(ip("fd00:0:0:0:0:0:0:5"), 7420))
        assertEquals("http://[2001:db8::1]:7420", DiscoveredBrains.urlFor(ip("2001:db8::1"), 7420))
        val scoped = Inet6Address.getByAddress(null, ip("fd00::9").address, 3)
        assertTrue(scoped.hostAddress!!.contains('%')) // what NsdManager can hand back
        assertEquals("http://[fd00::9]:7420", DiscoveredBrains.urlFor(scoped, 7420))
    }

    @Test
    fun badPortsMakeNoUrl() {
        assertNull(DiscoveredBrains.urlFor(ip("192.168.1.50"), 0))
        assertNull(DiscoveredBrains.urlFor(ip("192.168.1.50"), 70_000))
        assertNull(DiscoveredBrains.from(resolved("Velvet", 0, emptyMap(), "192.168.1.50")))
    }

    @Test
    fun onlyPlainTxtPathsAreAppended() {
        assertEquals("http://192.168.1.50:7420/velvet", DiscoveredBrains.urlFor(ip("192.168.1.50"), 7420, "/velvet/"))
        assertEquals("http://192.168.1.50:7420", DiscoveredBrains.urlFor(ip("192.168.1.50"), 7420, "/"))
        for (hostile in listOf("velvet", "/../etc", "/a//b", "/a/./b", "/a?x=1", "/a#b", "/a b", "/%2e%2e", "//evil.com")) {
            assertEquals(hostile, "", DiscoveredBrains.safePath(hostile))
        }
    }

    @Test
    fun aPrivateLanIpv4BeatsLoopbackLinkLocalAndIpv6() {
        val pick = DiscoveredBrains.pickAddress(
            listOf(ip("127.0.0.1"), ip("fe80::1"), ip("169.254.10.2"), ip("fd00::5"), ip("100.64.0.9"), ip("192.168.1.50")),
        )
        assertEquals(ip("192.168.1.50"), pick)
    }

    @Test
    fun addressRankingFallsBackInOrder() {
        assertEquals(ip("100.64.0.9"), DiscoveredBrains.pickAddress(listOf(ip("fd00::5"), ip("100.64.0.9"))))
        assertEquals(ip("fd00::5"), DiscoveredBrains.pickAddress(listOf(ip("169.254.1.1"), ip("fd00::5"), ip("127.0.0.1"))))
        assertEquals(ip("169.254.1.1"), DiscoveredBrains.pickAddress(listOf(ip("127.0.0.1"), ip("169.254.1.1"))))
        // Loopback only when it is all there is (a brain on the same box, or an emulator).
        assertEquals(ip("127.0.0.1"), DiscoveredBrains.pickAddress(listOf(ip("::1"), ip("127.0.0.1"))))
        // IPv6 link-local needs a zone no URL can carry; wildcard and multicast are junk.
        assertNull(DiscoveredBrains.pickAddress(listOf(ip("fe80::1"), ip("0.0.0.0"), ip("224.0.0.251"), ip("ff02::fb"))))
        assertNull(DiscoveredBrains.pickAddress(emptyList()))
    }

    @Test
    fun aResolvedServiceBecomesABrain() {
        val brain = DiscoveredBrains.from(
            resolved(
                "velvet-brain", 7420,
                mapOf("name" to "Living Room", "auth" to "true", "version" to "0.2.0", "path" to "/"),
                "fe80::1", "192.168.1.50", "fd00::5",
            ),
        )!!
        assertEquals(DiscoveredBrain("Living Room", "http://192.168.1.50:7420", "192.168.1.50", 7420, true, "0.2.0"), brain)
    }

    @Test
    fun anIpv6OnlyBrainKeepsItsBareHost() {
        val brain = DiscoveredBrains.from(resolved("Velvet Brain", 7420, emptyMap(), "fe80::1", "fd00::5"))!!
        assertEquals("http://[fd00::5]:7420", brain.url)
        assertEquals("fd00::5", brain.host)
        assertEquals("Velvet Brain", brain.name)
        assertFalse(brain.authRequired)
        assertNull(brain.version)
    }

    @Test
    fun aServiceWithNoUsableAddressIsDropped() {
        assertNull(DiscoveredBrains.from(resolved("Velvet", 7420, emptyMap(), "fe80::1")))
        assertNull(DiscoveredBrains.from(resolved("Velvet", 7420, emptyMap())))
    }

    // ---- TXT records ----------------------------------------------------------------------

    @Test
    fun txtAuthFollowsDnsSdBooleanRules() {
        fun auth(vararg pairs: Pair<String, ByteArray?>) = DiscoveredBrains.TxtRecord(mapOf(*pairs)).flag("auth")
        assertTrue(auth("auth" to "true".toByteArray()))
        assertTrue(auth("auth" to "1".toByteArray()))
        assertTrue(auth("AUTH" to "Yes".toByteArray())) // keys are case-insensitive
        assertTrue(auth("auth" to null)) // a bare key is a boolean true
        assertTrue(auth("auth" to ByteArray(0)))
        assertFalse(auth("auth" to "false".toByteArray()))
        assertFalse(auth("auth" to "0".toByteArray()))
        assertFalse(auth("auth" to "off".toByteArray()))
        assertFalse(auth())
    }

    @Test
    fun txtNameWinsAndIsCleanedUp() {
        fun name(txt: Map<String, String?>, service: String = "velvet-brain") =
            DiscoveredBrains.from(resolved(service, 7420, txt, "192.168.1.50"))!!.name
        assertEquals("Den", name(mapOf("name" to "  Den  ")))
        assertEquals("BadName", name(mapOf("name" to "Bad\u0000Na\u001Bme")))
        assertEquals("x".repeat(64), name(mapOf("name" to "x".repeat(300))))
        assertEquals("velvet-brain", name(mapOf("name" to "   ")))
        assertEquals("Café Brain", name(mapOf("name" to "Café Brain")))
    }

    @Test
    fun oldNsdEscapedServiceNamesAreUnescaped() {
        assertEquals("Velvet Brain", DiscoveredBrains.unescapeServiceName("Velvet\\032Brain"))
        assertEquals("Velvet.Brain (2)", DiscoveredBrains.unescapeServiceName("Velvet\\.Brain\\032(2)"))
        assertEquals("Velvet Brain", DiscoveredBrains.from(resolved("Velvet\\032Brain", 7420, emptyMap(), "192.168.1.50"))!!.name)
    }

    @Test
    fun serviceTypesAreMatchedInEveryNsdSpelling() {
        for (type in listOf("_velvet._tcp", "_velvet._tcp.", "_velvet._tcp.local.", "_VELVET._TCP.", " _velvet._tcp.local ")) {
            assertTrue(type, BrainDiscovery.isVelvetType(type))
        }
        for (type in listOf("_http._tcp.", "_velvet._udp.", "_velvetx._tcp.", "")) {
            assertFalse(type, BrainDiscovery.isVelvetType(type))
        }
    }

    // ---- Scan lifecycle and the multicast lock --------------------------------------------

    @Test
    fun aScanHoldsTheLockOnlyWhileItRuns() {
        assertTrue(discovery.start())
        assertTrue(discovery.isScanning)
        assertTrue(lock.held)
        assertTrue(platform.browsing)
        assertFalse("a second start while scanning", discovery.start())
        assertEquals(1, lock.acquires)

        discovery.stop()
        assertFalse(discovery.isScanning)
        assertFalse(lock.held)
        assertFalse(platform.browsing)
        assertEquals(1, platform.browseStops)
        assertTrue("stop() is not a finish", listener.finished.isEmpty())
        assertEquals("timeout cancelled", 0, clock.pending)

        discovery.stop() // idempotent: no second release
        assertEquals(1, lock.releases)
    }

    @Test
    fun theScanTimesOutAfterTwelveSecondsAndReleasesTheLock() {
        discovery.start()
        clock.advance(BrainDiscovery.SCAN_TIMEOUT_MS - 1)
        assertTrue(discovery.isScanning)
        assertTrue(lock.held)

        clock.advance(1)
        assertFalse(discovery.isScanning)
        assertFalse(lock.held)
        assertFalse(platform.browsing)
        assertEquals(listOf(BrainDiscovery.ScanOutcome.TIMED_OUT to 0), listener.finished)

        discovery.stop() // after a timeout, nothing is released twice
        assertEquals(1, lock.releases)
    }

    @Test
    fun scansCanRunAgainAfterwardsWithAFreshLock() {
        repeat(3) {
            assertTrue(discovery.start())
            clock.advance(BrainDiscovery.SCAN_TIMEOUT_MS)
        }
        assertEquals(3, lock.acquires)
        assertEquals(3, lock.releases)
        assertEquals(3, platform.browseStarts)
        assertEquals(3, listener.finished.size)
    }

    @Test
    fun aBrowseThatCannotStartFailsCleanly() {
        platform.throwOnStart = true
        assertFalse(discovery.start())
        assertFalse(discovery.isScanning)
        assertFalse(lock.held)
        assertEquals(listOf(BrainDiscovery.ScanOutcome.FAILED to 0), listener.finished)
        assertEquals(0, clock.pending)
    }

    @Test
    fun aBrowseFailureReportedLaterAlsoReleasesTheLock() {
        discovery.start()
        platform.browseSink!!.onBrowseFailed("start failed (0)")
        assertFalse(lock.held)
        assertFalse(discovery.isScanning)
        assertEquals(BrainDiscovery.ScanOutcome.FAILED, listener.finished.single().first)
    }

    @Test
    fun aRefusedLockDoesNotStopDiscoveryOrGetReleased() {
        val refusing = FakeLock(refuse = true)
        val d = BrainDiscovery(platform, refusing, clock, listener)
        assertTrue(d.start())
        assertTrue(platform.browsing)
        d.stop()
        assertEquals(0, refusing.releases)
        assertEquals("never released what it was refused", 0, refusing.unbalancedReleases)
    }

    @Test
    fun shutdownStopsAndReleasesThePlatform() {
        discovery.start()
        discovery.shutdown()
        assertFalse(lock.held)
        assertTrue(platform.released)
    }

    // ---- Resolution, deduplication and stale callbacks ------------------------------------

    @Test
    fun aFoundServiceIsResolvedAndReported() {
        discovery.start()
        platform.found("Velvet Brain")
        assertEquals(1, platform.resolves.size)
        platform.answer(0, "192.168.1.50", txt = mapOf("name" to "Den", "auth" to "false"))

        assertEquals(listOf(DiscoveredBrain("Den", "http://192.168.1.50:7420", "192.168.1.50", 7420, false)), listener.brains)
        assertTrue("reporting does not end the scan", discovery.isScanning)
    }

    @Test
    fun otherServiceTypesAndEmptyNamesAreIgnored() {
        discovery.start()
        platform.found("printer", type = "_ipp._tcp.")
        platform.found("")
        assertTrue(platform.resolves.isEmpty())
    }

    @Test
    fun duplicateFindsAreResolvedOnceAndResolvesRunOneAtATime() {
        discovery.start()
        platform.found("Velvet Brain")
        platform.found("Velvet Brain") // once per interface / address family on many TVs
        platform.found("Other Brain")
        assertEquals("serialised: the second waits", 1, platform.resolves.size)

        platform.answer(0, "192.168.1.50")
        assertEquals(2, platform.resolves.size)
        assertEquals("Other Brain", platform.resolves[1].first.name)
        platform.found("Velvet Brain") // still known this scan
        platform.answer(1, "192.168.1.51")
        assertEquals(2, platform.resolves.size)
        assertEquals(listOf("http://192.168.1.50:7420", "http://192.168.1.51:7420"), listener.brains.map { it.url })
    }

    @Test
    fun theSameBrainUnderTwoNamesIsReportedOnce() {
        discovery.start()
        platform.found("Velvet Brain")
        platform.found("Velvet Brain (2)") // a name conflict renamed by the responder
        platform.answer(0, "192.168.1.50")
        platform.answer(1, "192.168.1.50")
        assertEquals(1, listener.brains.size)
    }

    @Test
    fun aLostServiceLeavesTheQueueAndCanBeFoundAgain() {
        discovery.start()
        platform.found("A")
        platform.found("B")
        platform.browseSink!!.onLost(BrainDiscovery.FoundService("B", "_velvet._tcp."))
        platform.answer(0, "192.168.1.50")
        assertEquals("B was dropped from the queue", 1, platform.resolves.size)
        platform.found("B")
        assertEquals(2, platform.resolves.size)
    }

    @Test
    fun aSlowResolveTimesOutIsCancelledAndRetried() {
        discovery.start()
        platform.found("Velvet Brain")
        clock.advance(BrainDiscovery.RESOLVE_TIMEOUT_MS)
        assertEquals(1, platform.resolveCancels)
        assertEquals("not straight back in", 1, platform.resolves.size)
        clock.advance(BrainDiscovery.RESOLVE_RETRY_DELAY_MS)
        assertEquals(2, platform.resolves.size)

        // The first, abandoned resolve answering late changes nothing.
        platform.answer(0, "192.168.1.99")
        assertTrue(listener.brains.isEmpty())
        platform.answer(1, "192.168.1.50")
        assertEquals("http://192.168.1.50:7420", listener.brains.single().url)
    }

    @Test
    fun busyResolvesAreRetriedAFewTimesThenGivenUp() {
        discovery.start()
        platform.found("Velvet Brain")
        repeat(BrainDiscovery.MAX_RESOLVE_ATTEMPTS) { attempt ->
            platform.resolves[attempt].second.onResolveFailed("resolve failed (3)", retryable = true)
            clock.advance(BrainDiscovery.RESOLVE_RETRY_DELAY_MS)
        }
        assertEquals(BrainDiscovery.MAX_RESOLVE_ATTEMPTS, platform.resolves.size)
        // Given up for now, but a fresh onServiceFound may try again.
        platform.found("Velvet Brain")
        assertEquals(BrainDiscovery.MAX_RESOLVE_ATTEMPTS + 1, platform.resolves.size)
    }

    @Test
    fun aHardResolveFailureMovesOnToTheNextService() {
        discovery.start()
        platform.found("Broken")
        platform.found("Working")
        platform.resolves[0].second.onResolveFailed("lost", retryable = false)
        assertEquals("Working", platform.resolves[1].first.name)
        platform.answer(1, "192.168.1.50")
        assertEquals(1, listener.brains.size)
    }

    @Test
    fun callbacksFromAStoppedScanAreIgnored() {
        discovery.start()
        val oldSink = platform.browseSink!!
        platform.found("Velvet Brain")
        val (service, oldResolve) = platform.resolves.single()
        discovery.stop()
        assertEquals("the in-flight resolve is cancelled", 1, platform.resolveCancels)

        oldSink.onFound(BrainDiscovery.FoundService("Late", "_velvet._tcp."))
        oldResolve.onResolved(resolved(service.name, 7420, emptyMap(), "192.168.1.50"))
        oldSink.onBrowseFailed("late")
        assertEquals(1, platform.resolves.size)
        assertTrue(listener.brains.isEmpty())
        assertTrue(listener.finished.isEmpty())

        // Nor do they leak into the next scan.
        discovery.start()
        oldResolve.onResolved(resolved(service.name, 7420, emptyMap(), "192.168.1.50"))
        assertTrue(listener.brains.isEmpty())
    }

    @Test
    fun aListenerThatStopsTheScanFromItsCallbackIsSafe() {
        listener.onDiscovered = { discovery.stop() }
        discovery.start()
        platform.found("A")
        platform.found("B")
        platform.answer(0, "192.168.1.50")
        assertEquals(1, listener.brains.size)
        assertEquals("B is never resolved", 1, platform.resolves.size)
        assertFalse(lock.held)
        assertEquals(1, lock.releases)
        assertEquals(0, clock.pending)
    }

    @Test
    fun theFinishReportsHowManyBrainsTurnedUp() {
        discovery.start()
        platform.found("A")
        platform.answer(0, "192.168.1.50")
        clock.advance(BrainDiscovery.SCAN_TIMEOUT_MS)
        assertEquals(listOf(BrainDiscovery.ScanOutcome.TIMED_OUT to 1), listener.finished)
    }

    // ---- Brain source policy and health replies -------------------------------------------

    @Test
    fun brainSourcesDecideWhetherDiscoveryMayRun() {
        assertEquals(BrainSource.DEFAULT, BrainSource.of(null, null))
        assertEquals(BrainSource.DISCOVERED, BrainSource.of("http://192.168.1.50:7420", "discovered"))
        assertEquals(BrainSource.EXPLICIT, BrainSource.of("http://192.168.1.50:7420", "intent"))
        assertEquals(BrainSource.EXPLICIT, BrainSource.of("http://127.0.0.1:7420", "intent"))
        // Saved before discovery existed: explicit, unless it is the adb-reverse default.
        assertEquals(BrainSource.EXPLICIT, BrainSource.of("http://192.168.1.50:7420", null))
        assertEquals(BrainSource.DEFAULT, BrainSource.of("http://127.0.0.1:7420", null))
        assertEquals(BrainSource.DEFAULT, BrainSource.of("http://localhost:7420", null))
        assertEquals(BrainSource.DEFAULT, BrainSource.of("http://[::1]:7420", null))
        assertFalse(BrainSource.EXPLICIT.mayDiscover)
        assertTrue(BrainSource.DEFAULT.mayDiscover)
        assertTrue(BrainSource.DISCOVERED.mayDiscover)
    }

    @Test
    fun onlyAnOkHealthReplyCountsAsABrain() {
        assertTrue(HealthReplies.isHealthy(true, """{"status":"ok","brain_name":"Den"}"""))
        assertFalse("a missing status is not ok", HealthReplies.isHealthy(true, "{}"))
        assertFalse(HealthReplies.isHealthy(true, """{"status":"starting"}"""))
        assertFalse(HealthReplies.isHealthy(false, """{"status":"ok"}"""))
        assertFalse(HealthReplies.isHealthy(true, "<html>router login</html>"))
        assertFalse(HealthReplies.isHealthy(true, null))
    }

    @Test
    fun aDiscoveredBrainUrlFeedsTheClientAndPlaybackGuardUnchanged() {
        val brain = DiscoveredBrains.from(resolved("Velvet", 7420, emptyMap(), "192.168.1.50"))!!
        assertEquals(brain.url, BrainUrls.normalize(brain.url))
        assertEquals("http://192.168.1.50:7420/health", BrainUrls.resolve(brain.url, "/health"))
        // The brain's own LAN host stays playable even though it is a private address.
        assertNotNull(PlaybackUrlGuard.sanitize("http://192.168.1.50:7420/api/v1/stream/x", brain.url))
    }

    private companion object {
        fun ip(literal: String): InetAddress = InetAddress.getByName(literal) // literals never hit DNS

        fun resolved(name: String, port: Int, txt: Map<String, String?>, vararg addresses: String) =
            BrainDiscovery.ResolvedService(
                name = name,
                addresses = addresses.map { ip(it) },
                port = port,
                txt = txt.mapValues { it.value?.toByteArray() },
            )
    }
}

/**
 * The activity's side of zero-touch discovery: the real [MainActivity] against fake LAN brains
 * (MockWebServer), with a scripted NsdManager standing in for multicast.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], qualifiers = "w960dp-h540dp-land-xhdpi")
class BrainAutoConnectTest {
    private val lanBrain = MockWebServer()
    private val otherBrain = MockWebServer()
    private val requests = CopyOnWriteArrayList<String>()
    @Volatile private var healthReply: () -> MockResponse = { json("""{"status":"ok","brain_name":"Den Brain"}""") }

    private val platform = BrainDiscoveryTest.FakePlatform()
    private val lock = BrainDiscoveryTest.FakeLock()
    private var factoryCalls = 0
    private val originalFactory = MainActivity.discoveryFactory
    private val originalDefault = MainActivity.defaultBrainUrl
    private lateinit var deadUrl: String
    private var controller: ActivityController<MainActivity>? = null

    private fun json(body: String) = MockResponse().setHeader("Content-Type", "application/json").setBody(body)

    private fun dispatcher(tag: String) = object : Dispatcher() {
        private val identity = TestBrainIdentity() // each fake brain proves its own P-256 key

        override fun dispatch(request: RecordedRequest): MockResponse {
            val path = request.path.orEmpty()
            requests += "$tag ${request.method} $path"
            return when (path) {
                "/api/v1/identity/challenge" -> identity.challenge(request.body.readUtf8(), requireAuth = false)
                "/health" -> healthReply()
                "/ws/remote" -> MockResponse().setResponseCode(404)
                "/api/v1/home" -> json(HOME)
                "/movie.mp4" -> MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE)
                else -> json("{}")
            }
        }
    }

    @Before
    fun setUp() {
        ShadowLog.clear()
        lanBrain.dispatcher = dispatcher("lan")
        otherBrain.dispatcher = dispatcher("other")
        lanBrain.start()
        otherBrain.start()
        // A port that certainly refuses: the unconfigured default with no adb reverse.
        deadUrl = MockWebServer().run {
            start()
            url("/").toString().also { shutdown() }
        }
        MainActivity.defaultBrainUrl = { deadUrl }
        MainActivity.discoveryFactory = { _, listener ->
            factoryCalls++
            BrainDiscovery(platform, lock, HandlerScheduler(Handler(Looper.getMainLooper())), listener)
        }
    }

    @After
    fun tearDown() {
        runCatching { controller?.pause()?.stop()?.destroy() }
        MainActivity.discoveryFactory = originalFactory
        MainActivity.defaultBrainUrl = originalDefault
        runCatching { lanBrain.shutdown() }
        runCatching { otherBrain.shutdown() }
        assertEquals("unbalanced multicast lock releases", 0, lock.unbalancedReleases)
    }

    // ---- Helpers --------------------------------------------------------------------------

    private fun boot(intent: Intent = Intent(app(), MainActivity::class.java)): MainActivity {
        controller = Robolectric.buildActivity(MainActivity::class.java, intent).setup()
        return controller!!.get()
    }

    private fun app(): Context = RuntimeEnvironment.getApplication()

    private fun prefs() = app().getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE)

    private fun address(server: MockWebServer): String = InetAddress.getByName(server.hostName).hostAddress!!

    private fun urlOf(server: MockWebServer) = DiscoveredBrains.urlFor(InetAddress.getByName(server.hostName), server.port)!!

    /** Plays NsdManager: finds [name] and resolves it to [server], with TXT `id` when given. */
    private fun advertise(server: MockWebServer, name: String, id: String? = null) {
        val index = platform.resolves.size
        platform.found(name)
        assertEquals("resolve started for $name", index + 1, platform.resolves.size)
        val txt = mapOf("name" to name, "auth" to "false") + (id?.let { mapOf("id" to it) } ?: emptyMap())
        platform.answer(index, address(server), port = server.port, txt = txt)
    }

    private fun await(what: String, condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 15_000
        while (!condition()) {
            check(System.currentTimeMillis() < deadline) { "Timed out waiting for $what; saw $requests; ${stateEvents()}" }
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(20)
        }
        shadowOf(Looper.getMainLooper()).idle()
    }

    private fun idleFor(seconds: Long) = shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(seconds))

    private fun stateEvents(): List<JSONObject> =
        ShadowLog.getLogsForTag(VelvetStateLog.TAG).map { JSONObject(it.msg) }

    private fun events(name: String) = stateEvents().filter { it.getString("event") == name }

    private fun fallback(activity: MainActivity): VelvetFallbackView =
        find(activity.window.decorView) { it is VelvetFallbackView } as VelvetFallbackView

    private fun notice(activity: MainActivity, text: String): Boolean =
        find(activity.window.decorView) { it is TextView && it.visibility == View.VISIBLE && it.text.toString() == text } != null

    private fun find(view: View, match: (View) -> Boolean): View? = when {
        match(view) -> view
        view is ViewGroup -> (0 until view.childCount).firstNotNullOfOrNull { find(view.getChildAt(it), match) }
        else -> null
    }

    private fun awaitFailure(activity: MainActivity) =
        await("the configured brain to fail") { fallback(activity).state.status?.error != null }

    // ---- Tests ----------------------------------------------------------------------------

    @Test
    fun aTvWithNoBrainFindsOneOnTheLanConnectsAndRemembersIt() {
        val activity = boot()
        assertEquals("discovery starts at once when nothing is configured", 1, factoryCalls)
        assertTrue(platform.browsing)
        assertTrue(lock.held)
        awaitFailure(activity)
        assertTrue(notice(activity, "Looking for a Velvet Brain on your network…"))

        advertise(lanBrain, "Den Brain")
        val lanUrl = urlOf(lanBrain)
        await("the LAN brain to be adopted and answer") {
            prefs().getString(MainActivity.PREF_BRAIN_URL, null) == lanUrl &&
                requests.contains("lan GET /api/v1/home") && fallback(activity).state.status?.reachable == true
        }
        assertEquals(BrainSource.DISCOVERED.wire, prefs().getString(MainActivity.PREF_BRAIN_SOURCE, null))
        assertEquals("Den Brain", prefs().getString(MainActivity.PREF_BRAIN_NAME, null))
        assertEquals(lanUrl, fallback(activity).state.brainUrl)
        assertTrue(notice(activity, "Connected to Velvet Brain “Den Brain”"))
        // Health was checked before anything else was asked of it.
        assertEquals("lan GET /health", requests.first { it.startsWith("lan ") })

        assertFalse("scan stopped once connected", platform.browsing)
        assertFalse("multicast lock released", lock.held)
        assertEquals("releases ${stateEvents()}", 1, lock.releases)

        val discovered = events("brain_discovered").single()
        assertEquals("Den Brain", discovered.getString("name"))
        assertEquals(lanUrl, discovered.getString("url"))
        assertEquals(lanBrain.port, discovered.getInt("port"))
        assertFalse(discovered.getBoolean("auth_required"))
        assertTrue(events("brain_probe").single().getBoolean("healthy"))
        assertEquals(lanUrl, events("brain_adopted").single().getString("url"))
        assertEquals(lanUrl, events("brain_connected").last().getString("url"))
        assertEquals("starts ${stateEvents()}", 1, events("discovery_started").size)

        // No rescans once connected.
        idleFor(300)
        assertEquals("browse starts ${stateEvents()} $requests", 1, platform.browseStarts)
    }

    @Test
    fun theRememberedBrainIsUsedNextLaunchWithoutScanning() {
        prefs().edit()
            .putString(MainActivity.PREF_BRAIN_URL, urlOf(lanBrain))
            .putString(MainActivity.PREF_BRAIN_SOURCE, BrainSource.DISCOVERED.wire)
            .putString(MainActivity.PREF_BRAIN_NAME, "Den Brain")
            .commit()
        val activity = boot()
        await("the saved brain to answer") { fallback(activity).state.status?.reachable == true }
        idleFor(30) // socket retries keep getting a 404: an answer, so never a reason to look
        assertEquals("a reachable saved brain never starts discovery ${stateEvents()}", 0, factoryCalls)
        assertFalse(requests.contains("lan GET /health"))
    }

    @Test
    fun aSocketRefusalIsAnAnswerSoItNeverTriggersDiscovery() {
        // Library REST calls hang; the identity handshake and registration answer so the TV
        // gets as far as the socket, which answers with an HTTP 404 instead of an upgrade.
        val socketOnly = MockWebServer().apply {
            val identity = TestBrainIdentity()
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    requests += "socket-only ${request.method} ${request.path}"
                    return when (request.path) {
                        "/api/v1/identity/challenge" -> identity.challenge(request.body.readUtf8(), requireAuth = false)
                        "/api/v1/devices/register" -> json("{}")
                        "/ws/remote" -> MockResponse().setResponseCode(404)
                        else -> MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE)
                    }
                }
            }
            start()
        }
        try {
            prefs().edit()
                .putString(MainActivity.PREF_BRAIN_URL, BrainUrls.normalize(socketOnly.url("/").toString()))
                .putString(MainActivity.PREF_BRAIN_SOURCE, BrainSource.DISCOVERED.wire)
                .commit()
            val activity = boot()
            await("the socket refusal (${fallback(activity).state.status})") {
                fallback(activity).state.status?.error?.contains("101") == true
            }
            assertEquals(true, fallback(activity).state.status?.reachable)
            assertEquals(0, factoryCalls)
        } finally {
            runCatching { socketOnly.shutdown() }
        }
    }

    @Test
    fun anExplicitBrainIsNeverReplacedByDiscovery() {
        val activity = boot(Intent(app(), MainActivity::class.java).putExtra(MainActivity.EXTRA_BRAIN_URL, deadUrl))
        awaitFailure(activity)
        idleFor(60)
        assertEquals(0, factoryCalls)
        assertEquals(BrainSource.EXPLICIT.wire, prefs().getString(MainActivity.PREF_BRAIN_SOURCE, null))
        assertFalse(lock.held)
    }

    @Test
    fun anExplicitIntentStopsAScanInProgress() {
        boot()
        assertTrue(platform.browsing)
        controller!!.newIntent(
            Intent(app(), MainActivity::class.java).putExtra(MainActivity.EXTRA_BRAIN_URL, urlOf(otherBrain)),
        )
        shadowOf(Looper.getMainLooper()).idle()
        assertFalse(platform.browsing)
        assertFalse(lock.held)
        await("the explicit brain to answer") { requests.contains("other GET /api/v1/home") }
        assertEquals(1, platform.browseStarts)
    }

    @Test
    fun brainUrlAutoGoesBackToZeroTouch() {
        val activity = boot(Intent(app(), MainActivity::class.java).putExtra(MainActivity.EXTRA_BRAIN_URL, urlOf(otherBrain)))
        await("the explicit brain to answer") { fallback(activity).state.status?.reachable == true }
        assertEquals(0, factoryCalls)

        controller!!.newIntent(Intent(app(), MainActivity::class.java).putExtra(MainActivity.EXTRA_BRAIN_URL, "auto"))
        shadowOf(Looper.getMainLooper()).idle()
        assertNull(prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertEquals("back on the default, and looking", 1, factoryCalls)
        assertTrue(platform.browsing)
        advertise(lanBrain, "Den Brain")
        await("adoption") { prefs().getString(MainActivity.PREF_BRAIN_URL, null) == urlOf(lanBrain) }
    }

    @Test
    fun aDefaultBrainThatAnswersStopsTheScanAndNothingIsSaved() {
        MainActivity.defaultBrainUrl = { lanBrain.url("/").toString() }
        val activity = boot()
        assertEquals(1, factoryCalls)
        assertEquals("the scan took the lock", 1, lock.acquires)
        await("the default brain to answer") { fallback(activity).state.status?.reachable == true }
        assertFalse(platform.browsing)
        assertFalse(lock.held)
        assertEquals(1, lock.releases)
        assertNull(prefs().getString(MainActivity.PREF_BRAIN_URL, null))
    }

    @Test
    fun aBrainVerifiedBeforeTheDefaultHasFailedWaitsForIt() {
        // A default that hangs rather than refusing: the TV cannot tell yet whether it is up.
        val hanging = hangingServer()
        try {
            MainActivity.defaultBrainUrl = { hanging.url("/").toString() }
            boot()
            advertise(lanBrain, "Den Brain")
            await("the probe") { events("brain_probe").isNotEmpty() }
            assertNull("held until the default fails", prefs().getString(MainActivity.PREF_BRAIN_URL, null))
            hanging.shutdown() // now it fails
            await("adoption after the default fails") {
                prefs().getString(MainActivity.PREF_BRAIN_URL, null) == urlOf(lanBrain)
            }
        } finally {
            runCatching { hanging.shutdown() }
        }
    }

    @Test
    fun aBrainThatFailsItsHealthCheckIsNotAdopted() {
        healthReply = { MockResponse().setResponseCode(503) }
        val activity = boot()
        awaitFailure(activity)
        advertise(lanBrain, "Den Brain")
        await("the probe") { events("brain_probe").isNotEmpty() }
        assertFalse(events("brain_probe").single().getBoolean("healthy"))
        assertNull(prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertTrue("still looking", platform.browsing)
        assertFalse(requests.contains("lan GET /api/v1/home"))
    }

    @Test
    fun anEmptyHealthObjectIsNotABrain() {
        healthReply = { json("{}") }
        val activity = boot()
        awaitFailure(activity)
        advertise(lanBrain, "Den Brain")
        await("the probe") { events("brain_probe").isNotEmpty() }
        val probe = events("brain_probe").single()
        assertFalse(probe.getBoolean("healthy"))
        assertEquals("unhealthy", probe.getString("reason"))
        idleFor(BrainDiscovery.SCAN_TIMEOUT_MS / 1000) // not even held for the end of the scan
        assertNull(prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertFalse(requests.contains("lan GET /api/v1/home"))
    }

    @Test
    fun aDegradedBrainIsNotAdopted() {
        healthReply = { json("""{"status":"degraded","brain_name":"Den Brain"}""") }
        val activity = boot()
        awaitFailure(activity)
        advertise(lanBrain, "Den Brain")
        await("the probe") { events("brain_probe").isNotEmpty() }
        assertFalse(events("brain_probe").single().getBoolean("healthy"))
        idleFor(BrainDiscovery.SCAN_TIMEOUT_MS / 1000)
        assertNull(prefs().getString(MainActivity.PREF_BRAIN_URL, null))
    }

    @Test
    fun aBrainWhoseHealthNamesAnotherBrainIdIsNotAdopted() {
        // The address the mDNS record resolved to now answers as a different brain.
        healthReply = { json("""{"status":"ok","brain_id":"kitchen-9"}""") }
        val activity = boot()
        awaitFailure(activity)
        advertise(lanBrain, "Den Brain", id = "den-1")
        await("the probe") { events("brain_probe").isNotEmpty() }
        val probe = events("brain_probe").single()
        assertFalse(probe.getBoolean("healthy"))
        assertEquals("brain_id_mismatch", probe.getString("reason"))
        assertEquals("kitchen-9", probe.getString("brain_id"))
        idleFor(BrainDiscovery.SCAN_TIMEOUT_MS / 1000)
        assertNull(prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertFalse(requests.contains("lan GET /api/v1/home"))
    }

    @Test
    fun aMatchingBrainIdIsAdoptedAndPinned() {
        healthReply = { json("""{"status":"ok","brain_id":"den-1"}""") }
        val activity = boot()
        awaitFailure(activity)
        advertise(lanBrain, "Den Brain", id = "den-1")
        await("adoption") { prefs().getString(MainActivity.PREF_BRAIN_URL, null) == urlOf(lanBrain) }
        assertEquals("den-1", prefs().getString(MainActivity.PREF_BRAIN_ID, null))
        assertTrue(events("brain_probe").single().isNull("reason"))
    }

    @Test
    fun aBrainIdOnlyHealthReportsIsSavedWithTheBrain() {
        healthReply = { json("""{"status":"ok","brain_id":"abc"}""") }
        val activity = boot()
        awaitFailure(activity)
        advertise(lanBrain, "Den Brain") // an older advertisement with no TXT id
        await("adoption") { prefs().getString(MainActivity.PREF_BRAIN_URL, null) == urlOf(lanBrain) }
        assertEquals("abc", prefs().getString(MainActivity.PREF_BRAIN_ID, null))
    }

    @Test
    fun anAdvertisedIdIsKeptWhenHealthDoesNotReportOne() {
        val activity = boot() // the default reply carries no brain_id: an older brain
        awaitFailure(activity)
        advertise(lanBrain, "Den Brain", id = "den-1")
        await("adoption") { prefs().getString(MainActivity.PREF_BRAIN_URL, null) == urlOf(lanBrain) }
        assertEquals("den-1", prefs().getString(MainActivity.PREF_BRAIN_ID, null))
    }

    @Test
    fun aHealthRedirectIsNotFollowed() {
        // The candidate points /health at a real brain instead of answering for itself.
        val realBrain = MockWebServer().apply {
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    requests += "real ${request.method} ${request.path}"
                    return json("""{"status":"ok"}""")
                }
            }
            start()
        }
        try {
            healthReply = { MockResponse().setResponseCode(302).setHeader("Location", realBrain.url("/health").toString()) }
            val activity = boot()
            awaitFailure(activity)
            advertise(lanBrain, "Den Brain")
            await("the probe") { events("brain_probe").isNotEmpty() }
            assertFalse(events("brain_probe").single().getBoolean("healthy"))
            assertFalse("the redirect was never followed", requests.any { it.startsWith("real ") })
            idleFor(BrainDiscovery.SCAN_TIMEOUT_MS / 1000)
            assertNull(prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        } finally {
            runCatching { realBrain.shutdown() }
        }
    }

    @Test
    fun stoppingTheActivityStopsTheScanAndReleasesTheLock() {
        boot()
        assertTrue(lock.held)
        controller!!.pause().stop()
        assertFalse(platform.browsing)
        assertFalse(lock.held)
        idleFor(600)
        assertEquals("nothing scans in the background", 1, platform.browseStarts)

        controller!!.start()
        assertTrue("scans again in the foreground", platform.browsing)
        assertEquals(2, lock.acquires)
        controller!!.stop().destroy()
        controller = null
        assertFalse(lock.held)
        assertTrue(platform.released)
    }

    @Test
    fun aScanThatFindsNothingTimesOutAndRetriesWithBackoff() {
        val activity = boot()
        awaitFailure(activity)
        idleFor(BrainDiscovery.SCAN_TIMEOUT_MS / 1000)
        assertFalse(platform.browsing)
        assertFalse(lock.held)
        assertEquals("timed_out", events("discovery_finished").single().getString("outcome"))

        idleFor(15)
        assertEquals("first retry after 15 s", 2, platform.browseStarts)
        assertTrue(lock.held)
        idleFor(BrainDiscovery.SCAN_TIMEOUT_MS / 1000)
        idleFor(29)
        assertEquals("then 30 s", 2, platform.browseStarts)
        idleFor(1)
        assertEquals(3, platform.browseStarts)
        assertEquals(platform.browseStarts, lock.acquires)
    }

    /** A brain that accepts connections and never answers, until it is shut down. */
    private fun hangingServer() = MockWebServer().apply {
        dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest) = MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE)
        }
        start()
    }

    @Test
    fun aSavedBrainThatMovedIsRediscoveredByName() {
        val oldLease = hangingServer()
        try {
            prefs().edit()
                .putString(MainActivity.PREF_BRAIN_URL, BrainUrls.normalize(oldLease.url("/").toString()))
                .putString(MainActivity.PREF_BRAIN_SOURCE, BrainSource.DISCOVERED.wire)
                .putString(MainActivity.PREF_BRAIN_NAME, "Den Brain")
                .commit()
            val activity = boot()
            idleFor(2)
            assertEquals("a saved brain gets its chance first", 0, factoryCalls)
            oldLease.shutdown() // the lease moved on
            awaitFailure(activity)
        } finally {
            runCatching { oldLease.shutdown() }
        }
        assertEquals(1, factoryCalls)
        assertTrue(platform.browsing)

        advertise(otherBrain, "Kitchen Brain") // healthy, but not the one this TV knew
        await("the kitchen probe") { events("brain_probe").size == 1 }
        assertEquals(BrainSource.DISCOVERED.wire, prefs().getString(MainActivity.PREF_BRAIN_SOURCE, null))
        assertFalse(prefs().getString(MainActivity.PREF_BRAIN_URL, null) == urlOf(otherBrain))

        advertise(lanBrain, "Den Brain")
        await("the den brain to be adopted") {
            prefs().getString(MainActivity.PREF_BRAIN_URL, null) == urlOf(lanBrain)
        }
        assertEquals("Den Brain", prefs().getString(MainActivity.PREF_BRAIN_NAME, null))
    }

    @Test
    fun aRenamedBrainIsStillTakenWhenTheScanEndsWithNothingBetter() {
        prefs().edit()
            .putString(MainActivity.PREF_BRAIN_URL, BrainUrls.normalize(deadUrl))
            .putString(MainActivity.PREF_BRAIN_SOURCE, BrainSource.DISCOVERED.wire)
            .putString(MainActivity.PREF_BRAIN_NAME, "Den Brain")
            .commit()
        val activity = boot()
        awaitFailure(activity)
        advertise(otherBrain, "Kitchen Brain")
        await("the kitchen probe") { events("brain_probe").isNotEmpty() }
        assertEquals(BrainUrls.normalize(deadUrl), prefs().getString(MainActivity.PREF_BRAIN_URL, null))

        idleFor(BrainDiscovery.SCAN_TIMEOUT_MS / 1000)
        await("adoption at the end of the scan") {
            prefs().getString(MainActivity.PREF_BRAIN_URL, null) == urlOf(otherBrain)
        }
        assertEquals("Kitchen Brain", prefs().getString(MainActivity.PREF_BRAIN_NAME, null))
    }

    @Test
    fun aFeatureThatIsPlayingIsNotInterruptedByAdoption() {
        // The configured brain's host still serves the feature it handed out, but can no longer
        // prove its identity. The playback guard only exempts that exact origin on a LAN, so the
        // stream lives there rather than on another loopback "CDN" the guard would refuse.
        val failing = MockWebServer().apply {
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    requests += "failing ${request.method} ${request.path}"
                    return if (request.path == "/movie.mp4") {
                        MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE)
                    } else {
                        MockResponse().setResponseCode(503)
                    }
                }
            }
            start()
        }
        try {
            MainActivity.defaultBrainUrl = { failing.url("/").toString() }
            playsThroughAdoption(failing.url("/movie.mp4").toString())
        } finally {
            runCatching { controller?.pause()?.stop()?.destroy() }
            controller = null
            runCatching { failing.shutdown() }
        }
    }

    private fun playsThroughAdoption(streamUrl: String) {
        val activity = boot()
        awaitFailure(activity)
        // A feature that is already streaming keeps playing while the brain is away.
        activity.onEngineCommand("""{"cmd":"play_stream","url":"$streamUrl","title":"Film"}""")
        shadowOf(Looper.getMainLooper()).idle()
        assertEquals(VelvetPlaybackController.Mode.MEDIA, activity.playbackMode)

        advertise(otherBrain, "Den Brain")
        await("the probe") { events("brain_probe").isNotEmpty() }
        assertNull("adoption waits for the feature", prefs().getString(MainActivity.PREF_BRAIN_URL, null))
        assertEquals(VelvetPlaybackController.Mode.MEDIA, activity.playbackMode)

        activity.onEngineCommand("""{"cmd":"stop"}""")
        await("adoption after the feature stops") {
            prefs().getString(MainActivity.PREF_BRAIN_URL, null) == urlOf(otherBrain)
        }
    }

    private companion object {
        const val HOME = """{"generated_at":"2026-11-28T00:00:00Z","brain_name":"Den Brain","rails":[]}"""
    }
}

/**
 * The Android adapters against Robolectric's framework: whatever NsdManager does here (there
 * is no multicast in a JVM), discovery must neither crash nor leave the Wi-Fi lock held.
 */
@RunWith(RobolectricTestRunner::class)
class AndroidDiscoveryAdaptersTest {
    private val app: Context get() = RuntimeEnvironment.getApplication()

    @Test
    @Config(sdk = [28])
    fun theMulticastLockIsBalancedAndIdempotent() {
        val lock = WifiMulticastLock(app)
        assertTrue(lock.acquire())
        assertTrue(lock.isHeld)
        assertTrue("a second acquire while held is a no-op", lock.acquire())
        lock.release()
        assertFalse(lock.isHeld)
        lock.release() // an extra release must not under-lock (and throw) the platform lock
        assertFalse(lock.isHeld)
        assertTrue("reusable for the next scan", lock.acquire())
        lock.release()
    }

    @Test
    @Config(sdk = [28])
    fun aFireOs7ScanStartsAndEndsCleanly() = scanEndsCleanly()

    @Test
    @Config(sdk = [34])
    fun anAndroid14ScanStartsAndEndsCleanly() = scanEndsCleanly()

    @Test
    @Config(sdk = [34])
    fun resolvingWithTheApi34CallbackNeverEscapesAsACrash() = resolveIsContained()

    @Test
    @Config(sdk = [28])
    fun resolvingWithTheLegacyResolverNeverEscapesAsACrash() = resolveIsContained()

    private fun scanEndsCleanly() {
        val listener = BrainDiscoveryTest.RecordingListener()
        val lock = WifiMulticastLock(app)
        val main = Handler(Looper.getMainLooper())
        val platform = NsdBrainPlatform(app, main)
        val discovery = BrainDiscovery(platform, lock, HandlerScheduler(main), listener)

        discovery.start()
        shadowOf(Looper.getMainLooper()).idle()
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(BrainDiscovery.SCAN_TIMEOUT_MS))
        assertFalse(discovery.isScanning)
        assertFalse("the lock is released however the scan ended", lock.isHeld)
        assertEquals(1, listener.finished.size)

        // And again, then an explicit stop mid-scan.
        discovery.start()
        discovery.stop()
        assertFalse(lock.isHeld)
        discovery.shutdown()
        discovery.shutdown()
        assertFalse(lock.isHeld)
    }

    private fun resolveIsContained() {
        val platform = NsdBrainPlatform(app)
        val info = android.net.nsd.NsdServiceInfo().apply {
            serviceName = "Velvet Brain"
            serviceType = "_velvet._tcp."
        }
        val sink = object : BrainDiscovery.ResolveSink {
            override fun onResolved(service: BrainDiscovery.ResolvedService) = Unit
            override fun onResolveFailed(reason: String, retryable: Boolean) = Unit
        }
        // BrainDiscovery treats a RuntimeException from resolve() as a failed resolve.
        try {
            platform.resolve(BrainDiscovery.FoundService("Velvet Brain", "_velvet._tcp.", info), sink)
        } catch (_: RuntimeException) {
        }
        platform.cancelResolve()
        platform.cancelResolve()
        platform.release()
        shadowOf(Looper.getMainLooper()).idle()
    }
}
