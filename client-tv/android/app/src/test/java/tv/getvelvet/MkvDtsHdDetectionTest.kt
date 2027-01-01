@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.content.Context
import android.media.MediaFormat
import android.net.Uri
import android.os.Handler
import androidx.media3.common.C
import androidx.media3.common.DataReader
import androidx.media3.common.Format
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.util.ParsableByteArray
import androidx.media3.datasource.BaseDataSource
import androidx.media3.datasource.DataSource
import androidx.media3.datasource.DataSourceException
import androidx.media3.datasource.DataSpec
import androidx.media3.exoplayer.DecoderReuseEvaluation
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.Renderer
import androidx.media3.exoplayer.analytics.AnalyticsListener
import androidx.media3.exoplayer.audio.AudioCapabilities
import androidx.media3.exoplayer.audio.AudioRendererEventListener
import androidx.media3.exoplayer.audio.AudioSink
import androidx.media3.exoplayer.audio.DefaultAudioSink
import androidx.media3.exoplayer.audio.ForwardingAudioSink
import androidx.media3.exoplayer.mediacodec.MediaCodecSelector
import androidx.media3.exoplayer.mediacodec.MediaCodecUtil
import androidx.media3.exoplayer.source.MediaSource
import androidx.media3.exoplayer.source.ProgressiveMediaSource
import androidx.media3.exoplayer.video.VideoRendererEventListener
import androidx.media3.extractor.DefaultExtractorInput
import androidx.media3.extractor.Extractor
import androidx.media3.extractor.ExtractorOutput
import androidx.media3.extractor.ExtractorsFactory
import androidx.media3.extractor.PositionHolder
import androidx.media3.extractor.SeekMap
import androidx.media3.extractor.TrackOutput
import androidx.media3.extractor.mkv.MatroskaExtractor
import androidx.media3.extractor.text.SubtitleParser
import androidx.media3.test.utils.FakeAudioRenderer
import androidx.media3.test.utils.FakeClock
import androidx.media3.test.utils.FakeVideoRenderer
import androidx.media3.test.utils.robolectric.RobolectricUtil
import androidx.media3.test.utils.robolectric.ShadowMediaCodecConfig
import androidx.media3.test.utils.robolectric.TestPlayerRunHelper
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.shadows.MediaCodecInfoBuilder
import org.robolectric.shadows.ShadowAudioTrack
import org.robolectric.shadows.ShadowMediaCodec
import org.robolectric.shadows.ShadowMediaCodecList
import java.io.ByteArrayOutputStream
import java.io.InterruptedIOException
import java.nio.ByteBuffer
import java.nio.charset.StandardCharsets
import java.util.concurrent.CountDownLatch
import java.util.concurrent.atomic.AtomicInteger
import java.util.concurrent.atomic.AtomicLong

/**
 * Regression tests for getvelvet/velvet#109:
 * Real-world Blu-ray MKV remuxes tag DTS-HD MA tracks with Matroska `CodecID = A_DTS` (not
 * `A_DTS/LOSSLESS`). Media3 1.9+ inspects the first audio sample in `MatroskaExtractor` to
 * distinguish DTS-HD (`audio/vnd.dts.hd`) from core DTS (`audio/vnd.dts`). Covers detection, the
 * bounded wait for it, and playback of the detected format on DTS-HD, core DTS, and PCM-only outputs,
 * through both Velvet's default Matroska extractor and `FastStartMatroskaExtractor`.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30]) // NVIDIA Shield TV Pro 2019 (mdarcy) runs Android 11 (API 30)
class MkvDtsHdDetectionTest {

    /** Clears the codecs a test registers, and Media3's cache of them. */
    @get:Rule
    val codecs: ShadowMediaCodecConfig = ShadowMediaCodecConfig.withNoDefaultSupportedCodecs()

    /** Makes a 5.1 core DTS decoder, and no DTS-HD one, available to Media3. */
    private fun addCoreDtsDecoder() = addDecoder(CORE_DTS_DECODER, MimeTypes.AUDIO_DTS, 20_000)

    private fun addDecoder(name: String, mime: String, capacity: Int) {
        ShadowMediaCodecList.addCodec(
            MediaCodecInfoBuilder.newBuilder()
                .setName(name)
                .setCapabilities(
                    MediaCodecInfoBuilder.CodecCapabilitiesBuilder.newBuilder()
                        .setMediaFormat(
                            // Keys as in media_codecs.xml, since the platform has no DTS defaults.
                            MediaFormat().apply {
                                setString(MediaFormat.KEY_MIME, mime)
                                setString("max-channel-count", "6")
                                setString("sample-rate-ranges", "48000")
                            },
                        )
                        .build(),
                )
                .build(),
        )
        ShadowMediaCodec.addDecoder(
            name,
            ShadowMediaCodec.CodecConfig(capacity, capacity) { input, output -> output.put(input) },
        )
        MediaCodecUtil.clearDecoderInfoCache()
    }

    /**
     * File contents as literal bytes and runs of zeros. The MiB-scale fixtures here are nearly all
     * filler video, which would otherwise exhaust the unit-test JVM's default 512 MiB heap.
     */
    private class SparseBytes private constructor(private val runs: List<Run>) {
        /** [length] bytes: [literal], or zeros if null. */
        private class Run(val length: Int, val literal: ByteArray?)

        constructor(bytes: ByteArray) : this(listOf(Run(bytes.size, bytes)))

        val size: Int = runs.sumOf { it.length }

        operator fun plus(other: SparseBytes) = SparseBytes(runs + other.runs)

        /** Copies the bytes from [position] on, returning how many of [length] there were before the end. */
        fun copyInto(buffer: ByteArray, offset: Int, position: Int, length: Int): Int {
            var copied = 0
            var runStart = 0
            for (run in runs) {
                if (copied == length) break
                val from = position + copied - runStart
                if (from < run.length) {
                    val count = minOf(length - copied, run.length - from)
                    val to = offset + copied
                    run.literal?.copyInto(buffer, to, from, from + count) ?: buffer.fill(0, to, to + count)
                    copied += count
                }
                runStart += run.length
            }
            return copied
        }

        companion object {
            fun zeros(length: Int) = SparseBytes(listOf(Run(length, literal = null)))
        }
    }

    private class SparseDataReader(private val data: SparseBytes, private var pos: Int) : DataReader {
        override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
            if (length == 0) return 0
            if (pos >= data.size) return C.RESULT_END_OF_INPUT
            return data.copyInto(buffer, offset, pos, length).also { pos += it }
        }
    }

    private class SparseDataSource(
        private val data: SparseBytes,
        private val bytesRead: AtomicLong,
        /** Reads block here until the load is canceled, like a stalled connection. */
        private val stallAt: Int = Int.MAX_VALUE,
    ) : BaseDataSource(/* isNetwork = */ false) {
        private var uri: Uri? = null
        private var position = 0
        private var remaining = 0
        private var opened = false

        override fun open(dataSpec: DataSpec): Long {
            uri = dataSpec.uri
            transferInitializing(dataSpec)
            if (dataSpec.position > data.size) {
                throw DataSourceException(PlaybackException.ERROR_CODE_IO_READ_POSITION_OUT_OF_RANGE)
            }
            position = dataSpec.position.toInt()
            remaining = data.size - position
            if (dataSpec.length != C.LENGTH_UNSET.toLong()) {
                remaining = minOf(remaining.toLong(), dataSpec.length).toInt()
            }
            opened = true
            transferStarted(dataSpec)
            return if (dataSpec.length != C.LENGTH_UNSET.toLong()) dataSpec.length else remaining.toLong()
        }

        override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
            if (length == 0) return 0
            if (remaining == 0) return C.RESULT_END_OF_INPUT
            if (position >= stallAt) {
                try {
                    CountDownLatch(1).await()
                } catch (e: InterruptedException) {
                    throw InterruptedIOException()
                }
            }
            val count = data.copyInto(buffer, offset, position, minOf(length, remaining, stallAt - position))
            position += count
            remaining -= count
            bytesRead.addAndGet(count.toLong())
            bytesTransferred(count)
            return count
        }

        override fun getUri(): Uri? = uri

        override fun close() {
            uri = null
            if (opened) {
                opened = false
                transferEnded()
            }
        }
    }

    private class CapturingExtractorOutput : ExtractorOutput {
        val formats = HashMap<Int, Format>()
        val formatsAtEndTracks = HashMap<Int, Format>()
        var endTracksCalls = 0
        val tracksEnded get() = endTracksCalls > 0
        var seekMap: SeekMap? = null
        private val discarded = ByteArray(8 * 1024)

        override fun track(id: Int, type: Int): TrackOutput = object : TrackOutput {
            override fun format(format: Format) {
                formats[id] = format
            }

            override fun sampleData(input: DataReader, length: Int, allowEndOfInput: Boolean, sampleDataPart: Int): Int =
                input.read(discarded, 0, minOf(length, discarded.size))

            override fun sampleData(data: ParsableByteArray, length: Int, sampleDataPart: Int) {
                data.skipBytes(length)
            }

            override fun sampleMetadata(
                timeUs: Long,
                flags: Int,
                size: Int,
                offset: Int,
                cryptoData: TrackOutput.CryptoData?,
            ) = Unit
        }

        override fun endTracks() {
            if (endTracksCalls++ == 0) formatsAtEndTracks += formats
        }

        override fun seekMap(seekMap: SeekMap) {
            this.seekMap = seekMap
        }
    }

    private fun ebmlVintSize(len: Int): ByteArray = when {
        len < 0x7F -> byteArrayOf((0x80 or len).toByte())
        len < 0x3FFF -> byteArrayOf((0x40 or (len shr 8)).toByte(), (len and 0xFF).toByte())
        else -> ByteBuffer.allocate(4).putInt(0x10000000 or len).array()
    }

    private fun elem(id: ByteArray, body: ByteArray): ByteArray = id + ebmlVintSize(body.size) + body

    private fun elem(id: ByteArray, body: SparseBytes): SparseBytes = SparseBytes(id + ebmlVintSize(body.size)) + body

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

    /**
     * Builds a minimal big-endian DTS core frame (sync `0x7FFE8001`, valid 14-bit `FSIZE` matching
     * [coreSizeBytes]), optionally followed by a DTS-HD extension substream (`0x64582025` sync)
     * as muxed inside MKV `A_DTS` blocks for DTS-HD MA / DTS-HD HR tracks.
     */
    private fun buildDtsSample(coreSizeBytes: Int = 1024, includeDtsHdExtension: Boolean): ByteArray {
        val extSize = if (includeDtsHdExtension) 64 else 0
        val out = ByteArray(coreSizeBytes + extSize)
        // 16-bit BE DTS core sync word: 0x7FFE8001
        out[0] = 0x7F
        out[1] = 0xFE.toByte()
        out[2] = 0x80.toByte()
        out[3] = 0x01
        // FSIZE = (((data[5] & 0x03) << 12) | ((data[6] & 0xFF) << 4) | ((data[7] & 0xF0) >> 4)) + 1
        val fsizeMinus1 = coreSizeBytes - 1
        out[5] = ((fsizeMinus1 ushr 12) and 0x03).toByte()
        out[6] = ((fsizeMinus1 ushr 4) and 0xFF).toByte()
        out[7] = ((fsizeMinus1 and 0x0F) shl 4).toByte()
        if (includeDtsHdExtension) {
            // DTS-HD extension substream sync word: 0x64582025 (SYNC_VALUE_EXTSS_BE)
            out[coreSizeBytes] = 0x64
            out[coreSizeBytes + 1] = 0x58
            out[coreSizeBytes + 2] = 0x20
            out[coreSizeBytes + 3] = 0x25
        }
        return out
    }

    private class TestTrack(
        val number: Int,
        val codecId: String,
        val channels: Int = 0,
        val language: String = "eng",
        val defaultDurationNs: Long? = null,
        val codecPrivate: ByteArray? = null,
    ) {
        val isAudio get() = channels > 0
    }

    private class TestBlock(val track: Int, val payload: SparseBytes, val timecodeMs: Int = 0) {
        constructor(track: Int, payload: ByteArray) : this(track, SparseBytes(payload))
    }

    private class TestCluster(val timecodeMs: Long, vararg val blocks: TestBlock)

    private fun trackEntry(track: TestTrack): ByteArray {
        val settings = if (track.isAudio) {
            elem(
                byteArrayOf(0xE1.toByte()),
                elem(byteArrayOf(0xB5.toByte()), ByteBuffer.allocate(8).putDouble(48_000.0).array()) +
                    elem(byteArrayOf(0x9F.toByte()), uintBytes(track.channels.toLong())) +
                    elem(byteArrayOf(0x62, 0x64), uintBytes(24L)),
            )
        } else {
            elem(
                byteArrayOf(0xE0.toByte()),
                elem(byteArrayOf(0xB0.toByte()), uintBytes(1920L)) + elem(byteArrayOf(0xBA.toByte()), uintBytes(1080L)),
            )
        }
        return elem(
            byteArrayOf(0xAE.toByte()),
            elem(byteArrayOf(0xD7.toByte()), uintBytes(track.number.toLong())) + // TrackNumber
                elem(byteArrayOf(0x73, 0xC5.toByte()), uintBytes(track.number.toLong())) + // TrackUID
                elem(byteArrayOf(0x83.toByte()), uintBytes(if (track.isAudio) 2L else 1L)) + // TrackType
                elem(byteArrayOf(0x86.toByte()), track.codecId.toByteArray(StandardCharsets.US_ASCII)) + // CodecID
                elem(byteArrayOf(0x22, 0xB5.toByte(), 0x9C.toByte()), track.language.toByteArray(StandardCharsets.US_ASCII)) +
                (track.codecPrivate?.let { elem(byteArrayOf(0x63, 0xA2.toByte()), it) } ?: byteArrayOf()) +
                settings + (track.defaultDurationNs?.let {
                    elem(byteArrayOf(0x23, 0xE3.toByte(), 0x83.toByte()), uintBytes(it))
                } ?: byteArrayOf()),
        )
    }

    private fun simpleBlock(block: TestBlock): SparseBytes = elem(
        byteArrayOf(0xA3.toByte()),
        SparseBytes(
            byteArrayOf(
                (0x80 or block.track).toByte(),
                (block.timecodeMs shr 8).toByte(),
                block.timecodeMs.toByte(),
                0x80.toByte(), // Keyframe
            ),
        ) + block.payload,
    )

    /** Builds a Matroska file. [withCuesAtEnd] adds a SeekHead that sends the stock extractor there first. */
    private fun buildMkv(
        tracks: List<TestTrack>,
        clusters: List<TestCluster>,
        withCuesAtEnd: Boolean = false,
    ): SparseBytes {
        val docType = elem(byteArrayOf(0x42, 0x82.toByte()), "matroska".toByteArray(StandardCharsets.US_ASCII))
        val ebml = elem(byteArrayOf(0x1A, 0x45, 0xDF.toByte(), 0xA3.toByte()), docType)

        val scale = elem(byteArrayOf(0x2A, 0xD7.toByte(), 0xB1.toByte()), uintBytes(1_000_000L))
        val duration = elem(byteArrayOf(0x44, 0x89.toByte()), ByteBuffer.allocate(8).putDouble(10_000.0).array())
        val header = elem(byteArrayOf(0x15, 0x49, 0xA9.toByte(), 0x66), scale + duration) +
            elem(byteArrayOf(0x16, 0x54, 0xAE.toByte(), 0x6B), tracks.map(::trackEntry).reduce(ByteArray::plus))
        val body = clusters.map { cluster ->
            val timecode = SparseBytes(elem(byteArrayOf(0xE7.toByte()), uintBytes(cluster.timecodeMs)))
            elem(byteArrayOf(0x1F, 0x43, 0xB6.toByte(), 0x75), cluster.blocks.map(::simpleBlock).fold(timecode, SparseBytes::plus))
        }.reduce(SparseBytes::plus)

        val cuesId = byteArrayOf(0x1C, 0x53, 0xBB.toByte(), 0x6B)
        fun seekHead(cuesPosition: Long) = elem(
            byteArrayOf(0x11, 0x4D, 0x9B.toByte(), 0x74),
            elem(
                byteArrayOf(0x4D, 0xBB.toByte()),
                elem(byteArrayOf(0x53, 0xAB.toByte()), cuesId) +
                    elem(byteArrayOf(0x53, 0xAC.toByte()), ByteBuffer.allocate(8).putLong(cuesPosition).array()),
            ),
        )
        val segment = if (withCuesAtEnd) {
            val firstCluster = (seekHead(0L).size + header.size).toLong()
            val cues = elem(
                cuesId,
                elem(
                    byteArrayOf(0xBB.toByte()),
                    elem(byteArrayOf(0xB3.toByte()), uintBytes(0L)) +
                        elem(
                            byteArrayOf(0xB7.toByte()),
                            elem(byteArrayOf(0xF7.toByte()), uintBytes(tracks.first().number.toLong())) +
                                elem(byteArrayOf(0xF1.toByte()), uintBytes(firstCluster)),
                        ),
                ),
            )
            SparseBytes(seekHead(firstCluster + body.size) + header) + body + SparseBytes(cues)
        } else {
            SparseBytes(header) + body
        }
        return SparseBytes(ebml) + elem(byteArrayOf(0x18, 0x53, 0x80.toByte(), 0x67), segment)
    }

    /** Builds a valid Matroska container with a single `A_DTS` 48 kHz English audio track. */
    private fun buildMkvWithADtsTrack(samplePayload: ByteArray, channels: Int = 6): SparseBytes = buildMkv(
        listOf(TestTrack(1, "A_DTS", channels)),
        listOf(TestCluster(0L, TestBlock(1, samplePayload))),
    )

    private fun fastStartExtractor(): Extractor =
        FastStartMatroskaExtractor(SubtitleParser.Factory.UNSUPPORTED) { durUs, firstClusterOff ->
            DeferredCuesSeekMap(durUs, firstClusterOff)
        }

    /** The Matroska extractor Velvet uses when fast start is off. */
    private fun defaultExtractor(): Extractor =
        BoundedDtsMatroskaExtractor.createDefaultExtractors(SubtitleParser.Factory.UNSUPPORTED).let { all ->
            assertTrue("No unbounded MatroskaExtractor may remain", all.none { it is MatroskaExtractor })
            all.single { it is BoundedDtsMatroskaExtractor }
        }

    private val extractorPaths: Map<String, () -> Extractor> =
        mapOf("default" to ::defaultExtractor, "fast start" to ::fastStartExtractor)

    /** Runs [extractor] until [stop] or the end of input, returning the position it reached. */
    private fun extract(
        mkv: SparseBytes,
        extractor: Extractor,
        output: CapturingExtractorOutput,
        stop: () -> Boolean = { output.tracksEnded },
    ): Long {
        fun inputAt(position: Long) = DefaultExtractorInput(
            SparseDataReader(mkv, position.toInt()), position, mkv.size.toLong(),
        )
        extractor.init(output)
        var input = inputAt(0L)
        val seekPosition = PositionHolder()
        while (!stop()) {
            when (extractor.read(input, seekPosition)) {
                Extractor.RESULT_END_OF_INPUT -> break
                Extractor.RESULT_SEEK -> input = inputAt(seekPosition.position)
            }
        }
        return input.position
    }

    @Test
    fun bothPathsSendVideoCadenceAtEndTracksWithAndWithoutDeferredCues() {
        val rates = listOf(
            41_708_333L to 24_000f / 1001f, 41_666_667L to 24f,
            33_366_667L to 30_000f / 1001f, 16_683_333L to 60_000f / 1001f,
        )
        val tracks = rates.mapIndexed { index, (duration, _) ->
            TestTrack(index + 1, "V_VP9", defaultDurationNs = duration)
        }
        for ((path, extractor) in extractorPaths) for (cues in listOf(false, true)) {
            val output = CapturingExtractorOutput()
            extract(buildMkv(tracks, listOf(TestCluster(0)), withCuesAtEnd = cues), extractor(), output)
            rates.forEachIndexed { index, (_, fps) ->
                assertEquals("$path cues=$cues", fps, output.formatsAtEndTracks.getValue(index + 1).frameRate, 0.0001f)
            }
        }
    }

    @Test
    fun durationIsPerTrackAndMustBePlausibleVideoBeforeNarrowing() {
        val tracks = listOf(
            TestTrack(1, "A_AC3", channels = 2, defaultDurationNs = 32_000_000),
            TestTrack(2, "V_VP9"),
            TestTrack(3, "V_VP9", defaultDurationNs = 0),
            TestTrack(4, "V_VP9", defaultDurationNs = 3_999_999),
            TestTrack(5, "V_VP9", defaultDurationNs = 100_000_001),
            TestTrack(6, "V_VP9", defaultDurationNs = (1L shl 32) + 40_000_000),
        )
        for ((path, extractor) in extractorPaths) {
            val output = CapturingExtractorOutput()
            extract(buildMkv(tracks, listOf(TestCluster(0))), extractor(), output)
            for (track in tracks) {
                assertEquals(path, Format.NO_VALUE.toFloat(), output.formatsAtEndTracks.getValue(track.number).frameRate, 0f)
            }
        }
    }

    @Test
    fun defaultDurationCannotOverrideAnExplicitRate() {
        val video = Format.Builder().setSampleMimeType(MimeTypes.VIDEO_VP9).setFrameRate(24f).build()
        assertSame(video, BoundedDtsMatroskaExtractor.withDefaultFrameRate(video, 40_000_000L))
    }

    private fun extractSingleAudioTrack(mkvBytes: SparseBytes, extractor: Extractor): Format {
        val output = CapturingExtractorOutput()
        extract(mkvBytes, extractor, output)
        assertTrue("Extractor must finish track analysis and call endTracks()", output.tracksEnded)
        val format = output.formats[1]
        assertNotNull("Expected extracted audio track format", format)
        return format!!
    }

    @Test
    fun matroskaExtractorDetectsDtsHdMaInsideADtsInBothStockAndFastStartPaths() {
        val mkv = buildMkvWithADtsTrack(buildDtsSample(includeDtsHdExtension = true))

        val stockFormat = extractSingleAudioTrack(
            mkv,
            defaultExtractor(),
        )
        assertEquals(MimeTypes.AUDIO_DTS_HD, stockFormat.sampleMimeType)
        assertEquals(6, stockFormat.channelCount)
        assertEquals(48_000, stockFormat.sampleRate)

        val fastStartFormat = extractSingleAudioTrack(
            mkv,
            fastStartExtractor(),
        )
        assertEquals(MimeTypes.AUDIO_DTS_HD, fastStartFormat.sampleMimeType)
        assertEquals(6, fastStartFormat.channelCount)
        assertEquals(48_000, fastStartFormat.sampleRate)
    }

    @Test
    fun matroskaExtractorKeepsPlainCoreDtsAsAudioDtsInBothStockAndFastStartPaths() {
        val mkv = buildMkvWithADtsTrack(buildDtsSample(includeDtsHdExtension = false))

        val stockFormat = extractSingleAudioTrack(
            mkv,
            defaultExtractor(),
        )
        assertEquals(MimeTypes.AUDIO_DTS, stockFormat.sampleMimeType)

        val fastStartFormat = extractSingleAudioTrack(
            mkv,
            fastStartExtractor(),
        )
        assertEquals(MimeTypes.AUDIO_DTS, fastStartFormat.sampleMimeType)
    }

    @Test
    fun detectedDtsHdFormatSelectsDtsHdPassthroughOnEarcFallsBackToCoreOnOpticalAndLabelsDtsHd() {
        val mkv = buildMkvWithADtsTrack(buildDtsSample(includeDtsHdExtension = true))
        val format = extractSingleAudioTrack(
            mkv,
            fastStartExtractor(),
        )

        // Shield TV Pro 2019 (HDMI eARC -> soundbar advertising DTS + DTS-HD) opens ENCODING_DTS_HD.
        val earcSelection = earcCaps.getEncodingAndChannelConfigForPassthrough(format, VelvetPlaybackController.movieAudio)
        assertNotNull("DTS-HD passthrough must be selected on eARC sinks advertising ENCODING_DTS_HD", earcSelection)
        assertEquals(C.ENCODING_DTS_HD, earcSelection!!.first)

        // Optical S/PDIF sink advertising core DTS only still plays cleanly via core DTS fallback.
        val opticalSelection = opticalCaps.getEncodingAndChannelConfigForPassthrough(format, VelvetPlaybackController.movieAudio)
        assertNotNull("Optical S/PDIF sink must fall back to core ENCODING_DTS", opticalSelection)
        assertEquals(C.ENCODING_DTS, opticalSelection!!.first)

        // TrackCatalog & doctor audio_track report DTS-HD 5.1 and prefer DTS-HD over core DTS on HDMI eARC.
        val dtsCoreInput = TrackCatalog.AudioInput(
            id = "1:0", containerIndex = 1, rawLanguage = "eng", rawLabel = null,
            sampleMimeType = MimeTypes.AUDIO_DTS, channelCount = 6, defaultFlag = true,
            commentaryRole = false, audioDescriptionRole = false, selected = false,
        )
        val dtsHdInput = TrackCatalog.AudioInput(
            id = "1:1", containerIndex = 2, rawLanguage = format.language, rawLabel = null,
            sampleMimeType = format.sampleMimeType, channelCount = format.channelCount, defaultFlag = false,
            commentaryRole = false, audioDescriptionRole = false, selected = true,
        )
        assertEquals(
            1,
            TrackCatalog.pickBestDefaultAudioIndex(
                tracks = listOf(dtsCoreInput, dtsHdInput),
                preferredLangs = listOf("en"),
                audioOutput = AudioOutput.HDMI_EARC,
            ),
        )
        val catalog = TrackCatalog.build(
            subtitleInputs = emptyList(),
            audioInputs = listOf(dtsHdInput),
            textDisabled = true,
            unsupportedSubCount = 0,
            preferredSubLangs = listOf("en"),
            preferredAudioLangs = listOf("en"),
            audioOutput = AudioOutput.HDMI_EARC,
            tracksLoaded = true,
        )
        assertEquals("English · DTS-HD 5.1", catalog.audioLabel)
        assertEquals("HDMI passthrough · Track 2", catalog.audioTracks.single().detail)
    }

    @Test
    fun videoPlusDtsHdIsDetectedOnBothPathsIncludingTheCuesDetour() {
        val tracks = listOf(TestTrack(1, "V_VP9"), TestTrack(2, "A_DTS", channels = 8))
        val clusters = listOf(
            TestCluster(
                0L,
                TestBlock(1, SparseBytes.zeros(2 * MIB)),
                TestBlock(2, buildDtsSample(includeDtsHdExtension = true)),
            ),
            // Puts the Cues further from the first cluster than the analysis window.
            TestCluster(1_000L, *Array(9) { TestBlock(1, SparseBytes.zeros(MIB)) }),
        )
        for (withCues in listOf(false, true)) {
            val mkv = buildMkv(tracks, clusters, withCuesAtEnd = withCues)
            for ((path, extractor) in extractorPaths) {
                val output = CapturingExtractorOutput()
                extract(mkv, extractor(), output)
                val case = "$path, cues=$withCues"
                assertEquals(case, MimeTypes.VIDEO_VP9, output.formatsAtEndTracks[1]?.sampleMimeType)
                assertEquals(case, MimeTypes.AUDIO_DTS_HD, output.formatsAtEndTracks[2]?.sampleMimeType)
                assertEquals(case, 8, output.formatsAtEndTracks[2]?.channelCount)
                // Only a real Cues parse gives the default path a seekable map.
                if (path == "default") assertEquals(case, withCues, output.seekMap!!.isSeekable)
            }
        }
    }

    @Test
    fun emptySecondaryDtsTrackEndsTracksAtEndOfInputOnBothPaths() {
        val mkv = buildMkv(
            listOf(TestTrack(1, "A_DTS", channels = 6), TestTrack(2, "A_DTS", channels = 2)),
            listOf(TestCluster(0L, TestBlock(1, buildDtsSample(includeDtsHdExtension = true)))),
        )
        for ((path, extractor) in extractorPaths) {
            val output = CapturingExtractorOutput()
            extract(mkv, extractor(), output, stop = { false })
            assertEquals(path, 1, output.endTracksCalls)
            assertEquals(path, MimeTypes.AUDIO_DTS_HD, output.formatsAtEndTracks[1]?.sampleMimeType)
            assertEquals(path, MimeTypes.AUDIO_DTS, output.formatsAtEndTracks[2]?.sampleMimeType)
            assertEquals(path, 2, output.formatsAtEndTracks[2]?.channelCount)

            // ExoPlayer reported "Loading finished before preparation is complete" here.
            val prepared = prepareAndGetAudioFormats(mkv, extractor)
            assertEquals(path, listOf(MimeTypes.AUDIO_DTS_HD, MimeTypes.AUDIO_DTS), prepared.map { it.sampleMimeType })
        }
    }

    @Test
    fun lateSecondaryDtsTrackEndsTracksWithinTheByteWindowThenUpgrades() {
        val video = Array(12) { TestBlock(1, SparseBytes.zeros(MIB)) }
        val mkv = buildMkv(
            listOf(TestTrack(1, "V_VP9"), TestTrack(2, "A_DTS", channels = 6), TestTrack(3, "A_DTS", channels = 6)),
            listOf(
                TestCluster(
                    0L,
                    TestBlock(2, buildDtsSample(includeDtsHdExtension = true)),
                    *video,
                    TestBlock(3, buildDtsSample(includeDtsHdExtension = true)),
                ),
            ),
        )
        for ((path, extractor) in extractorPaths) {
            val instance = extractor()
            val output = CapturingExtractorOutput()
            val position = extract(mkv, instance, output)
            assertTrue("$path: read $position bytes", position in (8 * MIB)..(10 * MIB).toLong())
            assertEquals(path, MimeTypes.AUDIO_DTS_HD, output.formatsAtEndTracks[2]?.sampleMimeType)
            assertEquals(path, MimeTypes.AUDIO_DTS, output.formatsAtEndTracks[3]?.sampleMimeType)

            val full = CapturingExtractorOutput()
            extract(mkv, extractor(), full, stop = { false })
            assertEquals("$path: endTracks() must be called once", 1, full.endTracksCalls)
            assertEquals("$path: late upgrade", MimeTypes.AUDIO_DTS_HD, full.formats[3]?.sampleMimeType)

            val prepared = prepareAndGetAudioFormats(mkv, extractor)
            assertEquals(path, listOf(MimeTypes.AUDIO_DTS_HD, MimeTypes.AUDIO_DTS), prepared.map { it.sampleMimeType })
        }
    }

    @Test
    fun lowBitrateFileEndsTracksWithinTheTimeWindow() {
        val clusters = (0L until 10L).map { TestCluster(it * 1_000L, TestBlock(1, byteArrayOf(it.toByte()))) }
        val tracks = listOf(TestTrack(1, "V_VP9"), TestTrack(2, "A_DTS", channels = 6))
        val throughFourthCluster = buildMkv(tracks, clusters.take(4)).size
        for ((path, extractor) in extractorPaths) {
            val output = CapturingExtractorOutput()
            val position = extract(buildMkv(tracks, clusters), extractor(), output)
            // The segment size field may be a byte or two longer in the full file.
            assertTrue("$path: read $position", position in (throughFourthCluster - 2L)..(throughFourthCluster + 4L))
            assertEquals(path, MimeTypes.AUDIO_DTS, output.formatsAtEndTracks[2]?.sampleMimeType)
        }
    }

    @Test
    fun dtsExpressKeepsItsIdentityOnBothPathsAndRanksAsHeavyOnOptical() {
        // DTS Express has no core frame: samples start at the extension substream sync word.
        val expressSample = ByteArray(256).also { ByteBuffer.wrap(it).putInt(0x64582025) }
        val tracks = listOf(
            TestTrack(1, "A_DTS/EXPRESS", channels = 6),
            TestTrack(2, "A_DTS", channels = 6),
            TestTrack(3, "A_DTS", channels = 6),
        )
        val dtsBlocks = arrayOf(
            TestBlock(2, buildDtsSample(includeDtsHdExtension = false)),
            TestBlock(3, buildDtsSample(includeDtsHdExtension = true)),
        )
        val withSamples = buildMkv(tracks, listOf(TestCluster(0L, TestBlock(1, expressSample), *dtsBlocks)))
        val withoutSamples = buildMkv(tracks, listOf(TestCluster(0L, *dtsBlocks)))
        val expected = listOf(MimeTypes.AUDIO_DTS_EXPRESS, MimeTypes.AUDIO_DTS, MimeTypes.AUDIO_DTS_HD)
        for ((path, extractor) in extractorPaths) {
            for ((case, mkv) in mapOf("samples" to withSamples, "empty" to withoutSamples)) {
                val output = CapturingExtractorOutput()
                extract(mkv, extractor(), output, stop = { false })
                assertEquals("$path, $case", 1, output.endTracksCalls)
                assertEquals("$path, $case", expected, (1..3).map { output.formatsAtEndTracks[it]?.sampleMimeType })
                assertEquals("$path, $case", expected, (1..3).map { output.formats[it]?.sampleMimeType })
            }

            val express = prepareAndGetAudioFormats(withSamples, extractor).first()
            assertEquals(path, MimeTypes.AUDIO_DTS_EXPRESS, express.sampleMimeType)
            fun input(index: Int, mime: String?, channels: Int) = TrackCatalog.AudioInput(
                id = "1:$index", containerIndex = index + 1, rawLanguage = "eng", rawLabel = null,
                sampleMimeType = mime, channelCount = channels, defaultFlag = index == 0,
                commentaryRole = false, audioDescriptionRole = false, selected = index == 0,
            )
            val inputs = listOf(
                input(0, express.sampleMimeType, express.channelCount),
                input(1, MimeTypes.AUDIO_AAC, 2),
            )
            assertEquals(
                "$path: optical must prefer AAC over default-flagged DTS Express",
                1,
                TrackCatalog.pickBestDefaultAudioIndex(inputs, listOf("en"), AudioOutput.OPTICAL_SPDIF),
            )
            val catalog = TrackCatalog.build(
                subtitleInputs = emptyList(),
                audioInputs = inputs,
                textDisabled = true,
                unsupportedSubCount = 0,
                preferredSubLangs = listOf("en"),
                preferredAudioLangs = listOf("en"),
                audioOutput = AudioOutput.OPTICAL_SPDIF,
                tracksLoaded = true,
            )
            assertEquals(path, "English · DTS-HD 5.1", catalog.audioLabel)
            assertTrue(
                "$path: ${catalog.audioTracks.first().detail}",
                catalog.audioTracks.first().detail.orEmpty().contains("Heavy for optical"),
            )
        }
    }

    /**
     * Media3 reports the least-buffered selected track, so selecting an empty one pins the buffered
     * duration at 0 for the whole file.
     */
    @Test
    fun selectedEmptyDtsTrackStopsLoadingAtTheRecoveryByteCap() {
        val clusters = (0L until 40L).map { second ->
            TestCluster(
                second * 1_000L,
                TestBlock(1, SparseBytes.zeros(MIB / 2)),
                TestBlock(3, buildDtsSample(includeDtsHdExtension = false)),
            )
        }
        val mkv = buildMkv(
            listOf(
                TestTrack(1, "V_VP9"),
                TestTrack(2, "A_DTS", channels = 6, language = "eng"), // Never gets a sample.
                TestTrack(3, "A_DTS", channels = 6, language = "jpn"),
            ),
            clusters,
        )
        val targetBytes = 4 * MIB
        val recoveryCapBytes = 6 * MIB
        for ((path, extractor) in extractorPaths) {
            val context = RuntimeEnvironment.getApplication()
            val clock = FakeClock(/* isAutoAdvancing = */ true)
            val bytesRead = AtomicLong()
            val renderersFactory = object : DefaultRenderersFactory(context) {
                override fun buildAudioRenderers(
                    context: Context,
                    extensionRendererMode: Int,
                    mediaCodecSelector: MediaCodecSelector,
                    enableDecoderFallback: Boolean,
                    audioSink: AudioSink,
                    eventHandler: Handler,
                    eventListener: AudioRendererEventListener,
                    out: ArrayList<Renderer>,
                ) {
                    out.add(FakeAudioRenderer(clock.createHandler(eventHandler.looper, null), eventListener))
                }

                override fun buildVideoRenderers(
                    context: Context,
                    extensionRendererMode: Int,
                    mediaCodecSelector: MediaCodecSelector,
                    enableDecoderFallback: Boolean,
                    eventHandler: Handler,
                    eventListener: VideoRendererEventListener,
                    allowedVideoJoiningTimeMs: Long,
                    out: ArrayList<Renderer>,
                ) {
                    out.add(FakeVideoRenderer(clock.createHandler(eventHandler.looper, null), eventListener))
                }
            }
            val loadControl = IgnitionLoadControl(
                DefaultLoadControl.Builder()
                    .setBufferDurationsMs(15_000, 50_000, 350, 3_000)
                    .setTargetBufferBytes(targetBytes)
                    .setPrioritizeTimeOverSizeThresholds(false)
                    .build(),
                maxRecoveryBufferBytes = recoveryCapBytes,
            )
            val player = ExoPlayer.Builder(context, renderersFactory)
                .setClock(clock)
                .setLoadControl(loadControl)
                .build()
            try {
                player.trackSelectionParameters = player.trackSelectionParameters.buildUpon()
                    .setPreferredAudioLanguage("en")
                    .build()
                player.setMediaSource(mkvSource(mkv, extractor, bytesRead))
                // Left paused: Media3 fails a playing player that stays stuck, which would hide the load state.
                player.prepare()
                RobolectricUtil.runMainLooperUntil {
                    player.playerError?.let { throw AssertionError("$path: playback failed", it) }
                    !player.currentTracks.isEmpty && !player.isLoading
                }
                val selectedAudio = player.currentTracks.groups
                    .single { it.type == C.TRACK_TYPE_AUDIO && it.isSelected }
                    .getTrackFormat(0)
                assertEquals(path, "en", selectedAudio.language)
                // Media3 asks the load control again once per MiB loaded.
                assertTrue(
                    "$path: read ${bytesRead.get()} of ${mkv.size} bytes",
                    bytesRead.get() in recoveryCapBytes.toLong()..(recoveryCapBytes + 2L * MIB),
                )
            } finally {
                player.release()
            }
        }
    }

    @Suppress("DEPRECATION")
    private val earcCaps = AudioCapabilities(intArrayOf(C.ENCODING_AC3, C.ENCODING_DTS, C.ENCODING_DTS_HD), 8)

    @Suppress("DEPRECATION")
    private val opticalCaps = AudioCapabilities(intArrayOf(C.ENCODING_AC3, C.ENCODING_DTS), 6)

    @Suppress("DEPRECATION")
    private val pcmCaps = AudioCapabilities(intArrayOf(C.ENCODING_PCM_16BIT), 8)

    /** A real [DefaultAudioSink] on the given output that records what the renderer configures. */
    private class RecordingSink(caps: AudioCapabilities) : ForwardingAudioSink(
        @Suppress("DEPRECATION")
        DefaultAudioSink.Builder().setAudioCapabilities(caps).build(),
    ) {
        @Volatile
        var configured: Format? = null

        override fun configure(inputFormat: Format, specifiedBufferSize: Int, outputChannels: IntArray?) {
            configured = inputFormat
            super.configure(inputFormat, specifiedBufferSize, outputChannels)
        }
    }

    /** What the production audio renderer did with a track: the format it consumed and the sink's input. */
    private class RenderedAudio(val support: Int, val consumed: Format, val sinkInput: Format, val decoder: String?)

    /** The production audio renderer, playing to [sink]. */
    private fun audioRenderersFactory(sink: PcmPreferringAudioSink, onPlaybackStarted: () -> Unit = {}) =
        object : DefaultRenderersFactory(RuntimeEnvironment.getApplication()) {
            override fun buildAudioRenderers(
                context: Context,
                extensionRendererMode: Int,
                mediaCodecSelector: MediaCodecSelector,
                enableDecoderFallback: Boolean,
                audioSink: AudioSink,
                eventHandler: Handler,
                eventListener: AudioRendererEventListener,
                out: ArrayList<Renderer>,
            ) {
                out.add(
                    VelvetAudioRenderer(
                        context, codecAdapterFactory, mediaCodecSelector, enableDecoderFallback,
                        eventHandler, eventListener, sink, onPlaybackStarted,
                    ),
                )
            }
        }

    private fun renderAudio(
        mkv: SparseBytes,
        caps: AudioCapabilities,
        leveling: Boolean = false,
        hasPcmDecoder: (Format) -> Boolean = { false },
        expectedTrackMime: String = MimeTypes.AUDIO_DTS_HD,
    ): RenderedAudio {
        val context = RuntimeEnvironment.getApplication()
        val recording = RecordingSink(caps)
        val sink = PcmPreferringAudioSink(recording, hasPcmDecoder).apply { preferPcmForLeveling = leveling }
        var consumed: Format? = null
        var decoder: String? = null
        val player = ExoPlayer.Builder(context, audioRenderersFactory(sink)).setClock(FakeClock(true)).build()
        try {
            player.addAnalyticsListener(object : AnalyticsListener {
                override fun onAudioInputFormatChanged(
                    eventTime: AnalyticsListener.EventTime,
                    format: Format,
                    decoderReuseEvaluation: DecoderReuseEvaluation?,
                ) {
                    consumed = format
                }

                override fun onAudioDecoderInitialized(
                    eventTime: AnalyticsListener.EventTime,
                    decoderName: String,
                    initializedTimestampMs: Long,
                    initializationDurationMs: Long,
                ) {
                    decoder = decoderName
                }
            })
            player.setMediaSource(mkvSource(mkv, ::fastStartExtractor))
            player.prepare()
            RobolectricUtil.runMainLooperUntil {
                player.playerError?.let { throw AssertionError("Playback failed", it) }
                consumed != null && recording.configured != null && !player.currentTracks.isEmpty
            }
            val group = player.currentTracks.groups.single()
            // The track list keeps its original format, whatever it renders as.
            assertEquals(expectedTrackMime, group.getTrackFormat(0).sampleMimeType)
            return RenderedAudio(group.getTrackSupport(0), consumed!!, recording.configured!!, decoder)
        } finally {
            player.release()
        }
    }

    private fun flacHeader(maxFrame: Int) = ByteBuffer.allocate(42).apply {
        put("fLaC".toByteArray())
        putInt(Int.MIN_VALUE or 34) // last metadata block, STREAMINFO
        putShort(4096)
        putShort(4096)
        put(byteArrayOf(0, 0, 0)) // unknown minimum frame size
        put((maxFrame ushr 16).toByte())
        putShort(maxFrame.toShort())
        putLong((48_000L shl 44) or (5L shl 41) or (23L shl 36) or 4096L) // 48 kHz, 5.1, 24-bit
    }.array()

    @Test
    fun shieldFlacRendererReceivesTheMaximumFrameSizeFromMkvCodecPrivate() {
        addDecoder("OMX.test.flac.decoder", MimeTypes.AUDIO_FLAC, 56_000)
        val mkv = buildMkv(
            listOf(TestTrack(1, "A_FLAC", channels = 6, codecPrivate = flacHeader(56_000))),
            listOf(TestCluster(0, TestBlock(1, ByteArray(37_229)))),
        )
        val rendered = renderAudio(mkv, pcmCaps, expectedTrackMime = MimeTypes.AUDIO_FLAC)
        assertEquals(56_000, rendered.consumed.maxInputSize)
        assertEquals("OMX.test.flac.decoder", rendered.decoder)
    }

    @Test
    fun streamedFlacWithUnknownFrameSizeAllowsAVerbatim51BlockAndOverhead() {
        val flac = Format.Builder().setSampleMimeType(MimeTypes.AUDIO_FLAC)
            .setInitializationData(listOf(flacHeader(0))).build()
        assertEquals(4096 * 6 * 3 + 64, withFlacInputSize(flac).maxInputSize)
    }

    @Test
    fun flacSizeRequiresCompleteStreamInfoAndNeverOverridesAnExplicitSize() {
        val header = flacHeader(56_000)
        val flac = Format.Builder().setSampleMimeType(MimeTypes.AUDIO_FLAC)
            .setInitializationData(listOf(header)).build()
        assertEquals(56_000, withFlacInputSize(flac).maxInputSize)
        for (format in listOf(
            flac.buildUpon().setMaxInputSize(16_384).build(),
            flac.buildUpon().setSampleMimeType(MimeTypes.AUDIO_AAC).build(),
            flac.buildUpon().setInitializationData(emptyList()).build(),
        )) assertSame(format, withFlacInputSize(format))
        for (bad in listOf(
            header.copyOf(41), header.copyOfRange(8, 42), flacHeader(0).apply { fill(0, 8, 12) },
            header.clone().apply { this[0] = 0 },
            header.clone().apply { this[4] = 1 },
            header.clone().apply { this[7] = 33 },
            header.clone().apply { fill(0, 8, 12) },
        )) {
            val format = flac.buildUpon().setInitializationData(listOf(bad)).build()
            assertSame(format, withFlacInputSize(format))
        }
    }

    @Test
    fun dtsHd71PassesThroughInFullOnEarcAndAsCoreDtsOnOptical() {
        ShadowAudioTrack.addAllowedNonPcmEncoding(C.ENCODING_DTS)
        ShadowAudioTrack.addAllowedNonPcmEncoding(C.ENCODING_DTS_HD)
        val mkv = buildMkvWithADtsTrack(buildDtsSample(includeDtsHdExtension = true), channels = 8)
        val attributes = VelvetPlaybackController.movieAudio

        val earc = renderAudio(mkv, earcCaps)
        assertEquals(C.FORMAT_HANDLED, earc.support)
        assertEquals(MimeTypes.AUDIO_DTS_HD, earc.sinkInput.sampleMimeType)
        assertEquals(8, earc.sinkInput.channelCount)
        assertEquals(
            C.ENCODING_DTS_HD,
            earcCaps.getEncodingAndChannelConfigForPassthrough(earc.sinkInput, attributes)?.first,
        )

        // Unmodified, the 8-channel format exceeds the sink's 6-channel core DTS.
        val detected = extractSingleAudioTrack(mkv, fastStartExtractor())
        assertNull(opticalCaps.getEncodingAndChannelConfigForPassthrough(detected, attributes))
        val optical = renderAudio(mkv, opticalCaps)
        assertEquals(C.FORMAT_HANDLED, optical.support)
        assertEquals(MimeTypes.AUDIO_DTS, optical.sinkInput.sampleMimeType)
        assertEquals(6, optical.sinkInput.channelCount)
        assertNull("Passthrough needs no decoder", optical.decoder)
        assertEquals(
            C.ENCODING_DTS,
            opticalCaps.getEncodingAndChannelConfigForPassthrough(optical.sinkInput, attributes)?.first,
        )
    }

    @Test
    fun dtsHdDecodesThroughACoreOnlyDecoderOnPcmOutputsAndInNightMode() {
        addCoreDtsDecoder()
        // Whole 5.1 PCM frames, since the fake codec copies its input to its output.
        val sample = buildDtsSample(coreSizeBytes = 1028, includeDtsHdExtension = true)
        val coreDecoderOnly = { format: Format ->
            format.sampleMimeType == MimeTypes.AUDIO_DTS && format.channelCount <= 6
        }
        for (channels in listOf(6, 8)) {
            val mkv = buildMkvWithADtsTrack(sample, channels)
            // Night mode must decode even where the output could take the bitstream.
            for ((caps, leveling) in listOf(pcmCaps to false, earcCaps to true, opticalCaps to true)) {
                val case = "$channels ch, leveling=$leveling, $caps"
                val rendered = renderAudio(mkv, caps, leveling, coreDecoderOnly)
                assertEquals(case, C.FORMAT_HANDLED, rendered.support)
                assertEquals(case, MimeTypes.AUDIO_DTS, rendered.consumed.sampleMimeType)
                assertEquals(case, 6, rendered.consumed.channelCount)
                assertEquals(case, CORE_DTS_DECODER, rendered.decoder)
                assertEquals(case, MimeTypes.AUDIO_RAW, rendered.sinkInput.sampleMimeType)
            }
        }
    }

    /**
     * Plays DTS-HD through the production renderer and sink with the connection stalled after
     * [bufferedMs], and returns whether playback became ready. With [afterShortItem], first plays an
     * item too short to fill any runway, which starts only because nothing is left to load.
     */
    private fun startsWithBuffered(
        bufferedMs: Int,
        caps: AudioCapabilities,
        hasPcmDecoder: (Format) -> Boolean = { false },
        afterShortItem: Boolean = false,
    ): Boolean {
        val context = RuntimeEnvironment.getApplication()
        val sink = PcmPreferringAudioSink(RecordingSink(caps), hasPcmDecoder)
        val startChecks = AtomicInteger()
        val loadControl = IgnitionLoadControl(
            DefaultLoadControl.Builder().setBufferDurationsMs(15_000, 50_000, 350, 3_000).build(),
            isHdmiBitstream = {
                startChecks.incrementAndGet()
                sink.isBitstream
            },
        )
        val sample = buildDtsSample(coreSizeBytes = 1028, includeDtsHdExtension = true)
        val tracks = listOf(TestTrack(1, "A_DTS", channels = 6))
        val clusters = (0L..1_000L step 10L).map { TestCluster(it, TestBlock(1, sample)) }
        val stallAt = buildMkv(tracks, clusters.filter { it.timecodeMs <= bufferedMs }).size
        val player = ExoPlayer.Builder(context, audioRenderersFactory(sink, loadControl::onPlaybackStarted))
            .setClock(FakeClock(true))
            .setLoadControl(loadControl)
            .build()
        try {
            val stalled = mkvSource(buildMkv(tracks, clusters), ::fastStartExtractor, stallAt = stallAt)
            if (afterShortItem) {
                player.setMediaSource(mkvSource(buildMkv(tracks, clusters.take(10)), ::fastStartExtractor))
                player.prepare()
                player.play()
                RobolectricUtil.runMainLooperUntil {
                    player.playerError?.let { throw AssertionError("Playback failed", it) }
                    player.isPlaying || player.playbackState == Player.STATE_ENDED
                }
                player.pause()
                player.addMediaSource(stalled)
                player.seekTo(/* mediaItemIndex = */ 1, /* positionMs = */ 0L)
            } else {
                player.setMediaSource(stalled)
                player.prepare()
            }
            // Paused from here on: Media3 fails a playing player that stays stuck.
            var checksWhenBuffered = -1
            RobolectricUtil.runMainLooperUntil {
                player.playerError?.let { throw AssertionError("Playback failed", it) }
                if (checksWhenBuffered < 0 && player.bufferedPosition >= bufferedMs - 10) {
                    checksWhenBuffered = startChecks.get()
                }
                player.playbackState == Player.STATE_READY ||
                    (checksWhenBuffered >= 0 && startChecks.get() >= checksWhenBuffered + 5)
            }
            return player.playbackState == Player.STATE_READY
        } finally {
            player.release()
        }
    }

    @Test
    fun bitstreamWaitsForItsRunwayWhileDecodedPcmStartsAtOnce() {
        ShadowAudioTrack.addAllowedNonPcmEncoding(C.ENCODING_DTS_HD)
        assertFalse("Passthrough, 150 ms buffered", startsWithBuffered(150, earcCaps))
        assertTrue("Passthrough, 300 ms buffered", startsWithBuffered(300, earcCaps))

        addCoreDtsDecoder()
        val coreDecoderOnly = { format: Format ->
            format.sampleMimeType == MimeTypes.AUDIO_DTS && format.channelCount <= 6
        }
        assertTrue("Decoded to PCM, 150 ms buffered", startsWithBuffered(150, pcmCaps, coreDecoderOnly))
    }

    @Test
    fun seekAfterAFullyBufferedBitstreamStartWaitsForTheUsualBuffer() {
        ShadowAudioTrack.addAllowedNonPcmEncoding(C.ENCODING_DTS_HD)
        assertFalse("300 ms buffered", startsWithBuffered(300, earcCaps, afterShortItem = true))
        assertTrue("400 ms buffered", startsWithBuffered(400, earcCaps, afterShortItem = true))
    }

    @Test
    fun dtsHdStaysDtsHdWheneverItsOwnPassthroughOrDecoderIsUsable() {
        val dtsHd = Format.Builder()
            .setSampleMimeType(MimeTypes.AUDIO_DTS_HD).setChannelCount(8).setSampleRate(48_000).build()
        val hdDecoder = { format: Format -> format.sampleMimeType == MimeTypes.AUDIO_DTS_HD }
        val anyDecoder = { _: Format -> true }
        fun playable(caps: AudioCapabilities, leveling: Boolean, decoder: (Format) -> Boolean) =
            PcmPreferringAudioSink(RecordingSink(caps), decoder)
                .apply { preferPcmForLeveling = leveling }
                .playableFormat(dtsHd)

        assertSame(dtsHd, playable(earcCaps, leveling = false, anyDecoder))
        assertSame(dtsHd, playable(pcmCaps, leveling = false, anyDecoder))
        assertSame(dtsHd, playable(earcCaps, leveling = true, anyDecoder))
        assertSame("Night mode must not fall back to core passthrough", dtsHd, playable(opticalCaps, leveling = true, hdDecoder))
        assertSame("No decoder: night mode keeps passthrough", dtsHd, playable(earcCaps, leveling = true) { false })
        assertEquals(MimeTypes.AUDIO_DTS, playable(opticalCaps, leveling = true) { false }.sampleMimeType)

        // A late 7.1 track is provisionally declared as 8-channel plain DTS.
        val provisional = dtsHd.buildUpon().setSampleMimeType(MimeTypes.AUDIO_DTS).build()
        val provisionalOnOptical = PcmPreferringAudioSink(RecordingSink(opticalCaps)) { false }
        assertTrue(provisionalOnOptical.supportsFormat(provisionalOnOptical.playableFormat(provisional)))

        // DTS Express has no core stream to fall back to.
        val express = dtsHd.buildUpon().setSampleMimeType(MimeTypes.AUDIO_DTS_EXPRESS).build()
        assertSame(express, PcmPreferringAudioSink(RecordingSink(opticalCaps)) { false }.playableFormat(express))
    }

    private fun mkvSource(
        mkv: SparseBytes,
        extractor: () -> Extractor,
        bytesRead: AtomicLong = AtomicLong(),
        stallAt: Int = Int.MAX_VALUE,
    ): MediaSource = ProgressiveMediaSource.Factory(
        DataSource.Factory { SparseDataSource(mkv, bytesRead, stallAt) },
        ExtractorsFactory { arrayOf(extractor()) },
    ).createMediaSource(
        MediaItem.Builder()
            .setUri("velvet://test/dts-hd-ma.mkv")
            .setMimeType(MimeTypes.VIDEO_MATROSKA)
            .build(),
    )

    private fun prepareAndGetAudioFormats(mkv: SparseBytes, extractor: () -> Extractor): List<Format> {
        val context = RuntimeEnvironment.getApplication()
        val clock = FakeClock(/* isAutoAdvancing = */ true)
        val renderersFactory = object : DefaultRenderersFactory(context) {
            override fun buildAudioRenderers(
                context: Context,
                extensionRendererMode: Int,
                mediaCodecSelector: MediaCodecSelector,
                enableDecoderFallback: Boolean,
                audioSink: AudioSink,
                eventHandler: Handler,
                eventListener: AudioRendererEventListener,
                out: ArrayList<Renderer>,
            ) {
                out.add(FakeAudioRenderer(clock.createHandler(eventHandler.looper, null), eventListener))
            }
        }
        val player = ExoPlayer.Builder(context, renderersFactory)
            .setClock(clock)
            .build()
        try {
            player.setMediaSource(mkvSource(mkv, extractor))
            player.prepare()
            TestPlayerRunHelper.runUntilPlaybackState(player, Player.STATE_READY)
            return player.currentTracks.groups
                .filter { it.type == C.TRACK_TYPE_AUDIO }
                .flatMap { group -> (0 until group.length).map { group.getTrackFormat(it) } }
        } finally {
            player.release()
        }
    }

    @Test
    fun exoPlayerExposesDtsHdTrackFromFastStartMkvWithADtsCodecId() {
        val mkv = buildMkvWithADtsTrack(buildDtsSample(includeDtsHdExtension = true))
        val format = prepareAndGetAudioFormats(mkv, ::fastStartExtractor).single()
        assertEquals(MimeTypes.AUDIO_DTS_HD, format.sampleMimeType)
        assertEquals(6, format.channelCount)
        assertEquals(48_000, format.sampleRate)
    }

    private companion object {
        const val MIB = 1024 * 1024
        const val CORE_DTS_DECODER = "OMX.test.dts.core.decoder"
    }
}
