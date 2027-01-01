@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.util.SparseArray
import androidx.media3.common.C
import androidx.media3.common.DataReader
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.util.LongArray as LongList
import androidx.media3.common.util.ParsableByteArray
import androidx.media3.common.util.Util
import androidx.media3.extractor.ExtractorInput
import androidx.media3.extractor.ExtractorOutput
import androidx.media3.extractor.ForwardingExtractor
import androidx.media3.extractor.ForwardingExtractorInput
import androidx.media3.extractor.ForwardingTrackOutput
import androidx.media3.extractor.IndexSeekMap
import androidx.media3.extractor.MpegAudioUtil
import androidx.media3.extractor.PositionHolder
import androidx.media3.extractor.SeekMap
import androidx.media3.extractor.TrackOutput
import androidx.media3.extractor.avi.AviExtractor
import java.io.EOFException
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * Media3 1.9.5 sends each AVI chunk as one decoder sample and assumes equal chunk durations.
 * Keep its sniffing, demux and seek map unless a missing audio index invalidates the map.
 * Observe only the header/index reads it already makes:
 * Format omits dwSampleSize and ChunkReader discards the idx1 lengths needed after a seek.
 */
internal class VelvetAviExtractor(delegate: AviExtractor) : ForwardingExtractor(delegate) {
    private val clocks = SparseArray<AviClock>()
    private val audio = mutableListOf<AviAudioOutput>()
    private var headersDone = false
    private var moviStart = 0L
    private var indexBody = false
    private var videoId = -1
    private var videoOnlyIndex: IndexSeekMap? = null

    override fun init(output: ExtractorOutput) {
        clocks.clear()
        audio.clear()
        headersDone = false
        moviStart = 0L
        indexBody = false
        videoId = -1
        videoOnlyIndex = null
        super.init(object : ExtractorOutput by output {
            override fun track(id: Int, type: Int): TrackOutput {
                val track = output.track(id, type)
                if (type == C.TRACK_TYPE_VIDEO && videoId == -1) videoId = id
                if (type != C.TRACK_TYPE_AUDIO) return track
                return AviAudioOutput(track, clocks[id]).also(audio::add)
            }

            override fun seekMap(seekMap: SeekMap) {
                headersDone = true
                videoOnlyIndex?.setDurationUs(seekMap.durationUs)
                output.seekMap(videoOnlyIndex ?: seekMap)
            }
        })
    }

    override fun read(input: ExtractorInput, seekPosition: PositionHolder): Int {
        val result = super.read(if (headersDone) input else HeaderInput(input), seekPosition)
        if (result == RESULT_END_OF_INPUT) audio.forEach { it.finish() }
        return result
    }

    override fun seek(position: Long, timeUs: Long) {
        indexBody = false
        // Media3 supplies the requested time even when the byte position is an earlier keyframe.
        val keyframeUs = if (position > 0L) videoOnlyIndex?.getTimeUs(position) ?: C.TIME_UNSET else C.TIME_UNSET
        audio.forEach { it.seek(position, timeUs, keyframeUs) }
        super.seek(position, timeUs)
    }

    private inner class HeaderInput(input: ExtractorInput) : ForwardingExtractorInput(input) {
        override fun peekFully(target: ByteArray, offset: Int, length: Int) {
            super.peekFully(target, offset, length)
            if (length == 12) {
                val header = ByteBuffer.wrap(target, offset, length).order(ByteOrder.LITTLE_ENDIAN)
                if (header.int == LIST && header.getInt(offset + 8) == MOVI) moviStart = position
            }
        }

        override fun readFully(target: ByteArray, offset: Int, length: Int) {
            val start = position
            super.readFully(target, offset, length)
            val data = ByteBuffer.wrap(target, offset, length).order(ByteOrder.LITTLE_ENDIAN)
            when {
                // RIFF + AVI form type, then LIST + hdrl type, each 12 bytes.
                start == 24L -> readStreams(data)
                indexBody -> {
                    readIndex(data)
                    indexBody = false
                }
                length == 8 && data.int == IDX1 -> indexBody = true
            }
        }
    }

    private fun readStreams(data: ByteBuffer) {
        var id = 0
        data.chunks(data.limit()) { type, end ->
            if (type == LIST && end - data.position() >= 4 && data.int == STRL) {
                data.chunks(end) { child, limit ->
                    val start = data.position()
                    if (child == STRH && limit - start >= 48) {
                        val stream = data.int
                        val scale = data.getInt(start + 20)
                        val rate = data.getInt(start + 24)
                        val sampleSize = if (stream == VIDS) 0 else data.getInt(start + 44)
                        if ((stream == AUDS || stream == VIDS) && scale > 0 && rate > 0 && sampleSize >= 0) {
                            clocks.put(id, AviClock(scale, rate, sampleSize))
                        }
                    }
                }
                id++ // Includes unsupported streams, just like AviExtractor.processStreamList.
            }
        }
    }

    private fun readIndex(data: ByteBuffer) {
        if (data.remaining() < 16) return
        // Match AviExtractor.peekSeekOffset: absolute file positions or relative to the movi fourCC.
        val base = if (data.getInt(data.position() + 8) > moviStart) 0L else moviStart + 8
        val start = data.position()
        var hasAudio = false
        while (data.remaining() >= 16) {
            val chunk = data.int
            data.int // flags: count even chunks without AVIIF_KEYFRAME
            val position = base + data.int
            val size = data.int
            if (chunk ushr 16 != 0x6277 || size < 0) continue // ##wb
            hasAudio = true
            val tens = (chunk and 255) - '0'.code
            val ones = ((chunk ushr 8) and 255) - '0'.code
            if (tens in 0..9 && ones in 0..9) clocks[tens * 10 + ones]?.append(position, size)
        }
        if (hasAudio || audio.isEmpty()) return
        // With no ##wb entries Media3 picks the audio reader's -1 offset over every video
        // keyframe. Recover just the video seek points from the same idx1 in that case.
        val video = clocks[videoId] ?: return
        val id = videoId.toString().padStart(2, '0')
        val dc = fourCc(id + "dc")
        val db = fourCc(id + "db")
        val positions = LongList()
        val timesUs = LongList()
        var frame = 0L
        data.position(start)
        while (data.remaining() >= 16) {
            val chunk = data.int
            val flags = data.int
            val position = base + data.int
            data.int // size
            if (chunk != dc && chunk != db) continue
            if (flags and 0x10 != 0 && position >= moviStart + 12) {
                positions.add(position)
                timesUs.add(video.timeUs(frame))
            }
            frame++
        }
        if (positions.size() > 0) {
            videoOnlyIndex = IndexSeekMap(positions.toArray(), timesUs.toArray(), C.TIME_UNSET)
        }
    }

    private inline fun ByteBuffer.chunks(end: Int, visit: (Int, Int) -> Unit) {
        while (end - position() >= 8) {
            val type = int
            val size = int
            if (size < 0 || size > end - position()) break
            val next = position() + size
            visit(type, next)
            if (next == end) break
            position(next + (size and 1))
        }
    }

    private companion object {
        fun fourCc(value: String) = Integer.reverseBytes(Util.getIntegerCodeForString(value))
        val LIST = fourCc("LIST")
        val MOVI = fourCc("movi")
        val STRL = fourCc("strl")
        val STRH = fourCc("strh")
        val AUDS = fourCc("auds")
        val VIDS = fourCc("vids")
        val IDX1 = fourCc("idx1")
    }
}

/** dwSampleSize > 0 counts fixed-size samples. A VBR stream instead counts chunks. */
private class AviClock(scale: Int, rate: Int, sampleSize: Int) {
    val cbr = sampleSize > 0
    private var baseUs = 0L
    val anchored get() = baseUs != C.TIME_UNSET
    private val numerator = scale * C.MICROS_PER_SECOND
    private val denominator = rate.toLong() * maxOf(1, sampleSize)
    private val positions = LongList()
    private val bytesThrough = LongList()
    private var indexedBytes = 0L
    private var start = 0L

    fun append(position: Long, size: Int) {
        positions.add(position)
        if (cbr) {
            indexedBytes += size
            bytesThrough.add(indexedBytes)
        }
    }

    fun seek(position: Long, keyframeUs: Long) {
        baseUs = if (position == 0L || positions.size() > 0) 0L else keyframeUs
        // A video keyframe can land BETWEEN two audio chunks. Count only chunks strictly before it.
        val previous = Util.binarySearchFloor(positions, position, false, false)
        start = when {
            previous < 0 -> 0L
            cbr -> bytesThrough[previous]
            else -> previous + 1L
        }
    }

    fun durationUs(units: Long): Long = Util.scaleLargeTimestamp(units, numerator, denominator)

    fun timeUs(units: Long): Long = baseUs + durationUs(start + units)
}

private class AviAudioOutput(
    private val output: TrackOutput,
    private val clock: AviClock?,
) : ForwardingTrackOutput(output) {
    private var frames: MpegFrames? = null
    private var bytes = 0L

    override fun format(format: Format) {
        frames = if (format.sampleMimeType == MimeTypes.AUDIO_MPEG) MpegFrames(output, clock) else null
        val maxFrame = MpegAudioUtil.MAX_FRAME_SIZE_BYTES
        if (frames != null && format.maxInputSize != Format.NO_VALUE && format.maxInputSize < maxFrame) {
            super.format(format.buildUpon().setMaxInputSize(maxFrame).build())
        } else super.format(format)
    }

    fun seek(position: Long, timeUs: Long, keyframeUs: Long) {
        clock?.seek(position, keyframeUs)
        frames?.reset(if (keyframeUs != C.TIME_UNSET) keyframeUs else timeUs)
        bytes = 0
    }

    fun finish() = frames?.drain(end = true)

    // ChunkReader uses this three-argument overload and emits one metadata call per nonempty chunk.
    override fun sampleData(input: DataReader, length: Int, allowEndOfInput: Boolean): Int =
        frames?.read(input, length, allowEndOfInput) ?: super.sampleData(input, length, allowEndOfInput)

    override fun sampleMetadata(timeUs: Long, flags: Int, size: Int, offset: Int, cryptoData: TrackOutput.CryptoData?) {
        if (frames != null) return
        val timestamp = if (clock?.cbr == true && clock.anchored) clock.timeUs(bytes) else timeUs
        super.sampleMetadata(timestamp, flags, size, offset, cryptoData)
        bytes += size
    }
}

// MPEG version, layer and sample rate. Bitrate and padding may vary between frames.
private const val MPEG_HEADER_MASK = 0xFFFE0C00.toInt()

/** A split header or payload survives any number of chunks. */
private class MpegFrames(
    private val output: TrackOutput,
    private val clock: AviClock?,
) {
    private val buffer = ParsableByteArray(MpegAudioUtil.MAX_FRAME_SIZE_BYTES + 4)
    private val pending = ParsableByteArray()
    private var pendingUs = C.TIME_UNSET
    // Keep VBR chunk membership through split reads, lookahead and resync. Only chunks
    // entirely between frames (including empty ones) contribute extra time.
    private val chunkIds = if (clock?.cbr == false) IntArray(buffer.capacity()) else null
    private var chunk = 0
    private var lastFrameChunk = -1
    private val header = MpegAudioUtil.Header()
    private var count = 0
    private var synced = false
    private var confirmedHeader = 0
    private var skipped = 0L
    private var seekUs = 0L
    private var samples = 0L

    fun reset(timeUs: Long) {
        count = 0
        pendingUs = C.TIME_UNSET
        chunk = 0
        lastFrameChunk = -1
        synced = false
        skipped = 0
        seekUs = timeUs
        samples = 0
    }

    fun read(input: DataReader, length: Int, allowEndOfInput: Boolean): Int {
        if (length == 0) {
            chunk++
            return 0
        }
        val n = input.read(buffer.data, count, minOf(length, buffer.capacity() - count))
        if (n == C.RESULT_END_OF_INPUT) {
            if (allowEndOfInput) return n
            throw EOFException()
        }
        chunkIds?.fill(chunk, count, count + n)
        if (n == length) chunk++
        count += n
        drain(end = false)
        return n
    }

    fun drain(end: Boolean) {
        var pos = 0
        var frameEnd = 0
        while (count - pos >= 4) {
            buffer.position = pos
            val bits = buffer.readInt()
            val masked = bits and MPEG_HEADER_MASK
            if ((confirmedHeader != 0 && masked != confirmedHeader) || !header.setForHeaderData(bits)) {
                synced = false
                pos++
                continue
            }
            val size = header.frameSize
            val remaining = count - pos
            if (remaining < size) {
                if (!end) break
                pos++
                continue
            }
            val lost = if (chunkIds == null) pos - frameEnd else maxOf(0, chunkIds[pos] - lastFrameChunk - 1)
            // After landing inside a frame, reject accidental sync words in the remaining payload.
            if (!synced && !end) {
                if (remaining < size + 4) break
                buffer.position = pos + size
                val next = buffer.readInt()
                if (next and MPEG_HEADER_MASK != masked || MpegAudioUtil.getFrameSize(next) < 0) {
                    // EOF comes on a later read. Retain just the last complete candidate
                    // across trailing padding, unless we find a stronger sync first.
                    pending.reset(size)
                    buffer.data.copyInto(pending.data, 0, pos, pos + size)
                    pendingUs = frameTimeUs(skipped + lost)
                    pos++
                    continue
                }
                // Keep the stream's own confirmed format across resyncs and seeks.
                confirmedHeader = masked
            }
            synced = true
            pendingUs = C.TIME_UNSET
            skipped += lost
            if (chunkIds != null) lastFrameChunk = chunkIds[pos + size - 1]
            buffer.position = pos
            emit(buffer, size, frameTimeUs(skipped))
            samples += header.samplesPerFrame
            pos += size
            frameEnd = pos
        }
        if (end && pendingUs != C.TIME_UNSET) {
            emit(pending, pending.limit(), pendingUs)
            pendingUs = C.TIME_UNSET
        }
        if (chunkIds == null) skipped += pos - frameEnd
        if (pos > 0 && pos < count) {
            buffer.data.copyInto(buffer.data, 0, pos, count)
            chunkIds?.copyInto(chunkIds, 0, pos, count)
        }
        count = if (end) 0 else count - pos
    }

    // Scale cumulative losses and decoded samples separately to avoid rounding drift.
    private fun frameTimeUs(lostUnits: Long): Long {
        val baseUs = when {
            clock == null -> seekUs
            clock.anchored -> clock.timeUs(lostUnits)
            else -> seekUs + clock.durationUs(lostUnits)
        }
        return baseUs + Util.scaleLargeTimestamp(samples, C.MICROS_PER_SECOND, header.sampleRate.toLong())
    }

    private fun emit(data: ParsableByteArray, size: Int, timeUs: Long) {
        output.sampleData(data, size)
        output.sampleMetadata(timeUs, C.BUFFER_FLAG_KEY_FRAME, size, 0, null)
    }
}
