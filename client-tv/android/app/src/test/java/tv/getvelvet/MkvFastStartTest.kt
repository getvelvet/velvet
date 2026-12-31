@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.net.Uri
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.Timeline
import androidx.media3.datasource.DataSpec
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.LoadControl
import androidx.media3.exoplayer.analytics.PlayerId
import androidx.media3.exoplayer.source.MediaSource
import androidx.media3.exoplayer.source.SinglePeriodTimeline
import androidx.media3.exoplayer.source.TrackGroupArray
import androidx.media3.extractor.SeekPoint
import okhttp3.OkHttpClient
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okio.Buffer
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.util.concurrent.CopyOnWriteArrayList

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class MkvFastStartTest {

    @get:Rule
    val tempFolder = TemporaryFolder()

    // Minimal EBML encoding helpers for synthetic Matroska fixtures.
    private fun ebmlSize(len: Int): ByteArray {
        return when {
            len < 0x7F -> byteArrayOf((0x80 or len).toByte())
            len < 0x3FFF -> byteArrayOf((0x40 or (len shr 8)).toByte(), (len and 0xFF).toByte())
            else -> byteArrayOf(
                (0x20 or (len shr 16)).toByte(),
                ((len shr 8) and 0xFF).toByte(),
                (len and 0xFF).toByte(),
            )
        }
    }

    private fun elem(idBytes: ByteArray, body: ByteArray): ByteArray {
        val out = ByteArrayOutputStream()
        out.write(idBytes)
        out.write(ebmlSize(body.size))
        out.write(body)
        return out.toByteArray()
    }

    private fun uintBytes(v: Long): ByteArray {
        val out = ByteArrayOutputStream()
        var started = false
        for (shift in 56 downTo 0 step 8) {
            val b = ((v ushr shift) and 0xFFL).toInt()
            if (b != 0 || started || shift == 0) {
                out.write(b)
                started = true
            }
        }
        return out.toByteArray()
    }

    private fun buildSyntheticMkvHeadAndCues(): Triple<ByteArray, ByteArray, Long> {
        val ebmlHeader = elem(byteArrayOf(0x1A, 0x45, 0xDF.toByte(), 0xA3.toByte()), byteArrayOf(0x42, 0x86.toByte(), 0x81.toByte(), 0x01))
        val segIdAndUnknownSize = byteArrayOf(
            0x18, 0x53, 0x80.toByte(), 0x67,
            0x01, 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte(),
        )
        val segDataOffset = (ebmlHeader.size + segIdAndUnknownSize.size).toLong()
        val cuesRelPos = 2_000_000L

        val seekId = elem(byteArrayOf(0x53, 0xAB.toByte()), byteArrayOf(0x1C, 0x53, 0xBB.toByte(), 0x6B))
        val seekPos = elem(byteArrayOf(0x53, 0xAC.toByte()), uintBytes(cuesRelPos))
        val seekEntry = elem(byteArrayOf(0x4D, 0xBB.toByte()), seekId + seekPos)
        val seekHead = elem(byteArrayOf(0x11, 0x4D, 0x9B.toByte(), 0x74), seekEntry)

        val scale = elem(byteArrayOf(0x2A, 0xD7.toByte(), 0xB1.toByte()), uintBytes(1_000_000L))
        val durBuf = ByteBuffer.allocate(8).putDouble(7200_000.0).array() // 2 hours in ms
        val dur = elem(byteArrayOf(0x44, 0x89.toByte()), durBuf)
        val info = elem(byteArrayOf(0x15, 0x49, 0xA9.toByte(), 0x66), scale + dur)

        val videoEntry = elem(
            byteArrayOf(0xAE.toByte()),
            elem(byteArrayOf(0xD7.toByte()), uintBytes(1L)) + elem(byteArrayOf(0x83.toByte()), uintBytes(1L)),
        )
        val subEntry = elem(
            byteArrayOf(0xAE.toByte()),
            elem(byteArrayOf(0xD7.toByte()), uintBytes(3L)) + elem(byteArrayOf(0x83.toByte()), uintBytes(17L)),
        )
        val tracks = elem(byteArrayOf(0x16, 0x54, 0xAE.toByte(), 0x6B), videoEntry + subEntry)
        val clusterHeader = byteArrayOf(0x1F, 0x43, 0xB6.toByte(), 0x75, 0x84.toByte(), 0x00, 0x00, 0x00, 0x00)

        val head = ebmlHeader + segIdAndUnknownSize + seekHead + info + tracks + clusterHeader

        // Cues with both video (track 1) and subtitle (track 3) CuePoints — parser must keep video only!
        val cuePoints = ByteArrayOutputStream()
        for ((tMs, track, clusterRel) in listOf(
            Triple(0L, 1L, 128L),
            Triple(1000L, 3L, 200L), // subtitle cue: must be ignored
            Triple(2000L, 1L, 500_000L),
            Triple(4000L, 3L, 800_000L), // subtitle cue: must be ignored
            Triple(5000L, 1L, 1_200_000L),
        )) {
            val tp = elem(
                byteArrayOf(0xB7.toByte()),
                elem(byteArrayOf(0xF7.toByte()), uintBytes(track)) +
                    elem(byteArrayOf(0xF1.toByte()), uintBytes(clusterRel)),
            )
            cuePoints.write(elem(byteArrayOf(0xBB.toByte()), elem(byteArrayOf(0xB3.toByte()), uintBytes(tMs)) + tp))
        }
        val cues = elem(byteArrayOf(0x1C, 0x53, 0xBB.toByte(), 0x6B), cuePoints.toByteArray())
        return Triple(head, cues, segDataOffset + cuesRelPos)
    }

    @Test
    fun ebmlParserExtractsHeadAndVideoOnlyKeyframesAndRoundTripsVkc2Capsule() {
        val (head, cues, expectedCuesOff) = buildSyntheticMkvHeadAndCues()
        val totalLength = expectedCuesOff + cues.size + 1024L

        val headInfo = MkvEbmlParser.parseHead(head, totalLength)
        assertNotNull(headInfo)
        assertEquals(expectedCuesOff, headInfo!!.cuesFileOffset)
        assertEquals(1L, headInfo.videoTrackNumber)
        assertEquals(7_200_000_000L, headInfo.durationUs)
        assertTrue(headInfo.firstClusterOffset > headInfo.segmentDataOffset)

        val idx = MkvEbmlParser.parseCues(
            cuesBytes = cues,
            segmentDataOffset = headInfo.segmentDataOffset,
            timecodeScaleNs = headInfo.timecodeScaleNs,
            videoTrackNumber = headInfo.videoTrackNumber,
            firstClusterOffset = headInfo.firstClusterOffset,
            durationUs = headInfo.durationUs,
        )
        assertNotNull(idx)
        assertEquals("Only 3 video keyframes kept (subtitle cues skipped)", 3, idx!!.size)
        assertArrayEquals(longArrayOf(0L, 2_000_000L, 5_000_000L), idx.timesUs)
        assertEquals(headInfo.segmentDataOffset + 500_000L, idx.offsets[1])

        // Sync-point lookup snaps 3.7s -> 2.0s keyframe!
        val sync = idx.findSyncPoint(3_700_000L)
        assertNotNull(sync)
        assertEquals(2_000_000L, sync!!.first)
        assertEquals(headInfo.segmentDataOffset + 500_000L, sync.second)

        // VKC2 capsule round-trip preserves SeekIndex with zero raw Cues bytes needed.
        val cache = MkvIgnitionCache(tempFolder.newFolder("vkc2"))
        val cap = MkvIgnitionCapsule(
            key = "deadbeef:0",
            totalLength = totalLength,
            headBytes = head,
            cuesOffset = expectedCuesOff,
            cuesBytes = ByteArray(0),
            seekIndex = idx,
        )
        cache.saveBlocking(cap)
        val freshCache = MkvIgnitionCache(cache.let { tempFolder.root.resolve("vkc2") })
        val reloaded = freshCache.load("deadbeef:0")
        assertNotNull(reloaded)
        assertNotNull(reloaded!!.seekIndex)
        assertArrayEquals(idx.timesUs, reloaded.seekIndex!!.timesUs)
        assertArrayEquals(idx.offsets, reloaded.seekIndex!!.offsets)
    }

    @Test
    fun incompleteCuesNeverBecomeASeekIndex() {
        val (head, cues, offset) = buildSyntheticMkvHeadAndCues()
        val info = checkNotNull(MkvEbmlParser.parseHead(head, offset + cues.size))
        for (size in cues.indices) {
            val index = MkvEbmlParser.parseCues(cues.copyOf(size), info.segmentDataOffset, info.timecodeScaleNs,
                info.videoTrackNumber, info.firstClusterOffset, info.durationUs)
            assertNull("Accepted a truncated Cues element at $size bytes", index)
        }
        val session = MkvIgnitionController.ArmedSession("movie.mkv", "hash:0", true, false, true, null)
        session.knownTotalLength = offset + cues.size
        session.recordHead(head)
        session.recordCues(offset, cues.copyOf(cues.size - 1))
        assertNull(session.buildSaveableCapsule())
        session.recordCues(offset, cues)
        assertEquals(3, session.buildSaveableCapsule()?.seekIndex?.size)
    }

    @Test
    fun failedHydrationFallsBackToNearestKnownPrecedingCluster() {
        val launch = SeekPoint(10_000_000L, 1_000_000L)
        val map = DeferredCuesSeekMap(60_000_000L, 4096L, resumePoint = launch, resumeTargetUs = 11_000_000L)
        map.markUnavailable()
        assertEquals(launch, map.getSeekPoints(25_000_000L).first)
        assertEquals(4096L, map.getSeekPoints(9_000_000L).first.position)
    }

    @Test
    fun deferredCuesSeekMapIsSeekableImmediatelyAndSwapsRealIndexAtomically() {
        val map = DeferredCuesSeekMap(initialDurationUs = 60_000_000L, firstClusterOffset = 4096L)
        assertTrue(map.isSeekable)
        assertFalse(map.isResolved())
        assertEquals(4096L, map.getSeekPoints(0L).first.position)

        val idx = MkvSeekIndex(
            timesUs = longArrayOf(0L, 10_000_000L, 20_000_000L),
            offsets = longArrayOf(4096L, 1_000_000L, 2_500_000L),
            firstClusterOffset = 4096L,
            durationUs = 60_000_000L,
        )
        map.install(idx)
        assertTrue(map.isResolved())
        assertEquals(1_000_000L, map.getSeekPoints(15_000_000L).first.position)
        assertEquals(10_000_000L, map.getSeekPoints(15_000_000L).first.timeUs)

        val pending = DeferredCuesSeekMap(60_000_000L, 4096L)
        pending.invalidate()
        pending.install(idx)
        assertFalse(pending.isResolved())
    }

    @Test
    fun ignitionLoadControlReleasesFirstFrameAt42MsThenRestoresRebufferThreshold() {
        val base = DefaultLoadControl.Builder()
            .setBufferDurationsMs(15_000, 50_000, 350, 3_000)
            .setTargetBufferBytes(40 * 1024 * 1024)
            .build()
        val ctrl = IgnitionLoadControl(base, initialPlaybackUs = 42_000L)
        ctrl.onPrepared(PlayerId.UNSET)

        val timeline = SinglePeriodTimeline(
            /* durationUs = */ 60_000_000L,
            /* isSeekable = */ true,
            /* isDynamic = */ false,
            /* useLiveConfiguration = */ false,
            /* manifest = */ null,
            MediaItem.fromUri("http://127.0.0.1:7420/test.mkv"),
        )
        val periodUid = timeline.getUidOfPeriod(0)

        fun params(bufferedUs: Long, rebuffering: Boolean) = LoadControl.Parameters(
            PlayerId.UNSET,
            timeline,
            MediaSource.MediaPeriodId(periodUid),
            0L,
            bufferedUs,
            1.0f,
            true,
            rebuffering,
            C.TIME_UNSET,
            C.TIME_UNSET,
        )

        assertFalse(ctrl.shouldStartPlayback(params(bufferedUs = 20_000L, rebuffering = false)))
        assertTrue("42ms pre-frame-1 starts immediately", ctrl.shouldStartPlayback(params(bufferedUs = 45_000L, rebuffering = false)))
        assertFalse("Rebuffer still requires 3,000ms", ctrl.shouldStartPlayback(params(bufferedUs = 500_000L, rebuffering = true)))
        assertTrue(ctrl.shouldStartPlayback(params(bufferedUs = 3_100_000L, rebuffering = true)))

        ctrl.onFirstFrameRendered()
        assertFalse("Post-frame-1 delegates to DefaultLoadControl (350ms)", ctrl.shouldStartPlayback(params(bufferedUs = 45_000L, rebuffering = false)))
        assertTrue(ctrl.shouldStartPlayback(params(bufferedUs = 400_000L, rebuffering = false)))
    }

    @Test
    fun bitstreamRunwayAppliesOnlyToTheFirstStartOfABitstreamTrack() {
        var bitstream = true
        val ctrl = IgnitionLoadControl(
            DefaultLoadControl.Builder()
                .setBufferDurationsMs(15_000, 50_000, 350, 3_000)
                .setPrioritizeTimeOverSizeThresholds(false)
                .build(),
            isHdmiBitstream = { bitstream },
        )
        val timeline = SinglePeriodTimeline(60_000_000L, true, false, false, null, MediaItem.EMPTY)
        val period = MediaSource.MediaPeriodId(timeline.getUidOfPeriod(0))
        fun starts(bufferedMs: Long, rebuffering: Boolean = false) = ctrl.shouldStartPlayback(
            LoadControl.Parameters(
                PlayerId.UNSET, timeline, period, 0L, bufferedMs * 1_000L, 1f, true, rebuffering,
                C.TIME_UNSET, C.TIME_UNSET,
            ),
        )

        ctrl.onPrepared(PlayerId.UNSET)
        assertFalse("One video frame can't prime a bitstream", starts(42))
        ctrl.onFirstFrameRendered()
        assertFalse(starts(249))
        assertTrue("Frame 0 showing during the wait must not extend it to 350 ms", starts(250))

        // Once started: the usual 350 ms after a seek or track switch, and 3 s after a rebuffer.
        assertFalse("Seek", starts(349))
        assertTrue("Seek", starts(350))
        assertFalse("Rebuffer", starts(2_999, rebuffering = true))
        assertTrue("Rebuffer", starts(3_000, rebuffering = true))
        bitstream = false
        assertFalse("Bitstream to PCM", starts(349))
        assertTrue("Bitstream to PCM", starts(350))

        // Re-preparing starts over, with whichever kind of audio the new item plays.
        ctrl.onStopped(PlayerId.UNSET)
        ctrl.resetForNewItem()
        ctrl.onPrepared(PlayerId.UNSET)
        assertFalse(starts(41))
        assertTrue("PCM keeps the 42 ms start", starts(42))
        bitstream = true
        assertFalse("PCM to bitstream", starts(349))
        assertTrue("PCM to bitstream", starts(350))
        ctrl.onPrepared(PlayerId.UNSET)
        bitstream = false
        assertFalse(starts(41))
        bitstream = true
        assertFalse("Switching before the start takes effect at once", starts(249))
        assertTrue(starts(250))

        // Media3 starts without asking when nothing is left to load.
        ctrl.onPrepared(PlayerId.UNSET)
        ctrl.onPlaybackStarted()
        assertFalse("Seek after a start that never asked", starts(349))
        assertTrue("Seek after a start that never asked", starts(350))
    }

    @Test
    fun bitstreamRunwayCannotDeadlockAtTheByteCap() {
        val byteCap = 64 * 1024
        val ctrl = IgnitionLoadControl(
            DefaultLoadControl.Builder()
                .setBufferDurationsMs(15_000, 50_000, 350, 3_000)
                .setTargetBufferBytes(byteCap)
                .setPrioritizeTimeOverSizeThresholds(false)
                .build(),
            isHdmiBitstream = { true },
        )
        ctrl.onPrepared(PlayerId.UNSET)
        val timeline = SinglePeriodTimeline(60_000_000L, true, false, false, null, MediaItem.EMPTY)
        val params = LoadControl.Parameters(
            PlayerId.UNSET, timeline, MediaSource.MediaPeriodId(timeline.getUidOfPeriod(0)), 0L, 100_000L, 1f,
            true, false, C.TIME_UNSET, C.TIME_UNSET,
        )
        assertFalse(ctrl.shouldStartPlayback(params))
        val allocator = ctrl.getAllocator(PlayerId.UNSET)
        while (allocator.totalBytesAllocated < byteCap) allocator.allocate()
        assertTrue(ctrl.shouldStartPlayback(params))
    }

    @Test
    fun ignitionLoadControlNeverDeadlocksRebufferWhenByteCapIsReached() {
        val tinyByteCap = 64 * 1024
        val base = DefaultLoadControl.Builder()
            .setBufferDurationsMs(15_000, 50_000, 350, 3_000)
            .setTargetBufferBytes(tinyByteCap)
            .setPrioritizeTimeOverSizeThresholds(false)
            .build()
        val recoveryByteCap = 4 * tinyByteCap
        val ctrl = IgnitionLoadControl(
            base,
            initialPlaybackUs = 42_000L,
            minRecoveryBufferUs = 5_000_000L,
            maxRecoveryBufferBytes = recoveryByteCap,
        )
        ctrl.onPrepared(PlayerId.UNSET)
        ctrl.onFirstFrameRendered()

        // Exhaust the allocator up to the byte cap so DefaultLoadControl.shouldContinueLoading() returns false.
        val allocator = ctrl.getAllocator(PlayerId.UNSET)
        val allocs = ArrayList<androidx.media3.exoplayer.upstream.Allocation>()
        while (allocator.totalBytesAllocated < tinyByteCap) {
            allocs += allocator.allocate()
        }

        val timeline = SinglePeriodTimeline(
            /* durationUs = */ 60_000_000L,
            /* isSeekable = */ true,
            /* isDynamic = */ false,
            /* useLiveConfiguration = */ false,
            /* manifest = */ null,
            MediaItem.fromUri("http://127.0.0.1:7420/test.mkv"),
        )
        val periodUid = timeline.getUidOfPeriod(0)

        fun params(bufferedUs: Long) = LoadControl.Parameters(
            PlayerId.UNSET,
            timeline,
            MediaSource.MediaPeriodId(periodUid),
            0L,
            bufferedUs,
            1.0f,
            true,
            true,
            C.TIME_UNSET,
            C.TIME_UNSET,
        )

        assertFalse("Byte cap holds while the period is still preparing", ctrl.shouldContinueLoading(params(0L)))
        ctrl.onTracksSelected(params(0L), TrackGroupArray.EMPTY, emptyArray())
        assertTrue("A prepared period may always reach the recovery floor", ctrl.shouldContinueLoading(params(0L)))

        assertFalse("Delegate byte cap blocks loading at 1s buffered", base.shouldContinueLoading(params(1_000_000L)))
        assertTrue("IgnitionLoadControl overrides byte cap below recovery floor (1s)", ctrl.shouldContinueLoading(params(1_000_000L)))
        assertTrue("IgnitionLoadControl overrides byte cap below recovery floor (4.5s)", ctrl.shouldContinueLoading(params(4_500_000L)))
        assertFalse("IgnitionLoadControl still enforces byte cap above recovery floor (6s)", ctrl.shouldContinueLoading(params(6_000_000L)))

        // An empty selected track reports 0 buffered forever, so the override itself has a hard cap.
        while (allocator.totalBytesAllocated < recoveryByteCap) {
            assertTrue("Below the recovery cap", ctrl.shouldContinueLoading(params(0L)))
            allocs += allocator.allocate()
        }
        assertFalse("The recovery cap holds at 0s buffered", ctrl.shouldContinueLoading(params(0L)))
        assertFalse("The recovery cap holds at 4.5s buffered", ctrl.shouldContinueLoading(params(4_500_000L)))
        assertTrue("A stream stopped by the recovery cap still leaves the rebuffer", ctrl.shouldStartPlayback(params(1_000_000L)))
        val maxUhdBluRayBytes = 128_000_000L / 8 * IgnitionLoadControl.MIN_RECOVERY_BUFFER_US / 1_000_000L
        assertTrue(
            "The default cap must fit the recovery floor at the UHD Blu-ray peak bitrate",
            IgnitionLoadControl.MAX_RECOVERY_BUFFER_BYTES >= maxUhdBluRayBytes,
        )

        ctrl.onPrepared(PlayerId.UNSET)
        assertFalse("Re-preparing restores the byte cap", ctrl.shouldContinueLoading(params(0L)))

        for (a in allocs) allocator.release(a)
    }

    @Test
    fun fastStartColdOpenUsesSingleContinuousGetAndPreopenAdoptsOnCapsuleHit() {
        val totalSize = 1_200_000
        val payload = ByteArray(totalSize) { i -> ((i * 19 + 5) and 0xFF).toByte() }
        val requests = CopyOnWriteArrayList<RecordedRequest>()
        val server = MockWebServer().apply {
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse {
                    requests += request
                    val range = request.getHeader("Range")
                    if (range != null && range.startsWith("bytes=")) {
                        val spec = range.removePrefix("bytes=")
                        val start = spec.substringBefore('-').toInt()
                        val endStr = spec.substringAfter('-')
                        val end = if (endStr.isEmpty()) totalSize - 1 else minOf(endStr.toInt(), totalSize - 1)
                        val len = end - start + 1
                        return MockResponse()
                            .setResponseCode(206)
                            .setHeader("Content-Type", "application/octet-stream")
                            .setHeader("Content-Range", "bytes $start-$end/$totalSize")
                            .setHeader("Content-Length", len.toString())
                            .setBody(Buffer().write(payload, start, len))
                    }
                    return MockResponse()
                        .setResponseCode(200)
                        .setHeader("Content-Type", "application/octet-stream")
                        .setHeader("Content-Length", totalSize.toString())
                        .setBody(Buffer().write(payload))
                }
            }
            start()
        }
        val client = OkHttpClient.Builder().build()
        val upstreamFactory = MkvIgnitionController.HttpSources(client)
        val cacheDir = tempFolder.newFolder("faststart")

        try {
            val url = server.url("/cold.mkv").toString()
            val controller = MkvIgnitionController(cacheDir)
            val wrapped = controller.wrapFactory(upstreamFactory)
            controller.armSession(url, capsuleKey = "hash1:0", isMkv = true, startPositionMs = 0L, enableFastStart = true)
            assertNotNull(controller.captureSeekMapFactory(Uri.parse(url)))

            // Cold fast-start reads 700 KiB past HEAD_WINDOW_BYTES in ONE single continuous GET!
            val ds = wrapped.createDataSource()
            assertEquals(totalSize.toLong(), ds.open(DataSpec(Uri.parse(url))))
            val got = ByteArray(700 * 1024)
            var off = 0
            while (off < got.size) {
                val n = ds.read(got, off, got.size - off)
                if (n <= 0) break
                off += n
            }
            ds.close()
            assertEquals(got.size, off)
            assertArrayEquals(payload.copyOfRange(0, got.size), got)
            assertEquals("Cold fast-start must issue only 1 continuous HTTP GET", 1, requests.size)

            // Seed a VKC2 capsule and verify PreopenedRange adoption + keyframe snap on resume!
            val key = "hash2:0"
            val resumeOff = 600_000L
            val seekIdx = MkvSeekIndex(
                timesUs = longArrayOf(0L, 30_000_000L),
                offsets = longArrayOf(4096L, resumeOff),
                firstClusterOffset = 4096L,
                durationUs = 120_000_000L,
            )
            MkvIgnitionCache(cacheDir.resolve("mkv-capsules")).saveBlocking(
                MkvIgnitionCapsule(
                    key = key,
                    totalLength = totalSize.toLong(),
                    headBytes = payload.copyOfRange(0, 64 * 1024),
                    cuesOffset = -1L,
                    cuesBytes = ByteArray(0),
                    seekIndex = seekIdx,
                ),
            )

            requests.clear()
            val url2 = server.url("/resume.mkv").toString()
            val controller2 = MkvIgnitionController(cacheDir)
            val wrapped2 = controller2.wrapFactory(upstreamFactory)
            val effectiveStartMs = controller2.armSession(
                url = url2,
                capsuleKey = key,
                isMkv = true,
                startPositionMs = 35_000L, // 35s snaps back to 30s keyframe!
                enableFastStart = true,
            )
            assertEquals(30_000L, effectiveStartMs)

            val ds2 = wrapped2.createDataSource()
            assertEquals(totalSize.toLong() - resumeOff, ds2.open(DataSpec.Builder().setUri(url2).setPosition(resumeOff).build()))
            val resumeBuf = ByteArray(16 * 1024)
            var rOff = 0
            while (rOff < resumeBuf.size) {
                val n = ds2.read(resumeBuf, rOff, resumeBuf.size - rOff)
                if (n <= 0) break
                rOff += n
            }
            ds2.close()
            assertArrayEquals(payload.copyOfRange(resumeOff.toInt(), resumeOff.toInt() + resumeBuf.size), resumeBuf)
            assertTrue("Speculative PreopenedRange should be adopted", controller2.currentSummary().contains("preopen=1"))
            assertEquals("Only 1 upstream Range request (the adopted preopen)", 1, requests.size)
            assertEquals("bytes=$resumeOff-", requests[0].getHeader("Range"))
        } finally {
            server.shutdown()
            client.dispatcher.executorService.shutdown()
            client.connectionPool.evictAll()
        }
    }
}
