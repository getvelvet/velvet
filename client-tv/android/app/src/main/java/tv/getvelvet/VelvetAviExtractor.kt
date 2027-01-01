@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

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
import java.math.RoundingMode
import java.nio.ByteBuffer
import java.nio.ByteOrder

/**
 * AVI playback for files Media3 1.9.5 can't handle. Media3 still detects the file, parses its headers and
 * creates the tracks. From there this reads the index and the media itself, because Media3's extractor:
 *
 *  - sends each audio chunk as one decoder sample, and assumes that all chunks last equally long,
 *  - finds no samples in files that group their chunks in `LIST rec `,
 *  - ends at the first `RIFF`. OpenDML files over 1 or 2 GB go on in further ones, of type `AVIX`, with an
 *    index of their own (`indx` in the headers, which points to an `ix##` for each part of the file).
 *
 * All chunk IDs are unique, so the media is read as one flat run of chunks: containers are entered by
 * skipping just their header, and everything that isn't media is skipped whole.
 */
internal class VelvetAviExtractor(
    delegate: AviExtractor,
    private val maxIndexEntries: Int = MAX_INDEX_ENTRIES,
) : ForwardingExtractor(delegate) {
    private enum class Phase { FIND_MOVI, FIND_IDX1, READ_CHUNK_INDEXES, READ_MEDIA }

    private lateinit var output: ExtractorOutput
    private val headers = mutableMapOf<Int, StreamHeader>()
    private val tracks = mutableListOf<AviTrack>()

    /** The track whose chunks can be sought to. */
    private var seekTrack: AviTrack? = null

    /** Tracks by the ID of their chunks. */
    private val trackOf = mutableMapOf<Int, AviTrack>()
    private var hasIdx1 = false
    private var headerDurationUs = 0L
    private var headersDone = false

    private var phase = Phase.FIND_MOVI
    private var moviStart = 0L
    private var moviEnd = 0L

    /** Whether the next read is of the body of an index, as after a read that failed. */
    private var inIndexBody = false
    private val chunkIndexes = ArrayDeque<ChunkIndexRef>()

    /** How many more chunks the indexes of all tracks together may list. */
    private var indexEntriesLeft = 0
    private var seekPoints: IndexSeekMap? = null
    private var seekMapSent = false

    /** Where to go on reading, or [NOWHERE] for right here. If past the end, [peekChunk] finds nothing. */
    private var target = NOWHERE
    private var current: AviTrack? = null
    private val header = ByteBuffer.allocate(12).order(ByteOrder.LITTLE_ENDIAN)
    private var chunkId = 0
    private var chunkSize = 0L
    private var listType = 0

    override fun init(output: ExtractorOutput) {
        this.output = output
        headers.clear()
        tracks.clear()
        seekTrack = null
        trackOf.clear()
        headersDone = false
        seekMapSent = false
        restart()
        super.init(object : ExtractorOutput by output {
            override fun track(id: Int, type: Int): TrackOutput {
                val isVideo = type == C.TRACK_TYPE_VIDEO
                return AviTrack(output.track(id, type), isVideo, headers[id] ?: StreamHeader()).also { track ->
                    tracks += track
                    val number = id.toString().padStart(2, '0')
                    for (kind in if (isVideo) listOf("dc", "db") else listOf("wb")) trackOf[fourCc(number + kind)] = track
                }
            }

            override fun endTracks() {
                headersDone = true
                // Video has to start at a keyframe. Without it, any chunk of audio will do.
                seekTrack = tracks.firstOrNull { it.isVideo } ?: tracks.firstOrNull()
                seekTrack?.hasSeekPoints = true
                output.endTracks()
            }
        })
    }

    override fun seek(position: Long, timeUs: Long) {
        if (!headersDone) return super.seek(position, timeUs)
        // Loading can start over while the index is still being read.
        if (!seekMapSent) return restart()
        target = NOWHERE
        current = null
        // Media3 supplies the requested time even when the byte position is an earlier keyframe.
        val pointUs = if (position > 0L) seekPoints?.getTimeUs(position) ?: timeUs else 0L
        tracks.forEach { it.seek(position, pointUs) }
    }

    private fun restart() {
        phase = Phase.FIND_MOVI
        target = NOWHERE
        current = null
        moviStart = 0L
        inIndexBody = false
        chunkIndexes.clear()
        indexEntriesLeft = maxIndexEntries
        seekPoints = null
        tracks.forEach { it.clearIndex() }
    }

    override fun read(input: ExtractorInput, seekPosition: PositionHolder): Int {
        if (!headersDone) return super.read(HeaderInput(input), seekPosition)
        // Never request data from past the end, which servers answer with an error.
        if (target != NOWHERE && (input.hasUnknownLength || target < input.length)) {
            val distance = target - input.position
            if (phase == Phase.READ_MEDIA && input.hasUnknownLength && distance > 0) {
                // The chunk being skipped may be the last one, so read to its end to find out.
                val skipped = input.skip(minOf(distance, MAX_SKIP).toInt())
                return if (skipped == C.RESULT_END_OF_INPUT) finishMedia() else RESULT_CONTINUE
            }
            if (distance !in 0..MAX_SKIP) {
                seekPosition.position = target
                target = NOWHERE
                return RESULT_SEEK
            }
            input.skipFully(distance.toInt())
            target = NOWHERE
        }
        when (phase) {
            Phase.FIND_MOVI -> findMovi(input)
            Phase.FIND_IDX1 -> findIdx1(input)
            Phase.READ_CHUNK_INDEXES -> readChunkIndex(input)
            Phase.READ_MEDIA -> if (!readMedia(input)) return finishMedia()
        }
        return RESULT_CONTINUE
    }

    private fun finishMedia(): Int {
        target = NOWHERE
        tracks.forEach { it.finish() }
        return RESULT_END_OF_INPUT
    }

    /**
     * Reads the header of the chunk at the current position without moving past it, into [chunkId],
     * [chunkSize] and, for containers, [listType]. Returns false if no whole chunk is left.
     */
    private fun peekChunk(input: ExtractorInput): Boolean {
        if (target != NOWHERE) {
            target = NOWHERE
            return false
        }
        // Chunks are padded to even sizes.
        if (input.position and 1L == 1L && !input.skipFully(1, /* allowEndOfInput = */ true)) return false
        val left = if (input.hasUnknownLength) Long.MAX_VALUE else input.length - input.position
        if (left < 8 || !peekHeader(input, 8)) return false
        // The size of a container only matters if it is skipped, and interrupted recordings get it wrong.
        if (chunkId == RIFF || chunkId == LIST) return left >= 12 && peekHeader(input, 12)
        return chunkSize <= left - 8
    }

    private fun peekHeader(input: ExtractorInput, size: Int): Boolean {
        val found = try {
            input.peekFully(header.array(), 0, size, /* allowEndOfInput = */ true)
        } catch (e: EOFException) {
            // Ends within the header, which only an input of known length tells in advance.
            if (!input.hasUnknownLength) throw e
            false
        }
        input.resetPeekPosition()
        if (!found) return false
        chunkId = header.getInt(0)
        chunkSize = header.getInt(4).unsigned()
        listType = if (size == 12) header.getInt(8) else 0
        // Anything else is not a chunk, and its size would lead nowhere.
        return (0..3).all { header.get(it) in 0x20..0x7E }
    }

    private fun skipChunk(input: ExtractorInput) {
        target = input.position + 8 + chunkSize + (chunkSize and 1L)
    }

    private fun findMovi(input: ExtractorInput) {
        when {
            !peekChunk(input) -> finishIndex()
            chunkId == RIFF -> input.skipFully(12)
            chunkId != LIST || listType != MOVI -> skipChunk(input)
            else -> {
                moviStart = input.position
                moviEnd = moviStart + 8 + chunkSize
                if (hasIdx1) {
                    phase = Phase.FIND_IDX1
                    target = moviEnd
                } else {
                    planChunkIndexes()
                }
            }
        }
    }

    private fun findIdx1(input: ExtractorInput) {
        if (!inIndexBody) {
            if (!peekChunk(input) || chunkId == RIFF) return planChunkIndexes()
            if (chunkId != IDX1 || chunkSize > MAX_INDEX_BYTES) return skipChunk(input)
        }
        readIdx1(readIndexBody(input))
        planChunkIndexes()
    }

    /** Reads the body of the chunk that [peekChunk] found. */
    private fun readIndexBody(input: ExtractorInput): ByteBuffer {
        if (!inIndexBody) input.skipFully(8)
        inIndexBody = true
        val body = ByteArray(chunkSize.toInt())
        input.readFully(body, 0, body.size)
        inIndexBody = false
        return ByteBuffer.wrap(body).order(ByteOrder.LITTLE_ENDIAN)
    }

    private fun readIdx1(data: ByteBuffer) {
        if (data.remaining() < 16) return
        // Offsets are from the start of the file or from the movi fourCC. The spec allows both.
        val base = if (data.getInt(8).unsigned() > moviStart) 0L else moviStart + 8
        while (data.remaining() >= 16) {
            val track = trackOf[data.int]
            val flags = data.int
            val position = base + data.int.unsigned()
            val size = data.int
            if (track == null || size < 0) continue
            if (indexEntriesLeft == 0) return
            indexEntriesLeft--
            track.index(position, size, isKeyframe = flags and AVIIF_KEYFRAME != 0)
        }
    }

    /** Goes on to the OpenDML indexes, in file order, of what idx1 doesn't list: all but the first RIFF. */
    private fun planChunkIndexes() {
        for (track in tracks) {
            if (track.isIndexed) {
                chunkIndexes += track.header.chunkIndexes.filter { it.position >= moviEnd }
            } else {
                track.header.inlineIndex?.let(::addChunkIndex)
                chunkIndexes += track.header.chunkIndexes
            }
        }
        chunkIndexes.sortBy { it.position }
        // Each one can take a request of its own. Rather start with part of the index than after minutes.
        while (chunkIndexes.size > MAX_CHUNK_INDEXES) chunkIndexes.removeLast()
        nextChunkIndex()
    }

    private fun nextChunkIndex() {
        val next = chunkIndexes.firstOrNull() ?: return finishIndex()
        phase = Phase.READ_CHUNK_INDEXES
        target = next.position
    }

    private fun readChunkIndex(input: ExtractorInput) {
        val isChunk = inIndexBody || (peekChunk(input) && chunkId != RIFF && chunkId != LIST)
        val added = isChunk && chunkSize <= MAX_INDEX_BYTES && addChunkIndex(readIndexBody(input))
        val stream = chunkIndexes.removeFirst().stream
        // Later parts can't be counted without this one.
        if (!added) chunkIndexes.removeAll { it.stream == stream }
        nextChunkIndex()
    }

    /**
     * Adds an OpenDML index of chunks to its track, except for those that idx1 already listed, as when an
     * `ix##` of the first RIFF comes after its media. [data] is the body of an `ix##` or `indx` chunk.
     * Returns false if it can't be used, or only in part.
     */
    private fun addChunkIndex(data: ByteBuffer): Boolean {
        if (data.limit() < INDEX_HEADER_SIZE || data.get(3).toInt() != INDEX_OF_CHUNKS) return false
        // Interlaced video adds a third number, the offset of the second field.
        val entrySize = data.getShort(0) * 4
        if (entrySize < 8) return false
        val count = data.getInt(4).unsigned()
        if (count > (data.limit() - INDEX_HEADER_SIZE) / entrySize) return false
        val track = trackOf[data.getInt(8)] ?: return false
        val base = data.getLong(12)
        // Points to the data, past the chunk's own header.
        fun positionOf(entry: Int) = base + data.getInt(INDEX_HEADER_SIZE + entry * entrySize).unsigned() - 8
        // Chunks are found by binary search, so check all of them before adding any.
        var previous = -1L
        for (i in 0 until count.toInt()) {
            val position = positionOf(i)
            if (position <= previous) return false
            previous = position
        }
        for (i in 0 until count.toInt()) {
            val position = positionOf(i)
            if (position <= track.lastIndexed) continue
            if (indexEntriesLeft == 0) return false
            indexEntriesLeft--
            // The top bit marks frames that need others.
            val size = data.getInt(INDEX_HEADER_SIZE + i * entrySize + 4)
            track.index(position, size and Int.MAX_VALUE, isKeyframe = size >= 0)
        }
        return true
    }

    private fun finishIndex() {
        phase = Phase.READ_MEDIA
        target = moviStart
        seekMapSent = true
        val durationUs = maxOf(0L, headerDurationUs, tracks.maxOfOrNull { it.durationUs } ?: 0L)
        seekPoints = seekTrack?.seekPoints(durationUs, tracks.filter { !it.isVideo && it != seekTrack })
        output.seekMap(seekPoints ?: SeekMap.Unseekable(durationUs))
    }

    /** Returns false at the end. */
    private fun readMedia(input: ExtractorInput): Boolean {
        current?.let {
            if (it.readChunk(input)) current = null
            return true
        }
        if (!peekChunk(input)) return false
        val track = trackOf[chunkId]
        when {
            // Further files, as appended by some tools, have headers of their own.
            chunkId == RIFF && listType != AVIX && input.position > 0L -> return false
            chunkId == RIFF || (chunkId == LIST && (listType == MOVI || listType == REC)) -> input.skipFully(12)
            track == null || chunkSize > Int.MAX_VALUE -> skipChunk(input)
            else -> {
                input.skipFully(8)
                track.startChunk(chunkSize.toInt())
                current = track
            }
        }
        return true
    }

    /** Media3 reads the whole header list at once, but keeps much of it to itself. */
    private inner class HeaderInput(input: ExtractorInput) : ForwardingExtractorInput(input) {
        override fun readFully(target: ByteArray, offset: Int, length: Int) {
            val start = position
            super.readFully(target, offset, length)
            // RIFF + AVI form type, then LIST + hdrl type, each 12 bytes.
            if (start == 24L) readHeaders(ByteBuffer.wrap(target, offset, length).order(ByteOrder.LITTLE_ENDIAN))
        }
    }

    private fun readHeaders(data: ByteBuffer) {
        headers.clear()
        hasIdx1 = false
        headerDurationUs = 0L
        var id = 0
        data.chunks(data.limit()) { type, end ->
            val start = data.position()
            if (type == AVIH && end - start >= 20) {
                hasIdx1 = data.getInt(start + 12) and AVIF_HASINDEX != 0
                headerDurationUs = data.getInt(start).toLong() * data.getInt(start + 16)
            } else if (type == LIST && end - start >= 4 && data.int == STRL) {
                // Includes unsupported streams, just like AviExtractor.processStreamList.
                val stream = id++
                data.chunks(end) { child, limit ->
                    val at = data.position()
                    if (child == STRH && limit - at >= 48) {
                        headers[stream] = StreamHeader(
                            scale = data.getInt(at + 20),
                            rate = data.getInt(at + 24),
                            length = data.getInt(at + 32),
                            sampleSize = if (data.getInt(at) == VIDS) 0 else data.getInt(at + 44),
                        )
                    } else if (child == INDX && limit - at >= INDEX_HEADER_SIZE) {
                        headers[stream]?.readIndex(stream, data.part(at, limit))
                    }
                }
            }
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

    private fun ByteBuffer.part(from: Int, to: Int): ByteBuffer {
        val part = duplicate()
        part.limit(to)
        part.position(from)
        return part.slice().order(ByteOrder.LITTLE_ENDIAN)
    }

    /** Where to find the `ix##` chunk that lists part of a stream's chunks. */
    private class ChunkIndexRef(val stream: Int, val position: Long)

    /** What Media3 doesn't say about a stream. The defaults stand for a header it can't use either. */
    private class StreamHeader(val scale: Int = 0, val rate: Int = 0, val length: Int = 0, val sampleSize: Int = 0) {
        val chunkIndexes = mutableListOf<ChunkIndexRef>()

        /** An index of chunks right in the headers, as short files can have instead. */
        var inlineIndex: ByteBuffer? = null

        /** [data] is the body of an OpenDML `indx` chunk. */
        fun readIndex(stream: Int, data: ByteBuffer) {
            if (data.get(3).toInt() == INDEX_OF_CHUNKS) inlineIndex = data
            if (data.get(3).toInt() != INDEX_OF_INDEXES || data.getShort(0).toInt() != 4) return
            val count = minOf(data.getInt(4).unsigned(), (data.limit() - INDEX_HEADER_SIZE) / 16L).toInt()
            repeat(count) {
                val position = data.getLong(INDEX_HEADER_SIZE + it * 16)
                if (position > 0L) chunkIndexes += ChunkIndexRef(stream, position)
            }
        }
    }

    /** Media of one stream, and where its chunks are as far as an index says. */
    private class AviTrack(output: TrackOutput, val isVideo: Boolean, val header: StreamHeader) :
        ForwardingTrackOutput(output) {
        private val clock = AviClock(header.scale, header.rate, header.sampleSize)
        private val media = output

        /** Whether [seekPoints] will be asked for. Only then, audio needs to list its chunks as keyframes. */
        var hasSeekPoints = false
        private var frames: MpegFrames? = null

        /** Positions and numbers of the chunks that can be decoded on their own. */
        private var keyframes = LongList()
        private var keyframeNumbers = LongList()

        private var size = 0
        private var remaining = 0

        /** Chunks, or for CBR audio bytes, since the last seek. */
        private var units = 0L

        val isIndexed get() = clock.chunks > 0
        val lastIndexed get() = clock.lastPosition
        val durationUs get() = maxOf(clock.durationUs(header.length), clock.indexedUs)

        override fun format(format: Format) {
            frames = if (format.sampleMimeType == MimeTypes.AUDIO_MPEG) MpegFrames(media, clock) else null
            val maxFrame = MpegAudioUtil.MAX_FRAME_SIZE_BYTES
            if (frames != null && format.maxInputSize != Format.NO_VALUE && format.maxInputSize < maxFrame) {
                super.format(format.buildUpon().setMaxInputSize(maxFrame).build())
            } else super.format(format)
        }

        fun clearIndex() {
            clock.clear()
            keyframes = LongList()
            keyframeNumbers = LongList()
        }

        fun index(position: Long, size: Int, isKeyframe: Boolean) {
            // All audio can be decoded on its own. An empty chunk repeats the frame before it.
            if (size > 0 && (if (isVideo) isKeyframe else hasSeekPoints)) {
                keyframes.add(position)
                keyframeNumbers.add(clock.chunks.toLong())
            }
            clock.append(position, size)
        }

        /**
         * The keyframes by time. Muxers may write audio well ahead of the video it goes with, so each one is
         * sought to where the first of it or its [audio] is, as far as the index of that says.
         */
        fun seekPoints(durationUs: Long, audio: List<AviTrack>): IndexSeekMap? {
            if (!isIndexed) return null
            // Without any keyframe all there is to do is to start from the top.
            if (keyframes.size() == 0) return IndexSeekMap(longArrayOf(0L), longArrayOf(0L), durationUs)
            val timesUs = LongArray(keyframeNumbers.size()) { clock.chunkTimeUs(keyframeNumbers[it].toInt()) }
            val positions = keyframes.toArray()
            for (track in audio) {
                for (i in positions.indices) positions[i] = minOf(positions[i], track.clock.positionAt(timesUs[i]))
            }
            return IndexSeekMap(positions, timesUs, durationUs)
        }

        fun seek(position: Long, pointUs: Long) {
            clock.seek(position, pointUs)
            frames?.reset()
            units = 0
        }

        fun finish() = frames?.drain(end = true)

        fun startChunk(size: Int) {
            this.size = size
            remaining = size
        }

        /** Returns whether the chunk is done. */
        fun readChunk(input: ExtractorInput): Boolean {
            val frames = frames
            if (frames != null) {
                remaining -= frames.read(input, remaining, allowEndOfInput = false)
                return remaining == 0
            }
            if (remaining > 0) remaining -= media.sampleData(input, remaining, /* allowEndOfInput = */ false)
            if (remaining > 0) return false
            if (size > 0) {
                val flags = if (!isVideo || isKeyframe(clock.start + units)) C.BUFFER_FLAG_KEY_FRAME else 0
                media.sampleMetadata(clock.timeUs(units), flags, size, /* offset = */ 0, null)
            }
            units += if (clock.cbr) size else 1
            return true
        }

        private fun isKeyframe(number: Long): Boolean {
            if (keyframeNumbers.size() == 0) return number == 0L
            val at = Util.binarySearchFloor(keyframeNumbers, number, /* inclusive = */ true, /* stayInBounds = */ true)
            return keyframeNumbers[at] == number
        }
    }

    private companion object {
        fun fourCc(value: String) = Integer.reverseBytes(Util.getIntegerCodeForString(value))
        fun Int.unsigned() = toLong() and 0xFFFFFFFFL
        val ExtractorInput.hasUnknownLength get() = length == C.LENGTH_UNSET.toLong()

        val RIFF = fourCc("RIFF")
        val AVIX = fourCc("AVIX")
        val LIST = fourCc("LIST")
        val MOVI = fourCc("movi")
        val REC = fourCc("rec ")
        val AVIH = fourCc("avih")
        val STRL = fourCc("strl")
        val STRH = fourCc("strh")
        val INDX = fourCc("indx")
        val VIDS = fourCc("vids")
        val IDX1 = fourCc("idx1")

        const val AVIF_HASINDEX = 0x10
        const val AVIIF_KEYFRAME = 0x10
        const val INDEX_OF_INDEXES = 0
        const val INDEX_OF_CHUNKS = 1
        const val INDEX_HEADER_SIZE = 24

        const val NOWHERE = -1L

        /** As in Media3: up to here, reading on is cheaper than another request. */
        const val MAX_SKIP = 256L * 1024

        /** Two million entries of idx1, some of them for `LIST rec ` or streams that aren't played. */
        const val MAX_INDEX_BYTES = 32L * 1024 * 1024

        /** Muxers start an `ix##` per stream every gigabyte or so. */
        const val MAX_CHUNK_INDEXES = 64

        /**
         * Six hours of film with audio. What comes later plays, but can't be sought to. Takes 8 to 24 MB,
         * as TV boxes may have little more than 100 MB for the whole app.
         */
        const val MAX_INDEX_ENTRIES = 1 shl 20
    }
}

/** dwSampleSize > 0 counts fixed-size samples. A VBR stream, like video, instead counts chunks. */
private class AviClock(scale: Int, rate: Int, sampleSize: Int) {
    val cbr = sampleSize > 0
    private val valid = scale > 0 && rate > 0 && sampleSize >= 0
    private val numerator = scale * C.MICROS_PER_SECOND
    private val denominator = rate.toLong() * maxOf(1, sampleSize)
    private val samplesToUnits = maxOf(1, sampleSize)
    private var positions = LongList()
    private var bytesThrough = LongList()
    private var indexedBytes = 0L
    private var baseUs = 0L

    /** Units before the position of the last seek. */
    var start = 0L
        private set

    val chunks get() = positions.size()
    val lastPosition get() = if (chunks == 0) -1L else positions[chunks - 1]
    val indexedUs get() = unitsUs(if (cbr) indexedBytes else chunks.toLong())

    fun clear() {
        positions = LongList()
        bytesThrough = LongList()
        indexedBytes = 0L
        baseUs = 0L
        start = 0L
    }

    fun append(position: Long, size: Int) {
        positions.add(position)
        if (cbr) {
            indexedBytes += size
            bytesThrough.add(indexedBytes)
        }
    }

    fun seek(position: Long, pointUs: Long) {
        // A video keyframe can land BETWEEN two audio chunks. Count only chunks strictly before it.
        val previous = Util.binarySearchFloor(positions, position, false, false)
        // Past the end of this stream's index, or without one, the time of the seek point has to do.
        val isCounted = position == 0L || (valid && previous < chunks - 1)
        baseUs = if (isCounted) 0L else pointUs
        start = if (isCounted) unitsBefore(previous + 1) else 0L
    }

    private fun unitsBefore(chunk: Int): Long = when {
        chunk == 0 -> 0L
        cbr -> bytesThrough[chunk - 1]
        else -> chunk.toLong()
    }

    /** Where the chunk that plays at [timeUs] is, or [Long.MAX_VALUE] if the index doesn't say. */
    fun positionAt(timeUs: Long): Long {
        if (!valid) return Long.MAX_VALUE
        // The last unit to start by then. Like all times here, its own is rounded down.
        val unit = Util.scaleLargeValue(timeUs + 1, denominator, numerator, RoundingMode.CEILING) - 1
        val chunk = if (cbr) Util.binarySearchFloor(bytesThrough, unit, true, false) + 1L else unit
        return if (chunk < chunks) positions[chunk.toInt()] else Long.MAX_VALUE
    }

    fun chunkTimeUs(chunk: Int): Long = unitsUs(unitsBefore(chunk))

    /** The duration of [length] as given in a stream header, which counts samples rather than bytes. */
    fun durationUs(length: Int): Long = unitsUs(length.toLong() * samplesToUnits)

    private fun unitsUs(units: Long): Long =
        if (valid) Util.scaleLargeTimestamp(units, numerator, denominator) else 0L

    fun timeUs(units: Long): Long = baseUs + unitsUs(start + units)
}

// MPEG version, layer and sample rate. Bitrate and padding may vary between frames.
private const val MPEG_HEADER_MASK = 0xFFFE0C00.toInt()

/** A split header or payload survives any number of chunks. */
private class MpegFrames(
    private val output: TrackOutput,
    private val clock: AviClock,
) {
    private val buffer = ParsableByteArray(MpegAudioUtil.MAX_FRAME_SIZE_BYTES + 4)
    private val pending = ParsableByteArray()
    private var pendingUs = C.TIME_UNSET
    // Keep VBR chunk membership through split reads, lookahead and resync. Only chunks
    // entirely between frames (including empty ones) contribute extra time.
    private val chunkIds = if (!clock.cbr) IntArray(buffer.capacity()) else null
    private var chunk = 0
    private var lastFrameChunk = -1
    private val header = MpegAudioUtil.Header()
    private var count = 0
    private var synced = false
    private var confirmedHeader = 0
    private var skipped = 0L
    private var samples = 0L

    fun reset() {
        count = 0
        pendingUs = C.TIME_UNSET
        chunk = 0
        lastFrameChunk = -1
        synced = false
        skipped = 0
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
    private fun frameTimeUs(lostUnits: Long): Long =
        clock.timeUs(lostUnits) + Util.scaleLargeTimestamp(samples, C.MICROS_PER_SECOND, header.sampleRate.toLong())

    private fun emit(data: ParsableByteArray, size: Int, timeUs: Long) {
        output.sampleData(data, size)
        output.sampleMetadata(timeUs, C.BUFFER_FLAG_KEY_FRAME, size, 0, null)
    }
}
