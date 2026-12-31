@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.net.Uri
import androidx.media3.common.MediaItem
import androidx.media3.common.Player
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.RenderersFactory
import androidx.media3.exoplayer.SeekParameters
import androidx.media3.exoplayer.source.ProgressiveMediaSource
import androidx.media3.extractor.ExtractorsFactory
import androidx.media3.extractor.text.SubtitleParser
import androidx.media3.test.utils.FakeClock
import androidx.media3.test.utils.FakeVideoRenderer
import androidx.media3.test.utils.robolectric.TestPlayerRunHelper
import org.robolectric.RuntimeEnvironment
import androidx.media3.common.C
import androidx.media3.common.MimeTypes
import androidx.media3.datasource.DataSource
import androidx.media3.datasource.DataSpec
import androidx.media3.datasource.HttpDataSource
import androidx.media3.datasource.TransferListener
import okhttp3.Call
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okhttp3.mockwebserver.SocketPolicy
import okio.Buffer
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertSame
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assert.assertThrows
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.io.IOException
import java.nio.ByteBuffer
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicInteger

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class MkvIgnitionDataSourceTest {

    @get:Rule
    val tempFolder = TemporaryFolder()

    private fun syntheticFile(size: Int): ByteArray = ByteArray(size) { i -> ((i * 31 + 17) and 0xFF).toByte() }

    private fun rangeServer(
        fileBytes: ByteArray,
        recorded: CopyOnWriteArrayList<RecordedRequest>,
        contentType: String = "application/octet-stream",
        supportRange: Boolean = true,
        contentRange: (Int, Int, Int) -> String = { start, end, total -> "bytes $start-$end/$total" },
    ): MockWebServer = MockWebServer().apply {
        dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                recorded += request
                val total = fileBytes.size
                val range = request.getHeader("Range")
                if (supportRange && range != null && range.startsWith("bytes=")) {
                    val spec = range.removePrefix("bytes=")
                    val start = spec.substringBefore('-').toInt()
                    val endStr = spec.substringAfter('-')
                    val end = if (endStr.isEmpty()) total - 1 else minOf(endStr.toInt(), total - 1)
                    val len = (end - start + 1).coerceAtLeast(0)
                    val buf = Buffer().write(fileBytes, start, len)
                    return MockResponse()
                        .setResponseCode(206)
                        .setHeader("Content-Type", contentType)
                        .setHeader("Content-Range", contentRange(start, end, total))
                        .setHeader("Content-Length", len.toString())
                        .setBody(buf)
                }
                return MockResponse()
                    .setResponseCode(200)
                    .setHeader("Content-Type", contentType)
                    .setHeader("Content-Length", total.toString())
                    .setBody(Buffer().write(fileBytes))
            }
        }
        start()
    }

    private fun readFully(ds: androidx.media3.datasource.DataSource, count: Int): ByteArray {
        val out = ByteArray(count)
        var got = 0
        while (got < count) {
            val n = ds.read(out, got, count - got)
            if (n == C.RESULT_END_OF_INPUT) break
            got += n
        }
        return out.copyOf(got)
    }

    private data class SyntheticSeekableMkv(
        val bytes: ByteArray,
        val middleOffset: Long,
        val targetOffset: Long,
        val cuesOffset: Long,
    )

    // Three VP9 Clusters (0s, 30s, 60s) separated by 1 MiB Voids so seeks require real Range reads.
    private fun buildSyntheticSeekableMkv(): SyntheticSeekableMkv {
        fun bytes(vararg values: Int) = ByteArray(values.size) { values[it].toByte() }
        fun element(id: Int, data: ByteArray): ByteArray {
            val tag = ByteBuffer.allocate(4).putInt(id).array()
            return tag.copyOfRange(tag.indexOfFirst { it != 0.toByte() }, 4) +
                bytes(0x10, data.size shr 16, data.size shr 8, data.size) + data
        }
        fun cluster(ms: Int) = element(0x1f43b675,
            element(0xe7, bytes(ms shr 8, ms)) + element(0xa3, bytes(0x81, 0, 0, 0x80, 42)))
        val ebml = element(0x1a45dfa3, element(0x4282, "matroska".toByteArray()))
        val info = element(0x1549a966, element(0x4489, ByteBuffer.allocate(8).putDouble(61000.0).array()))
        val track = element(0xd7, bytes(1)) + element(0x83, bytes(1)) + element(0x86, "V_VP9".toByteArray()) +
            element(0xe0, element(0xb0, bytes(64)) + element(0xba, bytes(64)))
        val tracks = element(0x1654ae6b, element(0xae, track))
        fun uint(value: Int) = ByteBuffer.allocate(4).putInt(value).array()
        fun seekHead(position: Int) = element(0x114d9b74, element(0x4dbb,
            element(0x53ab, uint(0x1c53bb6b)) + element(0x53ac, uint(position))))
        fun cue(ms: Int, position: Int) = element(0xbb, element(0xb3, uint(ms)) +
            element(0xb7, element(0xf7, bytes(1)) + element(0xf1, uint(position))))
        val first = seekHead(0).size + info.size + tracks.size
        val beginning = cluster(0) + element(0xec, ByteArray(1_000_000))
        val video = beginning + cluster(30000) + element(0xec, ByteArray(1_000_000))
        val target = cluster(60000)
        // The middle and final entries lie beyond the old 2 MiB Cues window.
        val cues = element(0x1c53bb6b, cue(0, first) + element(0xec, ByteArray(2_100_000)) +
            cue(30000, first + beginning.size) + cue(60000, first + video.size))
        val header = seekHead(first + video.size + target.size) + info + tracks
        val file = ebml + element(0x18538067, header + video + target + cues)
        val cuesOffset = file.size.toLong() - cues.size
        val targetOffset = cuesOffset - target.size
        val middleOffset = targetOffset - video.size + beginning.size
        return SyntheticSeekableMkv(file, middleOffset, targetOffset, cuesOffset)
    }

    @Test
    fun coldResumeUsesTheTargetRangeAndTheOriginalHeaderWithRealMedia3() {
        val mkv = buildSyntheticSeekableMkv()
        val file = mkv.bytes
        val cuesOffset = mkv.cuesOffset
        val offset = mkv.targetOffset
        val middle = mkv.middleOffset
        val requests = CopyOnWriteArrayList<RecordedRequest>()
        val server = rangeServer(file, requests)
        val controller = MkvIgnitionController(tempFolder.newFolder())
        val url = server.url("/api/v1/streams/lan/movie.mkv").toString()
        val clock = FakeClock(true)
        val renderers = RenderersFactory { handler, video, _, _, _ ->
            arrayOf(FakeVideoRenderer(clock.createHandler(handler.looper, null), video))
        }
        val player = ExoPlayer.Builder(RuntimeEnvironment.getApplication(), renderers).setClock(clock).build()
        try {
            val start = controller.armSession(url, null, true, 60500, enableFastStart = true,
                brainResume = StreamPayloads.MkvResume(60000, offset, file.size.toLong()))
            assertEquals(60500L, start)
            val factory = controller.wrapFactory(MkvIgnitionController.HttpSources(OkHttpClient()))
            lateinit var map: DeferredCuesSeekMap
            var extractors = 0
            fun source() = ProgressiveMediaSource.Factory(factory, ExtractorsFactory {
                extractors++
                val createMap = checkNotNull(controller.captureSeekMapFactory(Uri.parse(url)))
                arrayOf(FastStartMatroskaExtractor(SubtitleParser.Factory.UNSUPPORTED) { duration, firstCluster ->
                    createMap(duration, firstCluster).also { map = it }
                })
            }).setContinueLoadingCheckIntervalBytes(128 * 1024).createMediaSource(MediaItem.fromUri(url))
            player.setSeekParameters(SeekParameters.PREVIOUS_SYNC)
            player.setMediaSource(source(), start)
            player.prepare()
            TestPlayerRunHelper.runUntilPlaybackState(player, Player.STATE_READY)
            assertEquals(start, player.currentPosition)
            assertTrue(controller.currentSummary(), controller.currentSummary().contains("preopen=1"))
            // On a busy runner the localhost loader thread can read past the 512 KiB head window
            // into the 1 MiB Void before ExoPlayer's playback thread cancels the initial load to
            // seek; bounded header continuations preserve the pre-open, so allow those while still
            // requiring exactly one target pre-open, one head probe, and zero Cues reads.
            val initialRanges = requests.mapNotNull { it.getHeader("Range") }
            assertEquals("Expected one target pre-open in $initialRanges", 1, initialRanges.count { it == "bytes=$offset-" })
            assertEquals("Expected one bounded head probe in $initialRanges", 1, initialRanges.count { it == "bytes=0-524287" })
            val extraInitial = initialRanges.filter { it != "bytes=$offset-" && it != "bytes=0-524287" }
            assertTrue(
                "Unexpected non-continuation requests before STATE_READY: $initialRanges",
                extraInitial.all { range ->
                    val spec = range.removePrefix("bytes=")
                    val startPos = spec.substringBefore('-').toLong()
                    val endStr = spec.substringAfter('-')
                    endStr.isNotEmpty() && startPos >= MkvIgnitionController.HEAD_WINDOW_BYTES && endStr.toLong() < offset
                },
            )
            assertEquals(offset, map.getSeekPoints(60_250_000L).first.position)
            assertFalse(map.isResolved())
            val original = map
            fun seekToMiddle() {
                player.seekTo(30_500)
                TestPlayerRunHelper.runUntilPlaybackState(player, Player.STATE_READY)
                assertTrue(map.isResolved())
                assertEquals("bytes=$middle-", requests.last().getHeader("Range"))
            }
            // Scrub before the first-frame callback. Only this request may start hydration.
            seekToMiddle()
            controller.onFirstFrameRendered()
            player.stop()
            player.setMediaSource(source(), start)
            player.prepare()
            TestPlayerRunHelper.runUntilPlaybackState(player, Player.STATE_READY)
            assertEquals(2, extractors)
            assertSame(original, map)
            seekToMiddle()
            val split = cuesOffset + 2 * 1024 * 1024
            val cueReads = requests.mapNotNull { it.getHeader("Range") }
                .filter { it.removePrefix("bytes=").substringBefore('-').toLong() >= cuesOffset }
            assertEquals(listOf("bytes=$cuesOffset-${split - 1}", "bytes=$split-${file.lastIndex}"), cueReads)
        } finally {
            player.release()
            controller.release()
            server.shutdown()
        }
    }

    @Test
    fun coldFastStartWithNullCapsuleKeyHydratesCuesForOutOfBufferSeeksWithoutWritingDiskCapsule() {
        val mkv = buildSyntheticSeekableMkv()
        val guestViewer = ViewerScope("http://127.0.0.1:7420", "fp", "tv", "guest")
        assertNull(MkvIgnitionController.buildCapsuleKey("0123456789abcdef0123456789abcdef01234567", 0, guestViewer))

        fun runCase(triggerFirstFrameBeforeSeek: Boolean) {
            val requests = CopyOnWriteArrayList<RecordedRequest>()
            val server = rangeServer(mkv.bytes, requests)
            val cacheDir = tempFolder.newFolder()
            val controller = MkvIgnitionController(cacheDir)
            val url = server.url("/direct/episode.mkv").toString()
            val clock = FakeClock(true)
            val renderers = RenderersFactory { handler, video, _, _, _ ->
                arrayOf(FakeVideoRenderer(clock.createHandler(handler.looper, null), video))
            }
            // Cap forward buffer at 20s so initial playback stops after the 30s Cluster and
            // leaves the 60s Cluster strictly outside Media3's in-memory SampleQueue buffer.
            val loadControl = DefaultLoadControl.Builder()
                .setBufferDurationsMs(5_000, 20_000, 250, 1_000)
                .build()
            val player = ExoPlayer.Builder(RuntimeEnvironment.getApplication(), renderers)
                .setLoadControl(loadControl)
                .setClock(clock)
                .build()
            try {
                val start = controller.armSession(
                    url = url,
                    capsuleKey = null,
                    isMkv = true,
                    startPositionMs = 0L,
                    enableFastStart = true,
                )
                assertEquals(0L, start)
                val factory = controller.wrapFactory(MkvIgnitionController.HttpSources(OkHttpClient()))
                lateinit var map: DeferredCuesSeekMap
                val source = ProgressiveMediaSource.Factory(factory, ExtractorsFactory {
                    val createMap = checkNotNull(controller.captureSeekMapFactory(Uri.parse(url)))
                    arrayOf(FastStartMatroskaExtractor(SubtitleParser.Factory.UNSUPPORTED) { duration, firstCluster ->
                        createMap(duration, firstCluster).also { map = it }
                    })
                }).setContinueLoadingCheckIntervalBytes(128 * 1024).createMediaSource(MediaItem.fromUri(url))

                player.setSeekParameters(SeekParameters.PREVIOUS_SYNC)
                player.setMediaSource(source, 0L)
                player.prepare()
                TestPlayerRunHelper.runUntilPlaybackState(player, Player.STATE_READY)

                // Cold 0:00 fast-start must stay on a single continuous GET with no EOF Cues detour before Frame 0.
                assertEquals("Expected single cold GET before first frame", 1, requests.size)
                assertTrue(controller.currentSummary(), controller.currentSummary().contains("capsule=nokey faststart=1"))

                if (triggerFirstFrameBeforeSeek) {
                    controller.onFirstFrameRendered()
                    val hydrateDeadline = System.currentTimeMillis() + 3_000L
                    while (System.currentTimeMillis() < hydrateDeadline &&
                        (!map.isResolved() || controller.hasRetainedHeadBuffer())
                    ) {
                        Thread.sleep(20)
                    }
                    assertTrue("Post-first-frame Cues hydration should resolve DeferredCuesSeekMap", map.isResolved())
                    assertFalse("Null-key head buffer must be released after hydration", controller.hasRetainedHeadBuffer())
                }

                // Skip Intro / out-of-buffer forward seek to 60s Cluster must land at 60s, never snap back to 0:00.
                player.seekTo(60_500L)
                TestPlayerRunHelper.runUntilPlaybackState(player, Player.STATE_READY)

                assertTrue("DeferredCuesSeekMap must resolve for null-key fast-start", map.isResolved())
                assertEquals(60_000L, player.currentPosition)
                assertEquals("bytes=${mkv.targetOffset}-", requests.last().getHeader("Range"))

                val releaseDeadline = System.currentTimeMillis() + 2_000L
                while (System.currentTimeMillis() < releaseDeadline && controller.hasRetainedHeadBuffer()) {
                    Thread.sleep(20)
                }
                assertFalse("Null-key head buffer must not be retained after hydration", controller.hasRetainedHeadBuffer())

                // Never persist any disk capsule when capsuleKey == null (direct URL or Guest profile).
                val capsuleFiles = cacheDir.resolve("mkv-capsules").listFiles { f -> f.name.endsWith(".cap") }.orEmpty()
                assertEquals("Null-key / Guest session must not write disk capsules", 0, capsuleFiles.size)
            } finally {
                player.release()
                controller.release()
                server.shutdown()
            }
        }

        runCase(triggerFirstFrameBeforeSeek = true)
        runCase(triggerFirstFrameBeforeSeek = false)
    }

    @Test
    fun nullCapsuleKeyHeadTeeBoundsCleanupAndFailurePathsNeverStallOrLeak() {
        val mkv = buildSyntheticSeekableMkv()
        val client = OkHttpClient.Builder().build()
        val upstreamFactory = MkvIgnitionController.HttpSources(client)

        // 1. Head tee is strictly capped at HEAD_WINDOW_BYTES and released by clearSession().
        run {
            val server = rangeServer(mkv.bytes, CopyOnWriteArrayList())
            val controller = MkvIgnitionController(tempFolder.newFolder())
            val ds = controller.wrapFactory(upstreamFactory).createDataSource()
            try {
                val url = server.url("/capped.mkv").toString()
                controller.armSession(url, capsuleKey = null, isMkv = true, startPositionMs = 0L, enableFastStart = true)
                ds.open(DataSpec(Uri.parse(url)))
                val got = readFully(ds, 700 * 1024)
                assertEquals(700 * 1024, got.size)
                assertEquals(MkvIgnitionController.HEAD_WINDOW_BYTES.toInt(), controller.retainedHeadBytes())
                ds.close()
                controller.clearSession()
                assertFalse(controller.hasRetainedHeadBuffer())
            } finally {
                ds.close()
                controller.release()
                server.shutdown()
            }
        }

        // 1b. Early seek before 512 KiB finishes hydrates from pendingHead, then releases buffers
        // and stops teeing on subsequent reads without writing any disk capsule.
        run {
            val server = rangeServer(mkv.bytes, CopyOnWriteArrayList())
            val cacheDir = tempFolder.newFolder()
            val controller = MkvIgnitionController(cacheDir)
            val ds = controller.wrapFactory(upstreamFactory).createDataSource()
            try {
                val url = server.url("/pending-head.mkv").toString()
                controller.armSession(url, capsuleKey = null, isMkv = true, startPositionMs = 0L, enableFastStart = true)
                ds.open(DataSpec(Uri.parse(url)))
                // Read only 64 KiB (< HEAD_WINDOW_BYTES) so only pendingHead is populated.
                assertEquals(64 * 1024, readFully(ds, 64 * 1024).size)
                assertEquals(64 * 1024, controller.retainedHeadBytes())
                val map = checkNotNull(controller.captureSeekMapFactory(Uri.parse(url)))(61_000_000L, 128L)
                val point = map.getSeekPoints(60_500_000L).first
                assertTrue(map.isResolved())
                assertEquals(mkv.targetOffset, point.position)

                val deadline = System.currentTimeMillis() + 2_000L
                while (System.currentTimeMillis() < deadline && controller.hasRetainedHeadBuffer()) {
                    Thread.sleep(20)
                }
                assertFalse(controller.hasRetainedHeadBuffer())

                // Reading past 512 KiB afterwards must not re-retain head bytes.
                assertEquals(600 * 1024, readFully(ds, 600 * 1024).size)
                assertFalse(controller.hasRetainedHeadBuffer())
                assertEquals(0, cacheDir.resolve("mkv-capsules").listFiles { f -> f.name.endsWith(".cap") }.orEmpty().size)
            } finally {
                ds.close()
                controller.release()
                server.shutdown()
            }
        }

        // 2. Zero-byte close after successful open releases pendingHead immediately.
        run {
            val server = rangeServer(mkv.bytes, CopyOnWriteArrayList())
            val controller = MkvIgnitionController(tempFolder.newFolder())
            val ds = controller.wrapFactory(upstreamFactory).createDataSource()
            try {
                val url = server.url("/zero-byte-close.mkv").toString()
                controller.armSession(url, capsuleKey = null, isMkv = true, startPositionMs = 0L, enableFastStart = true)
                assertEquals(mkv.bytes.size.toLong(), ds.open(DataSpec(Uri.parse(url))))
                assertTrue("open(0) must attach pendingHead before any read", controller.hasRetainedHeadBuffer())
                ds.close()
                assertFalse("Zero-byte close must release pendingHead", controller.hasRetainedHeadBuffer())
            } finally {
                ds.close()
                controller.release()
                server.shutdown()
            }
        }

        // 2b. Partial first read + close followed by retry prefers the active fuller pendingHead
        // instead of failing hydration on the truncated first prefix.
        run {
            val server = rangeServer(mkv.bytes, CopyOnWriteArrayList())
            val controller = MkvIgnitionController(tempFolder.newFolder())
            val ds = controller.wrapFactory(upstreamFactory).createDataSource()
            try {
                val url = server.url("/retry-after-partial.mkv").toString()
                controller.armSession(url, capsuleKey = null, isMkv = true, startPositionMs = 0L, enableFastStart = true)
                // Attempt 1 reads a truncated 20-byte prefix (before SeekHead/Tracks) then closes.
                ds.open(DataSpec(Uri.parse(url)))
                assertEquals(20, readFully(ds, 20).size)
                ds.close()
                assertEquals(20, controller.retainedHeadBytes())

                // Attempt 2 reopens byte 0 and reads 64 KiB (< HEAD_WINDOW_BYTES) into pendingHead.
                ds.open(DataSpec(Uri.parse(url)))
                assertEquals(64 * 1024, readFully(ds, 64 * 1024).size)
                val map = checkNotNull(controller.captureSeekMapFactory(Uri.parse(url)))(61_000_000L, 128L)
                // Post-first-frame callback must wait while Attempt 2 is still capturing, not fail on 20 bytes.
                controller.onFirstFrameRendered()
                // Early seek must use Attempt 2's 64 KiB pendingHead and resolve Cues accurately.
                assertEquals(mkv.targetOffset, map.getSeekPoints(60_500_000L).first.position)
                assertTrue(map.isResolved())
            } finally {
                ds.close()
                controller.release()
                server.shutdown()
            }
        }

        // 2c. clearSession() cancels an in-flight stalled Cues hydration HTTP call immediately.
        run {
            val cuesRequestArrived = CountDownLatch(1)
            val server = MockWebServer().apply {
                dispatcher = object : Dispatcher() {
                    override fun dispatch(request: RecordedRequest): MockResponse {
                        if (request.getHeader("Range") != null) {
                            cuesRequestArrived.countDown()
                            return MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE)
                        }
                        return MockResponse()
                            .setResponseCode(200)
                            .setHeader("Content-Length", mkv.bytes.size.toString())
                            .setBody(Buffer().write(mkv.bytes))
                    }
                }
                start()
            }
            val hydrationCalls = CopyOnWriteArrayList<Call>()
            val trackingFactory = MkvIgnitionController.HttpSources(Call.Factory { req ->
                client.newCall(req).also { call ->
                    if (req.header("Range") != null) hydrationCalls += call
                }
            })
            val controller = MkvIgnitionController(tempFolder.newFolder())
            val ds = controller.wrapFactory(trackingFactory).createDataSource()
            try {
                val url = server.url("/stalled-cues.mkv").toString()
                controller.armSession(url, capsuleKey = null, isMkv = true, startPositionMs = 0L, enableFastStart = true)
                ds.open(DataSpec(Uri.parse(url)))
                readFully(ds, MkvIgnitionController.HEAD_WINDOW_BYTES.toInt())
                checkNotNull(controller.captureSeekMapFactory(Uri.parse(url)))(61_000_000L, 128L)
                controller.onFirstFrameRendered()
                assertTrue("Expected stalled Cues Range request to start", cuesRequestArrived.await(3, TimeUnit.SECONDS))
                controller.clearSession()
                assertTrue("clearSession() must cancel in-flight Cues hydration call", hydrationCalls.any { it.isCanceled() })
                assertFalse(controller.hasRetainedHeadBuffer())
            } finally {
                ds.close()
                controller.release()
                server.shutdown()
            }
        }

        // 3. Early seek with head == null marks DeferredCuesSeekMap unavailable immediately (no 2s stall).
        run {
            val controller = MkvIgnitionController(tempFolder.newFolder())
            controller.wrapFactory(upstreamFactory)
            try {
                val url = "https://cdn.example/no-head.mkv"
                controller.armSession(url, capsuleKey = null, isMkv = true, startPositionMs = 0L, enableFastStart = true)
                val map = checkNotNull(controller.captureSeekMapFactory(Uri.parse(url)))(60_000_000L, 4096L)
                val startNs = System.nanoTime()
                val seekPoints = map.getSeekPoints(30_000_000L)
                val elapsedMs = (System.nanoTime() - startNs) / 1_000_000L
                assertEquals(4096L, seekPoints.first.position)
                assertTrue("Early seek without teed head must not stall for 2s (took ${elapsedMs}ms)", elapsedMs < 500L)
            } finally {
                controller.release()
            }
        }

        // 4. Failed Cues Range fetch (HTTP 500) marks map unavailable, releases head buffers, and writes no capsule.
        run {
            val server = MockWebServer().apply {
                dispatcher = object : Dispatcher() {
                    override fun dispatch(request: RecordedRequest): MockResponse {
                        val range = request.getHeader("Range")
                        if (range != null) return MockResponse().setResponseCode(500)
                        return MockResponse()
                            .setResponseCode(200)
                            .setHeader("Content-Length", mkv.bytes.size.toString())
                            .setBody(Buffer().write(mkv.bytes))
                    }
                }
                start()
            }
            val cacheDir = tempFolder.newFolder()
            val controller = MkvIgnitionController(cacheDir)
            val ds = controller.wrapFactory(upstreamFactory).createDataSource()
            try {
                val url = server.url("/cues-500.mkv").toString()
                controller.armSession(url, capsuleKey = null, isMkv = true, startPositionMs = 0L, enableFastStart = true)
                ds.open(DataSpec(Uri.parse(url)))
                readFully(ds, MkvIgnitionController.HEAD_WINDOW_BYTES.toInt())
                assertTrue(controller.hasRetainedHeadBuffer())
                val map = checkNotNull(controller.captureSeekMapFactory(Uri.parse(url)))(60_000_000L, 4096L)
                controller.onFirstFrameRendered()

                val deadline = System.currentTimeMillis() + 3_000L
                while (System.currentTimeMillis() < deadline && controller.hasRetainedHeadBuffer()) {
                    Thread.sleep(20)
                }
                assertFalse("Failed hydration must still release null-key head buffers", controller.hasRetainedHeadBuffer())
                assertFalse(map.isResolved())

                val startNs = System.nanoTime()
                assertEquals(4096L, map.getSeekPoints(30_000_000L).first.position)
                val elapsedMs = (System.nanoTime() - startNs) / 1_000_000L
                assertTrue("Seek after failed hydration must not stall (took ${elapsedMs}ms)", elapsedMs < 500L)
                assertEquals(0, cacheDir.resolve("mkv-capsules").listFiles { f -> f.name.endsWith(".cap") }.orEmpty().size)
            } finally {
                ds.close()
                controller.release()
                server.shutdown()
            }
        }

        client.dispatcher.executorService.shutdown()
        client.connectionPool.evictAll()
    }

    @Test
    fun largeHeaderKeepsTheTargetOpenAcrossBoundedContinuationsAndBalancesListeners() {
        val target = 1_800_000
        val file = syntheticFile(2_000_000)
        byteArrayOf(0x1f, 0x43, 0xb6.toByte(), 0x75).copyInto(file, target)
        val requests = CopyOnWriteArrayList<RecordedRequest>()
        val server = rangeServer(file, requests)
        val url = server.url("/api/v1/streams/lan/movie.mkv").toString()
        val controller = MkvIgnitionController(tempFolder.newFolder())
        val ds = controller.wrapFactory(MkvIgnitionController.HttpSources(OkHttpClient())).createDataSource()
        var starts = 0
        var ends = 0
        ds.addTransferListener(object : TransferListener {
            override fun onTransferInitializing(source: DataSource, spec: DataSpec, network: Boolean) {}
            override fun onTransferStart(source: DataSource, spec: DataSpec, network: Boolean) { starts++ }
            override fun onBytesTransferred(source: DataSource, spec: DataSpec, network: Boolean, count: Int) {}
            override fun onTransferEnd(source: DataSource, spec: DataSpec, network: Boolean) { ends++ }
        })
        try {
            controller.armSession(url, null, true, 6000, enableFastStart = true,
                brainResume = StreamPayloads.MkvResume(5000, target.toLong(), file.size.toLong()))
            ds.open(DataSpec(Uri.parse(url)))
            assertArrayEquals(file.copyOf(1_100_000), readFully(ds, 1_100_000))
            ds.close()
            ds.open(DataSpec.Builder().setUri(url).setPosition(target.toLong()).build())
            assertArrayEquals(file.copyOfRange(target, target + 128), readFully(ds, 128))
            ds.close()
            assertTrue(starts > 0)
            assertEquals(starts, ends)
            assertTrue(controller.currentSummary().contains("preopen=1"))
            assertEquals(listOf("bytes=$target-", "bytes=0-524287", "bytes=524288-1048575", "bytes=1048576-1572863"),
                requests.map { it.getHeader("Range") })
        } finally {
            ds.close()
            controller.release()
            server.shutdown()
        }
    }

    /** A DTS track whose first sample lies past the cached head must not cost the pre-opened resume Cluster. */
    @Test
    fun capsuleResumeKeepsTheTargetOpenWhileReadingPastTheCachedHead() {
        val window = MkvIgnitionController.HEAD_WINDOW_BYTES.toInt()
        val target = 1_800_000
        val file = syntheticFile(6_500_000)
        val key = MkvIgnitionController.buildCapsuleKey("0123456789abcdef0123456789abcdef01234567", 0)!!
        fun capsule(totalLength: Long) = MkvIgnitionCapsule(
            key, totalLength, file.copyOf(window), cuesOffset = -1L, cuesBytes = ByteArray(0),
            seekIndex = MkvSeekIndex(longArrayOf(0L, 5_000_000L), longArrayOf(1_000L, target.toLong()), 1_000L, 10_000_000L),
        )
        // The second capsule was cached from an earlier revision of the file.
        for (cachedLength in listOf(file.size.toLong(), file.size + 1L)) {
            val requests = CopyOnWriteArrayList<RecordedRequest>()
            val server = rangeServer(file, requests)
            val url = server.url("/movie.mkv").toString()
            val cacheDir = tempFolder.newFolder()
            MkvIgnitionCache(cacheDir.resolve("mkv-capsules")).apply { saveBlocking(capsule(cachedLength)) }.release()
            val controller = MkvIgnitionController(cacheDir)
            val ds = controller.wrapFactory(MkvIgnitionController.HttpSources(OkHttpClient())).createDataSource()
            try {
                assertEquals(5_000L, controller.armSession(url, key, true, 6_000, enableFastStart = true))
                ds.open(DataSpec(Uri.parse(url)))
                assertArrayEquals(file.copyOf(window), readFully(ds, window))
                if (cachedLength != file.size.toLong()) {
                    assertThrows(IOException::class.java) { ds.read(ByteArray(1), 0, 1) }
                    assertTrue(controller.currentSummary(), controller.currentSummary().contains("capsule=invalidated"))
                    continue
                }
                assertArrayEquals(file.copyOfRange(window, 1_100_000), readFully(ds, 1_100_000 - window))
                ds.close()
                ds.open(DataSpec.Builder().setUri(url).setPosition(target.toLong()).build())
                assertArrayEquals(file.copyOfRange(target, target + 128), readFully(ds, 128))
                assertTrue(controller.currentSummary(), controller.currentSummary().contains("preopen=1"))
                // Closing the continuation doesn't read out its remainder either.
                assertTrue(controller.currentSummary(), controller.currentSummary().endsWith("drain_kb=0"))
                // The pre-open and the first continuation run in parallel.
                assertEquals(
                    listOf("bytes=$window-${2 * window - 1}", "bytes=${2 * window}-${3 * window - 1}", "bytes=$target-").sorted(),
                    requests.map { it.getHeader("Range")!! }.sorted(),
                )
            } finally {
                ds.close()
                controller.release()
                server.shutdown()
            }
        }
    }

    /** Media3 cancels the header load by interrupting it, possibly just as it reads past the head window. */
    @Test
    fun interruptedHeaderContinuationKeepsTheTargetOpen() {
        val target = 1_800_000
        val file = syntheticFile(2_000_000)
        byteArrayOf(0x1f, 0x43, 0xb6.toByte(), 0x75).copyInto(file, target)
        val requests = CopyOnWriteArrayList<RecordedRequest>()
        val server = rangeServer(file, requests)
        val url = server.url("/api/v1/streams/lan/movie.mkv").toString()
        val controller = MkvIgnitionController(tempFolder.newFolder())
        val ds = controller.wrapFactory(MkvIgnitionController.HttpSources(OkHttpClient())).createDataSource()
        try {
            controller.armSession(url, null, true, 6000, enableFastStart = true,
                brainResume = StreamPayloads.MkvResume(5000, target.toLong(), file.size.toLong()))
            ds.open(DataSpec(Uri.parse(url)))
            readFully(ds, MkvIgnitionController.HEAD_WINDOW_BYTES.toInt())
            Thread.currentThread().interrupt()
            try {
                runCatching { ds.read(ByteArray(1), 0, 1) }
            } finally {
                Thread.interrupted()
            }
            ds.close()
            ds.open(DataSpec.Builder().setUri(url).setPosition(target.toLong()).build())
            assertArrayEquals(file.copyOfRange(target, target + 128), readFully(ds, 128))
            assertTrue(controller.currentSummary(), controller.currentSummary().contains("preopen=1"))
            assertEquals(1, requests.count { it.getHeader("Range") == "bytes=$target-" })
        } finally {
            ds.close()
            controller.release()
            server.shutdown()
        }
    }

    /** At 0:00 the pre-open is the continuation of the cached head, and claiming it already waits for it. */
    @Test(timeout = 20_000)
    fun readingPastTheCachedHeadDoesNotWaitForAPreopenThatIsNotAhead() {
        val window = MkvIgnitionController.HEAD_WINDOW_BYTES.toInt()
        val file = syntheticFile(window + 4_096)
        val server = rangeServer(file, CopyOnWriteArrayList())
        val url = server.url("/movie.mkv").toString()
        val key = MkvIgnitionController.buildCapsuleKey("0123456789abcdef0123456789abcdef01234567", 0)!!
        val cacheDir = tempFolder.newFolder()
        MkvIgnitionCache(cacheDir.resolve("mkv-capsules")).apply {
            saveBlocking(MkvIgnitionCapsule(key, file.size.toLong(), file.copyOf(window), -1L, ByteArray(0)))
        }.release()
        val controller = MkvIgnitionController(cacheDir)
        val ds = controller.wrapFactory(MkvIgnitionController.HttpSources(OkHttpClient())).createDataSource()
        try {
            controller.armSession(url, key, true)
            val session = MkvIgnitionController::class.java.getDeclaredField("activeSession")
                .apply { isAccessible = true }.get(controller) as MkvIgnitionController.ArmedSession
            session.cancelPreopen()
            // Never started, so waiting for it would take the whole hour.
            session.preopenedRange =
                MkvIgnitionController.PreopenedRange(url, window - 1L, awaitTimeoutMs = 3_600_000L)
            ds.open(DataSpec(Uri.parse(url)))
            assertArrayEquals(file, readFully(ds, file.size))
        } finally {
            ds.close()
            controller.release()
            server.shutdown()
        }
    }

    @Test
    fun oversizedHeaderSwitchesToStreamingAfterFourContinuations() {
        val target = 3_000_000
        val file = syntheticFile(target + 1024)
        byteArrayOf(0x1f, 0x43, 0xb6.toByte(), 0x75).copyInto(file, target)
        val requests = CopyOnWriteArrayList<RecordedRequest>()
        val server = rangeServer(file, requests)
        val url = server.url("/movie.mkv").toString()
        val controller = MkvIgnitionController(tempFolder.newFolder())
        val ds = controller.wrapFactory(MkvIgnitionController.HttpSources(OkHttpClient())).createDataSource()
        try {
            controller.armSession(url, null, true, 6000, enableFastStart = true,
                brainResume = StreamPayloads.MkvResume(5000, target.toLong(), file.size.toLong()))
            ds.open(DataSpec(Uri.parse(url)))
            assertArrayEquals(file, readFully(ds, file.size))
            val window = 512 * 1024
            val bounded = List(5) { "bytes=${it * window}-${(it + 1) * window - 1}" }
            assertEquals(listOf("bytes=$target-") + bounded + "bytes=${5 * window}-",
                requests.map { it.getHeader("Range") })
            assertTrue(controller.currentSummary().contains("preopen=0"))
        } finally {
            ds.close()
            controller.release()
            server.shutdown()
        }
    }

    @Test
    fun headerContinuationRejectsWrongStartOrEndEvenWhenTotalMatches() {
        val target = 1_200_000
        val file = syntheticFile(target + 1024)
        byteArrayOf(0x1f, 0x43, 0xb6.toByte(), 0x75).copyInto(file, target)
        for (badSpan in listOf("524287-1048574", "524288-1048574")) {
            val server = rangeServer(file, CopyOnWriteArrayList()) { start, end, total ->
                if (start == 524288) "bytes $badSpan/$total" else "bytes $start-$end/$total"
            }
            val url = server.url("/movie.mkv").toString()
            val controller = MkvIgnitionController(tempFolder.newFolder())
            val ds = controller.wrapFactory(MkvIgnitionController.HttpSources(OkHttpClient())).createDataSource()
            try {
                controller.armSession(url, null, true, 6000, enableFastStart = true,
                    brainResume = StreamPayloads.MkvResume(5000, target.toLong(), file.size.toLong()))
                ds.open(DataSpec(Uri.parse(url)))
                assertEquals(524288, readFully(ds, 524288).size)
                val error = assertThrows(IOException::class.java) { ds.read(ByteArray(1), 0, 1) }
                assertEquals("MKV range mismatch", error.message)
            } finally {
                ds.close()
                controller.release()
                server.shutdown()
            }
        }
    }

    @Test
    fun lateExtractorCannotSeedTheNextSessionEvenForTheSameUrl() {
        val controller = MkvIgnitionController(tempFolder.newFolder())
        val url = "https://cdn.example/movie.mkv"
        try {
            controller.armSession(url, null, true, enableFastStart = true)
            assertNull(controller.captureSeekMapFactory(Uri.parse("https://cdn.example/previous.mkv")))
            val oldExtractor = checkNotNull(controller.captureSeekMapFactory(Uri.parse(url)))
            controller.armSession(url, null, true, enableFastStart = true)
            oldExtractor(10_000_000L, 123L)
            val current = checkNotNull(controller.captureSeekMapFactory(Uri.parse(url)))(20_000_000L, 456L)
            assertEquals(20_000_000L, current.durationUs)
            assertEquals(456L, current.getSeekPoints(0L).first.position)
        } finally {
            controller.release()
        }
    }

    @Test
    fun speculativeRangeRejectsHttp200BeforeSkippingAndCancelsBlockedCalls() {
        val server = MockWebServer()
        server.enqueue(MockResponse().setBody("Range ignored"))
        server.enqueue(MockResponse().setSocketPolicy(SocketPolicy.NO_RESPONSE))
        val url = server.url("/movie.mkv").toString()
        val client = OkHttpClient()
        lateinit var call: Call
        val sources = MkvIgnitionController.HttpSources(Call.Factory {
            client.newCall(it).also { created -> call = created }
        })
        val worker = Executors.newSingleThreadExecutor()
        try {
            // A small offset would let Media3 skip successfully and falsely report READY.
            val ignored = MkvIgnitionController.PreopenedRange(url, 2L)
            ignored.start(sources.ranges(ignored), worker)
            assertFalse(ignored.awaitReady())
            assertTrue(call.isCanceled())
            assertEquals("bytes=2-", server.takeRequest(2, TimeUnit.SECONDS)?.getHeader("Range"))

            val blocked = MkvIgnitionController.PreopenedRange(url, 4_000_000_000L)
            blocked.start(sources.ranges(blocked), worker)
            assertEquals("bytes=4000000000-", server.takeRequest(2, TimeUnit.SECONDS)?.getHeader("Range"))
            blocked.cancel()
            assertTrue(call.isCanceled())
            worker.shutdown()
            assertTrue(worker.awaitTermination(2, TimeUnit.SECONDS))
        } finally {
            worker.shutdownNow()
            server.shutdown()
        }
    }

    @Test
    fun missingInvalidAndStaleBrainResumePointsKeepStockCuesSeeking() {
        val bytes = syntheticFile(800_000)
        val requests = CopyOnWriteArrayList<RecordedRequest>()
        val server = rangeServer(bytes, requests)
        val url = server.url("/movie.mkv").toString()
        val controller = MkvIgnitionController(tempFolder.newFolder())
        val factory = controller.wrapFactory(MkvIgnitionController.HttpSources(OkHttpClient()))
        val point = StreamPayloads.MkvResume(5000, 700_000, bytes.size.toLong())
        try {
            for (bad in listOf(null, point.copy(clusterOffset = 0), point.copy(clusterOffset = bytes.size.toLong()),
                point.copy(timeMs = 6001), point.copy(totalLength = -1),
                point.copy(clusterOffset = 100, totalLength = MkvIgnitionController.HEAD_WINDOW_BYTES))) {
                assertEquals(6000L, controller.armSession(url, null, true, 6000, enableFastStart = true, brainResume = bad))
                assertNull(controller.captureSeekMapFactory(Uri.parse(url)))
            }
            controller.armSession(url, null, false, 6000, enableFastStart = true, brainResume = point)
            assertNull(controller.captureSeekMapFactory(Uri.parse(url)))
            controller.armSession(url, null, true, 0, enableFastStart = true, brainResume = point)
            assertNotNull(controller.captureSeekMapFactory(Uri.parse(url)))
            assertTrue(requests.isEmpty())
            assertEquals(6000L, controller.armSession(url, null, true, 6000, enableFastStart = true, brainResume = point))
            val ds = factory.createDataSource()
            try {
                assertEquals(bytes.size.toLong(), ds.open(DataSpec(Uri.parse(url))))
                assertNull(controller.captureSeekMapFactory(Uri.parse(url)))
                assertArrayEquals(bytes.copyOf(128), readFully(ds, 128))
            } finally {
                ds.close()
            }
        } finally {
            controller.release()
            server.shutdown()
        }
    }

    @Test
    fun boundedRangeKeepAliveReusesSingleTcpSocketAndPersistsDiskCapsule() {
        val totalSize = 6 * 1024 * 1024 // 6 MiB synthetic MKV
        val payload = syntheticFile(totalSize)
        val requests = CopyOnWriteArrayList<RecordedRequest>()
        val server = rangeServer(payload, requests)
        val cacheDir = tempFolder.newFolder("cache-ka")
        val client = OkHttpClient.Builder().build()
        val upstreamFactory = MkvIgnitionController.HttpSources(client)
        val key = MkvIgnitionController.buildCapsuleKey("0123456789abcdef0123456789abcdef01234567", 0)!!

        try {
            val url = server.url("/movie.mkv").toString()
            val controller1 = MkvIgnitionController(cacheDir)
            controller1.armSession(url, key, isMkv = true)
            val ds1 = controller1.wrapFactory(upstreamFactory).createDataSource()

            // 1. Head open @ pos=0 (length=UNSET): should send bounded 512 KiB Range, return full totalSize,
            // normalize Content-Type to video/x-matroska, and drain unread tail on close() to keep socket warm.
            val headLen = ds1.open(DataSpec(Uri.parse(url)))
            assertEquals(totalSize.toLong(), headLen)
            assertEquals(
                listOf(MimeTypes.VIDEO_MATROSKA),
                ds1.responseHeaders["Content-Type"],
            )
            val headRead = readFully(ds1, 32 * 1024)
            assertArrayEquals(payload.copyOfRange(0, 32 * 1024), headRead)
            ds1.close()

            // 2. EOF Cues jump @ total - 256 KiB: reuses the SAME warm HTTP/1.1 connection (sequenceNumber == 1)!
            val cuesPos = (totalSize - 256 * 1024).toLong()
            val cuesLen = ds1.open(DataSpec.Builder().setUri(url).setPosition(cuesPos).build())
            assertEquals(256L * 1024L, cuesLen)
            val cuesRead = readFully(ds1, 64 * 1024)
            assertArrayEquals(payload.copyOfRange(cuesPos.toInt(), cuesPos.toInt() + 64 * 1024), cuesRead)
            ds1.close()

            // 3. Cluster read @ 2 MiB: reuses the SAME warm HTTP/1.1 connection (sequenceNumber == 2)!
            val clusterPos = 2L * 1024L * 1024L
            ds1.open(DataSpec.Builder().setUri(url).setPosition(clusterPos).build())
            val clusterRead = readFully(ds1, 16 * 1024)
            assertArrayEquals(payload.copyOfRange(clusterPos.toInt(), clusterPos.toInt() + 16 * 1024), clusterRead)
            ds1.close()

            assertEquals("Expected exactly 3 upstream Range requests", 3, requests.size)
            assertEquals("bytes=0-${MkvIgnitionController.HEAD_WINDOW_BYTES - 1}", requests[0].getHeader("Range"))
            assertEquals("bytes=$cuesPos-${totalSize - 1}", requests[1].getHeader("Range"))
            assertEquals("bytes=$clusterPos-", requests[2].getHeader("Range"))
            assertEquals(0, requests[0].sequenceNumber)
            assertEquals("Cues request must reuse warm socket #0", 1, requests[1].sequenceNumber)
            assertEquals("Cluster request must reuse warm socket #0", 2, requests[2].sequenceNumber)

            // Wait briefly for the async capsule write to flush to disk.
            val capsuleDir = cacheDir.resolve("mkv-capsules")
            val deadline = System.currentTimeMillis() + 3_000L
            while (System.currentTimeMillis() < deadline &&
                capsuleDir.listFiles { f -> f.name.endsWith(".cap") }.orEmpty().isEmpty()
            ) {
                Thread.sleep(20)
            }
            assertTrue("Disk capsule file should exist", capsuleDir.listFiles { f -> f.name.endsWith(".cap") }.orEmpty().isNotEmpty())

            // 4. Fresh controller (cold in-memory cache, reads from disk!) on a DIFFERENT CDN URL for the same torrent:
            // Head + Cues must be served with ZERO upstream HTTP calls, then single WAN GET at resume Cluster!
            requests.clear()
            val url2 = server.url("/cdn-edge-2/movie.mkv").toString()
            val controller2 = MkvIgnitionController(cacheDir)
            controller2.armSession(url2, key, isMkv = true)
            val ds2 = controller2.wrapFactory(upstreamFactory).createDataSource()

            assertEquals(totalSize.toLong(), ds2.open(DataSpec(Uri.parse(url2))))
            assertArrayEquals(payload.copyOfRange(0, 48 * 1024), readFully(ds2, 48 * 1024))
            ds2.close()

            assertEquals(256L * 1024L, ds2.open(DataSpec.Builder().setUri(url2).setPosition(cuesPos).build()))
            assertArrayEquals(payload.copyOfRange(cuesPos.toInt(), cuesPos.toInt() + 64 * 1024), readFully(ds2, 64 * 1024))
            ds2.close()

            assertEquals("Head + Cues on resume must make 0 WAN HTTP requests", 0, requests.size)
            assertTrue(controller2.currentSummary().contains("capsule=hit(2)"))

            // Single WAN GET straight at the resume Cluster!
            val resumePos = 3L * 1024L * 1024L
            ds2.open(DataSpec.Builder().setUri(url2).setPosition(resumePos).build())
            assertArrayEquals(payload.copyOfRange(resumePos.toInt(), resumePos.toInt() + 32 * 1024), readFully(ds2, 32 * 1024))
            ds2.close()

            assertEquals("Resume play must make only 1 WAN request", 1, requests.size)
            assertEquals("bytes=$resumePos-", requests[0].getHeader("Range"))
        } finally {
            server.shutdown()
            client.dispatcher.executorService.shutdown()
            client.connectionPool.evictAll()
        }
    }

    @Test
    fun addonRelayHeadWindowClosesWithoutDraining() {
        val totalSize = 6 * 1024 * 1024
        val payload = syntheticFile(totalSize)
        val requests = CopyOnWriteArrayList<RecordedRequest>()
        val server = rangeServer(payload, requests)
        val client = OkHttpClient.Builder().build()
        val upstreamFactory = MkvIgnitionController.HttpSources(client)

        fun drainKbAfterHeadRead(path: String): String {
            val url = server.url(path).toString()
            val controller = MkvIgnitionController(tempFolder.newFolder())
            val ds = controller.wrapFactory(upstreamFactory).createDataSource()
            controller.armSession(url, capsuleKey = null, isMkv = true)
            assertEquals(totalSize.toLong(), ds.open(DataSpec(Uri.parse(url))))
            assertArrayEquals(payload.copyOfRange(0, 32 * 1024), readFully(ds, 32 * 1024))
            ds.close()
            return controller.currentSummary().substringAfter("drain_kb=")
        }

        try {
            // Both take the bounded head window; only the CDN reads the rest of it on close.
            assertEquals("480", drainKbAfterHeadRead("/movie.mkv"))
            assertEquals("0", drainKbAfterHeadRead("/api/v1/addons/media/0123456789abcdef?t=grant"))
            assertEquals(2, requests.size)
            assertEquals("bytes=0-${MkvIgnitionController.HEAD_WINDOW_BYTES - 1}", requests[1].getHeader("Range"))
        } finally {
            server.shutdown()
            client.dispatcher.executorService.shutdown()
            client.connectionPool.evictAll()
        }
    }

    @Test
    fun addonRelayIsNeverPreopenedFromACapsule() {
        val totalSize = 6 * 1024 * 1024
        val payload = syntheticFile(totalSize)
        val requests = CopyOnWriteArrayList<RecordedRequest>()
        val server = rangeServer(payload, requests)
        val cacheDir = tempFolder.newFolder("cache-relay")
        val client = OkHttpClient.Builder().build()
        val upstreamFactory = MkvIgnitionController.HttpSources(client)
        val key = MkvIgnitionController.buildCapsuleKey("0123456789abcdef0123456789abcdef01234567", 0)!!

        fun awaitRequests(count: Int) {
            val deadline = System.currentTimeMillis() + 3_000L
            while (System.currentTimeMillis() < deadline && requests.size < count) Thread.sleep(20)
        }

        try {
            // Save a head + Cues capsule for the key, as an earlier play would.
            val cdn = server.url("/movie.mkv").toString()
            val seed = MkvIgnitionController(cacheDir)
            seed.armSession(cdn, key, isMkv = true)
            val ds = seed.wrapFactory(upstreamFactory).createDataSource()
            ds.open(DataSpec(Uri.parse(cdn)))
            readFully(ds, 32 * 1024)
            ds.close()
            val cuesPos = (totalSize - 256 * 1024).toLong()
            ds.open(DataSpec.Builder().setUri(cdn).setPosition(cuesPos).build())
            readFully(ds, 64 * 1024)
            ds.close()
            val capsuleDir = cacheDir.resolve("mkv-capsules")
            val deadline = System.currentTimeMillis() + 3_000L
            while (System.currentTimeMillis() < deadline &&
                capsuleDir.listFiles { f -> f.name.endsWith(".cap") }.orEmpty().isEmpty()
            ) {
                Thread.sleep(20)
            }

            // A CDN URL with that capsule is pre-opened at the end of the cached head...
            requests.clear()
            val withCdn = MkvIgnitionController(cacheDir)
            withCdn.wrapFactory(upstreamFactory)
            withCdn.armSession(server.url("/cdn-edge-2/movie.mkv").toString(), key, isMkv = true)
            awaitRequests(1)
            assertEquals(1, requests.size)
            withCdn.release()

            // ...an addon relay is not.
            requests.clear()
            val withRelay = MkvIgnitionController(cacheDir)
            withRelay.wrapFactory(upstreamFactory)
            withRelay.armSession(server.url("/api/v1/addons/media/0123456789abcdef?t=grant").toString(), key, isMkv = true)
            Thread.sleep(300)
            assertEquals(0, requests.size)
            withRelay.release()
        } finally {
            server.shutdown()
            client.dispatcher.executorService.shutdown()
            client.connectionPool.evictAll()
        }
    }

    @Test
    fun seamlessContinuationPastHeadWindowReadsAllBytesWithoutPrematureEof() {
        val totalSize = 2 * 1024 * 1024
        val payload = syntheticFile(totalSize)
        val requests = CopyOnWriteArrayList<RecordedRequest>()
        val server = rangeServer(payload, requests)
        val client = OkHttpClient.Builder().build()

        try {
            val url = server.url("/continuous.mkv").toString()
            val controller = MkvIgnitionController(tempFolder.newFolder("cache-cont"))
            controller.armSession(url, capsuleKey = null, isMkv = true)
            val ds = controller.wrapFactory(MkvIgnitionController.HttpSources(client)).createDataSource()

            assertEquals(totalSize.toLong(), ds.open(DataSpec(Uri.parse(url))))
            val readLen = 700 * 1024 // Past HEAD_WINDOW_BYTES (512 KiB)
            val got = readFully(ds, readLen)
            ds.close()

            assertEquals(readLen, got.size)
            assertArrayEquals(payload.copyOfRange(0, readLen), got)
            assertEquals(2, requests.size)
            assertEquals("bytes=0-${MkvIgnitionController.HEAD_WINDOW_BYTES - 1}", requests[0].getHeader("Range"))
            assertEquals("bytes=${MkvIgnitionController.HEAD_WINDOW_BYTES}-", requests[1].getHeader("Range"))
            assertEquals("Continuation must reuse warm socket #0", 1, requests[1].sequenceNumber)
        } finally {
            server.shutdown()
            client.dispatcher.executorService.shutdown()
            client.connectionPool.evictAll()
        }
    }

    @Test
    fun nonRange200OkServerDegradesCleanlyToPassthrough() {
        val payload = syntheticFile(900 * 1024)
        val requests = CopyOnWriteArrayList<RecordedRequest>()
        val server = rangeServer(payload, requests, supportRange = false)
        val client = OkHttpClient.Builder().build()

        try {
            val url = server.url("/no-range.mkv").toString()
            val controller = MkvIgnitionController(tempFolder.newFolder("cache-200"))
            controller.armSession(url, capsuleKey = null, isMkv = true)
            val ds = controller.wrapFactory(MkvIgnitionController.HttpSources(client)).createDataSource()

            assertEquals(payload.size.toLong(), ds.open(DataSpec(Uri.parse(url))))
            val got = readFully(ds, payload.size)
            ds.close()

            assertArrayEquals(payload, got)
            assertEquals("First probe discovers 200 OK, fallback re-opens unbounded stream", 2, requests.size)
        } finally {
            server.shutdown()
            client.dispatcher.executorService.shutdown()
            client.connectionPool.evictAll()
        }
    }

    @Test
    fun staleCapsuleSizeMismatchEvictsCacheAndThrowsForCleanRetry() {
        val oldSize = 4 * 1024 * 1024
        val newSize = 5 * 1024 * 1024
        val newPayload = syntheticFile(newSize)
        val requests = CopyOnWriteArrayList<RecordedRequest>()
        val server = rangeServer(newPayload, requests)
        val cacheDir = tempFolder.newFolder("cache-stale")
        val client = OkHttpClient.Builder().build()
        val url = server.url("/changed.mkv").toString()
        val seed = MkvIgnitionCache(cacheDir.resolve("mkv-capsules"))
        try {
            // Exercise an unbounded Cluster request and a bounded EOF probe.
            for ((idx, position) in listOf(1024L * 1024L, oldSize - 128L * 1024L).withIndex()) {
                val key = MkvIgnitionController.buildCapsuleKey("abcdef0123456789abcdef0123456789abcdef01", idx)!!
                seed.saveBlocking(MkvIgnitionCapsule(
                    key = key,
                    totalLength = oldSize.toLong(),
                    headBytes = syntheticFile(64 * 1024),
                    cuesOffset = -1L,
                    cuesBytes = ByteArray(0),
                    seekIndex = MkvSeekIndex(longArrayOf(0L), longArrayOf(123L), 123L, 60_000_000L),
                ))
                val controller = MkvIgnitionController(cacheDir)
                controller.armSession(url, key, isMkv = true, enableFastStart = true)
                val createMap = checkNotNull(controller.captureSeekMapFactory(Uri.parse(url)))
                val retained = createMap(55_000_000L, 456L)
                assertTrue(retained.isResolved())
                assertEquals(123L, retained.getSeekPoints(10_000_000L).first.position)
                val ds = controller.wrapFactory(MkvIgnitionController.HttpSources(client)).createDataSource()
                try {
                    val error = assertThrows(IOException::class.java) {
                        ds.open(DataSpec.Builder().setUri(url).setPosition(position).build())
                    }
                    assertTrue(error.message.orEmpty().contains("capsule size mismatch"))
                    assertTrue(controller.currentSummary().contains("capsule=invalidated"))
                    assertNull(controller.captureSeekMapFactory(Uri.parse(url)))
                    assertFalse(retained.isResolved())
                    assertEquals(456L, retained.getSeekPoints(10_000_000L).first.position)
                    assertEquals(55_000_000L, retained.durationUs)
                    assertFalse(createMap(60_000_000L, 456L).isResolved())
                } finally {
                    ds.close()
                    controller.release()
                }
            }
        } finally {
            seed.release()
            server.shutdown()
            client.dispatcher.executorService.shutdown()
            client.connectionPool.evictAll()
        }
    }

    @Test
    fun containerMimeInferenceUsesReleaseFilenameEvenForOpaqueDebridUrls() {
        assertEquals(
            MimeTypes.VIDEO_MATROSKA,
            MkvIgnitionController.inferContainerMimeType(
                "https://cdn.example.com/d/opaque-token-12345",
                "Dune.2021.2160p.DV.REMUX.mkv",
            ),
        )
        assertEquals(
            MimeTypes.VIDEO_MATROSKA,
            MkvIgnitionController.inferContainerMimeType(
                "https://cdn.example.com/files/movie.MKV?sig=abc",
                null,
            ),
        )
        assertEquals(
            MimeTypes.VIDEO_MP4,
            MkvIgnitionController.inferContainerMimeType("https://cdn.example.com/trailer.mp4", null),
        )
        assertNull(
            MkvIgnitionController.inferContainerMimeType("https://cdn.example.com/d/opaque", null),
        )
    }

    private class StubHttpDataSource(
        private val onOpen: () -> Long,
        private val closeCount: AtomicInteger,
    ) : HttpDataSource {
        override fun addTransferListener(transferListener: TransferListener) {}
        override fun open(dataSpec: DataSpec): Long = onOpen()
        override fun read(buffer: ByteArray, offset: Int, length: Int): Int = C.RESULT_END_OF_INPUT
        override fun getUri(): Uri? = null
        override fun getResponseHeaders(): Map<String, List<String>> = emptyMap()
        override fun close() {
            closeCount.incrementAndGet()
        }
        override fun setRequestProperty(name: String, value: String) {}
        override fun clearRequestProperty(name: String) {}
        override fun clearAllRequestProperties() {}
        override fun getResponseCode(): Int = 206
    }

    private fun stubHttpFactory(onOpen: () -> Long, closeCount: AtomicInteger): HttpDataSource.Factory =
        object : HttpDataSource.Factory {
            override fun createDataSource(): HttpDataSource = StubHttpDataSource(onOpen, closeCount)
            override fun setDefaultRequestProperties(defaultRequestProperties: Map<String, String>): HttpDataSource.Factory = this
        }

    @Test
    fun preopenedRangeClosesDataSourceOnStartCancelRace() {
        val openEntered = CountDownLatch(1)
        val allowOpenFinish = CountDownLatch(1)
        val closes = AtomicInteger(0)
        val executor = Executors.newSingleThreadExecutor()
        try {
            val pre = MkvIgnitionController.PreopenedRange("https://cdn.example/a.mkv", 512L)
            pre.start(
                stubHttpFactory({
                    openEntered.countDown()
                    allowOpenFinish.await(5, TimeUnit.SECONDS)
                    1024L
                }, closes),
                executor,
            )
            assertTrue(openEntered.await(5, TimeUnit.SECONDS))
            pre.cancel()
            allowOpenFinish.countDown()
            executor.shutdown()
            assertTrue(executor.awaitTermination(5, TimeUnit.SECONDS))
            assertEquals("open completing after cancel must close HttpDataSource exactly once", 1, closes.get())
            assertNull(pre.claim("https://cdn.example/a.mkv", 512L))
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun preopenedRangeClosesDataSourceAfterClaimTimeout() {
        val openEntered = CountDownLatch(1)
        val allowOpenFinish = CountDownLatch(1)
        val closes = AtomicInteger(0)
        val executor = Executors.newSingleThreadExecutor()
        try {
            val pre = MkvIgnitionController.PreopenedRange("https://cdn.example/b.mkv", 1024L, awaitTimeoutMs = 25L)
            pre.start(
                stubHttpFactory({
                    openEntered.countDown()
                    allowOpenFinish.await(5, TimeUnit.SECONDS)
                    2048L
                }, closes),
                executor,
            )
            assertTrue(openEntered.await(5, TimeUnit.SECONDS))
            assertNull("claim must time out while open is still blocked", pre.claim("https://cdn.example/b.mkv", 1024L))
            allowOpenFinish.countDown()
            executor.shutdown()
            assertTrue(executor.awaitTermination(5, TimeUnit.SECONDS))
            assertEquals("late open after claim timeout must close HttpDataSource exactly once", 1, closes.get())
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun preopenedRangeClaimCancelRaceNeverLeaksOrDoubleCloses() {
        val executor = Executors.newCachedThreadPool()
        try {
            repeat(50) {
                val closes = AtomicInteger(0)
                val openDone = CountDownLatch(1)
                val openExecutor = Executors.newSingleThreadExecutor()
                try {
                    val pre = MkvIgnitionController.PreopenedRange("https://cdn.example/c.mkv", 2048L)
                    pre.start(
                        stubHttpFactory({
                            openDone.countDown()
                            4096L
                        }, closes),
                        openExecutor,
                    )
                    assertTrue(openDone.await(5, TimeUnit.SECONDS))
                    val gate = CountDownLatch(1)
                    var claimedDs: HttpDataSource? = null
                    val claimFuture = executor.submit {
                        gate.await(5, TimeUnit.SECONDS)
                        claimedDs = pre.claim("https://cdn.example/c.mkv", 2048L)?.first
                    }
                    val cancelFuture = executor.submit {
                        gate.await(5, TimeUnit.SECONDS)
                        pre.cancel()
                    }
                    gate.countDown()
                    claimFuture.get(5, TimeUnit.SECONDS)
                    cancelFuture.get(5, TimeUnit.SECONDS)
                    // Wait for start()'s worker to finish releasing any HttpDataSource
                    // that lost the race to cancel() while ds.open() was returning.
                    openExecutor.shutdown()
                    assertTrue(openExecutor.awaitTermination(5, TimeUnit.SECONDS))
                    if (claimedDs != null) {
                        assertEquals("cancel must not close a claimed HttpDataSource", 0, closes.get())
                        claimedDs!!.close()
                    }
                    assertEquals("HttpDataSource must be closed exactly once", 1, closes.get())
                } finally {
                    openExecutor.shutdownNow()
                }
            }
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun preopenedRangeCancelWakesBlockedClaimImmediately() {
        val openEntered = CountDownLatch(1)
        val allowOpenFinish = CountDownLatch(1)
        val closes = AtomicInteger(0)
        val executor = Executors.newCachedThreadPool()
        try {
            // Default 1500ms await timeout: cancel() must wake claim() immediately instead of stalling.
            val pre = MkvIgnitionController.PreopenedRange("https://cdn.example/wake.mkv", 4096L)
            pre.start(
                stubHttpFactory({
                    openEntered.countDown()
                    allowOpenFinish.await(5, TimeUnit.SECONDS)
                    8192L
                }, closes),
                executor,
            )
            assertTrue(openEntered.await(5, TimeUnit.SECONDS))
            val claimStart = System.nanoTime()
            val claimFuture = executor.submit<Pair<HttpDataSource, Long>?> {
                pre.claim("https://cdn.example/wake.mkv", 4096L)
            }
            Thread.sleep(30)
            pre.cancel()
            assertNull(claimFuture.get(1, TimeUnit.SECONDS))
            val elapsedMs = (System.nanoTime() - claimStart) / 1_000_000L
            assertTrue("cancel() should wake claim() well before 1500ms timeout (took ${elapsedMs}ms)", elapsedMs < 500L)
            allowOpenFinish.countDown()
            executor.shutdown()
            assertTrue(executor.awaitTermination(5, TimeUnit.SECONDS))
            assertEquals(1, closes.get())
        } finally {
            executor.shutdownNow()
        }
    }

    @Test
    fun controllerReleaseShutsDownBothExecutorsAndGuardsPrefetch() {
        val controller = MkvIgnitionController(tempFolder.newFolder("release-test"))
        assertTrue(!controller.isReleased())
        controller.release()
        assertTrue(controller.isReleased())
        // Must be a safe no-op after release (never throws RejectedExecutionException).
        controller.prefetchCapsuleAsync("0123456789abcdef0123456789abcdef01234567:0")
    }
}
