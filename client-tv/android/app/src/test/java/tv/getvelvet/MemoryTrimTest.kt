@file:Suppress("DEPRECATION") // The RUNNING_*, MODERATE and COMPLETE levels are still sent below API 34.

package tv.getvelvet

import android.content.ComponentCallbacks2.TRIM_MEMORY_BACKGROUND
import android.content.ComponentCallbacks2.TRIM_MEMORY_COMPLETE
import android.content.ComponentCallbacks2.TRIM_MEMORY_MODERATE
import android.content.ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL
import android.content.ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN
import android.app.Instrumentation
import android.content.Intent
import android.os.Handler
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
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.android.controller.ActivityController
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowLog
import java.io.ByteArrayOutputStream
import java.io.PrintStream
import java.nio.ByteBuffer
import java.time.Duration
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.CyclicBarrier
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

/** Tiered `onTrimMemory`: what each level gives back, and what comes back afterwards. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class MemoryTrimTest {
    private class StagingEngine : EngineLink {
        /** `keepPriority` of each drop. */
        val stagedDrops = mutableListOf<Boolean>()
        var gpuReleases = 0

        /** False stands for a release that has to wait for the surface. */
        var releasesAtOnce = true
        private var waiting: (() -> Unit)? = null

        /** The surface went: the waiting release happens. */
        fun finishRelease() {
            waiting?.invoke()
            waiting = null
        }

        override fun dropStagedArt(keepPriority: Boolean): List<String> {
            stagedDrops += keepPriority
            return emptyList()
        }

        override fun releaseGpu(onReleased: (() -> Unit)?) {
            gpuReleases++
            if (releasesAtOnce) onReleased?.invoke() else waiting = onReleased
        }

        override fun sendDpad(action: DpadAction) = Unit
        override fun setHomeJson(json: String) = Unit
        override fun setStreamsJson(json: String) = Unit
        override fun setFeedJson(json: String, append: Boolean, gen: Int) = Unit
        override fun setDiscoveryJson(json: String) = Unit
        override fun setSeriesJson(json: String) = Unit
        override fun setPairingJson(json: String) = Unit
        override fun setPlaybackState(state: VelvetEngineView.PlaybackState) = Unit
        override fun notifyTrailerStopped() = Unit
        override fun uploadTexture(key: String, art: DecodedArt, priority: Boolean) = emptyList<String>()
    }

    private val requests = CopyOnWriteArrayList<String>()
    private val engine = StagingEngine()
    private val lazyServer = lazy {
        MockWebServer().apply {
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    val path = request.path.orEmpty()
                    requests += path
                    return when {
                        path.endsWith(".mp4") -> MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE)
                        path.startsWith("/art/") -> MockResponse().setBody("art")
                        else -> MockResponse().setResponseCode(500)
                    }
                }
            }
            start()
        }
    }
    private val server by lazyServer

    /** Booted on first use: the artwork and engine view tests need no activity. */
    private val lazyController = lazy {
        Robolectric.buildActivity(
            MainActivity::class.java,
            Intent(RuntimeEnvironment.getApplication(), MainActivity::class.java)
                .putExtra(MainActivity.EXTRA_BRAIN_URL, server.url("/").toString()),
        ).setup().also { it.get().engine = engine }
    }
    private val controller: ActivityController<MainActivity> by lazyController
    private val activity: MainActivity get() = controller.get()

    private val releaseLevels = listOf(
        TRIM_MEMORY_RUNNING_CRITICAL,
        TRIM_MEMORY_BACKGROUND,
        TRIM_MEMORY_MODERATE,
        TRIM_MEMORY_COMPLETE,
    )

    @After
    fun tearDown() {
        if (lazyController.isInitialized()) runCatching { controller.pause().stop().destroy() }
        if (lazyServer.isInitialized()) runCatching { server.shutdown() }
    }

    private fun field(owner: Any, name: String): Any? =
        owner.javaClass.getDeclaredField(name).apply { isAccessible = true }.get(owner)

    private val playback get() = field(activity, "playback") as VelvetPlaybackController
    private val player get() = field(playback, "player") as ExoPlayer?
    private val responses get() = field(activity, "responses") as ResponseCache
    private val bufferPool get() = field(field(activity, "artwork")!!, "bufferPool") as DirectBufferPool

    private fun idle() = shadowOf(Looper.getMainLooper()).idle()

    /** Idle handlers run only once the looper has handled a message and found no more. */
    private fun runIdleHandlers() {
        Handler(Looper.getMainLooper()).post {}
        idle()
    }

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

    private fun assertStagingTrimmed() {
        assertNull(responses.get("feed:new"))
        assertEquals(0, bufferPool.pooledCount)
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
    fun artAndTexturesAreTouchedOnlyOnceNothingIsOnScreen() {
        activity.onTrimMemory(TRIM_MEMORY_RUNNING_CRITICAL)
        assertEquals("art about to be drawn stays", emptyList<Boolean>(), engine.stagedDrops)
        assertEquals(0, engine.gpuReleases)

        controller.pause().stop()
        activity.onTrimMemory(TRIM_MEMORY_UI_HIDDEN)
        assertEquals(listOf(true), engine.stagedDrops)
        assertEquals("textures stay for an instant return", 0, engine.gpuReleases)

        activity.onTrimMemory(TRIM_MEMORY_BACKGROUND)
        assertEquals(listOf(true, true, false), engine.stagedDrops)
        assertEquals(1, engine.gpuReleases)
    }

    @Test
    fun artForTheScreenStaysUntilTheTexturesAreReallyGone() {
        controller.pause().stop()
        val loader = field(activity, "artwork") as ArtworkLoader
        val queued = field(loader, "demanded") as Collection<*>
        loader.setPaused(true)
        loader.request(plan("visible").single())

        engine.releasesAtOnce = false
        activity.onTrimMemory(TRIM_MEMORY_BACKGROUND)
        assertEquals("priority art stays staged", listOf(true), engine.stagedDrops)
        assertEquals("and the demand stays queued", 1, queued.size)
        bufferPool.release(bufferPool.acquire(1024)) // a buffer handed back after the trim

        engine.finishRelease() // no second trim
        assertEquals(listOf(true, false), engine.stagedDrops)
        assertEquals(0, queued.size)
        assertEquals(0, bufferPool.pooledCount)
    }

    @Test
    fun aReleaseThatFinishesAfterTheActivityRestartsLeavesItsArtAlone() {
        controller.pause().stop()
        engine.releasesAtOnce = false
        activity.onTrimMemory(TRIM_MEMORY_BACKGROUND)

        controller.restart().start()
        engine.finishRelease()

        assertEquals(listOf(true), engine.stagedDrops)
    }

    /** A first home answer schedules the post-boot warm-up. */
    private fun answerHome() =
        activity.onHome("""{"rails":[]}""", JSONObject("""{"rails":[]}"""), cached = true)

    private fun finishBootDelay() = shadowOf(Looper.getMainLooper()).idleFor(Duration.ofSeconds(10))

    @Test
    fun criticalPressureBeforeTheIdlePrewarmCancelsItUntilTheNextResume() {
        answerHome()
        finishBootDelay()
        await("the boot prewarm") { player != null }
        // Instrumentation, unlike the controller, does not idle the looper after the callback.
        val lifecycle = Instrumentation()
        lifecycle.callActivityOnPause(activity)
        activity.onTrimMemory(TRIM_MEMORY_BACKGROUND)
        assertNull(player)

        lifecycle.callActivityOnResume(activity) // queues the prewarm
        activity.onTrimMemory(TRIM_MEMORY_RUNNING_CRITICAL)
        runIdleHandlers()
        assertNull(player)

        lifecycle.callActivityOnPause(activity)
        lifecycle.callActivityOnResume(activity)
        runIdleHandlers()
        assertNotNull(player)
    }

    @Test
    fun criticalPressureDuringTheBootDelaySuppressesThePrewarm() {
        answerHome()
        activity.onTrimMemory(TRIM_MEMORY_RUNNING_CRITICAL)
        finishBootDelay()
        runIdleHandlers()
        assertNull(player)
    }

    @Test
    fun returningToTheForegroundPrewarmsAFreshPlayer() {
        answerHome()
        finishBootDelay()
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

    private fun plan(vararg names: String) = names.map { ArtRequest("/art/$it.jpg", ArtVariant.POSTER) }

    private fun fetches(name: String) = requests.count { it == "/art/$name.jpg" }

    private fun withLoader(
        decode: () -> DecodedArt = { DecodedArt(1, 1, ByteArray(4)) },
        delivered: MutableList<String> = CopyOnWriteArrayList(),
        run: (ArtworkLoader, MutableList<String>) -> Unit,
    ) {
        val loader = ArtworkLoader(OkHttpClient(), { _, _ -> decode() }) { key, art, _ ->
            delivered += key
            art.release()
        }
        try {
            loader.reset(server.url("/").toString().trimEnd('/'))
            run(loader, delivered)
        } finally {
            loader.shutdown()
        }
    }

    @Test
    fun aTrimForgetsOnlyArtThatWasNeverDelivered() = withLoader { loader, delivered ->
        loader.prefetch(plan("shown"))
        await("delivery") { delivered.size == 1 }
        loader.setPaused(true)
        loader.prefetch(plan("queued"))

        loader.trim(keepDemanded = false)
        loader.setPaused(false)
        await("an idle loader") { loader.isIdle }
        assertEquals("cancelled before it was fetched", 0, fetches("queued"))

        loader.prefetch(plan("shown", "queued"))
        await("the second ask") { delivered.size == 2 }
        await("an idle loader") { loader.isIdle }
        assertEquals("already on the GPU", 1, fetches("shown"))
    }

    @Test
    fun aTrimCanSpareWhatTheEngineAskedForByName() = withLoader { loader, delivered ->
        loader.setPaused(true)
        loader.prefetch(plan("offscreen"))
        loader.request(plan("visible").single())

        loader.trim(keepDemanded = true)
        loader.setPaused(false)

        await("the demanded art") { delivered.size == 1 }
        await("an idle loader") { loader.isIdle }
        assertEquals(listOf("/art/visible.jpg"), delivered)
        assertEquals(0, fetches("offscreen"))
    }

    @Test
    fun aDecodeFinishingAfterATrimIsDiscarded() {
        val decoding = CountDownLatch(1)
        val finish = CountDownLatch(1)
        val repooled = AtomicInteger()
        val decode = {
            decoding.countDown()
            finish.await(10, TimeUnit.SECONDS)
            DecodedArt(1, 1, ByteBuffer.allocateDirect(4), onRelease = { repooled.incrementAndGet() })
        }
        withLoader(decode) { loader, delivered ->
            loader.prefetch(plan("late"))
            assertTrue(decoding.await(10, TimeUnit.SECONDS))

            loader.trim(keepDemanded = false)
            finish.countDown()

            await("an idle loader") { loader.isIdle }
            assertEquals(emptyList<String>(), delivered)
            assertEquals("a cancelled buffer stays out of the pool", 0, repooled.get())

            loader.prefetch(plan("late"))
            await("the second ask") { delivered.size == 1 }
        }
    }

    @Test
    fun aTrimLeavesADeliveredKeyClaimedWhenAnOlderPrefetchIsCancelled() {
        val prefetching = CountDownLatch(1)
        val finish = CountDownLatch(1)
        val decodes = AtomicInteger()
        val decode = {
            // Only the first decode, the prefetch, is slow.
            if (decodes.incrementAndGet() == 1) {
                prefetching.countDown()
                finish.await(10, TimeUnit.SECONDS)
            }
            DecodedArt(1, 1, ByteArray(4))
        }
        withLoader(decode) { loader, delivered ->
            loader.prefetch(plan("shared"))
            assertTrue(prefetching.await(10, TimeUnit.SECONDS))
            loader.request(plan("shared").single())
            await("the demanded delivery") { delivered.size == 1 }

            loader.trim(keepDemanded = true)
            finish.countDown()
            await("an idle loader") { loader.isIdle }

            loader.prefetch(plan("shared"))
            await("an idle loader") { loader.isIdle }
            assertEquals("the prefetch and the demand, no third", 2, fetches("shared"))
            assertEquals(1, delivered.size)
        }
    }

    @Test
    fun twoLoadsFailingTogetherStillGiveUpTheClaim() {
        val bothDecoding = CyclicBarrier(2)
        val bothFailed = CyclicBarrier(2)
        val decodes = AtomicInteger()
        // Each load logs its failure after giving up its claim and before its worker is done, so
        // meeting there holds both in that window.
        ShadowLog.stream = object : PrintStream(ByteArrayOutputStream()) {
            override fun println(x: String?) {
                if (x != null && "Artwork /art/shared.jpg" in x) bothFailed.await(10, TimeUnit.SECONDS)
            }
        }
        try {
            val loader = ArtworkLoader(
                OkHttpClient(),
                { _, _ ->
                    if (decodes.incrementAndGet() > 2) {
                        DecodedArt(1, 1, ByteArray(4))
                    } else {
                        bothDecoding.await(10, TimeUnit.SECONDS)
                        null
                    }
                },
            ) { _, art, _ -> art.release() }
            try {
                loader.reset(server.url("/").toString().trimEnd('/'))
                loader.prefetch(plan("shared"))
                await("the prefetch") { decodes.get() == 1 }
                loader.request(plan("shared").single())
                await("both failures") { decodes.get() == 2 && loader.isIdle }

                loader.prefetch(plan("shared"))
                await("a third ask") { fetches("shared") == 3 }
            } finally {
                loader.shutdown()
            }
        } finally {
            ShadowLog.stream = null
        }
    }

    private fun engineView() = VelvetEngineView(
        RuntimeEnvironment.getApplication(),
        object : VelvetEngineView.Listener {
            override fun onEngineCommand(json: String) = Unit
            override fun onEngineRecreated() = Unit
            override fun onEngineFailed(reason: String) = Unit
        },
    ).also { it.renderRequester = {} }

    @Test
    fun droppingStagedArtCanSpareTheScreensArt() {
        val view = engineView()
        var released = 0
        fun art() = DecodedArt(1, 1, ByteBuffer.allocateDirect(4), onRelease = { released++ })
        view.uploadTexture("/art/visible.jpg", art(), priority = true)
        view.uploadTexture("/art/offscreen.jpg", art(), priority = false)

        assertEquals(listOf("/art/offscreen.jpg"), view.dropStagedArt(keepPriority = true))
        assertEquals(1, released)
        assertEquals(listOf("/art/visible.jpg"), view.dropStagedArt(keepPriority = false))
        assertEquals(2, released)
    }

    /** A view whose pause cycles are recorded as the preserve flag each one ran under. */
    private fun recordingView(): Pair<VelvetEngineView, List<Boolean>> {
        val view = engineView()
        val bounces = mutableListOf<Boolean>()
        view.contextBouncer = { bounces += view.preserveEGLContextOnPause }
        return view to bounces
    }

    @Test
    fun repeatedReleasesDropTheContextOnce() {
        val (view, bounces) = recordingView()
        var released = 0
        view.releaseGpu { released++ }
        assertEquals("never pause a GL thread that was not paused", emptyList<Boolean>(), bounces)
        assertEquals(0, released)

        view.onPause()
        repeat(3) { view.releaseGpu { released++ } }

        assertEquals("once, with preserving off", listOf(false), bounces)
        assertEquals("gone, and still gone", 3, released)
        assertTrue(view.preserveEGLContextOnPause)
    }

    @Test
    fun aReleaseWaitsForTheSurfaceToGo() {
        val (view, bounces) = recordingView()
        var released = 0
        view.onPause()
        view.surfaceCreated(view.holder)

        view.releaseGpu { released++ }
        view.releaseGpu { released++ }
        assertEquals(emptyList<Boolean>(), bounces)
        assertEquals(0, released)

        view.surfaceDestroyed(view.holder)
        assertEquals(listOf(false), bounces)
        assertEquals("told once, with no second ask", 1, released)

        view.surfaceCreated(view.holder)
        view.surfaceDestroyed(view.holder)
        assertEquals(1, released)
    }

    @Test
    fun resumingCancelsADeferredRelease() {
        val (view, bounces) = recordingView()
        var released = 0
        view.onPause()
        view.surfaceCreated(view.holder)
        view.releaseGpu { released++ }

        view.onResume()
        view.onPause()
        view.surfaceDestroyed(view.holder)
        assertEquals(emptyList<Boolean>(), bounces)
        assertEquals(0, released)

        view.releaseGpu { released++ } // a later trim still releases
        assertEquals(listOf(false), bounces)
        assertEquals(1, released)
    }

    @Test
    fun tearingDownCancelsADeferredRelease() {
        val (view, bounces) = recordingView()
        var released = 0
        view.onPause()
        view.surfaceCreated(view.holder)
        view.releaseGpu { released++ }

        view.destroyEngine()
        view.surfaceDestroyed(view.holder)

        assertEquals(emptyList<Boolean>(), bounces)
        assertEquals(0, released)
    }

    /** The release itself needs a real GPU; this runs the real pause cycle to completion. */
    @Test
    fun releasingTheGpuKeepsLaterStopsPreservingTheContext() {
        val view = engineView()
        view.onPause()
        view.releaseGpu()
        assertTrue(view.preserveEGLContextOnPause)
    }
}
