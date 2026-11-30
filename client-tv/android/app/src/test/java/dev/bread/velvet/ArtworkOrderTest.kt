package dev.bread.velvet

import okhttp3.OkHttpClient
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.Semaphore
import java.util.concurrent.TimeUnit

/** What loads and uploads first. */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class ArtworkOrderTest {
    private val server = MockWebServer()

    /** Names in the order the decoder saw them. */
    private val decoded = CopyOnWriteArrayList<String>()
    private val gates = ConcurrentHashMap<String, Semaphore>()
    private lateinit var loader: ArtworkLoader

    @Before
    fun start() {
        // The body names the image, so the decoder knows which one it was given.
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest) =
                MockResponse().setBody(request.path.orEmpty().substringAfterLast('/'))
        }
        server.start()
        loader = ArtworkLoader(OkHttpClient(), { bytes, _ ->
            val name = String(bytes)
            decoded += name
            gates[name]?.tryAcquire(10, TimeUnit.SECONDS)
            DecodedArt(1, 1, ByteArray(4))
        }) { _, _, _ -> }
        loader.reset(server.url("/").toString().trimEnd('/'))
    }

    @After
    fun stop() {
        gates.values.forEach { it.release(100) }
        loader.shutdown()
        runCatching { server.shutdown() }
    }

    private fun art(name: String) = ArtRequest("/art/$name", ArtVariant.LANDSCAPE)

    private fun names(prefix: String, range: IntRange) = range.map { "$prefix$it" }

    private fun await(what: String, condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 15_000
        while (!condition()) {
            check(System.currentTimeMillis() < deadline) { "Timed out waiting for $what; saw $decoded" }
            Thread.sleep(10)
        }
    }

    /** Parks all four workers. Releasing `busy1` alone then drains the rest one at a time. */
    private fun occupyWorkers() {
        val busy = names("busy", 1..4)
        busy.forEach { gates[it] = Semaphore(0) }
        busy.forEach { loader.request(art(it)) }
        await("four loads at once") { decoded.containsAll(busy) }
    }

    private fun drainOnOneWorker(count: Int): List<String> {
        gates.getValue("busy1").release()
        await("drain") { decoded.size >= 4 + count }
        return decoded.drop(4)
    }

    @Test
    fun artTheEngineAsksForLoadsInTheOrderAskedAheadOfEveryPlan() {
        occupyWorkers()
        loader.prefetch(names("home", 1..3).map(::art))
        loader.prefetchNext(names("screen", 1..3).map(::art))
        names("ep", 1..6).forEach { loader.request(art(it)) }
        loader.request(art("ep1")) // a retry keeps its place
        assertEquals(
            names("ep", 1..6) + names("screen", 1..3) + names("home", 1..3),
            drainOnOneWorker(12),
        )
    }

    @Test
    fun askingForPlannedStillsKeepsThemInOrder() {
        occupyWorkers()
        loader.prefetchNext(names("ep", 1..8).map(::art))
        listOf("ep3", "ep4", "ep5").forEach { loader.request(art(it)) }
        assertEquals(listOf("ep3", "ep4", "ep5", "ep1", "ep2", "ep6", "ep7", "ep8"), drainOnOneWorker(8))
    }

    @Test
    fun idleWorkersStartOnTheFrontOfANewScreen() {
        repeat(3) { round ->
            decoded.clear()
            val plan = names("r$round-", 1..12)
            plan.take(4).forEach { gates[it] = Semaphore(0) }
            loader.prefetchNext(plan.map(::art))
            await("four loads") { decoded.size >= 4 }
            assertEquals(plan.take(4).toSet(), decoded.take(4).toSet())
            plan.take(4).forEach { gates.getValue(it).release() }
            await("round $round") { decoded.size == plan.size && loader.isIdle }
        }
    }

    @Test
    fun pausingArtworkLoaderHaltsQueuedDecodesAndResumingDrainsThem() {
        loader.setPaused(true)
        loader.prefetch(names("paused", 1..4).map(::art))
        Thread.sleep(150)
        assertEquals(emptyList<String>(), decoded.toList())

        loader.setPaused(false)
        await("resumed decodes") { decoded.size == 4 }
        assertEquals(names("paused", 1..4).toSet(), decoded.toSet())
    }
}

/** Pure-JVM upload queue & direct buffer pool tests (no Robolectric). */
class TextureQueueJvmTest {
    private fun names(prefix: String, range: IntRange) = range.map { "$prefix$it" }

    private fun PendingTextureQueue.add(key: String, priority: Boolean = false, size: Int = 4) =
        offer(PendingTexture(key, 1, 1, ByteArray(size), priority))

    private fun PendingTextureQueue.drain() = generateSequence { poll() }.map { it.key }.toList()

    @Test
    fun priorityUploadsDrainFirstAndEachLineStaysFirstInFirstOut() {
        val queue = PendingTextureQueue()
        queue.add("poster1")
        queue.add("ep1", priority = true)
        queue.add("poster2")
        for (n in 2..4) queue.add("ep$n", priority = true)
        queue.add("poster3")
        assertEquals(listOf("ep1", "ep2", "ep3", "ep4", "poster1", "poster2", "poster3"), queue.drain())
    }

    @Test
    fun aRedeliveredUploadKeepsItsPlaceAndIsNeverDemoted() {
        val queue = PendingTextureQueue()
        for (n in 1..3) queue.add("ep$n", priority = true)
        for (n in 1..3) queue.add("poster$n")
        queue.add("ep1") // again, from a plan that did not rank it
        queue.add("poster1", size = 8)
        queue.add("poster2", priority = true) // now wanted: the back of the priority line
        val first = queue.poll()!!
        assertEquals("ep1" to true, first.key to first.priority)
        assertEquals("ep2", queue.poll()!!.key)
        assertEquals("ep3", queue.poll()!!.key)
        assertEquals("poster2", queue.poll()!!.key)
        val replaced = queue.poll()!!
        assertEquals("poster1" to 8, replaced.key to replaced.rgba.size)
        assertEquals(listOf("poster3"), queue.drain())
    }

    @Test
    fun aFullQueueOfFortyDropsOldNormalUploadsAndOnlyThenPriorityOnes() {
        val queue = PendingTextureQueue()
        names("n", 1..10).forEach { assertEquals(emptyList<String>(), queue.add(it)) }
        names("p", 1..30).forEach { assertEquals(emptyList<String>(), queue.add(it, priority = true)) }
        assertEquals(40, queue.size)
        // Ten more priority uploads push out the ten normal ones, oldest first.
        assertEquals(names("n", 1..10), names("p", 31..40).flatMap { queue.add(it, priority = true) })
        // A normal upload cannot displace a priority one.
        assertEquals(listOf("late"), queue.add("late"))
        assertEquals(listOf("p1"), queue.add("p41", priority = true))
        assertEquals(names("p", 2..41), queue.drain())
    }

    @Test
    fun theByteCeilingOnlyCostsNormalUploads() {
        val queue = PendingTextureQueue(byteCapacity = 100)
        queue.add("n1", size = 40)
        queue.add("n2", size = 40)
        assertEquals(listOf("n1"), queue.add("p1", priority = true, size = 40))
        assertEquals(listOf("n2"), queue.add("p2", priority = true, size = 40))
        assertEquals(emptyList<String>(), queue.add("p3", priority = true, size = 40))
        assertEquals(listOf("p1", "p2", "p3"), queue.drain())
        // Draining and clearing give the room back.
        assertEquals(emptyList<String>(), queue.add("n3", size = 100))
        queue.clear()
        assertEquals(emptyList<String>(), queue.add("n4", size = 100))
    }

    @Test
    fun directBufferPoolReusesBucketsAndQueueReleasesOnEvictReplaceAndClear() {
        val pool = DirectBufferPool(maxPooledBytes = 8L * 1024 * 1024)
        val first = pool.acquire(540 * 1024)
        assertTrue("Pooled buffer must be direct", first.isDirect)
        assertEquals(DirectBufferPool.BUCKET_SMALL, first.capacity())
        assertEquals(540 * 1024, first.remaining())
        pool.release(first)
        assertEquals(1, pool.pooledCount)

        val reused = pool.acquire(300 * 1024)
        assertSame("Pool should recycle small direct buffer", first, reused)
        assertEquals(0, pool.pooledCount)

        // Queue releases buffers back to pool on replace, eviction, and clear.
        val queue = PendingTextureQueue(capacity = 2)
        fun offerPooled(key: String, bytes: Int, priority: Boolean = false) {
            val buf = pool.acquire(bytes)
            queue.offer(
                PendingTexture(key, 1, 1, buf, bytes, ArtVariant.POSTER.ordinal, priority) {
                    pool.release(buf)
                },
            )
        }
        pool.release(reused)
        assertEquals(1, pool.pooledCount)

        offerPooled("a", 500 * 1024) // takes reused small buffer
        assertEquals(0, pool.pooledCount)
        offerPooled("a", 500 * 1024) // replaces "a" -> old buffer returned to pool
        assertEquals(1, pool.pooledCount)
        offerPooled("b", 500 * 1024)
        offerPooled("c", 500 * 1024) // evicts "a" -> buffer returned to pool
        assertEquals(1, pool.pooledCount)
        queue.clear() // releases "b" and "c" -> all 3 back in pool
        assertEquals(3, pool.pooledCount)
    }

    @Test
    fun pollWithinBudgetPeeksBeforePollingToPreventBackdropOvershoot() {
        val queue = PendingTextureQueue()
        val posterBytes = 540 * 1024 // ~0.53 MiB
        val backdropBytes = 1280 * 720 * 4 // ~3.52 MiB
        val budget = VelvetEngineView.UPLOAD_BYTES_PER_FRAME // 4 MiB

        queue.add("poster1", priority = true, size = posterBytes)
        queue.add("backdrop1", priority = true, size = backdropBytes)
        queue.add("poster2", priority = true, size = posterBytes)

        // Frame 1: poster1 fits; remaining is ~3.47 MiB, so 3.52 MiB backdrop must NOT be polled this frame!
        var uploaded = 0
        var count = 0
        val frame1 = mutableListOf<String>()
        while (true) {
            val next = queue.pollWithinBudget(budget - uploaded, forceOne = count == 0) ?: break
            frame1 += next.key
            uploaded += next.byteCount
            count++
        }
        assertEquals(listOf("poster1"), frame1)
        assertEquals("backdrop1", queue.peek()?.key)

        // Frame 2: backdrop1 fits as first texture; poster2 (~0.53 MiB) exceeds remaining (~0.48 MiB) so waits.
        uploaded = 0
        count = 0
        val frame2 = mutableListOf<String>()
        while (true) {
            val next = queue.pollWithinBudget(budget - uploaded, forceOne = count == 0) ?: break
            frame2 += next.key
            uploaded += next.byteCount
            count++
        }
        assertEquals(listOf("backdrop1"), frame2)
        assertEquals("poster2", queue.peek()?.key)

        // Oversized single texture still uploads when forceOne = true so queue never starves.
        queue.clear()
        queue.add("huge", priority = true, size = budget + 1024)
        assertNull(queue.pollWithinBudget(budget, forceOne = false))
        assertEquals("huge", queue.pollWithinBudget(budget, forceOne = true)?.key)
    }
}
