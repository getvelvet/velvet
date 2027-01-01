@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import androidx.media3.common.C
import androidx.media3.common.MimeTypes
import androidx.media3.extractor.Extractor
import androidx.media3.extractor.ExtractorOutput
import androidx.media3.extractor.ForwardingExtractorInput
import androidx.media3.extractor.MpegAudioUtil
import androidx.media3.extractor.PositionHolder
import androidx.media3.extractor.SeekMap
import androidx.media3.extractor.avi.AviExtractor
import androidx.media3.extractor.text.SubtitleParser
import androidx.media3.test.utils.FakeExtractorInput
import androidx.media3.test.utils.FakeExtractorOutput
import androidx.media3.test.utils.FakeTrackOutput
import org.junit.Assert.assertArrayEquals
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.io.ByteArrayOutputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.random.Random

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30])
class VelvetAviExtractorTest {
    // MPEG-1 Layer III, 48 kHz: 1,152 samples = 24 ms, or 384 bytes at 128 kbit/s.
    // Leave side information zero (silence) and label the ancillary data so dropped frames show up.
    private fun frame(id: Int, kbps: Int = 128): ByteArray = ByteArray(kbps * 3).apply {
        val bitrateIndex = when (kbps) {
            96 -> 7
            128 -> 9
            192 -> 11
            else -> error("Unsupported test bitrate")
        }
        ByteBuffer.wrap(this).putInt(0xFFFB0400.toInt() or (bitrateIndex shl 12)).putInt(size - 4, id)
    }

    private fun List<ByteArray>.joinBytes() = ByteArrayOutputStream().apply {
        for (part in this@joinBytes) write(part)
    }.toByteArray()

    private fun little(size: Int, body: ByteBuffer.() -> Unit) =
        ByteBuffer.allocate(size).order(ByteOrder.LITTLE_ENDIAN).apply(body).array()

    private fun chunk(id: String, payload: ByteArray) = little(8 + payload.size + (payload.size and 1)) {
        put(id.toByteArray())
        putInt(payload.size)
        put(payload)
    }

    private fun list(type: String, payload: ByteArray) = chunk("LIST", type.toByteArray() + payload)

    private fun stream(
        type: String, scale: Int, rate: Int, length: Int, sampleSize: Int, format: ByteArray,
        suggestedBufferSize: Int = 0, index: ByteArray = byteArrayOf(),
    ): ByteArray {
        val header = little(56) {
            put(type.toByteArray())
            putInt(20, scale)
            putInt(24, rate)
            putInt(32, length)
            putInt(36, suggestedBufferSize)
            putInt(44, sampleSize)
        }
        return list("strl", chunk("strh", header) + chunk("strf", format) + index)
    }

    /** One video frame before each audio chunk so seeks exercise the interleaved index. */
    private fun avi(
        chunks: List<ByteArray>,
        vbr: Boolean = false,
        pcm: Boolean = false,
        absolute: Boolean = false,
        indexed: Boolean = true,
        sampleRate: Int = 48_000,
        suggestedBufferSize: Int = 0,
        videoOnlyIndex: Boolean = false,
        keyframeInterval: Int = 1,
    ): ByteArray {
        val bytesPerSecond = if (pcm) sampleRate * 4 else 16_000
        val sampleSize = if (vbr) 0 else if (pcm) 4 else 1
        val length = if (vbr) chunks.size else chunks.sumOf { it.size } / sampleSize
        val scale = if (vbr) 1152 else sampleSize
        val rate = if (vbr) sampleRate else bytesPerSecond
        val videoUs = (length * scale * 1_000_000L / rate / chunks.size).toInt().coerceAtLeast(1)
        val main = chunk("avih", little(56) {
            putInt(videoUs)
            putInt(12, if (indexed) 16 else 0)
            putInt(16, chunks.size)
            putInt(24, 2)
        })
        val video = stream("vids", videoUs, 1_000_000, chunks.size, 0, little(40) {
            putInt(40).putInt(320).putInt(240).putShort(1).putShort(24).put("XVID".toByteArray())
        })
        val audio = stream("auds", scale, rate, length, sampleSize, little(18) {
            putShort(if (pcm) 1 else 0x55)
            putShort(2)
            putInt(sampleRate)
            putInt(bytesPerSecond)
            putShort(if (pcm) 4 else 1)
            putShort(if (pcm) 16 else 0)
            putShort(0)
        }, suggestedBufferSize)
        val header = list("hdrl", main + video + audio)
        val media = ByteArrayOutputStream()
        val index = ByteArrayOutputStream()
        fun add(id: String, bytes: ByteArray, keyframe: Boolean = true) {
            val offset = (if (absolute) 12 + header.size + 12 else 4) + media.size()
            if (!videoOnlyIndex || id == "00dc") {
                val flags = if (keyframe) 16 else 0
                index.write(little(16) { put(id.toByteArray()).putInt(flags).putInt(offset).putInt(bytes.size) })
            }
            media.write(chunk(id, bytes))
        }
        for ((i, bytes) in chunks.withIndex()) {
            add("00dc", little(4) { putInt(i) }, keyframe = i % keyframeInterval == 0)
            add("01wb", bytes)
        }
        val idx1 = if (indexed) chunk("idx1", index.toByteArray()) else byteArrayOf()
        return chunk("RIFF", "AVI ".toByteArray() + header + list("movi", media.toByteArray()) + idx1)
    }

    /**
     * An OpenDML file with one RIFF per element of [riffs], each a list of audio chunks with a 24 ms video
     * frame before each. Every RIFF ends with an `ix##` per stream, which the `indx` in the headers point to.
     * With [rec], each pair of chunks is in a `LIST rec ` of its own.
     */
    private fun openDml(
        riffs: List<List<ByteArray>>, idx1: Boolean = true, indx: Boolean = true, rec: Boolean = false,
        pcm: Boolean = false, keyframeInterval: Int = 1, badAudioIndexIn: Int = -1,
    ): ByteArray {
        val total = riffs.sumOf { it.size }
        val bytesPerSecond = if (pcm) 192_000 else 16_000
        val sampleSize = if (pcm) 4 else 1
        // Where each ix## landed, by stream. Known only once the file is laid out, so lay it out twice.
        var located = List(2) { LongArray(riffs.size) }
        var file = byteArrayOf()
        repeat(2) {
            val next = List(2) { LongArray(riffs.size) }
            fun superIndex(stream: Int, id: String) = if (!indx) byteArrayOf() else chunk("indx", little(24 + 16 * riffs.size) {
                putShort(4).put(0).put(0).putInt(riffs.size).put(id.toByteArray())
                position(24)
                for ((i, riff) in riffs.withIndex()) putLong(located[stream][i]).putInt(32 + 8 * riff.size).putInt(riff.size)
            })
            val header = list("hdrl", chunk("avih", little(56) {
                putInt(24_000)
                putInt(12, if (idx1) 16 else 0)
                putInt(16, riffs.first().size) // The first RIFF only, by the spec.
                putInt(24, 2)
            }) + stream("vids", 24, 1000, total, 0, little(40) {
                putInt(40).putInt(320).putInt(240).putShort(1).putShort(24).put("XVID".toByteArray())
            }, index = superIndex(0, "00dc")) + stream(
                "auds", sampleSize, bytesPerSecond, riffs.flatten().sumOf { it.size } / sampleSize, sampleSize, little(18) {
                    putShort(if (pcm) 1 else 0x55).putShort(2).putInt(48_000).putInt(bytesPerSecond)
                    putShort(sampleSize.toShort()).putShort(if (pcm) 16 else 0)
                }, index = superIndex(1, "01wb"),
            ))
            val out = ByteArrayOutputStream()
            var frame = 0
            for ((n, riff) in riffs.withIndex()) {
                val first = n == 0
                val bodyStart = out.size() + 12 + (if (first) header.size else 0) + 12
                val media = ByteArrayOutputStream()
                val old = ByteArrayOutputStream()
                val entries = List(2) { mutableListOf<Pair<Int, Int>>() }
                fun oldIndex(id: String, flags: Int, at: Int, size: Int) =
                    old.write(little(16) { put(id.toByteArray()).putInt(flags).putInt(4 + at).putInt(size) })
                for (audio in riff) {
                    val isKey = frame % keyframeInterval == 0
                    val video = little(4) { putInt(frame++) }
                    if (rec) {
                        val size = 4 + chunk("00dc", video).size + chunk("01wb", audio).size
                        oldIndex("rec ", 1, media.size(), size)
                        media.write(little(12) { put("LIST".toByteArray()).putInt(size).put("rec ".toByteArray()) })
                    }
                    oldIndex("00dc", if (isKey) 16 else 0, media.size(), video.size)
                    entries[0] += media.size() + 8 to (if (isKey) video.size else video.size or Int.MIN_VALUE)
                    media.write(chunk("00dc", video))
                    oldIndex("01wb", 16, media.size(), audio.size)
                    entries[1] += media.size() + 8 to audio.size
                    media.write(chunk("01wb", audio))
                }
                for ((stream, id) in listOf("00dc", "01wb").withIndex()) {
                    next[stream][n] = (bodyStart + media.size()).toLong()
                    media.write(chunk("ix0$stream", little(24 + 8 * riff.size) {
                        val type = if (stream == 1 && n == badAudioIndexIn) 9 else 1
                        putShort(2).put(0).put(type.toByte()).putInt(riff.size).put(id.toByteArray())
                        putLong(bodyStart.toLong()).putInt(0)
                        for ((offset, size) in entries[stream]) putInt(offset).putInt(size)
                    }))
                }
                val body = list("movi", media.toByteArray())
                out.write(
                    if (first) {
                        chunk("RIFF", "AVI ".toByteArray() + header + body + if (idx1) chunk("idx1", old.toByteArray()) else byteArrayOf())
                    } else chunk("RIFF", "AVIX".toByteArray() + body),
                )
            }
            located = next
            file = out.toByteArray()
        }
        return file
    }

    private class Playback(
        private val file: ByteArray, private val stock: Boolean = false, partialReads: Boolean = false,
        failIndexAt: Int = -1, retryInPlace: Boolean = false,
    ) {
        private val delegate = AviExtractor(0, SubtitleParser.Factory.UNSUPPORTED)
        private val extractor: Extractor = if (stock) delegate else VelvetAviExtractor(delegate)
        private val source = FakeExtractorInput.Builder().setData(file).setSimulatePartialReads(partialReads).build()
        var largestRead = 0
        var retried = false
            private set
        private val input = object : ForwardingExtractorInput(source) {
            override fun readFully(target: ByteArray, offset: Int, length: Int) {
                if (!retried && position == failIndexAt.toLong()) throw IOException("Interrupted index")
                super.readFully(target, offset, length)
            }

            override fun read(target: ByteArray, offset: Int, length: Int): Int {
                largestRead = maxOf(largestRead, length)
                return super.read(target, offset, length)
            }
        }
        private lateinit var map: SeekMap
        private val output = FakeExtractorOutput()
        val durationUs get() = map.durationUs
        val isSeekable get() = map.isSeekable
        private val holder = PositionHolder()
        private var steps = 0
        val audio: FakeTrackOutput get() = output.trackOutputs[1]
        val video: FakeTrackOutput get() = output.trackOutputs[0]

        init {
            assertTrue(extractor.sniff(input))
            input.resetPeekPosition()
            extractor.init(object : ExtractorOutput by output {
                override fun seekMap(seekMap: SeekMap) {
                    map = seekMap
                    output.seekMap(seekMap)
                }
            })
            try {
                while (!::map.isInitialized) check(step())
            } catch (e: IOException) {
                if (input.position != failIndexAt.toLong()) throw e
                retried = true
                if (!retryInPlace) {
                    source.setPosition(0)
                    extractor.seek(0, 0)
                }
                while (!::map.isInitialized) check(step())
            }
        }

        private fun step(): Boolean {
            check(++steps < 100_000) { "Extractor stopped making progress at ${input.position}" }
            when (extractor.read(input, holder)) {
                Extractor.RESULT_SEEK -> {
                    if (stock && holder.position >= file.size) return false
                    check(holder.position in file.indices) { "Seek past the end, to ${holder.position}" }
                    source.setPosition(holder.position.toInt())
                }
                Extractor.RESULT_END_OF_INPUT -> return false
            }
            return true
        }

        fun seek(timeUs: Long) {
            val point = map.getSeekPoints(timeUs).first
            output.clearTrackOutputs()
            source.setPosition(point.position.toInt())
            extractor.seek(point.position, timeUs)
        }

        fun readUntil(samples: Int = Int.MAX_VALUE): FakeTrackOutput {
            while (audio.sampleCount < samples && step()) Unit
            return audio
        }
    }

    private fun assertFrames(expected: List<ByteArray>, actual: FakeTrackOutput, first: Int = 0, rate: Int = 48_000) {
        assertEquals(expected.size - first, actual.sampleCount)
        for (i in first until expected.size) {
            val bytes = actual.getSampleData(i - first)
            assertEquals(bytes.size, MpegAudioUtil.getFrameSize(ByteBuffer.wrap(bytes).int))
            assertArrayEquals("frame $i", expected[i], bytes)
            assertEquals("frame $i", i * 1152_000_000L / rate, actual.getSampleTimeUs(i - first))
            assertEquals(C.BUFFER_FLAG_KEY_FRAME, actual.getSampleFlags(i - first))
        }
    }

    @Test
    fun unevenCbrChunksUseExactFrameTimesFromStartAndAfterColdSeek() {
        // 504, 768, 768, 768, 384, 456, 480 ms. Uniform timing puts chunk 5 about 449 ms early.
        val counts = listOf(21, 32, 32, 32, 16, 19, 20)
        val frames = List(counts.sum()) { frame(it) }
        val cuts = counts.runningFold(0, Int::plus)
        val file = avi(cuts.zipWithNext { a, b -> frames.subList(a, b).joinBytes() })
        val stock = Playback(file, stock = true).readUntil()
        assertEquals(2_358_857L, stock.getSampleTimeUs(4))
        val player = Playback(file)
        player.seek(2_400_000)
        assertFrames(frames, player.readUntil(), first = 117)
        assertEquals(2_808_000L, player.audio.getSampleTimeUs(0))
        assertEquals(2_358_856L, player.video.getSampleTimeUs(0))
        player.seek(0)
        assertFrames(frames, player.readUntil())
    }

    @Test
    fun seekClearsPartialFrameAndCountsTheFragmentBeforeTheNextSync() {
        val frames = List(10) { frame(it) }
        // A plausible sync inside the fragment must not hide the real next frame.
        frame(0).copyInto(frames[3], 120, 0, 4)
        val data = frames.joinBytes()
        val cuts = listOf(0, 2 * 384 + 1, 3 * 384 + 71, 4 * 384 + 2, 4 * 384 + 3, data.size)
        val player = Playback(avi(cuts.zipWithNext { a, b -> data.copyOfRange(a, b) }, absolute = true))
        player.readUntil(2) // One header byte left over.
        player.seek(100_000)
        assertFrames(frames, player.readUntil(), first = 4)
        player.seek(0)
        assertFrames(frames, player.readUntil())
    }

    @Test
    fun seededSplitsEvenInsideHeadersPreserveEveryFrameWithoutAnIndex() {
        val random = Random(155)
        val frames = List(200) { frame(it) }
        val data = frames.joinBytes()
        val chunks = mutableListOf<ByteArray>()
        var start = 0
        while (start < data.size) {
            val end = minOf(data.size, start + random.nextInt(1, 253))
            chunks.add(data.copyOfRange(start, end))
            start = end
        }
        assertFrames(frames, Playback(avi(chunks, indexed = false), partialReads = true).readUntil())
    }

    @Test
    fun variableBitrateUsesSamplesAndChunkIndexInsteadOfAverageByteRate() {
        val frames = List(18) { frame(it, if (it % 3 == 0) 192 else 96) }
        val player = Playback(avi(frames, vbr = true))
        assertFrames(frames, player.readUntil())
        player.seek(99_000)
        assertFrames(frames, player.readUntil(), first = 4)
    }

    @Test
    fun emptyVbrChunksKeepTheSameGapAcrossLinearPlaybackAndSeek() {
        val chunks = listOf(byteArrayOf(), frame(1), frame(2)) + List(42) { byteArrayOf() } +
            listOf(frame(45), frame(46))
        val player = Playback(avi(chunks, vbr = true))
        val linear = player.readUntil().sampleTimesUs.toList()
        assertEquals(listOf(24_000L, 48_000L, 1_080_000L, 1_104_000L), linear)
        player.seek(1_080_000)
        assertEquals(linear.takeLast(2), player.readUntil().sampleTimesUs)
    }

    @Test
    fun resyncCountsDamagedCbrBytesEvenWithinAChunkAndAcrossReads() {
        val chunks = listOf(frame(0) + frame(1) + ByteArray(384 * 15) + frame(17) + frame(18))
        val audio = Playback(avi(chunks), partialReads = true).readUntil()
        assertEquals(listOf(0L, 24_000L, 408_000L, 432_000L), audio.sampleTimesUs)
    }

    @Test
    fun resyncCountsWholeDamagedVbrChunksRegardlessOfSizeOrReadBoundaries() {
        val chunks = listOf(frame(0), frame(1), ByteArray(288), ByteArray(576), frame(4), frame(5))
        val audio = Playback(avi(chunks, vbr = true), partialReads = true).readUntil()
        assertEquals(listOf(0L, 24_000L, 96_000L, 120_000L), audio.sampleTimesUs)
    }

    @Test
    fun mpegHeadersOverrideAMistaggedWaveFormatSampleRate() {
        val frames = List(6) { frame(it) }
        assertFrames(frames, Playback(avi(frames, sampleRate = 44_100)).readUntil())
    }

    @Test
    fun restartingAfterAnInterruptedIndexReadRestoresTheByteClock() {
        val frames = List(9) { frame(it) }
        val chunks = listOf(frames.take(5).joinBytes(), frames[5], frames.drop(6).joinBytes())
        val file = avi(chunks)
        val player = Playback(file, failIndexAt = file.size - chunks.size * 2 * 16)
        assertTrue(player.retried)
        player.seek(75_000)
        assertFrames(frames, player.readUntil(), first = 5)
    }

    @Test
    fun subFrameBufferHintAllowsAWholeReassembledMpegFrame() {
        val frames = listOf(frame(0), frame(1))
        val data = frames.joinBytes()
        val chunks = (data.indices step 128).map { data.copyOfRange(it, it + 128) }
        val audio = Playback(avi(chunks, suggestedBufferSize = 128)).readUntil()
        assertEquals(MpegAudioUtil.MAX_FRAME_SIZE_BYTES, audio.lastFormat?.maxInputSize)
        assertFrames(frames, audio)
    }

    @Test
    fun seekToVideoKeyframeWithoutAudioEntriesKeepsRequestedTime() {
        val frames = List(6) { frame(it) }
        for (absolute in listOf(false, true)) {
            val player = Playback(avi(frames, absolute = absolute, videoOnlyIndex = true))
            player.seek(72_000)
            assertFrames(frames, player.readUntil(), first = 3)
            assertEquals(72_000L, player.video.getSampleTimeUs(0))
        }
    }

    @Test
    fun offKeyframeSeekWithVideoOnlyIndexStartsMp3AtVideoKeyframe() {
        val frames = List(21) { frame(it) }
        val player = Playback(avi(frames, videoOnlyIndex = true, keyframeInterval = 10))
        player.seek(350_000)
        assertFrames(frames, player.readUntil(), first = 10)
        assertEquals(240_000L, player.video.getSampleTimeUs(0))
    }

    @Test
    fun offKeyframeSeekWithVideoOnlyIndexCountsPcmBytesFromVideoKeyframe() {
        // Alternating 12 and 36 ms chunks average 24 ms per video frame.
        val chunks = List(22) { ByteArray(if (it % 2 == 0) 2304 else 6912) }
        val player = Playback(avi(chunks, pcm = true, videoOnlyIndex = true, keyframeInterval = 10))
        player.seek(350_000)
        assertEquals(listOf(240_000L, 252_000L, 288_000L), player.readUntil(3).sampleTimesUs)
        assertEquals(240_000L, player.video.getSampleTimeUs(0))
    }

    @Test
    fun truncatedFinalFrameRejectsPayloadSyncAtAnotherSampleRate() {
        val frames = List(4) { frame(it) }
        val tail = frame(4).copyOf(192)
        // A complete 144-byte MPEG-1 Layer III candidate at 32 kHz, 32 kbit/s.
        ByteBuffer.wrap(tail).putInt(48, 0xFFFB1800.toInt())
        assertFrames(frames, Playback(avi(frames + tail)).readUntil())
    }

    @Test
    fun unsyncedFinalFrameSurvivesTrailingNonHeaderBytes() {
        val last = frame(0)
        for (trailing in listOf(4, 12, 128, 8192)) {
            val audio = Playback(avi(listOf(last + ByteArray(trailing))), partialReads = true).readUntil()
            assertFrames(listOf(last), audio)
        }
    }

    @Test
    fun paddedFramesAt44100HzDoNotAccumulateRoundingError() {
        val frames = List(500) { i ->
            // At 128 kbit/s, 44.1 kHz frames alternate between 417 and 418 bytes.
            val size = ((i + 1) * 144_000 * 128L / 44_100 - i * 144_000 * 128L / 44_100).toInt()
            ByteArray(size).apply {
                ByteBuffer.wrap(this).putInt(if (size == 417) 0xFFFB9000.toInt() else 0xFFFB9200.toInt())
            }
        }
        val player = Playback(avi(frames.chunked(25).map { it.joinBytes() }, sampleRate = 44_100))
        assertFrames(frames, player.readUntil(), rate = 44_100)
    }

    @Test
    fun mpeg2LayerThreeUses576SamplesAndFlushesASingleCompleteFrameAtEof() {
        // MPEG-2 Layer III, 24 kHz, 64 kbit/s. One 192-byte frame every 24 ms.
        val frame = ByteArray(192).apply { ByteBuffer.wrap(this).putInt(0xFFF38400.toInt()) }
        val player = Playback(avi(listOf(frame, frame, frame), sampleRate = 24_000))
        assertEquals(listOf(0L, 24_000L, 48_000L), player.readUntil().sampleTimesUs)
        val last = Playback(avi(listOf(frame), sampleRate = 24_000)).readUntil()
        assertEquals(1, last.sampleCount)
        assertArrayEquals(frame, last.getSampleData(0))
    }

    @Test
    fun pcmPayloadsStayIntactWithByteAccurateTimes() {
        val chunks = listOf(frame(0), ByteArray(1920), ByteArray(768))
        val player = Playback(avi(chunks, pcm = true))
        val audio = player.readUntil()
        assertEquals(MimeTypes.AUDIO_RAW, audio.lastFormat?.sampleMimeType)
        assertEquals(listOf(0L, 2_000L, 12_000L), audio.sampleTimesUs)
        chunks.forEachIndexed { i, data -> assertArrayEquals(data, audio.getSampleData(i)) }
    }

    private fun assertVideo(player: Playback, frames: IntRange, keyframeInterval: Int = 1) {
        val video = player.video
        assertEquals(frames.count(), video.sampleCount)
        for ((i, frame) in frames.withIndex()) {
            assertArrayEquals(little(4) { putInt(frame) }, video.getSampleData(i))
            assertEquals(frame * 24_000L, video.getSampleTimeUs(i))
            val isKeyframe = frame % keyframeInterval == 0
            assertEquals("frame $frame", if (isKeyframe) C.BUFFER_FLAG_KEY_FRAME else 0, video.getSampleFlags(i))
        }
    }

    @Test
    fun recListsPlayAndSeekWhereStockMedia3FindsNothing() {
        val frames = List(40) { frame(it) }
        val file = openDml(listOf(frames), indx = false, rec = true, keyframeInterval = 5)
        assertEquals(0, Playback(file, stock = true).run { readUntil().sampleCount + video.sampleCount })
        for (partialReads in listOf(false, true)) {
            val player = Playback(file, partialReads = partialReads)
            assertFrames(frames, player.readUntil())
            assertVideo(player, 0..39, keyframeInterval = 5)
            player.seek(700_000)
            assertFrames(frames, player.readUntil(), first = 25)
            assertVideo(player, 25..39, keyframeInterval = 5)
        }
    }

    @Test
    fun openDmlPlaysAndSeeksPastTheFirstRiffWhereStockMedia3Ends() {
        val frames = List(60) { frame(it) }
        val riffs = listOf(frames.subList(0, 20), frames.subList(20, 45), frames.subList(45, 60))
        val stock = Playback(openDml(riffs, keyframeInterval = 5), stock = true)
        stock.readUntil()
        assertEquals("Stock plays the first RIFF only", 20, stock.video.sampleCount)
        stock.seek(1_200_000)
        assertTrue("and seeks no further", stock.readUntil().sampleCount <= 5)

        // With either index or both, and with records too.
        for ((idx1, rec) in listOf(true to false, false to false, true to true)) {
            val player = Playback(openDml(riffs, idx1 = idx1, rec = rec, keyframeInterval = 5), partialReads = rec)
            assertEquals(60 * 24_000L, player.durationUs)
            assertFrames(frames, player.readUntil())
            assertVideo(player, 0..59, keyframeInterval = 5)
            // Into the second RIFF, its last keyframe, the third, and back into the first.
            for ((target, first) in listOf(550_000L to 20, 1_079_999L to 40, 1_300_000L to 50, 130_000L to 5, 0L to 0)) {
                player.seek(target)
                assertFrames(frames, player.readUntil(), first = first)
                assertVideo(player, first..59, keyframeInterval = 5)
            }
        }
    }

    @Test
    fun openDmlCountsUnevenPcmBytesAcrossRiffs() {
        // Alternating 12 and 36 ms chunks average 24 ms per video frame.
        val chunks = List(40) { ByteArray(if (it % 2 == 0) 2304 else 6912) }
        val player = Playback(openDml(chunks.chunked(15), pcm = true))
        val linear = player.readUntil().sampleTimesUs.toList()
        assertEquals(List(40) { it / 2 * 48_000L + it % 2 * 12_000L }, linear)
        player.seek(33 * 24_000L)
        assertEquals(linear.drop(33), player.readUntil().sampleTimesUs)
        assertVideo(player, 33..39)
    }

    @Test
    fun openDmlWithoutItsIndexStillPlaysToTheEnd() {
        val frames = List(30) { frame(it) }
        val player = Playback(openDml(frames.chunked(10), indx = false))
        assertFrames(frames, player.readUntil())
        assertEquals(30, player.video.sampleCount)
        player.seek(600_000)
        assertFrames(frames, player.readUntil(), first = 9) // The last seek point there is.
        val unindexed = Playback(openDml(frames.chunked(10), idx1 = false, indx = false))
        assertEquals(false, unindexed.isSeekable)
        assertFrames(frames, unindexed.readUntil())
    }

    @Test
    fun audioIndexThatCantBeReadLeavesAudioInStepWithVideo() {
        val frames = List(30) { frame(it) }
        for (bad in 1..2) {
            val player = Playback(openDml(frames.chunked(10), badAudioIndexIn = bad))
            for (first in listOf(5, 15, 25)) {
                player.seek(first * 24_000L)
                assertFrames(frames, player.readUntil(), first = first)
                assertVideo(player, first..29)
            }
        }
    }

    @Test
    fun interruptedChunkIndexReadIsPickedUpWhereItFailedOrFromTheTop() {
        val frames = List(30) { frame(it) }
        val file = openDml(frames.chunked(10))
        // The body of the last ix01, which ends the file.
        for (inPlace in listOf(true, false)) {
            val player = Playback(file, failIndexAt = file.size - (24 + 8 * 10), retryInPlace = inPlace)
            assertTrue(player.retried)
            player.seek(25 * 24_000L)
            assertFrames(frames, player.readUntil(), first = 25)
            player.seek(0)
            assertFrames(frames, player.readUntil())
            assertVideo(player, 0..29)
        }
    }

    @Test
    fun truncatedOpenDmlPlaysWhatIsThere() {
        val frames = List(30) { frame(it) }
        val file = openDml(frames.chunked(10))
        // Cut inside the third RIFF, whose indexes come after its media, and inside a chunk of it.
        val cut = Playback(file.copyOf(file.size - 1_000))
        val played = cut.readUntil().sampleCount
        assertTrue("$played", played in 21..29)
        assertFrames(frames.take(played), cut.audio)
        cut.seek(15 * 24_000L)
        assertFrames(frames.take(played), cut.readUntil(), first = 15)
    }

    @Test
    fun garbageIsConsumedInBoundedReadsAndTruncatedTailIsDiscarded() {
        val frames = listOf(frame(1), frame(2))
        val chunks = listOf(ByteArray(1_000_000) { -1 }, frames.joinBytes(), frame(3).copyOf(102))
        val player = Playback(avi(chunks))
        val output = player.readUntil()
        assertTrue(player.largestRead <= MpegAudioUtil.MAX_FRAME_SIZE_BYTES + 4)
        assertEquals(2, output.sampleCount)
        frames.forEachIndexed { i, bytes -> assertArrayEquals(bytes, output.getSampleData(i)) }
    }
}
