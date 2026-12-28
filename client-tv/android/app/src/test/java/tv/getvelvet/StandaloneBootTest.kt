package tv.getvelvet

import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Canvas
import android.os.Looper
import android.view.KeyEvent
import android.view.View
import android.view.ViewGroup
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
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
import org.robolectric.annotation.GraphicsMode
import java.io.File
import java.util.concurrent.CopyOnWriteArrayList

/**
 * Boots the real activity at Fire OS 6 and 7 API levels and API 35 with no native engine, against a fake
 * brain: the standalone path an APK takes before libvelvet_engine.so is copied in.
 * Frames of the fallback canvas are written to build/reports/velvet-frames/.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [25, 28, 35], qualifiers = "w960dp-h540dp-land-xhdpi")
class StandaloneBootTest {
    private val server = MockWebServer()
    private val identity = TestBrainIdentity()
    private val requests = CopyOnWriteArrayList<Pair<String, String>>()
    private val socketMessages = CopyOnWriteArrayList<JSONObject>()
    @Volatile private var tvSocket: WebSocket? = null

    @Before
    fun startBrain() {
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                if (path.startsWith("/api/v1/profiles?")) return MockResponse().setResponseCode(404)
                if (path == "/ws/remote") {
                    return MockResponse().withWebSocketUpgrade(object : WebSocketListener() {
                        override fun onOpen(webSocket: WebSocket, response: Response) {
                            tvSocket = webSocket
                        }

                        override fun onMessage(webSocket: WebSocket, text: String) {
                            socketMessages += JSONObject(text)
                        }
                    })
                }
                if (path == "/api/v1/identity/challenge") {
                    return identity.challenge(request.body.readUtf8(), requireAuth = false)
                }
                requests += "${request.method} $path" to request.body.readUtf8()
                return when {
                    path == "/api/v1/home" -> json(HOME)
                    path == "/api/v1/pairing" -> json(PAIRING)
                    path == "/api/v1/streams/resolve" -> json(RESOLVE)
                    // Fails on purpose: Robolectric has no decoders to play a real stream.
                    path == "/api/v1/streams/play" -> MockResponse().setResponseCode(502)
                    else -> json("{}")
                }
            }
        }
        server.start()
    }

    @After
    fun stopBrain() {
        tvSocket?.close(1000, null)
        runCatching { server.shutdown() }
    }

    private fun json(body: String) = MockResponse().setHeader("Content-Type", "application/json").setBody(body)

    private fun await(what: String, condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 15_000
        while (!condition()) {
            check(System.currentTimeMillis() < deadline) { "Timed out waiting for $what; saw ${requests.map { it.first }}" }
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(20)
        }
        shadowOf(Looper.getMainLooper()).idle()
    }

    private fun body(request: String) = JSONObject(requests.first { it.first == request }.second)

    @Test
    fun bootsWithoutTheEngineThenPairsAndObeysThePhoneRemote() {
        val intent = Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
            .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString())
        val controller = Robolectric.buildActivity(MainActivity::class.java, intent).setup()
        val activity = controller.get()
        val fallback = find(activity.window.decorView) ?: error("fallback canvas not shown")

        await("boot traffic") {
            requests.any { it.first == "GET /api/v1/home" } &&
                requests.any { it.first == "GET /api/v1/pairing" } &&
                requests.any { it.first == "POST /api/v1/devices/register" } &&
                socketMessages.any { it.optString("type") == "device_state" } &&
                fallback.state.library != null && fallback.state.pairCode != null &&
                fallback.state.status?.socketOpen == true
        }
        val profile = body("POST /api/v1/devices/register")
        val deviceId = profile.getString("device_id")
        assertEquals("register_device", socketMessages.first().getString("type"))
        assertEquals("1 rail · 1 title", fallback.state.library)
        snapshot(fallback, "fallback-idle.png")

        // A physical key reaches the shared input path.
        activity.dispatchKeyEvent(KeyEvent(KeyEvent.ACTION_DOWN, KeyEvent.KEYCODE_DPAD_LEFT))
        assertEquals("left", fallback.state.lastInput)

        // The phone remote starts a title: resolve, then debrid-resolve the chosen candidate.
        tvSocket!!.send("""{"type":"play_media","target_device_id":"$deviceId","media_id":"movie:42","season":null,"episode":null,"stream_id":null}""")
        await("streams/play") { requests.any { it.first == "POST /api/v1/streams/play" } }

        val resolve = body("POST /api/v1/streams/resolve")
        assertEquals("movie:42", resolve.getString("media_id"))
        assertEquals("A Very Long Film Title", resolve.getString("title"))
        assertEquals(deviceId, resolve.getString("device_id"))
        val play = body("POST /api/v1/streams/play")
        assertEquals("c1", play.getString("stream_id"))
        assertEquals("abc", play.getString("info_hash"))
        assertEquals(2, play.getInt("file_idx"))

        controller.pause().stop().destroy()
    }

    @Test
    fun anUnreachableBrainStillBootsToTheStatusCanvas() {
        val deadUrl = server.url("/").toString()
        server.shutdown()
        val intent = Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
            .putExtra(MainActivity.EXTRA_BRAIN_URL, deadUrl)
        val controller = Robolectric.buildActivity(MainActivity::class.java, intent).setup()
        val fallback = find(controller.get().window.decorView)!!
        await("a connection error") { fallback.state.status?.error != null }
        assertTrue(fallback.state.status?.reachable == false)
        snapshot(fallback, "fallback-unreachable.png")
        controller.pause().stop().destroy()
    }

    private fun find(view: View): VelvetFallbackView? = when (view) {
        is VelvetFallbackView -> view
        is ViewGroup -> (0 until view.childCount).firstNotNullOfOrNull { find(view.getChildAt(it)) }
        else -> null
    }

    private fun snapshot(view: View, name: String) {
        if (System.getProperty("velvet.dumpRenders") != "true") return
        val bitmap = Bitmap.createBitmap(1920, 1080, Bitmap.Config.ARGB_8888)
        view.measure(
            View.MeasureSpec.makeMeasureSpec(1920, View.MeasureSpec.EXACTLY),
            View.MeasureSpec.makeMeasureSpec(1080, View.MeasureSpec.EXACTLY),
        )
        view.layout(0, 0, 1920, 1080)
        view.draw(Canvas(bitmap))
        val directory = File("build/reports/velvet-frames").apply { mkdirs() }
        File(directory, name).outputStream().use { bitmap.compress(Bitmap.CompressFormat.PNG, 100, it) }
    }

    private companion object {
        const val HOME = """{"generated_at":"2026-11-28T00:00:00Z","brain_name":"Test Brain","rails":[
          {"id":"trending","section":"movies","title":"Trending","card_style":"poster","items":[
            {"id":"movie:42","ids":{"tmdb":42,"imdb":null,"trakt":null},"kind":"movie",
             "title":"A Very Long Film Title","year":2026,"overview":"","genres":[],"progress":null}]}]}"""
        const val PAIRING = """{"brain_name":"Test Brain",
          "lan_url":"http://192.168.1.50:7420","tailscale_url":null,"pair_code":"K7QX-42",
          "remote_url":"http://192.168.1.50:7420/remote"}"""
        const val RESOLVE = """{"elapsed_ms":300,"candidates":[],"auto_play":
          {"id":"c1","provider":"torrentio","debrid_provider":"premiumize","raw_title":"x","filename":null,
           "info_hash":"abc","file_idx":2,"direct_url":null,"size_bytes":1,"seeders":1,"cached":true,
           "parsed":{"resolution":2160,"codec":"HEVC","hdr":"DV","audio":"AC3","channels":"5.1","is_remux":false,"is_webdl":true,"is_cam":false},
           "score":1,"optical_badge":"optical_native"}}"""
    }
}
