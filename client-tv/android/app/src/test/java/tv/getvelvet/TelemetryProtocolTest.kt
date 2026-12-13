package tv.getvelvet

import android.content.Intent
import android.os.Looper
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okhttp3.mockwebserver.SocketPolicy
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNotSame
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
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
import java.time.Duration
import java.time.Instant
import java.util.concurrent.CopyOnWriteArrayList

/** `velvet_proto::DeviceTelemetry` on the wire, and how the player fills it in. */
class TelemetryProtocolTest {
    private val canonicalAt = Instant.parse("2026-11-28T18:00:00Z").toEpochMilli()

    private val canonical = PlaybackTelemetry(
        videoCodec = "video/hevc",
        audioCodec = "audio/ac3",
        audioOutput = "optical_spdif",
        width = 3840,
        height = 2160,
        droppedFrames = 0,
        lastError = null,
        updatedAtMs = canonicalAt,
    )

    // ---- Wire format ----------------------------------------------------------------------

    @Test
    fun serialisesExactlyTheCanonicalExample() {
        val expected = JSONObject(
            """{"video_codec":"video/hevc","audio_codec":"audio/ac3","audio_output":"optical_spdif",
               "width":3840,"height":2160,"dropped_frames":0,"last_error":null,
               "updated_at":"2026-11-28T18:00:00Z"}""",
        )
        val actual = canonical.toJson()
        assertEquals(expected.keySet(), actual.keySet())
        // Compared as JSON text: org.json may box 0 as Integer on one side and Long on the other.
        for (key in expected.keySet()) assertEquals(key, expected.get(key).toString(), actual.get(key).toString())
        assertEquals(JSONObject.NULL, actual.get("last_error")) // JSON null, never the text "null"
        assertTrue(actual.toString().contains("\"last_error\":null"))
    }

    @Test
    fun unknownsAreJsonNullsButDroppedFramesIsAlwaysANumber() {
        val json = PlaybackTelemetry().toJson()
        for (key in listOf("video_codec", "audio_codec", "audio_output", "width", "height", "last_error", "updated_at")) {
            assertTrue(key, json.isNull(key))
            assertTrue("$key present", json.has(key))
        }
        assertEquals(0L, json.getLong("dropped_frames"))
        assertEquals(0L, PlaybackTelemetry(droppedFrames = -5).toJson().getLong("dropped_frames"))
        assertEquals(123_456_789_012L, PlaybackTelemetry(droppedFrames = 123_456_789_012L).toJson().getLong("dropped_frames"))
    }

    @Test
    fun updatedAtIsRfc3339UtcThatChronoAccepts() {
        assertEquals("2026-11-28T18:00:00Z", PlaybackTelemetry.isoInstant(canonicalAt))
        val withMillis = PlaybackTelemetry.isoInstant(canonicalAt + 123)
        assertEquals("2026-11-28T18:00:00.123Z", withMillis)
        assertEquals(canonicalAt + 123, Instant.parse(withMillis).toEpochMilli())
    }

    @Test
    fun dimensionsFitTheProtosU16() {
        assertEquals(3840, PlaybackTelemetry.dimension(3840))
        assertEquals(7680, PlaybackTelemetry.dimension(7680))
        assertEquals(65_535, PlaybackTelemetry.dimension(65_535))
        assertNull(PlaybackTelemetry.dimension(0))
        assertNull(PlaybackTelemetry.dimension(-1)) // Format.NO_VALUE
        assertNull(PlaybackTelemetry.dimension(65_536))
    }

    @Test
    fun droppedFramesAreBucketedByOrderOfMagnitude() {
        val expected = mapOf(0L to 0, -3L to 0, 1L to 1, 9L to 1, 10L to 2, 99L to 2, 100L to 3, 999L to 3, 1_000L to 4)
        for ((dropped, bucket) in expected) assertEquals("$dropped", bucket, PlaybackTelemetry.droppedFrameBucket(dropped))
        assertEquals(19, PlaybackTelemetry.droppedFrameBucket(Long.MAX_VALUE))
    }

    @Test
    fun theChangeKeyIgnoresTimeAndDropNoiseButNotRealChanges() {
        val base = canonical.copy(droppedFrames = 12)
        assertEquals(base.changeKey, base.copy(updatedAtMs = canonicalAt + 60_000).changeKey)
        assertEquals("12 -> 99 stays in one bucket", base.changeKey, base.copy(droppedFrames = 99).changeKey)
        assertNotEquals(base.changeKey, base.copy(droppedFrames = 100).changeKey)
        assertNotEquals(base.changeKey, base.copy(videoCodec = "video/dolby-vision").changeKey)
        assertNotEquals(base.changeKey, base.copy(audioCodec = "audio/eac3").changeKey)
        assertNotEquals(base.changeKey, base.copy(width = 1920, height = 1080).changeKey)
        assertNotEquals(base.changeKey, base.copy(lastError = "ERROR_CODE_DECODING_FAILED").changeKey)
        assertNotEquals(base.changeKey, base.copy(audioOutput = "hdmi_earc").changeKey)
    }

    // ---- device_state ---------------------------------------------------------------------

    @Test
    fun deviceStateCarriesTelemetryInsideTheExistingMessage() {
        val nowPlaying = DeviceStates.nowPlaying("movie:42", "Film", null, 61.5, 7200.0, false, "4K · DV")
        val state = DeviceStates.build("aftdct31-1a2b3c4d", "Living Room", "player", nowPlaying, canonical)
        assertEquals("device_state", state.getString("type"))
        assertEquals("aftdct31-1a2b3c4d", state.getString("device_id"))
        assertEquals("Living Room", state.getString("device_name"))
        assertEquals("player", state.getString("screen"))
        val playing = state.getJSONObject("now_playing")
        assertEquals("movie:42", playing.getString("media_id"))
        assertTrue(playing.isNull("subtitle"))
        assertEquals(61.5, playing.getDouble("position_secs"), 0.0)
        assertFalse(playing.getBoolean("paused"))
        assertEquals("4K · DV", playing.getString("stream_badge"))
        val telemetry = state.getJSONObject("telemetry")
        assertEquals("video/hevc", telemetry.getString("video_codec"))
        assertEquals(2160, telemetry.getInt("height"))
    }

    @Test
    fun deviceStateOmitsTelemetryEntirelyWhenThereIsNone() {
        val state = DeviceStates.build("tv", "TV", "browse", null, null)
        assertFalse("omitted, as skip_serializing_if expects", state.has("telemetry"))
        assertTrue(state.isNull("now_playing"))
        // Exactly what the brain parsed before telemetry existed.
        assertEquals(setOf("type", "device_id", "device_name", "screen", "now_playing"), state.keySet())
    }

    @Test
    fun theDeviceStateKeyResendsOnTelemetryChangesOnly() {
        fun key(t: PlaybackTelemetry?) = DeviceStates.changeKey("player", false, "Film", "4K", 7200.9, t)
        assertEquals(key(canonical), key(canonical.copy(updatedAtMs = canonicalAt + 5_000, droppedFrames = 0)))
        assertEquals(key(canonical.copy(droppedFrames = 3)), key(canonical.copy(droppedFrames = 7)))
        assertNotEquals(key(canonical), key(canonical.copy(droppedFrames = 1)))
        assertNotEquals(key(canonical), key(canonical.copy(lastError = "ERROR_CODE_IO_BAD_HTTP_STATUS")))
        assertNotEquals(key(canonical), key(null))
        assertEquals(
            "the duration still counts in whole seconds",
            DeviceStates.changeKey("player", false, "Film", "4K", 7200.1, canonical),
            DeviceStates.changeKey("player", false, "Film", "4K", 7200.9, canonical),
        )
    }

    // ---- Error descriptions ---------------------------------------------------------------

    @Test
    fun errorsAreConciseAndNeverCarryStreamUrlsOrSecrets() {
        val described = PlaybackErrors.describe(
            "ERROR_CODE_IO_NETWORK_CONNECTION_FAILED",
            "Source error",
            "Unable to connect to https://cdn.example/dl/abc123/Movie.mkv?token=SECRET&x=1 (port 443)",
        )
        assertEquals(
            "ERROR_CODE_IO_NETWORK_CONNECTION_FAILED: Source error · Unable to connect to <url> (port 443)",
            described,
        )
        assertFalse(described.contains("SECRET"))
        assertFalse(described.contains("abc123"))

        val bare = PlaybackErrors.sanitize("open failed apikey=XYZ token=abc&sig=def password=hunter2")
        assertEquals("open failed apikey=<redacted> token=<redacted>&sig=<redacted> password=<redacted>", bare)
    }

    @Test
    fun playerErrorLogLineCarriesNoMediaCapability() {
        val line = PlaybackErrors.logLine(
            "ERROR_CODE_IO_BAD_HTTP_STATUS",
            "Response code: 403",
            "Unable to open http://192.168.1.5:7420/api/v1/addons/media/r1?t=CAPABILITY123 " +
                "and /api/v1/adapters/media/u1?t=RELCAP&c=COMPANION9 sync=SYNC77",
        )
        assertTrue(line, line.startsWith("Playback error ERROR_CODE_IO_BAD_HTTP_STATUS: Response code: 403"))
        for (secret in listOf("CAPABILITY123", "RELCAP", "COMPANION9", "SYNC77", "192.168.1.5")) {
            assertFalse(line, line.contains(secret))
        }
        assertEquals(
            "/media/u1?t=<redacted>&c=<redacted> sync=<redacted> format=mkv",
            PlaybackErrors.sanitize("/media/u1?t=RELCAP&c=COMPANION9 sync=SYNC77 format=mkv"),
        )
    }

    @Test
    fun errorsFallBackToTheCodeAndAreCapped() {
        assertEquals("ERROR_CODE_DECODING_FAILED", PlaybackErrors.describe("ERROR_CODE_DECODING_FAILED", null, "  "))
        assertEquals("ERROR_CODE_TIMEOUT", PlaybackErrors.describe("ERROR_CODE_TIMEOUT", "ERROR_CODE_TIMEOUT"))
        assertEquals("ERROR_CODE_X: a · b", PlaybackErrors.describe("ERROR_CODE_X", "a", "a", "b"))
        val long = PlaybackErrors.describe("ERROR_CODE_UNSPECIFIED", "word ".repeat(200))
        assertTrue(long.length <= 200)
        assertTrue(long.endsWith("…"))
        assertEquals("ERROR_CODE_X: two lines", PlaybackErrors.describe("ERROR_CODE_X", "two\n\t lines"))
    }

    // ---- The tracker ----------------------------------------------------------------------

    private var now = canonicalAt
    private val tracker = PlaybackTelemetryTracker("optical_spdif") { now }

    @Test
    fun theTrackerBuildsTelemetryFromPlayerEvents() {
        tracker.startItem()
        tracker.onVideoFormat("video/hevc", 3840, 2160)
        tracker.onAudioFormat("audio/ac3")
        assertEquals(canonical, tracker.current())
    }

    @Test
    fun unchangedTelemetryIsTheSameInstanceSoTicksAllocateNothing() {
        tracker.startItem()
        tracker.onVideoFormat("video/hevc", 3840, 2160)
        val first = tracker.current()
        assertSame(first, tracker.current())
        now += 1_000
        tracker.onVideoFormat("video/hevc", 3840, 2160) // the same format again
        tracker.onAudioFormat(null) // still none
        tracker.onVideoSize(0, 0)
        tracker.onDroppedFrames(0)
        tracker.onPlayingCleanly() // no error to clear
        assertSame("nothing really changed", first, tracker.current())

        tracker.onAudioFormat("audio/ac3")
        tracker.onAudioFormat("audio/ac3")
        val second = tracker.current()
        assertNotSame("the audio change was real", first, second)
        assertSame(second, tracker.current())
        assertEquals(canonicalAt + 1_000, second.updatedAtMs)
    }

    @Test
    fun aSettingsAudioOutputChangeReachesTheNextTelemetry() {
        tracker.startItem()
        val before = tracker.current()
        tracker.audioOutput = "optical_spdif"
        assertSame("same output, nothing to send", before, tracker.current())
        tracker.audioOutput = "hdmi_earc"
        assertEquals("hdmi_earc", tracker.current().audioOutput)
    }

    @Test
    fun theDecodedSizeWinsOverTheContainersClaim() {
        tracker.startItem()
        tracker.onVideoFormat("video/avc", Format_NO_VALUE, Format_NO_VALUE)
        assertNull(tracker.current().width)
        tracker.onVideoFormat("video/avc", 1920, 1088)
        assertEquals(1088, tracker.current().height)
        tracker.onVideoSize(1920, 1080)
        assertEquals(1920, tracker.current().width)
        assertEquals(1080, tracker.current().height)
    }

    @Test
    fun droppedFramesAccumulatePerItem() {
        tracker.startItem()
        tracker.onDroppedFrames(50)
        tracker.onDroppedFrames(7)
        assertEquals(57, tracker.current().droppedFrames)
        tracker.endItem()
        tracker.startItem()
        assertEquals(0, tracker.current().droppedFrames)
    }

    @Test
    fun anErrorOutlivesItsItemUntilTheNextOnePlaysCleanly() {
        tracker.startItem()
        tracker.onVideoFormat("video/hevc", 3840, 2160)
        now += 10
        tracker.onError("ERROR_CODE_DECODING_FAILED: MediaCodecVideoRenderer error")
        tracker.endItem()
        val failed = tracker.current()
        assertEquals("ERROR_CODE_DECODING_FAILED: MediaCodecVideoRenderer error", failed.lastError)
        assertNull("decoder state belongs to the failed item", failed.videoCodec)
        assertNull(failed.width)
        assertEquals("optical_spdif", failed.audioOutput)
        assertEquals(canonicalAt + 10, failed.updatedAtMs)

        // The next source (an auto-fallback, say) is still loading: the failure is still news.
        now += 10
        tracker.startItem()
        tracker.onVideoFormat("video/avc", 1920, 1080)
        assertEquals(failed.lastError, tracker.current().lastError)
        assertEquals(canonicalAt + 20, tracker.current().updatedAtMs)

        tracker.onPlayingCleanly()
        assertNull(tracker.current().lastError)
        assertEquals("video/avc", tracker.current().videoCodec)
    }

    @Test
    fun aRepeatedErrorIsNotAChange() {
        tracker.onError("ERROR_CODE_TIMEOUT")
        val first = tracker.current()
        now += 5
        tracker.onError("ERROR_CODE_TIMEOUT")
        assertSame(first, tracker.current())
    }

    @Test
    fun stateLinesAreOneParseableJsonObject() {
        val line = VelvetStateLines.line(
            "playback_started",
            mapOf("media_id" to "movie:42", "width" to 3840, "last_error" to null, "auth" to false),
            nowMs = canonicalAt,
        )
        assertFalse(line.contains('\n'))
        val o = JSONObject(line)
        assertEquals("playback_started", o.getString("event"))
        assertEquals("2026-11-28T18:00:00Z", o.getString("at"))
        assertEquals("movie:42", o.getString("media_id"))
        assertEquals(3840, o.getInt("width"))
        assertTrue(o.has("last_error") && o.isNull("last_error"))
        assertFalse(o.getBoolean("auth"))
    }

    private companion object {
        const val Format_NO_VALUE = -1 // androidx.media3.common.Format.NO_VALUE
    }
}

/**
 * The real activity against a fake brain with a live `/ws/remote`: telemetry rides inside
 * `device_state` while a feature plays, and a failed feature's error reaches the brain.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], qualifiers = "w960dp-h540dp-land-xhdpi")
class DeviceStateTelemetryTest {
    private val server = MockWebServer()
    private val requests = CopyOnWriteArrayList<Pair<String, String>>()
    private val states = CopyOnWriteArrayList<JSONObject>()
    @Volatile private var tvSocket: WebSocket? = null
    private lateinit var controller: ActivityController<MainActivity>

    @Before
    fun startBrain() {
        ShadowLog.clear()
        server.dispatcher = object : Dispatcher() {
            private val identity = TestBrainIdentity()

            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                if (path.startsWith("/api/v1/profiles?")) return MockResponse().setResponseCode(404)
                if (path == "/api/v1/identity/challenge") {
                    return identity.challenge(request.body.readUtf8(), requireAuth = false)
                }
                if (path == "/ws/remote") {
                    return MockResponse().withWebSocketUpgrade(object : WebSocketListener() {
                        override fun onOpen(webSocket: WebSocket, response: Response) {
                            tvSocket = webSocket
                        }

                        override fun onMessage(webSocket: WebSocket, text: String) {
                            val o = JSONObject(text)
                            if (o.optString("type") == "device_state") states += o
                        }
                    })
                }
                requests += "${request.method} $path" to request.body.readUtf8()
                return when (path) {
                    "/stalls.mp4" -> MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE)
                    "/gone.mp4" -> MockResponse().setResponseCode(404)
                    else -> MockResponse().setHeader("Content-Type", "application/json").setBody("{}")
                }
            }
        }
        server.start()
        controller = Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
        ).setup()
    }

    @After
    fun tearDown() {
        runCatching { controller.pause().stop().destroy() }
        tvSocket?.close(1000, null)
        runCatching { server.shutdown() }
    }

    /**
     * [tick] also moves the fake clock: ExoPlayer's playback thread schedules its work loop
     * by `SystemClock`, which only Robolectric's main looper advances.
     */
    private fun await(what: String, tick: Boolean = false, condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 15_000
        while (!condition()) {
            check(System.currentTimeMillis() < deadline) {
                "Timed out waiting for $what; states: $states; ${requests.map { it.first }}"
            }
            val looper = shadowOf(Looper.getMainLooper())
            if (tick) looper.idleFor(Duration.ofMillis(50)) else looper.idle()
            Thread.sleep(20)
        }
        shadowOf(Looper.getMainLooper()).idle()
    }

    private fun audioOutputWire() =
        JSONObject(requests.first { it.first == "POST /api/v1/devices/register" }.second).getString("audio_output")

    private fun play(path: String) = controller.get().onEngineCommand(
        """{"cmd":"play_stream","url":"${server.url(path)}","title":"Film","badge":"4K"}""",
    )

    private fun stateEvents(event: String) =
        ShadowLog.getLogsForTag(VelvetStateLog.TAG).map { JSONObject(it.msg) }.filter { it.getString("event") == event }

    @Test
    fun telemetryRidesInDeviceStateOnlyWhileAFeaturePlays() {
        await("a browse state") { states.any { it.getString("screen") == "browse" } }
        assertFalse("nothing playing, nothing to report", states.first { it.getString("screen") == "browse" }.has("telemetry"))

        play("/stalls.mp4")
        await("a player state") { states.any { it.getString("screen") == "player" } }
        val playing = states.first { it.getString("screen") == "player" }
        val telemetry = playing.getJSONObject("telemetry")
        assertEquals(audioOutputWire(), telemetry.getString("audio_output"))
        assertEquals(0, telemetry.getLong("dropped_frames"))
        assertTrue("no format has arrived from a stalled stream", telemetry.isNull("video_codec"))
        assertTrue(telemetry.isNull("last_error"))
        val buffer = telemetry.getJSONObject("buffer")
        assertFalse(buffer.getBoolean("started"))
        assertFalse(buffer.getBoolean("rebuffering"))
        assertEquals(0L, buffer.getLong("rebuffer_count"))
        assertEquals(0L, buffer.getLong("rebuffer_ms"))
        assertTrue(playing.getJSONObject("now_playing").getString("playback_id").isNotBlank())
        // A new item is news: its timestamp is set even before a format arrives.
        Instant.parse(telemetry.getString("updated_at"))
        assertEquals("Film", playing.getJSONObject("now_playing").getString("title"))

        controller.get().onEngineCommand("""{"cmd":"stop"}""")
        await("back to browsing") { states.last().getString("screen") == "browse" }
        assertFalse("a clean stop leaves nothing to report", states.last().has("telemetry"))
    }

    @Test
    fun aFailedFeaturesErrorReachesTheBrainAndTheLog() {
        await("a browse state") { states.isNotEmpty() }
        play("/gone.mp4")
        await("the failure to be reported", tick = true) {
            states.any { it.optJSONObject("telemetry")?.isNull("last_error") == false }
        }
        val failed = states.first { it.optJSONObject("telemetry")?.isNull("last_error") == false }
        assertEquals("browse", failed.getString("screen"))
        assertTrue(failed.isNull("now_playing"))
        assertFalse(failed.getJSONObject("telemetry").has("buffer"))
        val error = failed.getJSONObject("telemetry").getString("last_error")
        assertTrue(error, error.startsWith("ERROR_CODE_IO_BAD_HTTP_STATUS"))
        assertFalse("the stream URL never leaves the TV: $error", error.contains("gone.mp4"))
        assertFalse(error.contains(server.hostName + ":" + server.port))
        assertEquals(VelvetPlaybackController.Mode.IDLE, controller.get().playbackMode)

        val logged = stateEvents("playback_error").single()
        assertEquals("ERROR_CODE_IO_BAD_HTTP_STATUS", logged.getString("error_code"))
        assertEquals("Film", logged.getString("title"))
        assertFalse(logged.toString().contains("gone.mp4"))

        // A new feature that has not played yet keeps the failure visible.
        play("/stalls.mp4")
        await("the next player state") { states.last().getString("screen") == "player" }
        assertEquals(error, states.last().getJSONObject("telemetry").getString("last_error"))
    }
}
