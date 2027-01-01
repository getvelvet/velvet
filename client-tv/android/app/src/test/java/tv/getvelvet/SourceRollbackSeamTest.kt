package tv.getvelvet

import android.content.Intent
import android.os.Looper
import android.widget.TextView
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.TrackGroup
import androidx.media3.common.Tracks
import androidx.media3.exoplayer.ExoPlayer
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
import java.time.Duration
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * A manual source switch that fails goes back to the source it replaced: the real activity and
 * player controller against a fake Brain, with the picture and its clock scripted.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28], qualifiers = "w960dp-h540dp-land-xhdpi")
class SourceRollbackSeamTest {
    private class Engine : EngineLink {
        val streams = CopyOnWriteArrayList<JSONObject>()

        override fun sendDpad(action: DpadAction) = Unit
        override fun setHomeJson(json: String) = Unit
        override fun setStreamsJson(json: String) {
            streams += JSONObject(json)
        }
        override fun setFeedJson(json: String, append: Boolean, gen: Int) = Unit
        override fun setDiscoveryJson(json: String) = Unit
        override fun setSeriesJson(json: String) = Unit
        override fun setPairingJson(json: String) = Unit
        override fun setPlaybackState(state: VelvetEngineView.PlaybackState) = Unit
        override fun notifyTrailerStopped() = Unit
        override fun uploadTexture(key: String, art: DecodedArt, priority: Boolean) = emptyList<String>()
    }

    private val server = MockWebServer()
    private val identity = TestBrainIdentity()
    private val engine = Engine()
    private val requests = CopyOnWriteArrayList<Pair<String, JSONObject>>()
    private lateinit var controller: ActivityController<MainActivity>
    private lateinit var activity: MainActivity

    @Volatile private var viewer = "household"
    @Volatile private var health: () -> MockResponse = { json("""{"status":"ok","wan":"online"}""") }
    /** Overrides for `/streams/play` by its 1-based count; null is an ordinary success. */
    @Volatile private var playReply: (JSONObject, Int) -> MockResponse? = { _, _ -> null }
    private var positionMs = 0L
    private var tracks: Tracks? = null
    private val syncIds = CopyOnWriteArrayList<String>()
    @Volatile private var syncReply: () -> MockResponse = { json("""{"state":"pending"}""") }
    @Volatile private var captionReply: () -> MockResponse = { refused(404, "NOT_FOUND") }

    private fun json(body: String) = MockResponse().setHeader("Content-Type", "application/json").setBody(body)

    private fun played(n: Int, route: String = "brain_online") = json(
        """{"url":"${server.url("/movie.mp4?play=$n")}","playback_id":"pb-$n","lease_id":"lease-$n","stream_route":"$route"}""",
    )

    private fun refused(status: Int, code: String, extra: String = "") =
        json("""{"code":"$code","error":"no"$extra}""").setResponseCode(status)

    private fun candidate(id: String) =
        """{"id":"torz:$id","info_hash":"${id.repeat(40)}","file_idx":0,"provider":"torbox","debrid_provider":"torbox","cached":true,"score":900}"""

    @Before
    fun boot() {
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                if (path == "/api/v1/identity/challenge") {
                    return identity.challenge(request.body.readUtf8(), requireAuth = false)
                }
                if (path == "/ws/remote") return MockResponse().withWebSocketUpgrade(object : WebSocketListener() {})
                if (path.startsWith("/movie.mp4")) return MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE)
                if (path.startsWith("/health")) return health()
                val body = request.body.readUtf8().takeIf { it.startsWith("{") }?.let(::JSONObject) ?: JSONObject()
                val route = path.substringBefore('?').removePrefix("/api/v1/")
                val count = synchronized(requests) {
                    requests += route to body
                    requests.count { it.first == route }
                }
                return when (route) {
                    "profiles", "profiles/select" -> {
                        body.str("profile_id")?.let { viewer = it }
                        val rows = listOf("household", "profile:b", "guest").joinToString(",") {
                            """{"id":"$it","name":"$it","avatar":"moon"}"""
                        }
                        json("""{"profiles":[$rows],"active_id":"$viewer","default_id":"household"}""")
                    }
                    "home" -> json("""{"brain_name":"b","rails":[]}""")
                    "discovery" -> json("""{"categories":[]}""")
                    "media/movie:7" -> json("""{"id":"movie:7","kind":"movie","title":"Film","ids":{"tmdb":7}}""")
                    "media/movie:8" -> json("""{"id":"movie:8","kind":"movie","title":"Other","ids":{"tmdb":8}}""")
                    "streams/resolve" -> json(
                        """{"auto_play":${candidate("a")},"candidates":[${candidate("a")},${candidate("b")},${candidate("c")}]}""",
                    )
                    "streams/play" -> playReply(body, count) ?: played(count)
                    "progress" -> json("""{"ok":true,"applied":true}""")
                    "subtitles/sync" -> {
                        syncIds += request.requestUrl!!.queryParameter("id")!!
                        syncReply()
                    }
                    "subtitles/search" -> {
                        val lease = if (body.optInt("audio_index") == 0) LEASE else OTHER_LEASE
                        val url = "/api/v1/subtitles/file/film.srt"
                        json("""{"subtitles":[{"id":"os1","url":"$url","sync_id":"$lease"}]}""")
                    }
                    "subtitles/file/film.srt" -> captionReply()
                    else -> json("{}")
                }
            }
        }
        server.start()
    }

    private fun start(viewer: String = "household") {
        this.viewer = viewer
        controller = Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
        ).setup()
        activity = controller.get()
        activity.engine = engine
        await("verified Brain for $viewer") {
            field<VelvetBrainClient>(activity, "brain").run { isVerified && this.viewer?.profileId == viewer } &&
                requests.any { it.first == "home" }
        }
    }

    @After
    fun tearDown() {
        runCatching { controller.pause().stop().destroy() }
        runCatching { server.shutdown() }
    }

    @Suppress("UNCHECKED_CAST")
    private fun <T> field(target: Any, name: String): T =
        target.javaClass.getDeclaredField(name).apply { isAccessible = true }.get(target) as T

    private val playback get() = field<VelvetPlaybackController>(activity, "playback")
    private val rollback get() = field<SourceRollback<*>>(activity, "rollback").state
    private val notice get() = field<TextView>(activity, "notice").text.toString()
    private val main get() = shadowOf(Looper.getMainLooper())

    private fun await(what: String, condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 15_000
        while (!condition()) {
            check(System.currentTimeMillis() < deadline) {
                "Timed out waiting for $what; notice \"$notice\", saw ${requests.map { it.first }}"
            }
            main.idle()
            Thread.sleep(5)
        }
        main.idle()
    }

    private fun settle() = repeat(12) {
        main.idle()
        Thread.sleep(10)
    }

    private fun command(json: String) = activity.onEngineCommand(json)

    private fun bodies(route: String) = requests.filter { it.first == route }.map { it.second }
    private fun plays() = bodies("streams/play")
    private fun releases() = bodies("streams/release")

    /** Keeps the player's real items and pause state; scripts its position and, once set, its tracks. */
    private fun scriptClock() {
        val holder = VelvetPlaybackController::class.java.getDeclaredField("player").apply { isAccessible = true }
        val original = holder.get(playback) as ExoPlayer
        holder.set(playback, object : ExoPlayer by original {
            override fun getCurrentPosition() = positionMs
            override fun getDuration() = 7_200_000L
            override fun getCurrentTracks() = tracks ?: original.currentTracks
        })
    }

    private fun showFrame() = VelvetPlaybackController::class.java.getDeclaredField("videoVisible")
        .apply { isAccessible = true }.setBoolean(playback, true)

    private fun run(ms: Long, playing: Boolean = false) = repeat((ms / 500).toInt()) {
        if (playing) positionMs += 500
        main.idleFor(Duration.ofMillis(500))
    }

    private fun fail(code: Int) =
        field<Player.Listener>(playback, "playerListener").onPlayerError(PlaybackException("no", null, code))

    private fun decodeError() = fail(PlaybackException.ERROR_CODE_DECODING_FAILED)

    private fun play(n: Int) = await("play $n on screen") { playback.session?.brainPlaybackId == "pb-$n" }

    private fun openSources() {
        val seen = engine.streams.size
        command("""{"cmd":"fetch_streams","media_id":"movie:7","request_id":${seen + 1}}""")
        await("source list") { engine.streams.size > seen }
    }

    private fun pick(id: String) {
        openSources()
        val list = engine.streams.last().getLong("resolve_id")
        command("""{"cmd":"play_stream","stream_id":"torz:$id","resolve_id":$list}""")
    }

    /** A plays at 10 minutes. */
    private fun playA() {
        command("""{"cmd":"play_media","media_id":"movie:7"}""")
        play(1)
        scriptClock()
        showFrame()
        positionMs = 600_000
    }

    private fun switchToB(viewer: String = "household") {
        start(viewer)
        playA()
        pick("b")
        play(2)
        assertEquals(SourceRollback.State.STARTING, rollback)
        positionMs = 600_000
    }

    /** The restored source plays; its notice appears only once it has a picture. */
    private fun assertBackOnA(n: Int, expected: String, reason: SourceRollback.Reason) {
        play(n)
        val back = plays().last()
        assertEquals("torz:a", back.getString("stream_id"))
        assertEquals(expected, back.getString("expected_playback_id"))
        assertTrue(back.getBoolean("strict_expected_playback_id"))
        val before = plays().dropLast(1).maxOf { it.optLong("switch_seq") }
        assertEquals("after every switch and recovery", before + 1, back.getLong("switch_seq"))
        assertEquals(600.0, back.getDouble("start_secs"), 0.01)
        assertTrue(notice != SourceRollback.notice(reason))
        showFrame()
        run(500)
        assertEquals(SourceRollback.notice(reason), notice)
        assertEquals(SourceRollback.State.IDLE, rollback)
    }

    /** An online English subtitle with a timing lease is on. */
    private fun showLeasedSubtitle() {
        settle()
        val track = TrackCatalog.ExternalTrack(
            id = "os1", provider = "OpenSubtitles", language = "en", languageName = "English", label = "English",
            format = "srt", mimeType = "application/x-subrip",
            url = server.url("/api/v1/subtitles/file/film.srt").toString(),
            hearingImpaired = false, forced = false, syncId = LEASE,
        )
        VelvetPlaybackController::class.java.getDeclaredField("externalSubtitles")
            .apply { isAccessible = true }.set(playback, listOf(track))
        val item = TrackCatalog.SubtitleItem(
            id = "ext:os1", label = "English", detail = "OpenSubtitles", format = "SRT", lang = "en", langName = "English",
            preferred = true, selected = true, forced = false, sdh = false, commentary = false, external = true, isBitmap = false,
        )
        activity.onTracksUpdated(
            TrackCatalog.BuiltCatalog(
                audioLabel = "English", subtitleLabel = "English", textDisabled = false, activeIsBitmap = false,
                unsupportedSubCount = 0, hasPreferredSub = true, preferredLangLabel = "English",
                externalStatus = "loaded", externalMessage = "", subtitleTracks = listOf(item), audioTracks = emptyList(),
            ),
        )
        settle()
    }

    private fun syncAsks() = bodies("subtitles/sync").size
    private fun captionLoads() = bodies("subtitles/file/film.srt").size
    private fun statuses() = field<Map<String, SubtitleSync.Status>>(activity, "subtitleSyncStatus")

    @Test
    fun aFailedSourceTakesItsTimingPollsWithIt() {
        switchToB()
        showLeasedSubtitle()
        repeat(3) { run(1_000); settle() }
        assertTrue("it is being asked about", syncAsks() > 0)
        assertEquals(SubtitleSync.State.PENDING, statuses()[LEASE]?.state)

        // The way back takes its time, and the player stays in MEDIA meanwhile.
        playReply = { _, _ -> MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE) }
        decodeError()
        assertEquals(VelvetPlaybackController.Mode.MEDIA, playback.mode)
        assertTrue(playback.isHoldingMediaForFallback)
        assertNull(field<String?>(activity, "syncPollId"))
        assertTrue(statuses().isEmpty())
        val asked = syncAsks()
        repeat(5) { run(1_000); settle() }
        assertEquals(asked, syncAsks())
    }

    @Test
    fun refusedTimingIsForgottenAndAskedForAgain() {
        start()
        playA()
        syncReply = { json("""{"state":"timed","variant":"$LEASE","offset_ms":1400}""") }
        showLeasedSubtitle()
        run(1_000)
        await("the refused window") { captionLoads() == 1 }
        settle()
        assertTrue("what it said before no longer counts", statuses().isEmpty())
        assertEquals(LEASE, field<String?>(activity, "syncPollId"))
        assertNull(field<String?>(activity, "loadedVariant"))

        captionReply = { MockResponse().setBody("WEBVTT\nNOTE velvet from=0.000 until=7200.000 complete=1\n") }
        run(1_000)
        await("the new timing") {
            main.idleFor(Duration.ofMillis(50))
            field<String?>(activity, "loadedVariant") == LEASE
        }
        assertEquals(listOf(2, 2), listOf(syncAsks(), captionLoads()))
    }

    @Test
    fun timingThatIsAlwaysRefusedIsLeftAlone() {
        start()
        playA()
        syncReply = { json("""{"state":"timed","variant":"$LEASE","offset_ms":1400}""") }
        captionReply = { refused(410, "GONE") }
        showLeasedSubtitle()
        repeat(12) { run(1_000); settle() }
        val once = 1 + SubtitleSync.MAX_REFUSALS
        assertEquals(listOf(once, once), listOf(syncAsks(), captionLoads()))
        assertTrue(statuses().isEmpty())
        assertNull(field<String?>(activity, "syncPollId"))

        // The sidecar itself was only slow. That does not earn the lease another round.
        activity.onExternalSubtitleLoaded("ext:os1")
        repeat(3) { run(1_000); settle() }
        assertNull(field<String?>(activity, "syncPollId"))
        assertEquals(listOf(once, once), listOf(syncAsks(), captionLoads()))
    }

    @Test
    fun returningToADecidedSoundtrackTellsTheBrainOnce() {
        start()
        playA()
        syncReply = { json("{\"state\":\"${if (syncIds.last() == LEASE) "unchanged" else "pending"}\"}") }
        showLeasedSubtitle()
        hear(0)
        repeat(4) { settle(); run(1_000) }
        settle()
        assertEquals(SubtitleSync.State.UNCHANGED, statuses()[LEASE]?.state)
        assertEquals("it is settled", listOf(LEASE), syncIds.toList())

        hear(1)
        await("the other soundtrack's lease") { playback.externalTrack("ext:os1")?.syncId == OTHER_LEASE }
        repeat(2) { run(1_000); settle() }
        assertEquals(setOf(LEASE, OTHER_LEASE), syncIds.toSet())
        assertEquals("it is still being read", SubtitleSync.State.PENDING, statuses()[OTHER_LEASE]?.state)
        val asked = syncIds.size

        hear(0)
        await("word that the first is back on") { syncIds.size > asked }
        repeat(3) { run(1_000); settle() }
        assertEquals("told once, and no longer asked about the other", listOf(LEASE), syncIds.drop(asked))
        assertNull(field<String?>(activity, "syncPollId"))
        assertEquals(SubtitleSync.State.UNCHANGED, statuses()[LEASE]?.state)
    }

    /** The player is on this soundtrack, for which the Brain has a lease of its own, with the online subtitle. */
    private fun hear(ordinal: Int) {
        fun group(id: String, mime: String, selected: Boolean) = Tracks.Group(
            TrackGroup(id, Format.Builder().setId(id).setSampleMimeType(mime).build()),
            false, intArrayOf(C.FORMAT_HANDLED), booleanArrayOf(selected),
        )
        val audio = (0..1).map { group("$it", MimeTypes.AUDIO_AAC, it == ordinal) }
        tracks = Tracks(audio + group("ext:os1", MimeTypes.APPLICATION_SUBRIP, true))
        activity.onTracksUpdated(playback.currentTrackCatalog())
    }

    private companion object {
        const val LEASE = "0123456789abcdef0123456789abcdef"
        const val OTHER_LEASE = "fedcba9876543210fedcba9876543210"
    }

    private fun assertStopped() {
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.mode)
        assertEquals(SourceRollback.State.IDLE, rollback)
        assertFalse(playback.isHoldingMediaForFallback)
    }

    @Test
    fun aSwitchIsFencedToThePlayingSourceAndFiveGoodSecondsEndTheTrial() {
        switchToB()
        val switch = plays()[1]
        assertEquals("pb-1", switch.getString("expected_playback_id"))
        assertTrue(switch.getBoolean("strict_expected_playback_id"))
        showFrame()
        run(3000, playing = true)
        assertEquals(SourceRollback.State.PROVING, rollback)
        run(3000, playing = true)
        assertEquals(SourceRollback.State.IDLE, rollback)
        decodeError()
        settle()
        assertEquals("a later failure is B's own", 2, plays().size)
    }

    @Test
    fun anEarlyDecodeErrorGoesBackOnceAfterReleasingTheFailedSource() {
        switchToB()
        val before = requests.size
        decodeError()
        assertTrue("playback stays on screen", playback.isHoldingMediaForFallback)
        assertBackOnA(3, "pb-2", SourceRollback.Reason.DECODE)
        val order = requests.drop(before).filter { it.first == "streams/release" || it.first == "streams/play" }
        assertEquals("lease-2", order.first().second.getString("lease_id"))
        assertFalse("a failure is not an abandoned switch", order.first().second.has("abandoned_playback_id"))
        assertEquals(listOf("streams/release", "streams/play"), order.map { it.first })
        // The restored source is on its own now.
        decodeError()
        settle()
        assertEquals(3, plays().size)
        assertStopped()
    }

    @Test
    fun noFrameForTwentyFiveSecondsGoesBackButNotWhilePaused() {
        switchToB()
        playback.pause()
        run(60_000)
        assertEquals(SourceRollback.State.STARTING, rollback)
        playback.play()
        run(24_500)
        assertEquals(SourceRollback.State.STARTING, rollback)
        run(500)
        assertBackOnA(3, "pb-2", SourceRollback.Reason.START)
    }

    @Test
    fun aGuestsOneFrameThenStallGoesBackToo() {
        switchToB("guest")
        showFrame()
        run(500)
        assertEquals(SourceRollback.State.PROVING, rollback)
        run(25_000)
        assertBackOnA(3, "pb-2", SourceRollback.Reason.START)
    }

    @Test
    fun aPreviousSourceThatIsGoneEndsInOneNotice() {
        for ((status, code) in listOf(410 to "PLAYBACK_EXPIRED", 409 to "PIN_CONFLICT")) {
            requests.clear()
            playReply = { _, n -> if (n == 3) refused(status, code) else null }
            switchToB()
            decodeError()
            await(code) { notice == SourceRollback.FAILED_NOTICE }
            assertStopped()
            settle()
            assertEquals(3, plays().size)
            controller.pause().stop().destroy()
        }
    }

    @Test
    fun aRestoredSourceThatFailsTooIsNotTriedAgain() {
        switchToB()
        decodeError()
        play(3)
        decodeError()
        await("one notice") { notice == SourceRollback.FAILED_NOTICE }
        assertStopped()
        settle()
        assertEquals(3, plays().size)
    }

    @Test
    fun openingSourcesOverATrialKeepsTheWayBack() {
        switchToB()
        openSources()
        assertEquals(SourceRollback.State.STARTING, rollback)
        // Even with the failure already being diagnosed.
        val answer = CountDownLatch(1)
        health = {
            answer.await(10, TimeUnit.SECONDS)
            json("""{"status":"ok","wan":"online"}""")
        }
        fail(PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED)
        openSources()
        answer.countDown()
        assertBackOnA(3, "pb-2", SourceRollback.Reason.START)
    }

    @Test
    fun anOutageHoldsTheTrialAndRecoveryFencesTheNewLease() {
        switchToB()
        health = { MockResponse().setResponseCode(503) }
        showFrame()
        fail(PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED)
        settle()
        assertEquals(SourceRollback.State.SUSPENDED, rollback)
        run(40_000)
        settle()
        assertEquals("nothing is tried while the Brain is away", 2, plays().size)
        health = { json("""{"status":"ok","wan":"online"}""") }
        repeat(20) {
            if (plays().size < 3) {
                run(1000)
                settle()
            }
        }
        play(3)
        assertEquals("torz:b", plays()[2].getString("stream_id"))
        assertEquals(SourceRollback.State.STARTING, rollback)
        decodeError()
        assertBackOnA(4, "pb-3", SourceRollback.Reason.DECODE)
    }

    @Test
    fun aRecoveryThatFailsForGoodGoesBack() {
        playReply = { _, n -> if (n == 3) refused(502, "ADDON_SOURCE_GONE") else null }
        switchToB()
        health = { MockResponse().setResponseCode(503) }
        fail(PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED)
        settle()
        health = { json("""{"status":"ok","wan":"online"}""") }
        repeat(20) {
            if (plays().size < 3) {
                run(1000)
                settle()
            }
        }
        assertBackOnA(4, "pb-2", SourceRollback.Reason.START)
    }

    /** B is held by an outage, which ends; its recovery is play 3. */
    private fun recoverB() {
        switchToB()
        health = { MockResponse().setResponseCode(503) }
        fail(PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED)
        settle()
        health = { json("""{"status":"ok","wan":"online"}""") }
        repeat(20) {
            if (plays().size < 3) {
                run(1000)
                settle()
            }
        }
        assertEquals("torz:b", plays()[2].getString("stream_id"))
    }

    @Test
    fun aRecoveryThatCannotBePlayedGoesBackUnderTheLeaseItWasGiven() {
        for (url in listOf("", """"url":"http://169.254.169.254/x.mp4",""")) {
            requests.clear()
            playReply = { _, n -> if (n == 3) json("""{$url"playback_id":"pb-3","lease_id":"lease-3"}""") else null }
            recoverB()
            assertBackOnA(4, "pb-3", SourceRollback.Reason.START)
            assertTrue(releases().any { it.optString("lease_id") == "lease-3" && !it.has("abandoned_playback_id") })
            assertEquals("no retry loop", 4, plays().size)
            controller.pause().stop().destroy()
        }
    }

    @Test
    fun aRecoveryAnsweredAfterPauseGivesTheUnitBackToTheHeldSource() {
        val gate = CountDownLatch(1)
        playReply = { _, n ->
            if (n == 3) gate.await(10, TimeUnit.SECONDS)
            null
        }
        recoverB()
        activity.onRemoteCommand(RemoteCommand.Dpad(DpadAction.PLAY_PAUSE))
        gate.countDown()
        await("given back") { releases().any { it.optString("abandoned_playback_id") == "pb-3" } }
        assertEquals("pb-2", playback.session?.brainPlaybackId)
        assertEquals(SourceRollback.State.SUSPENDED, rollback)
    }

    @Test
    fun aRestoredSourceThatNeverShowsAPictureEndsInOneNotice() {
        switchToB()
        decodeError()
        play(3)
        playback.pause()
        run(60_000)
        assertEquals("a pause is not a stall", SourceRollback.State.REVERTING, rollback)
        playback.play()
        run(24_000)
        assertEquals(SourceRollback.State.REVERTING, rollback)
        run(1500)
        assertEquals(SourceRollback.FAILED_NOTICE, notice)
        assertStopped()
        settle()
        assertEquals("no second revert", 3, plays().size)
    }

    @Test
    fun withoutInternetOnlyALocalSourceComesStraightBack() {
        for (local in listOf(true, false)) {
            requests.clear()
            health = { json("""{"status":"ok","wan":"online"}""") }
            playReply = { _, n -> if (n == 1 && local) played(1, "local") else null }
            switchToB()
            health = { json("""{"status":"ok","wan":"offline"}""") }
            fail(PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED)
            if (local) {
                assertBackOnA(3, "pb-2", SourceRollback.Reason.START)
            } else {
                settle()
                assertEquals(SourceRollback.State.SUSPENDED, rollback)
                assertEquals(2, plays().size)
            }
            assertTrue("an outage is never held against a source", bodies("playback/outcome").isEmpty())
            controller.pause().stop().destroy()
        }
    }

    @Test
    fun aFailureBehindAnotherWindowIsSettledOnReturn() {
        switchToB()
        controller.pause()
        decodeError()
        settle()
        assertEquals("nothing starts behind another window", 2, plays().size)
        controller.resume()
        assertBackOnA(3, "pb-2", SourceRollback.Reason.DECODE)
        controller.pause()
        assertTrue(playback.snapshot().paused)
    }

    @Test
    fun aSourceThatFailedWhilePausedGoesBackOnPlay() {
        switchToB()
        playback.pause()
        fail(PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED)
        await("held") { notice.startsWith("Paused") }
        settle()
        assertEquals(SourceRollback.State.SUSPENDED, rollback)
        assertEquals("nothing starts while paused", 2, plays().size)
        activity.onRemoteCommand(RemoteCommand.Dpad(DpadAction.PLAY_PAUSE))
        assertBackOnA(3, "pb-2", SourceRollback.Reason.START)
    }

    @Test
    fun aPhonesPlayOfTheSameTitleIsNotFencedButGivesTheUnitBackWhenDropped() {
        val gate = CountDownLatch(1)
        playReply = { _, n ->
            if (n == 2) gate.await(10, TimeUnit.SECONDS)
            null
        }
        start()
        playA()
        command("""{"cmd":"play_media","media_id":"movie:7","stream_id":"torz:b"}""")
        await("B in flight") { plays().size == 2 }
        assertFalse(plays()[1].has("expected_playback_id"))
        activity.onRemoteCommand(RemoteCommand.Dpad(DpadAction.BACK))
        gate.countDown()
        await("given back") { releases().singleOrNull()?.optString("abandoned_playback_id") == "pb-2" }
        assertEquals("pb-1", playback.session?.brainPlaybackId)
    }

    private fun duringRevert(cancel: () -> Unit) {
        val reply = CountDownLatch(1)
        playReply = { _, n ->
            if (n == 3) reply.await(10, TimeUnit.SECONDS)
            null
        }
        switchToB()
        decodeError()
        await("revert in flight") { plays().size == 3 }
        assertEquals(SourceRollback.State.REVERTING, rollback)
        cancel()
        settle()
        assertEquals(SourceRollback.State.IDLE, rollback)
        reply.countDown()
        await("late play released") { releases().any { it.optString("lease_id") == "lease-3" } }
        settle()
        assertTrue(playback.session?.brainPlaybackId != "pb-3")
    }

    @Test
    fun backDuringTheRevertStopsForGood() {
        duringRevert { activity.onRemoteCommand(RemoteCommand.Dpad(DpadAction.BACK)) }
        assertStopped()
    }

    @Test
    fun anotherTitleDuringTheRevertReplacesIt() {
        duringRevert { command("""{"cmd":"play_media","media_id":"movie:8"}""") }
        await("other title") { playback.session?.context?.mediaId == "movie:8" }
    }

    private fun switchViewer() {
        command("""{"cmd":"select_profile","expected_profile_id":"household","profile_id":"profile:b","stop_playback":true}""")
        await("stopped for the switch") { playback.mode == VelvetPlaybackController.Mode.IDLE }
    }

    @Test
    fun anotherViewerCancelsATrialAndARevert() {
        switchToB()
        switchViewer()
        assertStopped()
        settle()
        assertEquals(2, plays().size)
        controller.pause().stop().destroy()

        requests.clear()
        duringRevert(::switchViewer)
        assertStopped()
        assertEquals(3, plays().size)
    }

    private fun movedTo(id: String, previous: String?, owner: String? = null) = activity.onRemoteCommand(
        RemoteCommand.PlayheadMoved(
            "movie:7", null, null, 640.0, "iPhone", id, 9, owner, previous, "household",
        ),
    )

    @Test
    fun aHandoffDuringTheRevertWinsEvenWithNoSourceAttached() {
        duringRevert {
            assertNull(playback.session)
            movedTo("pb-3", "pb-2", owner = activity.currentProfile.deviceId)
            assertEquals("our own move is not a handoff", SourceRollback.State.REVERTING, rollback)
            movedTo("phone", "pb-3")
            assertEquals("Playing on iPhone now", notice)
        }
        assertStopped()
    }

    @Test
    fun aHandoffDuringDisplayResyncCancelsAutomaticResume() {
        start()
        playA()
        playback.onDisplayModeSwitchRequested(2)
        assertTrue(playback.snapshot().paused)
        movedTo("phone", "pb-1")
        assertEquals("Playing on iPhone now", notice)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(3))
        assertTrue(playback.snapshot().paused)
    }

    @Test
    fun aHandoffDuringTheTrialPausesAndDropsTheWayBack() {
        switchToB()
        movedTo("phone", "pb-2")
        assertEquals(SourceRollback.State.IDLE, rollback)
        assertTrue(playback.snapshot().paused)
        assertEquals("pb-2", playback.session?.brainPlaybackId)
    }

    @Test
    fun aRevertTheBrainRefusesLeavesTheTitleToTheOtherScreen() {
        playReply = { _, n -> if (n == 3) refused(409, "SUPERSEDED", ""","owner_name":"Bedroom"""") else null }
        switchToB()
        decodeError()
        await("yielded") { notice == "Playing on Bedroom now" }
        assertStopped()
    }

    @Test
    fun aNewerPickDropsTheOldWayBackAndArmsOnlyForAWorkingSource() {
        switchToB()
        pick("c")
        play(3)
        assertEquals("pb-2", plays()[2].getString("expected_playback_id"))
        assertEquals("B never showed a frame", SourceRollback.State.IDLE, rollback)
        decodeError()
        settle()
        assertEquals("A is not carried onto C", 3, plays().size)
    }

    @Test
    fun switchesDroppedBeforeTheyStartGiveTheUnitBackAndKeepPlaying() {
        val gates = List(2) { CountDownLatch(1) }
        playReply = { _, n ->
            gates.getOrNull(n - 2)?.await(10, TimeUnit.SECONDS)
            null
        }
        start()
        playA()
        pick("b")
        await("B in flight") { plays().size == 2 }
        activity.onRemoteCommand(RemoteCommand.Dpad(DpadAction.BACK))
        assertEquals("Cancelled", notice)
        pick("c")
        await("C in flight") { plays().size == 3 }
        // The lease may be B's for a moment: C outranks it.
        assertSwitchFrom("pb-1", 1, plays()[1])
        assertSwitchFrom("pb-1", 2, plays()[2])
        activity.onRemoteCommand(RemoteCommand.Dpad(DpadAction.BACK))
        gates.forEach { it.countDown() }
        await("both given back") { releases().size == 2 }
        settle()
        for (release in releases()) {
            val n = release.getString("lease_id").removePrefix("lease-")
            assertEquals("pb-$n", release.getString("abandoned_playback_id"))
            assertEquals(activity.currentProfile.deviceId, release.getString("device_id"))
        }
        assertEquals("pb-1", playback.session?.brainPlaybackId)
        pick("b")
        play(4)
        assertSwitchFrom("pb-1", 3, plays()[3])
    }

    private fun assertSwitchFrom(expected: String, seq: Long, play: JSONObject) {
        assertEquals(expected, play.getString("expected_playback_id"))
        assertTrue(play.getBoolean("strict_expected_playback_id"))
        assertEquals(seq, play.getLong("switch_seq"))
    }

    @Test
    fun aCancelledSwitchAnsweredAfterANewerOneStartedGivesNothingBack() {
        val slow = CountDownLatch(1)
        playReply = { _, n ->
            if (n == 2) slow.await(10, TimeUnit.SECONDS)
            null
        }
        start()
        playA()
        pick("b")
        await("B in flight") { plays().size == 2 }
        activity.onRemoteCommand(RemoteCommand.Dpad(DpadAction.BACK))
        pick("c")
        play(3)
        slow.countDown()
        await("B released") { releases().any { it.optString("lease_id") == "lease-2" } }
        settle()
        // Handing pb-2 back would return the title to A, which C has already replaced.
        assertTrue(releases().none { it.has("abandoned_playback_id") })
        assertEquals("pb-3", playback.session?.brainPlaybackId)
        assertEquals("A is still the way back from C", SourceRollback.State.STARTING, rollback)
    }

    @Test
    fun thePickAfterALostReplyIsStillFencedAndOutranksIt() {
        playReply = { _, n ->
            if (n == 2) played(2).setSocketPolicy(SocketPolicy.DISCONNECT_DURING_RESPONSE_BODY) else null
        }
        start()
        playA()
        pick("b")
        await("the lost reply") { notice == "Can’t reach your Velvet Brain." }
        assertEquals("A plays on", "pb-1", playback.session?.brainPlaybackId)
        pick("c")
        play(3)
        assertSwitchFrom("pb-1", 1, plays()[1])
        assertSwitchFrom("pb-1", 2, plays()[2])
    }

    @Test
    fun aHeldSourceIsNotRecoveredOverThePickThatReplacesIt() {
        val gate = CountDownLatch(1)
        playReply = { _, n ->
            if (n == 2) gate.await(10, TimeUnit.SECONDS)
            null
        }
        start()
        playA()
        health = { MockResponse().setResponseCode(503) }
        fail(PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_FAILED)
        await("held") { playback.isHoldingForRecovery }
        settle()
        pick("b")
        await("B in flight") { plays().size == 2 }
        health = { json("""{"status":"ok","wan":"online"}""") }
        repeat(8) {
            run(1000)
            settle()
        }
        gate.countDown()
        play(2)
        settle()
        assertEquals(listOf("torz:a", "torz:b"), plays().map { it.getString("stream_id") })
    }

    @Test
    fun aSwitchRefusedBecauseThePhoneTookTheTitlePausesWhatPlays() {
        playReply = { _, n -> if (n == 2) refused(409, "SUPERSEDED", ""","owner_name":"iPhone"""") else null }
        start()
        playA()
        pick("b")
        await("yielded") { notice == "Playing on iPhone now" }
        assertEquals("pb-1", playback.session?.brainPlaybackId)
        assertTrue(playback.snapshot().paused)
    }

    @Test
    fun theSameSourceAndASourceThatNeverPlayedArmNothing() {
        start()
        playA()
        pick("a")
        play(2)
        assertEquals("same source", SourceRollback.State.IDLE, rollback)
        pick("b")
        play(3)
        assertEquals("the replaced play had no frame", SourceRollback.State.IDLE, rollback)
    }
}
