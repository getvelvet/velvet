package dev.bread.velvet

import android.os.Looper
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
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.TimeUnit

private const val UPDATE_BODY =
    """{"current_version":"0.2.0","latest_version":"9.9.0","update_available":true,"status":"ok",""" +
        """"release_url":"https://github.com/0xBreadguy/velvet/releases/tag/v9.9.0","enabled":true,"install_kind":"tarball"}"""

/** Pure-JVM policy for the About notice payload handed to the engine. */
class BrainUpdateCheckPolicyTest {
    @Test
    fun theEnginePayloadIsTheBrainJsonVerbatimOrEmpty() {
        assertEquals(UPDATE_BODY, BrainUpdateCheck.engineJson(UPDATE_BODY))
        assertEquals(UPDATE_BODY, BrainUpdateCheck.engineJson("\n  $UPDATE_BODY \n"))
        for (junk in listOf(null, "", "   ", "[]", "<html>404</html>", "{truncated")) {
            assertEquals("", BrainUpdateCheck.engineJson(junk))
        }
    }

    @Test
    fun theCheckStaysOffTheColdStartPathWithStrictTimeouts() {
        assertEquals("/api/v1/system/update", BrainUpdateCheck.PATH)
        assertTrue(BrainUpdateCheck.DELAY_MS >= 10_000L)
        assertTrue(BrainUpdateCheck.CALL_TIMEOUT_MS <= 5_000L)
        assertTrue(BrainUpdateCheck.CONNECT_TIMEOUT_MS <= BrainUpdateCheck.CALL_TIMEOUT_MS)
        assertTrue(BrainUpdateCheck.READ_TIMEOUT_MS <= BrainUpdateCheck.CALL_TIMEOUT_MS)
    }
}

/** `fetchUpdateStatus` against a mock Brain: verbatim body, bearer-only-to-Brain, silent failures. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class BrainUpdateFetchTest {
    private val server = MockWebServer()
    private val identity = TestBrainIdentity()
    private val updateRequests = CopyOnWriteArrayList<RecordedRequest>()

    @Volatile private var updateReply: () -> MockResponse = { MockResponse().setBody(UPDATE_BODY) }

    @Before
    fun start() {
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse = when (request.path) {
                "/api/v1/identity/challenge" -> identity.challenge(request.body.readUtf8(), requireAuth = false)
                "/api/v1/devices/register", "/api/v1/home" -> MockResponse().setBody("{}")
                "/ws/remote" -> websocketResponse()
                BrainUpdateCheck.PATH -> {
                    updateRequests += request
                    updateReply()
                }
                else -> MockResponse().setResponseCode(404)
            }
        }
        server.start()
    }

    @After
    fun stop() {
        runCatching { server.shutdown() }
    }

    @Test
    fun handsBackTheBodyVerbatimAndFailsSilentlyWithoutTouchingBrainStatus() {
        val app = RuntimeEnvironment.getApplication()
        val profile = DeviceProfiles.resolve("m", "d", "tv-1", { CodecSupport(false, false, false, false) }, null)
        var ready = false
        val statuses = CopyOnWriteArrayList<VelvetBrainClient.Status>()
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
        client.start(server.url("/").toString().trimEnd('/'))
        await { ready }

        assertEquals(UPDATE_BODY, fetch(client))
        val recorded = updateRequests.single()
        assertEquals("GET", recorded.method)
        assertEquals(BrainUpdateCheck.PATH, recorded.path) // no query: the Brain rejects unknown params

        // 404 (older Brain), 401, and a stalled Brain all come back null and never flip status.
        val before = statuses.size
        for (reply in listOf(
            { MockResponse().setResponseCode(404) },
            { MockResponse().setResponseCode(401) },
            { MockResponse().setBody(UPDATE_BODY).setHeadersDelay(BrainUpdateCheck.CALL_TIMEOUT_MS + 2_000L, TimeUnit.MILLISECONDS) },
        )) {
            updateReply = reply
            assertNull(fetch(client))
        }
        assertFalse(
            "update failures must never mark the Brain unreachable",
            statuses.drop(before).any { !it.reachable || it.error != null },
        )
        client.shutdown()
    }

    private fun fetch(client: VelvetBrainClient): String? {
        var done = false
        var body: String? = null
        client.fetchUpdateStatus {
            body = it
            done = true
        }
        await { done }
        return body
    }

    private fun await(condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 20_000
        while (!condition()) {
            check(System.currentTimeMillis() < deadline) { "Timed out" }
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(10)
        }
    }
}
