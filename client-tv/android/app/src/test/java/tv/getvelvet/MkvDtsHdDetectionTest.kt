@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.content.Context
import android.os.Handler
import androidx.media3.common.C
import androidx.media3.common.DataReader
import androidx.media3.common.Format
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.util.ParsableByteArray
import androidx.media3.datasource.ByteArrayDataSource
import androidx.media3.datasource.DataSource
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.Renderer
import androidx.media3.exoplayer.audio.AudioCapabilities
import androidx.media3.exoplayer.audio.AudioRendererEventListener
import androidx.media3.exoplayer.audio.AudioSink
import androidx.media3.exoplayer.mediacodec.MediaCodecSelector
import androidx.media3.exoplayer.source.ProgressiveMediaSource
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
import androidx.media3.test.utils.robolectric.TestPlayerRunHelper
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.nio.charset.StandardCharsets

/**
 * Regression tests for getvelvet/velvet#109:
 * Real-world Blu-ray MKV remuxes tag DTS-HD MA tracks with Matroska `CodecID = A_DTS` (not
 * `A_DTS/LOSSLESS`). Media3 1.9+ inspects the first audio sample in `MatroskaExtractor` to
 * distinguish DTS-HD (`audio/vnd.dts.hd`) from core DTS (`audio/vnd.dts`), across both stock
 * `MatroskaExtractor` and Velvet's `FastStartMatroskaExtractor` (`FLAG_DISABLE_SEEK_FOR_CUES`).
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [30]) // NVIDIA Shield TV Pro 2019 (mdarcy) runs Android 11 (API 30)
class MkvDtsHdDetectionTest {

    private class ByteArrayDataReader(private val data: ByteArray) : DataReader {
        private var pos = 0
        override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
            if (pos >= data.size) return C.RESULT_END_OF_INPUT
            val toRead = minOf(length, data.size - pos)
            System.arraycopy(data, pos, buffer, offset, toRead)
            pos += toRead
            return toRead
        }
    }

    private class CapturingExtractorOutput : ExtractorOutput {
        val formats = HashMap<Int, Format>()
        var tracksEnded = false
        var seekMap: SeekMap? = null

        override fun track(id: Int, type: Int): TrackOutput = object : TrackOutput {
            override fun format(format: Format) {
                formats[id] = format
            }

            override fun sampleData(input: DataReader, length: Int, allowEndOfInput: Boolean, sampleDataPart: Int): Int {
                val buf = ByteArray(length)
                return input.read(buf, 0, length)
            }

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
            tracksEnded = true
        }

        override fun seekMap(seekMap: SeekMap) {
            this.seekMap = seekMap
        }
    }

    private fun ebmlVintSize(len: Int): ByteArray = when {
        len < 0x7F -> byteArrayOf((0x80 or len).toByte())
        len < 0x3FFF -> byteArrayOf((0x40 or (len shr 8)).toByte(), (len and 0xFF).toByte())
        else -> byteArrayOf(
            (0x20 or (len shr 16)).toByte(),
            ((len shr 8) and 0xFF).toByte(),
            (len and 0xFF).toByte(),
        )
    }

    private fun elem(id: ByteArray, body: ByteArray): ByteArray {
        val out = ByteArrayOutputStream()
        out.write(id)
        out.write(ebmlVintSize(body.size))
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

    /** Builds a valid Matroska container with a single `A_DTS` 5.1 48 kHz English audio track. */
    private fun buildMkvWithADtsTrack(samplePayload: ByteArray): ByteArray {
        val docType = elem(byteArrayOf(0x42, 0x82.toByte()), "matroska".toByteArray(StandardCharsets.US_ASCII))
        val ebml = elem(byteArrayOf(0x1A, 0x45, 0xDF.toByte(), 0xA3.toByte()), docType)

        val scale = elem(byteArrayOf(0x2A, 0xD7.toByte(), 0xB1.toByte()), uintBytes(1_000_000L))
        val duration = elem(byteArrayOf(0x44, 0x89.toByte()), ByteBuffer.allocate(8).putDouble(10_000.0).array())
        val info = elem(byteArrayOf(0x15, 0x49, 0xA9.toByte(), 0x66), scale + duration)

        val audioSettings = elem(
            byteArrayOf(0xE1.toByte()),
            elem(byteArrayOf(0xB5.toByte()), ByteBuffer.allocate(8).putDouble(48_000.0).array()) +
                elem(byteArrayOf(0x9F.toByte()), uintBytes(6L)) +
                elem(byteArrayOf(0x62, 0x64), uintBytes(24L)),
        )
        val trackEntry = elem(
            byteArrayOf(0xAE.toByte()),
            elem(byteArrayOf(0xD7.toByte()), uintBytes(1L)) + // TrackNumber = 1
                elem(byteArrayOf(0x73, 0xC5.toByte()), uintBytes(1L)) + // TrackUID = 1
                elem(byteArrayOf(0x83.toByte()), uintBytes(2L)) + // TrackType = Audio (2)
                elem(byteArrayOf(0x86.toByte()), "A_DTS".toByteArray(StandardCharsets.US_ASCII)) + // CodecID
                elem(byteArrayOf(0x22, 0xB5.toByte(), 0x9C.toByte()), "eng".toByteArray(StandardCharsets.US_ASCII)) +
                audioSettings,
        )
        val tracks = elem(byteArrayOf(0x16, 0x54, 0xAE.toByte(), 0x6B), trackEntry)

        // SimpleBlock: track=1 (vint 0x81), timecode=0 (0x0000), flags=keyframe (0x80) + payload
        val simpleBlockBody = ByteArray(4 + samplePayload.size)
        simpleBlockBody[0] = 0x81.toByte()
        simpleBlockBody[1] = 0x00
        simpleBlockBody[2] = 0x00
        simpleBlockBody[3] = 0x80.toByte()
        System.arraycopy(samplePayload, 0, simpleBlockBody, 4, samplePayload.size)
        val cluster = elem(
            byteArrayOf(0x1F, 0x43, 0xB6.toByte(), 0x75),
            elem(byteArrayOf(0xE7.toByte()), uintBytes(0L)) +
                elem(byteArrayOf(0xA3.toByte()), simpleBlockBody),
        )

        val segment = elem(byteArrayOf(0x18, 0x53, 0x80.toByte(), 0x67), info + tracks + cluster)
        return ebml + segment
    }

    private fun extractSingleAudioTrack(mkvBytes: ByteArray, extractor: Extractor): Format {
        val output = CapturingExtractorOutput()
        extractor.init(output)
        val input = DefaultExtractorInput(ByteArrayDataReader(mkvBytes), 0L, mkvBytes.size.toLong())
        val posHolder = PositionHolder()
        var steps = 0
        while (!output.tracksEnded && steps++ < 64) {
            val res = extractor.read(input, posHolder)
            if (res == Extractor.RESULT_END_OF_INPUT) break
        }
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
            MatroskaExtractor(SubtitleParser.Factory.UNSUPPORTED),
        )
        assertEquals(MimeTypes.AUDIO_DTS_HD, stockFormat.sampleMimeType)
        assertEquals(6, stockFormat.channelCount)
        assertEquals(48_000, stockFormat.sampleRate)

        val fastStartFormat = extractSingleAudioTrack(
            mkv,
            FastStartMatroskaExtractor(SubtitleParser.Factory.UNSUPPORTED) { durUs, firstClusterOff ->
                DeferredCuesSeekMap(durUs, firstClusterOff)
            },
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
            MatroskaExtractor(SubtitleParser.Factory.UNSUPPORTED),
        )
        assertEquals(MimeTypes.AUDIO_DTS, stockFormat.sampleMimeType)

        val fastStartFormat = extractSingleAudioTrack(
            mkv,
            FastStartMatroskaExtractor(SubtitleParser.Factory.UNSUPPORTED) { durUs, firstClusterOff ->
                DeferredCuesSeekMap(durUs, firstClusterOff)
            },
        )
        assertEquals(MimeTypes.AUDIO_DTS, fastStartFormat.sampleMimeType)
    }

    @Test
    fun detectedDtsHdFormatSelectsDtsHdPassthroughOnEarcFallsBackToCoreOnOpticalAndLabelsDtsHd() {
        val mkv = buildMkvWithADtsTrack(buildDtsSample(includeDtsHdExtension = true))
        val format = extractSingleAudioTrack(
            mkv,
            FastStartMatroskaExtractor(SubtitleParser.Factory.UNSUPPORTED) { durUs, firstClusterOff ->
                DeferredCuesSeekMap(durUs, firstClusterOff)
            },
        )

        // Shield TV Pro 2019 (HDMI eARC -> soundbar advertising DTS + DTS-HD) opens ENCODING_DTS_HD.
        @Suppress("DEPRECATION")
        val earcCaps = AudioCapabilities(intArrayOf(C.ENCODING_AC3, C.ENCODING_DTS, C.ENCODING_DTS_HD), 8)
        val earcSelection = earcCaps.getEncodingAndChannelConfigForPassthrough(format, VelvetPlaybackController.movieAudio)
        assertNotNull("DTS-HD passthrough must be selected on eARC sinks advertising ENCODING_DTS_HD", earcSelection)
        assertEquals(C.ENCODING_DTS_HD, earcSelection!!.first)

        // Optical S/PDIF sink advertising core DTS only still plays cleanly via core DTS fallback.
        @Suppress("DEPRECATION")
        val opticalCaps = AudioCapabilities(intArrayOf(C.ENCODING_AC3, C.ENCODING_DTS), 6)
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
    fun exoPlayerExposesDtsHdTrackFromFastStartMkvWithADtsCodecId() {
        val context = RuntimeEnvironment.getApplication()
        val mkv = buildMkvWithADtsTrack(buildDtsSample(includeDtsHdExtension = true))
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
        val extractorsFactory = ExtractorsFactory {
            arrayOf<Extractor>(
                FastStartMatroskaExtractor(SubtitleParser.Factory.UNSUPPORTED) { durUs, firstClusterOff ->
                    DeferredCuesSeekMap(durUs, firstClusterOff)
                },
            )
        }
        val mediaSource = ProgressiveMediaSource.Factory(
            DataSource.Factory { ByteArrayDataSource(mkv) },
            extractorsFactory,
        ).createMediaSource(
            MediaItem.Builder()
                .setUri("velvet://test/dts-hd-ma.mkv")
                .setMimeType(MimeTypes.VIDEO_MATROSKA)
                .build(),
        )

        val player = ExoPlayer.Builder(context, renderersFactory)
            .setClock(clock)
            .build()
        try {
            player.setMediaSource(mediaSource)
            player.prepare()
            TestPlayerRunHelper.runUntilPlaybackState(player, androidx.media3.common.Player.STATE_READY)

            val audioFormats = player.currentTracks.groups
                .filter { it.type == C.TRACK_TYPE_AUDIO }
                .flatMap { group -> (0 until group.length).map { group.getTrackFormat(it) } }
            assertEquals(1, audioFormats.size)
            assertEquals(MimeTypes.AUDIO_DTS_HD, audioFormats[0].sampleMimeType)
            assertEquals(6, audioFormats[0].channelCount)
            assertEquals(48_000, audioFormats[0].sampleRate)
        } finally {
            player.release()
        }
    }
}
