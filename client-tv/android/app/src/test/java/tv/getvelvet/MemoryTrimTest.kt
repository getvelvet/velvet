@file:Suppress("DEPRECATION") // The RUNNING_*, MODERATE and COMPLETE levels are still sent below API 34.

package tv.getvelvet

import android.content.ComponentCallbacks2.TRIM_MEMORY_BACKGROUND
import android.content.ComponentCallbacks2.TRIM_MEMORY_COMPLETE
import android.content.ComponentCallbacks2.TRIM_MEMORY_MODERATE
import android.content.ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL
import android.content.ComponentCallbacks2.TRIM_MEMORY_RUNNING_LOW
import android.content.ComponentCallbacks2.TRIM_MEMORY_RUNNING_MODERATE
import android.content.ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN
import android.content.Intent
import android.os.Looper
import androidx.media3.exoplayer.ExoPlayer
import okhttp3.OkHttpClient
import okhttp3.Request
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
import java.nio.ByteBuffer
import java.time.Duration
import java.util.concurrent.CopyOnWriteArrayList

/** Tiered `onTrimMemory`: what each level gives back, and what comes back afterwards. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class MemoryTrimTest {
    private class StagingEngine : EngineLink {
        var stagedDrops = 0

        override fun dropStagedArt() {
            stagedDrops++
        }

        override fun sendDpad(action: DpadAction) = Unit
        override fun setHomeJson(json: String) = Unit
        override fun setStreamsJson(json: String) = Unit
        override fun setFeedJson(json: String, append: Boolean) = Unit
        override fun setDiscoveryJson(json: String) = Unit
        override fun setSeriesJson(json: String) = Unit
        override fun setPairingJson(json: String) = Unit
        override fun setPlaybackState(state: VelvetEngineView.PlaybackState) = Unit
        override fun notifyTrailerStopped() = Unit
        override fun uploadTexture(key: String, art: DecodedArt, priority: Boolean) = emptyList<String>()
    }

    private val server = MockWebServer()
    private val requests = CopyOnWriteArrayList<String>()
    private val engine = StagingEngine()
    private lateinit var controller: ActivityController<MainActivity>
    private lateinit var activity: MainActivity

    private val releaseLevels = listOf(
        TRIM_MEMORY_RUNNING_CRITICAL,
        TRIM_MEMORY_BACKGROUND,
        TRIM_MEMORY_MODERATE,
        TRIM_MEMORY_COMPLETE,
    )

    @Before
    fun setUp() {
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.path.orEmpty()
                requests += path
                return when {
                    path.endsWith(".mp4") -> MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE)
                    else -> MockResponse().setResponseCode(500)
                }
            }
        }
        server.start()
        controller = Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
        ).setup()
        activity = controller.get()
        activity.engine = engine
    }

    @After
    fun tearDown() {
        runCatching { controller.pause().stop().destroy() }
        runCatching { server.shutdown() }
    }

    private fun field(owner: Any, name: String): Any? =
        owner.javaClass.getDeclaredField(name).apply { isAccessible = true }.get(owner)

    private val playback get() = field(activity, "playback") as VelvetPlaybackController
    private val player get() = field(playback, "player") as ExoPlayer?
    private val responses get() = field(activity, "responses") as ResponseCache
    private val bufferPool get() = field(field(activity, "artwork")!!, "bufferPool") as DirectBufferPool

    private fun idle() = shadowOf(Looper.getMainLooper()).idle()

    private fun await(what: String, condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 10_000
        while (!condition()) {
            check(System.currentTimeMillis() < deadline) { "Timed out waiting for $what" }
            idle()
            Thread.sleep(5)
        }
    }

    /** One cached answer and one idle decode buffer: the staging every trimming tier drops. */
    private fun stage() {
        responses.put("feed:new", "{}", emptySet(), responses.revision)
        bufferPool.release(bufferPool.acquire(1024))
    }

    private fun assertStagingKept() {
        assertNotNull(responses.get("feed:new"))
        assertEquals(1, bufferPool.pooledCount)
    }

    private fun assertStagingTrimmed() {
        assertNull(responses.get("feed:new"))
        assertEquals(0, bufferPool.pooledCount)
    }

    @Test
    fun levelsMapToTiersDespiteAndroidsOrdering() {
        val expected = mapOf(
            0 to MemoryTrim.NONE,
            TRIM_MEMORY_RUNNING_MODERATE to MemoryTrim.NONE,
            TRIM_MEMORY_RUNNING_LOW to MemoryTrim.NONE,
            TRIM_MEMORY_RUNNING_CRITICAL to MemoryTrim.RELEASE,
            TRIM_MEMORY_UI_HIDDEN to MemoryTrim.STAGING,
            TRIM_MEMORY_BACKGROUND - 1 to MemoryTrim.STAGING,
            TRIM_MEMORY_BACKGROUND to MemoryTrim.RELEASE,
            TRIM_MEMORY_MODERATE to MemoryTrim.RELEASE,
            TRIM_MEMORY_COMPLETE to MemoryTrim.RELEASE,
        )
        for ((level, trim) in expected) assertEquals("level $level", trim, MemoryTrim.of(level))
    }

    @Test
    fun lowerRunningLevelsChangeNothing() {
        playback.prewarmPlayer()
        val warm = player
        stage()
        for (level in listOf(TRIM_MEMORY_RUNNING_MODERATE, TRIM_MEMORY_RUNNING_LOW)) {
            activity.onTrimMemory(level)
            assertSame(warm, player)
            assertStagingKept()
        }
    }

    @Test
    fun uiHiddenTrimsStagingAndKeepsThePrewarmedPlayer() {
        playback.prewarmPlayer()
        val warm = player!!
        stage()
        val http = (field(activity, "brain") as VelvetBrainClient).http
        // A finished call parks its socket in the pool, as browsing leaves one behind.
        val probe = OkHttpClient.Builder().connectionPool(http.connectionPool).build()
        probe.newCall(Request.Builder().url(server.url("/health")).build()).execute()
            .use { it.body!!.string() }
        await("an idle socket") { http.connectionPool.idleConnectionCount() > 0 }

        activity.onTrimMemory(TRIM_MEMORY_UI_HIDDEN)

        assertStagingTrimmed()
        assertSame(warm, player)
        assertFalse(warm.isReleased)
        await("idle sockets to close") { http.connectionPool.idleConnectionCount() == 0 }
    }

    @Test
    fun criticalAndBackgroundLevelsReleaseAnIdlePlayer() {
        for (level in releaseLevels) {
            playback.prewarmPlayer()
            val warm = player!!
            stage()

            activity.onTrimMemory(level)
            activity.onTrimMemory(level) // Android repeats itself; the second has nothing to free.

            assertNull("level $level", player)
            assertTrue("level $level", warm.isReleased)
            assertStagingTrimmed()
        }
        // The next Play builds its own player.
        val session = VelvetPlaybackController.Session(server.url("/movie.mp4").toString(), "Movie", "", null)
        assertTrue(playback.playMedia(session, 0.0))
        assertFalse(player!!.isReleased)
        assertTrue(player!!.playWhenReady)
    }

    @Test
    fun noLevelDisturbsAnOpenFeature() {
        val session = VelvetPlaybackController.Session(server.url("/movie.mp4").toString(), "Movie", "", null)
        assertTrue(playback.playMedia(session, 0.0))
        val live = player!!
        for (paused in listOf(false, true)) {
            if (paused) playback.pause()
            for (level in releaseLevels + TRIM_MEMORY_UI_HIDDEN) {
                activity.onTrimMemory(level)
                assertSame("level $level paused=$paused", live, player)
                assertFalse(live.isReleased)
                assertEquals(VelvetPlaybackController.Mode.MEDIA, playback.mode)
                assertEquals(!paused, live.playWhenReady)
                assertEquals(1, live.mediaItemCount)
            }
        }
    }

    @Test
    fun stagedArtIsDroppedOnlyOnceNothingIsOnScreen() {
        activity.onTrimMemory(TRIM_MEMORY_RUNNING_CRITICAL)
        assertEquals("art about to be drawn stays", 0, engine.stagedDrops)

        controller.pause().stop()
        activity.onTrimMemory(TRIM_MEMORY_UI_HIDDEN)
        assertEquals(1, engine.stagedDrops)
        activity.onTrimMemory(TRIM_MEMORY_BACKGROUND)
        assertEquals(2, engine.stagedDrops)
    }

    @Test
    fun returningToTheForegroundPrewarmsAFreshPlayer() {
        // A first home answer schedules the post-boot warm-up.
        activity.onHome("""{"rails":[]}""", JSONObject("""{"rails":[]}"""), cached = true)
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(10))
        await("the boot prewarm") { player != null }
        val booted = player!!

        controller.pause().stop()
        assertTrue("onStop frees the player", booted.isReleased)
        activity.onTrimMemory(TRIM_MEMORY_UI_HIDDEN)
        activity.onTrimMemory(TRIM_MEMORY_BACKGROUND)
        assertNull(player)

        controller.restart().start().resume()
        await("the return prewarm") { player != null }
        assertNotSame(booted, player)
        assertFalse(player!!.isReleased)
    }

    @Test
    fun cancelledArtIsNeverFetchedAndCanBeAskedForAgain() {
        val loader = ArtworkLoader(OkHttpClient()) { _, art, _ -> art.release() }
        try {
            loader.reset(server.url("/").toString().trimEnd('/'))
            val plan = listOf(ArtRequest("/art/poster.jpg", ArtVariant.POSTER))
            loader.setPaused(true)
            loader.prefetch(plan)
            loader.cancelPending()
            loader.setPaused(false)
            await("an idle loader") { loader.isIdle }
            assertFalse("/art/poster.jpg" in requests)

            loader.prefetch(plan)
            await("the second ask") { "/art/poster.jpg" in requests }
        } finally {
            loader.shutdown()
        }
    }

    @Test
    fun droppingStagedArtReleasesItsBuffers() {
        val view = VelvetEngineView(
            RuntimeEnvironment.getApplication(),
            object : VelvetEngineView.Listener {
                override fun onEngineCommand(json: String) = Unit
                override fun onEngineRecreated() = Unit
                override fun onEngineFailed(reason: String) = Unit
            },
        )
        view.renderRequester = {}
        var released = 0
        val art = DecodedArt(1, 1, ByteBuffer.allocateDirect(4), onRelease = { released++ })
        view.uploadTexture("/art/poster.jpg", art, priority = true)

        view.dropStagedArt()

        assertEquals(1, released)
    }
}
