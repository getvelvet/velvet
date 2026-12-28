package tv.getvelvet

import okhttp3.MediaType.Companion.toMediaType
import okhttp3.ResponseBody.Companion.toResponseBody
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class OutageRecoveryTest {
    @Test
    fun statusAndPreparedResultsStayScoped() {
        val scope = ViewerScope("http://brain", "fp", "tv", "guest")
        val request = scope.bind(okhttp3.Request.Builder().url("http://brain/api/v1/system/status").build())
        assertEquals("tv", request.header("X-Velvet-Device"))
        assertEquals("guest", request.header("X-Velvet-Profile"))
        for (field in listOf("resolve_status", "degraded_providers")) {
            val body = JSONObject().put(field, "issue").put("id", "pick")
            assertTrue(ServiceNotices.incomplete(body))
            assertEquals(body.toString(), ServiceNotices.pickerJson(body.toString(), null))
            val pick = JSONObject(ServiceNotices.pickerJson(body.toString(), "pick"))
            assertFalse(ServiceNotices.incomplete(pick))
            assertEquals("pick", pick.getString("id"))
        }
    }

    @Test
    fun providerBackoffIsScopedAndUnknownNamesStayPrivate() {
        fun read(code: String, id: String) = BrainHttpFailure.read(
            502, "/api/v1/streams/play",
            JSONObject().put("code", code).put("provider", id)
                .put("skip_provider", true).toString().toResponseBody(),
            "25",
        )
        val failed = read("PROVIDER_TIMEOUT", "torbox")
        assertEquals("torbox", failed.provider)
        assertTrue(failed.skipProvider)
        assertEquals(25, failed.retryAfterSecs)
        assertFalse(read("SOURCE_UNCACHED", "torbox").skipProvider)
        assertNull(read("PROVIDER_TIMEOUT", "private").provider)
        val response = JSONObject("""{"degraded_providers":[{"provider":"premiumize","reason":"expired"}]}""")
        assertEquals("Premiumize subscription has expired.", ServiceNotices.resolve(response))
        assertNull(ServiceNotices.resolve(JSONObject()))
    }

    private val jsonType = "application/json; charset=utf-8".toMediaType()

    @Test
    fun `BrainHttpFailure parses BRAIN_NO_INTERNET on play and resolve and SUPERSEDED owner`() {
        val noNetBody = JSONObject()
            .put("code", "BRAIN_NO_INTERNET")
            .put("error", "Velvet Brain has no internet")
            .put("retry_after", 5)
            .toString()
            .toResponseBody(jsonType)
        val resolveErr = BrainHttpFailure.read(503, "/api/v1/streams/resolve", noNetBody, "5")
        assertTrue(resolveErr.isBrainNoInternet)
        assertEquals("BRAIN_NO_INTERNET", resolveErr.code)
        assertEquals(5, resolveErr.retryAfterSecs)

        val supersededBody = JSONObject()
            .put("code", "SUPERSEDED")
            .put("error", "Playing on Bedroom TV now")
            .put("owner_name", "Bedroom TV")
            .toString()
            .toResponseBody(jsonType)
        val supersededErr = BrainHttpFailure.read(409, "/api/v1/streams/play", supersededBody)
        assertTrue(supersededErr.isSuperseded)
        assertEquals("Bedroom TV", supersededErr.ownerName)
    }

    @Test
    fun `HealthReplies parses optional wan field cleanly`() {
        val offline = HealthReplies.parse(true, """{"status":"ok","brain_id":"b1","wan":"offline"}""")
        assertNotNull(offline)
        assertEquals("b1", offline?.brainId)
        assertEquals("offline", offline?.wan)

        val legacy = HealthReplies.parse(true, """{"status":"ok","brain_id":"b1"}""")
        assertNotNull(legacy)
        assertNull(legacy?.wan)
    }

    @Test
    fun `RemoteCommand parses brain_connectivity without scoping`() {
        val cmd = RemoteCommand.parse("""{"type":"brain_connectivity","wan_online":false}""", "tv-1")
        assertEquals(RemoteCommand.BrainConnectivity(false), cmd)
        assertTrue(cmd!!.acceptedFor(ViewerScope("http://192.168.1.5:7420", "fp", "tv-1", "viewer:a")))
    }

    @Test
    fun `AutoFallbackPolicy LOCAL_ONLY preserves local and adapter candidates on BRAIN_NO_INTERNET`() {
        val online = JSONObject().put("id", "torz:1").put("provider", "torz")
        val local = JSONObject().put("id", "local:42").put("provider", "local")
        val adapter = JSONObject().put("id", "adapter:jf:99").put("provider", "jellyfin")
        val kept = AutoFallbackPolicy.prune(
            code = "BRAIN_NO_INTERNET",
            failed = online,
            queue = listOf(online, local, adapter),
            retriedProviders = HashSet(),
        )
        assertEquals(listOf("local:42", "adapter:jf:99"), kept.map { it.getString("id") })
        assertEquals(
            "Velvet Brain has no internet. Check your router.",
            AutoFallbackPolicy.failureNotice("BRAIN_NO_INTERNET", null, null, null),
        )
        assertEquals(
            AutoFallbackPolicy.Effect.STOP,
            AutoFallbackPolicy.effectOf("SUPERSEDED"),
        )
    }

    @Test
    fun `OutageRecovery classifies A B C D and never flags local or unknown routes as State C`() {
        val wanOffline = HealthReply(brainId = "b1", wan = "offline")
        val wanOnline = HealthReply(brainId = "b1", wan = "online")

        assertEquals(
            OutageCause.TV_OFFLINE,
            OutageRecovery.classify(tvLanConnected = false, healthReply = null, velvetFault = null, streamRoute = "brain_online"),
        )
        assertEquals(
            OutageCause.BRAIN_UNREACHABLE,
            OutageRecovery.classify(tvLanConnected = true, healthReply = null, velvetFault = null, streamRoute = "brain_online"),
        )
        assertEquals(
            OutageCause.BRAIN_NO_INTERNET,
            OutageRecovery.classify(tvLanConnected = true, healthReply = wanOffline, velvetFault = null, streamRoute = "brain_online"),
        )
        assertEquals(
            OutageCause.BRAIN_NO_INTERNET,
            OutageRecovery.classify(tvLanConnected = true, healthReply = wanOnline, velvetFault = "brain_no_internet", streamRoute = "brain_online"),
        )
        // Strict product rule: local and unknown routes NEVER show "Brain has no internet".
        assertEquals(
            OutageCause.SOURCE_FAILED,
            OutageRecovery.classify(tvLanConnected = true, healthReply = wanOffline, velvetFault = null, streamRoute = "local"),
        )
        assertEquals(
            OutageCause.SOURCE_FAILED,
            OutageRecovery.classify(tvLanConnected = true, healthReply = wanOffline, velvetFault = null, streamRoute = "unknown"),
        )
        assertEquals(
            OutageCause.SOURCE_FAILED,
            OutageRecovery.classify(tvLanConnected = true, healthReply = wanOnline, velvetFault = null, streamRoute = "brain_online"),
        )
    }

    @Test
    fun `OutageRecovery clock and fresh-play predicates`() {
        assertEquals("5:43", OutageRecovery.formatClock(343.0))
        assertEquals("1:02:14", OutageRecovery.formatClock(3734.0))
        assertEquals("Press Play to pick up at 1:02:14", OutageRecovery.holdNotice(OutageCause.BRAIN_UNREACHABLE, 3734.0))

        assertTrue(OutageRecovery.needsFreshPlay(hasCandidate = true, httpStatus = null, isBrainOrigin = true, brainUrlChanged = false))
        assertTrue(OutageRecovery.needsFreshPlay(hasCandidate = false, httpStatus = 404, isBrainOrigin = true, brainUrlChanged = false))
        assertTrue(OutageRecovery.needsFreshPlay(hasCandidate = false, httpStatus = null, isBrainOrigin = false, brainUrlChanged = true))
        assertFalse(OutageRecovery.needsFreshPlay(hasCandidate = false, httpStatus = 503, isBrainOrigin = true, brainUrlChanged = false))
        assertFalse(OutageRecovery.needsFreshPlay(hasCandidate = false, httpStatus = 404, isBrainOrigin = false, brainUrlChanged = false))

        // Brain-restart 404 re-mint allowed once per session; carrying the spent marker across the
        // newly minted playback ID prevents a pre-first-frame 404 loop, while rendering a frame clears it.
        var reauthKey: String? = null
        val firstKey = "pb-1"
        assertTrue(OutageRecovery.shouldReauthorizeBrainUrl(404, isBrainOrigin = true, hasCandidate = true, alreadyRetried = reauthKey == firstKey))
        reauthKey = firstKey
        val remintedKey = "pb-2"
        reauthKey = OutageRecovery.carryReauthKey(reauthKey, firstKey, remintedKey)
        assertEquals(remintedKey, reauthKey)
        assertFalse(OutageRecovery.shouldReauthorizeBrainUrl(404, isBrainOrigin = true, hasCandidate = true, alreadyRetried = reauthKey == remintedKey))
        // Once a frame renders, a future Brain restart gets a fresh 1-shot re-mint.
        reauthKey = null
        assertTrue(OutageRecovery.shouldReauthorizeBrainUrl(404, isBrainOrigin = true, hasCandidate = true, alreadyRetried = reauthKey == remintedKey))
        assertFalse(OutageRecovery.shouldReauthorizeBrainUrl(404, isBrainOrigin = false, hasCandidate = true, alreadyRetried = false))
        assertFalse(OutageRecovery.shouldReauthorizeBrainUrl(500, isBrainOrigin = true, hasCandidate = true, alreadyRetried = false))
    }

    @Test
    fun `StreamPayloads includes expected_playback_id and parses stream_route`() {
        val candidate = JSONObject().put("id", "torz:1").put("info_hash", "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        val ctx = PlayContext(mediaId = "movie:42", kind = "movie", title = "Test", item = null, season = null, episode = null)
        val body = StreamPayloads.playRequest(candidate, ctx, "tv-1", startSecs = 343.0, expectedPlaybackId = "pb-123")
        assertEquals("pb-123", body.getString("expected_playback_id"))
        assertEquals("brain_online", StreamPayloads.streamRoute(JSONObject().put("stream_route", "brain_online")))
        assertEquals("unknown", StreamPayloads.streamRoute(JSONObject()))
    }
}
