package tv.getvelvet

import android.content.Intent
import android.opengl.GLSurfaceView
import android.os.Looper
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.time.Duration
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicReference

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], qualifiers = "w960dp-h540dp-land-xhdpi")
class PerformanceOptimizationTest {

    // ---- Cold-start network deduplication -------------------------------------------------

    @Test
    fun brainClientDoesNotDoubleFireColdStartRequestsOnInitialWebSocketOpen() {
        val server = MockWebServer()
        val requests = CopyOnWriteArrayList<String>()
        val sockets = CopyOnWriteArrayList<WebSocket>()
        val openCount = AtomicInteger(0)
        val identity = TestBrainIdentity()

        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                if (path.startsWith("/api/v1/profiles?")) return MockResponse().setResponseCode(404)
                // PR #11: every session (cold start and reconnect) first verifies the P-256 key.
                if (path == "/api/v1/identity/challenge") {
                    return identity.challenge(request.body.readUtf8(), requireAuth = false)
                }
                if (path == "/ws/remote") {
                    return MockResponse().withWebSocketUpgrade(object : WebSocketListener() {
                        override fun onOpen(webSocket: WebSocket, response: Response) {
                            sockets += webSocket
                        }

                        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                            webSocket.close(1000, null)
                        }
                    })
                }
                requests += "${request.method} $path"
                return when (path) {
                    "/api/v1/home" -> MockResponse().setBody("""{"brain_name":"B","rails":[]}""")
                    "/api/v1/pairing" -> MockResponse().setBody("""{"pair_code":"123456","remote_url":"http://x"}""")
                    else -> MockResponse().setBody("{}")
                }
            }
        }
        server.start()
        val app = RuntimeEnvironment.getApplication()
        val profile = DeviceProfiles.resolve("AFTDCT31", "mantis", "tv-1", { CodecSupport(true, true, true, true) })
        val client = VelvetBrainClient(
            app.cacheDir,
            app.filesDir,
            profile,
            object : VelvetBrainClient.Listener {
                override fun onHome(json: String, home: JSONObject, cached: Boolean) = Unit
                override fun onStatus(status: VelvetBrainClient.Status) = Unit
                override fun onPairing(info: JSONObject) = Unit
                override fun onRemoteCommand(command: RemoteCommand) = Unit
                override fun onRemoteConnected() {
                    openCount.incrementAndGet()
                }
            },
        )

        fun await(condition: () -> Boolean) {
            val deadline = System.currentTimeMillis() + 15_000
            while (!condition()) {
                check(System.currentTimeMillis() < deadline) { "Timed out; requests=$requests opens=${openCount.get()}" }
                shadowOf(Looper.getMainLooper()).idle()
                Thread.sleep(20)
            }
            shadowOf(Looper.getMainLooper()).idle()
        }

        try {
            client.start(server.url("/").toString().trimEnd('/'))
            await {
                openCount.get() == 1 &&
                    requests.contains("GET /api/v1/home") &&
                    requests.contains("GET /api/v1/pairing") &&
                    requests.contains("POST /api/v1/devices/register")
            }
            // Give any stray duplicate requests a chance to arrive.
            repeat(10) {
                shadowOf(Looper.getMainLooper()).idle()
                Thread.sleep(15)
            }
            assertEquals(1, requests.count { it == "GET /api/v1/home" })
            assertEquals(1, requests.count { it == "GET /api/v1/pairing" })
            assertEquals(1, requests.count { it == "POST /api/v1/devices/register" })

            // Drop the socket and let backoff reconnect -> reconnect MUST re-sync all 3 endpoints!
            sockets.first().close(1001, "drop")
            await { sockets.size == 1 && openCount.get() == 1 }
            // Advance main looper past the 1s socket retry backoff.
            repeat(5) {
                shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(500))
                Thread.sleep(20)
            }
            await {
                openCount.get() == 2 &&
                    requests.count { it == "GET /api/v1/home" } == 2 &&
                    requests.count { it == "GET /api/v1/pairing" } == 2 &&
                    requests.count { it == "POST /api/v1/devices/register" } == 2
            }
        } finally {
            client.shutdown()
            sockets.forEach { it.close(1000, null) }
            runCatching { server.shutdown() }
        }
    }

    // ---- VelvetEngineView dirty-mode scheduling -------------------------------------------

    @Test
    fun engineViewUsesDirtyRenderModeAndRequestsRenderOnWork() {
        val ctx = RuntimeEnvironment.getApplication()
        val view = VelvetEngineView(
            ctx,
            object : VelvetEngineView.Listener {
                override fun onEngineCommand(json: String) = Unit
                override fun onEngineRecreated() = Unit
                override fun onEngineFailed(reason: String) = Unit
            },
        )
        assertEquals(GLSurfaceView.RENDERMODE_WHEN_DIRTY, view.renderMode)

        var requests = 0
        view.renderRequester = { requests++ }

        view.sendDpad(DpadAction.RIGHT)
        assertEquals(1, requests)

        view.setHomeJson("""{"rails":[]}""")
        assertEquals(2, requests)

        view.setFeedJson("""{"items":[]}""", append = false, gen = 1)
        assertEquals(3, requests)

        view.setSeriesJson("""{"episodes":[]}""")
        assertEquals(4, requests)

        view.setSubtitleSettings("cinema", "large", "velvet")
        assertEquals(5, requests)
        // Identical settings do not trigger a redundant render.
        view.setSubtitleSettings("cinema", "large", "velvet")
        assertEquals(5, requests)

        val state = VelvetEngineView.PlaybackState(true, false, 1f, 100f, "Film", "4K")
        view.setPlaybackState(state)
        assertEquals(6, requests)
        view.setPlaybackState(state)
        assertEquals(6, requests)

        // While playing media, background texture upload should NOT wake the GL overlay.
        var released = false
        val pool = DirectBufferPool()
        val buf = pool.acquire(16)
        val art = DecodedArt(2, 2, buf, 16, ArtVariant.POSTER) { released = true }
        view.uploadTexture("/api/v1/artwork/poster/a.webp", art, priority = false)
        assertEquals(6, requests)

        // Returning to browse wakes render, and subsequent browse texture uploads wake render.
        view.setPlaybackState(VelvetEngineView.PlaybackState(false, false, 0f, 0f, "", ""))
        assertEquals(7, requests)
        view.uploadTexture("/api/v1/artwork/poster/b.webp", DecodedArt(1, 1, ByteArray(4)), priority = true)
        assertEquals(8, requests)

        // PR #7/#9 sticky state must wake a dirty-mode frame too, or a preset or Settings change
        // would sit unapplied until the next unrelated input.
        view.setNavSound("velvet_felt")
        assertEquals(9, requests)
        view.setNavSound("velvet_felt")
        assertEquals(9, requests)
        view.setSettingsJson("""{"nav_sound":"velvet_felt"}""")
        assertEquals(10, requests)
        view.setSettingsJson("""{"nav_sound":"velvet_felt"}""")
        assertEquals(10, requests)

        // Destroying releases queued direct buffers and stops future render requests.
        view.destroyEngine()
        assertTrue("Queued direct buffer must be released on destroyEngine()", released)
        view.sendDpad(DpadAction.LEFT)
        assertEquals(10, requests)
    }

    @Test
    fun videoSurfaceIsGoneWhileIdleAndVisibleDuringPlayback() {
        val server = MockWebServer()
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                if (path == "/ws/remote") return MockResponse().setResponseCode(404)
                return MockResponse().setBody("{}")
            }
        }
        server.start()
        val controller = Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
        ).setup()
        try {
            val activity = controller.get()
            val surface = findSurface(activity.window.decorView) ?: error("No video SurfaceView found")
            assertEquals("videoSurface should be GONE in Mode.IDLE", View.GONE, surface.visibility)

            activity.onEngineCommand("""{"cmd":"play_trailer","url":"${server.url("/t.mp4")}","muted":true}""")
            assertEquals("videoSurface should become VISIBLE on prepare", View.VISIBLE, surface.visibility)

            activity.onEngineCommand("""{"cmd":"stop_trailer"}""")
            assertEquals("videoSurface should return to GONE on stop", View.GONE, surface.visibility)
        } finally {
            runCatching { controller.pause().stop().destroy() }
            runCatching { server.shutdown() }
        }
    }

    @Test
    fun cachedHomeWaitsForTheVerifiedBrainAndItsSelectedViewer() {
        val app = RuntimeEnvironment.getApplication()
        val stateDir = java.io.File(app.filesDir, "preload-home-test-${System.nanoTime()}").apply { mkdirs() }
        val identity = TestBrainIdentity()
        fun catalog(name: String) = """{"brain_name":"$name","rails":[
            {"id":"newly_ready_movies","title":"Newly Ready","items":[{"id":"movie:1"}]},
            {"id":"newly_ready_tv","title":"Newly Ready","items":[{"id":"series:2"}]},
            {"id":"r1","title":"Popular","items":[]},
            {"id":"newly_ready_anime","title":"Newly Ready","items":[{"id":"al:3"}]}
        ]}"""
        fun railIds(home: JSONObject) = home.getJSONArray("rails").objects().map { it.getString("id") }
        val live = CountDownLatch(1)
        val server = MockWebServer()
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse = when (request.requestUrl?.encodedPath) {
                "/api/v1/identity/challenge" -> identity.challenge(request.body.readUtf8(), requireAuth = false)
                "/api/v1/profiles" -> MockResponse().setBody(
                    """{"active_id":"viewer:sam","default_id":"household","profiles":[{"id":"viewer:sam","name":"Sam"}]}""",
                )
                "/api/v1/home" -> {
                    live.await(15, TimeUnit.SECONDS)
                    MockResponse().setBody(catalog("Live"))
                }
                "/ws/remote" -> websocketResponse()
                else -> MockResponse().setBody("{}")
            }
        }
        server.start()
        val url = server.url("/").toString().trimEnd('/')
        val nonce = BrainIdentity.nonce()
        val key = BrainIdentity.verify(nonce, identity.proof(nonce, false)).fingerprint
        val scope = ViewerScope(url, key, "tv-1", "viewer:sam")
        java.io.File(stateDir, "home-${url.hashCode().toUInt()}.json").writeText("""{"brain_name":"Unscoped","rails":[]}""")
        val cacheFile = java.io.File(stateDir, "home-${scope.cacheKey}.json")
        cacheFile.writeText(catalog("Warm"))

        val delivered = CopyOnWriteArrayList<Pair<String, Boolean>>()
        val engineRails = mutableListOf<List<String>>()
        val catalogRails = mutableListOf<List<String>>()
        val profile = DeviceProfiles.resolve("AFTDCT31", "mantis", "tv-1", { CodecSupport(true, true, true, true) })
        val client = VelvetBrainClient(
            app.cacheDir,
            stateDir,
            profile,
            object : VelvetBrainClient.Listener {
                override fun onHome(json: String, home: JSONObject, cached: Boolean) {
                    engineRails.add(railIds(JSONObject(json)))
                    catalogRails.add(railIds(home))
                    delivered += home.getString("brain_name") to cached
                }
                override fun onStatus(status: VelvetBrainClient.Status) = Unit
                override fun onPairing(info: JSONObject) = Unit
                override fun onRemoteCommand(command: RemoteCommand) = Unit
                override fun onRemoteConnected() = Unit
            },
        )
        try {
            client.start(url)
            assertTrue(delivered.isEmpty())
            val deadline = System.currentTimeMillis() + 10_000
            fun waitForHome(condition: () -> Boolean) {
                while (!condition()) {
                    check(System.currentTimeMillis() < deadline) { "Timed out waiting for the selected viewer's Home" }
                    shadowOf(Looper.getMainLooper()).idle()
                    Thread.sleep(10)
                }
            }
            waitForHome { delivered.isNotEmpty() }
            assertEquals(listOf("Warm" to true), delivered.toList())
            assertEquals(listOf("r1"), engineRails.single())
            live.countDown()
            waitForHome { delivered.size >= 2 && JSONObject(cacheFile.readText()).getString("brain_name") == "Live" }
            assertEquals("Live" to false, delivered.last())
            assertEquals(railIds(JSONObject(catalog("Live"))), engineRails.last())
            assertEquals(engineRails, catalogRails)
            assertEquals(listOf("r1"), railIds(JSONObject(cacheFile.readText())))
        } finally {
            live.countDown()
            client.shutdown()
            runCatching { server.shutdown() }
            stateDir.deleteRecursively()
        }
    }

    @Test
    fun sameViewerPolicyRevChangeInvalidatesWarmHomeCacheAndReloadsWithoutLeavingViewer() {
        val identity = TestBrainIdentity()
        val requests = CopyOnWriteArrayList<String>()
        val sockets = CopyOnWriteArrayList<WebSocket>()
        val openCount = AtomicInteger(0)
        val contentPolicyChanges = AtomicInteger(0)
        val viewerLeaves = AtomicInteger(0)
        val kidRev = AtomicInteger(1)
        val kidName = AtomicReference("Robin")
        val kidCeiling = AtomicReference<String?>("pg")
        val homeTag = AtomicReference("pg-home")

        val server = MockWebServer()
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path?.substringBefore('?') ?: ""
                if (path == "/api/v1/identity/challenge") {
                    return identity.challenge(request.body.readUtf8(), requireAuth = false)
                }
                if (path == "/ws/remote") {
                    return MockResponse().withWebSocketUpgrade(object : WebSocketListener() {
                        override fun onOpen(webSocket: WebSocket, response: Response) {
                            sockets += webSocket
                        }

                        override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                            webSocket.close(1000, null)
                        }
                    })
                }
                requests += "${request.method} $path"
                return when (path) {
                    "/api/v1/profiles" -> {
                        val ceiling = kidCeiling.get()
                        val ceilingJson = ceiling?.let { "\"$it\"" } ?: "null"
                        MockResponse().setBody(
                            """{"active_id":"profile:kid","default_id":"profile:kid","active_restricted":${ceiling != null},"profiles":[
                                {"id":"household","name":"Everyone","policy_rev":0},
                                {"id":"profile:kid","name":"${kidName.get()}","is_kids":${ceiling != null},"max_maturity":$ceilingJson,"policy_rev":${kidRev.get()}},
                                {"id":"guest","name":"Guest"}
                            ]}""",
                        )
                    }
                    "/api/v1/home" -> MockResponse().setBody("""{"brain_name":"${homeTag.get()}","rails":[]}""")
                    "/api/v1/pairing" -> MockResponse().setBody("""{"pair_code":"123456","remote_url":"http://x"}""")
                    else -> MockResponse().setBody("{}")
                }
            }
        }
        server.start()
        val app = RuntimeEnvironment.getApplication()
        val stateDir = java.io.File(app.filesDir, "policy-home-test-${System.nanoTime()}").apply { mkdirs() }
        val profile = DeviceProfiles.resolve("AFTDCT31", "mantis", "tv-policy", { CodecSupport(true, true, true, true) })
        val latestHome = AtomicReference("")
        val client = VelvetBrainClient(
            app.cacheDir,
            stateDir,
            profile,
            object : VelvetBrainClient.Listener {
                override fun onHome(json: String, home: JSONObject, cached: Boolean) {
                    if (!cached) latestHome.set(home.optString("brain_name"))
                }
                override fun onStatus(status: VelvetBrainClient.Status) = Unit
                override fun onPairing(info: JSONObject) = Unit
                override fun onViewerLeaving() {
                    viewerLeaves.incrementAndGet()
                }
                override fun onContentPolicyChanged() {
                    contentPolicyChanges.incrementAndGet()
                }
                override fun onRemoteCommand(command: RemoteCommand) = Unit
                override fun onRemoteConnected() {
                    openCount.incrementAndGet()
                }
            },
        )

        fun await(condition: () -> Boolean) {
            val deadline = System.currentTimeMillis() + 15_000
            while (!condition()) {
                check(System.currentTimeMillis() < deadline) {
                    "Timed out; requests=$requests changes=${contentPolicyChanges.get()} home=${latestHome.get()}"
                }
                shadowOf(Looper.getMainLooper()).idle()
                Thread.sleep(20)
            }
            shadowOf(Looper.getMainLooper()).idle()
        }

        fun cachedHomeText(): String? {
            val key = client.viewer?.cacheKey ?: return null
            val file = java.io.File(stateDir, "home-$key.json")
            return if (file.isFile) file.readText() else null
        }

        try {
            client.start(server.url("/").toString().trimEnd('/'))
            await { openCount.get() == 1 && latestHome.get() == "pg-home" && cachedHomeText()?.contains("pg-home") == true }
            val homeCountInitial = requests.count { it == "GET /api/v1/home" }
            val profilesCountInitial = requests.count { it == "GET /api/v1/profiles" }
            val savedRevInitial = client.savedRevision

            // Unrelated name/avatar edit keeps policy_rev=1: no invalidation or Home reload.
            kidName.set("Robyn")
            client.onProfilesChanged()
            await { requests.count { it == "GET /api/v1/profiles" } > profilesCountInitial }
            repeat(5) {
                shadowOf(Looper.getMainLooper()).idle()
                Thread.sleep(15)
            }
            assertEquals(0, contentPolicyChanges.get())
            assertEquals(homeCountInitial, requests.count { it == "GET /api/v1/home" })
            assertEquals(savedRevInitial, client.savedRevision)
            assertTrue(cachedHomeText()?.contains("pg-home") == true)

            // Restricted -> restricted policy_rev bump (1 -> 2): invalidates warm cache and reloads Home without leaving viewer.
            kidCeiling.set("g")
            homeTag.set("g-home")
            kidRev.set(2)
            client.onProfilesChanged()
            await { contentPolicyChanges.get() == 1 && latestHome.get() == "g-home" && cachedHomeText()?.contains("g-home") == true }
            assertEquals(homeCountInitial + 1, requests.count { it == "GET /api/v1/home" })
            assertEquals(savedRevInitial + 1, client.savedRevision)
            assertEquals(0, viewerLeaves.get())

            // Loosening policy_rev bump (2 -> 3): invalidates warm cache and reloads Home again.
            kidCeiling.set(null)
            homeTag.set("open-home")
            kidRev.set(3)
            client.onProfilesChanged()
            await { contentPolicyChanges.get() == 2 && latestHome.get() == "open-home" && cachedHomeText()?.contains("open-home") == true }
            assertEquals(homeCountInitial + 2, requests.count { it == "GET /api/v1/home" })
            assertEquals(savedRevInitial + 2, client.savedRevision)
            assertEquals(0, viewerLeaves.get())
        } finally {
            sockets.forEach { it.close(1000, null) }
            client.shutdown()
            shadowOf(Looper.getMainLooper()).idle()
            runCatching { server.shutdown() }
            stateDir.deleteRecursively()
        }
    }

    private fun findSurface(view: View): SurfaceView? = when (view) {
        is SurfaceView -> if (view is VelvetEngineView) null else view
        is ViewGroup -> (0 until view.childCount).firstNotNullOfOrNull { findSurface(view.getChildAt(it)) }
        else -> null
    }
}

/** Pure-JVM render-policy, playback buffer, and payload non-mutation tests (no Robolectric). */
class EngineRenderPolicyTest {
    @Test
    fun slowTickStatusKeepsWallTimeWithoutFullRateFrames() {
        val lowRate = EngineRenderPolicy.STATUS_LOW_RATE
        assertTrue(EngineRenderPolicy.wantsLowRateFrames(lowRate))
        assertFalse(EngineRenderPolicy.wantsLowRateFrames(EngineRenderPolicy.LEGACY_STATUS))
        // A slow-tick status alone never asks for the next full-rate frame.
        assertFalse(EngineRenderPolicy.shouldRequestNextFrame(lowRate, false, false))
        // The real elapsed time (up to 1 s) reaches the engine at any rate: it clamps its own
        // animation steps, and its countdowns keep wall time through a hitch.
        assertEquals(1.0f, EngineRenderPolicy.MAX_FRAME_DELTA_SECS)
        assertTrue(EngineRenderPolicy.LOW_RATE_FRAME_MS in 200L..500L)
    }

    @Test
    fun engineRenderPolicyStopsRendersWhenIdleOrTransparentIdle() {
        assertTrue(EngineRenderPolicy.shouldPollCommands(EngineRenderPolicy.LEGACY_STATUS))
        assertFalse(EngineRenderPolicy.isTransparentIdle(EngineRenderPolicy.LEGACY_STATUS))
        assertTrue(EngineRenderPolicy.shouldRequestNextFrame(EngineRenderPolicy.LEGACY_STATUS, false, false))

        assertFalse(EngineRenderPolicy.shouldPollCommands(0))
        assertFalse(EngineRenderPolicy.shouldRequestNextFrame(0, false, false))
        assertTrue(EngineRenderPolicy.shouldRequestNextFrame(0, false, true))
        assertTrue(EngineRenderPolicy.shouldRequestNextFrame(0, true, false))

        assertFalse(EngineRenderPolicy.shouldPollCommands(EngineRenderPolicy.STATUS_NEEDS_NEXT_FRAME))
        assertTrue(EngineRenderPolicy.shouldRequestNextFrame(EngineRenderPolicy.STATUS_NEEDS_NEXT_FRAME, false, false))

        val transparent = EngineRenderPolicy.STATUS_TRANSPARENT_IDLE
        assertTrue(EngineRenderPolicy.isTransparentIdle(transparent))
        assertFalse(EngineRenderPolicy.shouldPollCommands(transparent))
        assertFalse(EngineRenderPolicy.shouldRequestNextFrame(transparent, false, true))
        assertTrue(EngineRenderPolicy.shouldRequestNextFrame(transparent, true, false))
    }

    @Test
    fun playbackBufferCappedAt40MiBOnLowRamAnd32BitFireTv() {
        assertEquals(
            VelvetPlaybackController.LOW_RAM_MAX_BUFFER_BYTES,
            VelvetPlaybackController.selectMaxBufferBytes("AFTDCT31", true, false, 1_700L * 1024 * 1024),
        )
        assertEquals(
            VelvetPlaybackController.LOW_RAM_MAX_BUFFER_BYTES,
            VelvetPlaybackController.selectMaxBufferBytes("GenericTV", true, false, 4_000L * 1024 * 1024),
        )
        assertEquals(
            VelvetPlaybackController.MAX_BUFFER_BYTES,
            VelvetPlaybackController.selectMaxBufferBytes("ShieldTV", false, false, 4_000L * 1024 * 1024),
        )
    }

    @Test
    fun prepareForEngineFromJsonObjectDoesNotMutateOriginalPayload() {
        val candidates = JSONArray()
        for (i in 0 until 50) candidates.put(JSONObject().put("id", "c$i"))
        val root = JSONObject().put("auto_play", JSONObject().put("id", "c0")).put("candidates", candidates)

        val prepared = JSONObject(StreamPayloads.prepareForEngine(root))
        assertEquals(36, prepared.getJSONArray("candidates").length())
        assertEquals("velvet-stream:c0", prepared.getJSONObject("auto_play").getString("direct_url"))
        assertEquals(50, root.getJSONArray("candidates").length())
        assertNull(root.getJSONObject("auto_play").str("direct_url"))
    }

    @Test
    fun codecSupportBitmaskRoundTripsAllCapabilities() {
        val samples = listOf(
            CodecSupport(hevc = false, av1 = false, dolbyVision = false, hdr10 = false, hi10pHw = false),
            CodecSupport(hevc = true, av1 = false, dolbyVision = true, hdr10 = true, hi10pHw = false),
            CodecSupport(hevc = true, av1 = true, dolbyVision = true, hdr10 = true, hi10pHw = true),
            CodecSupport(hevc = false, av1 = true, dolbyVision = false, hdr10 = false, hi10pHw = true),
        )
        for (sample in samples) {
            assertEquals(sample, DeviceProfiles.decodeCodecSupport(DeviceProfiles.encodeCodecSupport(sample)))
        }
    }
}
