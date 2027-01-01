@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.net.Uri
import android.util.Log
import android.util.SparseArray
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.Timeline
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.LoadControl
import androidx.media3.exoplayer.analytics.PlayerId
import androidx.media3.exoplayer.source.MediaSource
import androidx.media3.exoplayer.source.TrackGroupArray
import androidx.media3.exoplayer.trackselection.ExoTrackSelection
import androidx.media3.exoplayer.upstream.Allocator
import androidx.media3.extractor.DefaultExtractorsFactory
import androidx.media3.extractor.Extractor
import androidx.media3.extractor.ExtractorInput
import androidx.media3.extractor.ExtractorOutput
import androidx.media3.extractor.PositionHolder
import androidx.media3.extractor.SeekMap
import androidx.media3.extractor.SeekPoint
import androidx.media3.extractor.TrackOutput
import androidx.media3.extractor.avi.AviExtractor
import androidx.media3.extractor.mkv.MatroskaExtractor
import androidx.media3.extractor.text.SubtitleParser
import java.io.ByteArrayInputStream
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.DataOutputStream
import java.io.IOException
import java.nio.ByteBuffer
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

/**
 * Compact video-only Matroska keyframe index (`timesUs[]`, `offsets[]`) stored inside VKC2
 * ignition capsules and swapped directly into [DeferredCuesSeekMap] with zero EBML Cues parsing
 * on cold ART.
 */
internal class MkvSeekIndex(
    val timesUs: LongArray,
    val offsets: LongArray,
    val firstClusterOffset: Long,
    val durationUs: Long,
) {
    init {
        require(timesUs.size == offsets.size) { "timesUs and offsets length mismatch" }
    }

    val size: Int get() = timesUs.size

    /**
     * Returns `(keyframePtsUs, clusterFileOffset)` for the last video keyframe at or before
     * [targetUs], or null when the index is empty.
     */
    fun findSyncPoint(targetUs: Long): Pair<Long, Long>? {
        if (timesUs.isEmpty()) return null
        if (targetUs <= timesUs[0]) return timesUs[0] to offsets[0]
        var lo = 0
        var hi = timesUs.size - 1
        while (lo < hi) {
            val mid = (lo + hi + 1) ushr 1
            if (timesUs[mid] <= targetUs) lo = mid else hi = mid - 1
        }
        return timesUs[lo] to offsets[lo]
    }

    fun toSeekMap(fallbackDurationUs: Long = durationUs): SeekMap {
        val effectiveDuration = if (durationUs > 0L && durationUs != C.TIME_UNSET) durationUs else fallbackDurationUs
        return BinarySeekMap(timesUs, offsets, effectiveDuration)
    }

    fun encode(): ByteArray {
        val out = ByteArrayOutputStream(20 + timesUs.size * 16)
        DataOutputStream(out).use { d ->
            d.writeInt(timesUs.size)
            d.writeLong(firstClusterOffset)
            d.writeLong(durationUs)
            for (i in timesUs.indices) {
                d.writeLong(timesUs[i])
                d.writeLong(offsets[i])
            }
        }
        return out.toByteArray()
    }

    companion object {
        private const val MAX_ENTRIES = 65_536

        fun decode(raw: ByteArray): MkvSeekIndex? = runCatching {
            if (raw.size < 20) return null
            DataInputStream(ByteArrayInputStream(raw)).use { d ->
                val n = d.readInt()
                if (n < 0 || n > MAX_ENTRIES) return null
                if (raw.size < 20 + n * 16) return null
                val firstCluster = d.readLong()
                val duration = d.readLong()
                if (firstCluster < 0L) return null
                val times = LongArray(n)
                val offs = LongArray(n)
                for (i in 0 until n) {
                    times[i] = d.readLong()
                    offs[i] = d.readLong()
                }
                MkvSeekIndex(times, offs, firstCluster, duration)
            }
        }.getOrNull()
    }
}

/** Exact binary-search [SeekMap] over video keyframe `(timeUs, clusterFileOffset)` pairs. */
internal class BinarySeekMap(
    private val timesUs: LongArray,
    private val offsets: LongArray,
    private val durationUs: Long,
) : SeekMap {
    override fun isSeekable(): Boolean = timesUs.isNotEmpty()
    override fun getDurationUs(): Long = durationUs

    override fun getSeekPoints(timeUs: Long): SeekMap.SeekPoints {
        if (timesUs.isEmpty()) return SeekMap.SeekPoints(SeekPoint.START)
        var lo = 0
        var hi = timesUs.size - 1
        if (timeUs <= timesUs[0]) {
            val first = SeekPoint(timesUs[0], offsets[0])
            return SeekMap.SeekPoints(first)
        }
        while (lo < hi) {
            val mid = (lo + hi + 1) ushr 1
            if (timesUs[mid] <= timeUs) lo = mid else hi = mid - 1
        }
        val primary = SeekPoint(timesUs[lo], offsets[lo])
        if (primary.timeUs == timeUs || lo == timesUs.size - 1) {
            return SeekMap.SeekPoints(primary)
        }
        return SeekMap.SeekPoints(primary, SeekPoint(timesUs[lo + 1], offsets[lo + 1]))
    }
}

/**
 * Hot-swappable [SeekMap] paired with `MatroskaExtractor(FLAG_DISABLE_SEEK_FOR_CUES)`.
 *
 * On `0:00` cold opens, `MatroskaExtractor` skips the EOF `Cues` detour completely and rolls
 * straight from `Tracks` into `Cluster 1` on a single uninterrupted HTTP GET. This map reports
 * `isSeekable() = true` immediately so Media3's `Timeline` stays seekable, serves `timeUs <= 0`
 * at `firstClusterOffset`, and atomically swaps in the real video-keyframe [MkvSeekIndex] once
 * the background post-first-frame `Cues` fetch completes (or immediately on capsule hit!).
 */
internal class DeferredCuesSeekMap(
    private val initialDurationUs: Long,
    private val firstClusterOffset: Long,
    initialIndex: MkvSeekIndex? = null,
    private val resumePoint: SeekPoint? = null,
    private val resumeTargetUs: Long = 0L,
    private val onSeekWithoutIndex: (() -> Unit)? = null,
) : SeekMap {
    @Volatile
    private var resolved: SeekMap? = initialIndex?.toSeekMap(initialDurationUs)

    private val latch = CountDownLatch(if (initialIndex != null) 0 else 1)

    @Synchronized
    fun install(index: MkvSeekIndex) {
        if (latch.count == 0L) return // A late fetch cannot restore an invalidated index.
        if (index.size > 0) resolved = index.toSeekMap(initialDurationUs)
        latch.countDown()
    }

    /** Media3 can retain the published map across a load retry. */
    @Synchronized
    fun invalidate() {
        resolved = null
        latch.countDown()
    }

    fun markUnavailable() {
        latch.countDown()
    }

    fun isResolved(): Boolean = resolved != null

    override fun isSeekable(): Boolean = true

    override fun getDurationUs(): Long = resolved?.durationUs ?: initialDurationUs

    override fun getSeekPoints(timeUs: Long): SeekMap.SeekPoints {
        resolved?.let { return it.getSeekPoints(timeUs) }
        // Media3 may clamp the launch time or adjust it to PREVIOUS_SYNC.
        if (resumePoint != null && timeUs in resumePoint.timeUs..resumeTargetUs) {
            return SeekMap.SeekPoints(resumePoint)
        }
        if (timeUs <= 0L) {
            return SeekMap.SeekPoints(SeekPoint(0L, firstClusterOffset.coerceAtLeast(0L)))
        }
        // Early scrub before background Cues finish: wait briefly for the real keyframe table so
        // the seek lands on a real Cluster boundary instead of falling back to Cluster 1.
        if (latch.count > 0L) {
            onSeekWithoutIndex?.invoke()
            runCatching { latch.await(EARLY_SCRUB_WAIT_MS, TimeUnit.MILLISECONDS) }
        }
        resolved?.let { return it.getSeekPoints(timeUs) }
        if (resumePoint != null && timeUs >= resumePoint.timeUs) return SeekMap.SeekPoints(resumePoint)
        return SeekMap.SeekPoints(SeekPoint(0L, firstClusterOffset.coerceAtLeast(0L)))
    }

    companion object {
        private const val EARLY_SCRUB_WAIT_MS = 2_000L
    }
}

/** Parsed Matroska top-level metadata from the leading bytes (`0..512 KiB`). */
internal data class MkvHeadInfo(
    val segmentDataOffset: Long,
    val cuesFileOffset: Long,
    val firstClusterOffset: Long,
    val timecodeScaleNs: Long,
    val durationUs: Long,
    val videoTrackNumber: Long,
)

/**
 * Lightweight, allocation-minimal EBML parser that extracts `SeekHead -> Cues`, `Info`, video
 * `TrackNumber`, and `Cluster 1` offset from head bytes, and parses **video-track-only** keyframe
 * `(timeUs, clusterFileOffset)` pairs from EOF `Cues` bytes (skipping tens of thousands of
 * subtitle `CuePoint`s).
 */
internal object MkvEbmlParser {
    private const val ID_EBML = 0x1A45DFA3L
    private const val ID_SEGMENT = 0x18538067L
    private const val ID_SEEK_HEAD = 0x114D9B74L
    private const val ID_SEEK = 0x4DBBL
    private const val ID_SEEK_ID = 0x53ABL
    private const val ID_SEEK_POSITION = 0x53ACL
    private const val ID_INFO = 0x1549A966L
    private const val ID_TIMECODE_SCALE = 0x2AD7B1L
    private const val ID_DURATION = 0x4489L
    private const val ID_TRACKS = 0x1654AE6BL
    private const val ID_TRACK_ENTRY = 0xAEL
    private const val ID_TRACK_NUMBER = 0xD7L
    private const val ID_TRACK_TYPE = 0x83L
    private const val ID_CLUSTER = 0x1F43B675L
    private const val ID_CUES = 0x1C53BB6BL
    private const val ID_CUE_POINT = 0xBBL
    private const val ID_CUE_TIME = 0xB3L
    private const val ID_CUE_TRACK_POSITIONS = 0xB7L
    private const val ID_CUE_TRACK = 0xF7L
    private const val ID_CUE_CLUSTER_POSITION = 0xF1L
    private const val UNKNOWN_SIZE = -1L

    fun parseHead(head: ByteArray, totalLength: Long): MkvHeadInfo? {
        if (head.size < 16) return null
        val c = Cursor(head, 0, head.size)
        val ebmlId = c.readId() ?: return null
        if (ebmlId != ID_EBML) return null
        val ebmlSize = c.readSize() ?: return null
        if (ebmlSize < 0 || !c.skip(ebmlSize)) return null

        val segId = c.readId() ?: return null
        if (segId != ID_SEGMENT) return null
        c.readSize() ?: return null // Segment often has unknown size (-1)
        val segmentDataOffset = c.pos.toLong()

        var cuesFileOffset = -1L
        var firstClusterOffset = -1L
        var timecodeScaleNs = 1_000_000L
        var durationRaw = Double.NaN
        var videoTrackNumber = -1L

        while (c.remaining() > 0) {
            val elemStart = c.pos.toLong()
            val id = c.readId() ?: break
            val size = c.readSize() ?: break
            if (id == ID_CLUSTER) {
                firstClusterOffset = elemStart
                break
            }
            if (size < 0) break
            val bodyStart = c.pos
            val bodyEnd = bodyStart + size
            if (bodyEnd > head.size.toLong()) break
            val endInt = bodyEnd.toInt()
            when (id) {
                ID_SEEK_HEAD -> {
                    val found = parseSeekHeadForCues(head, bodyStart, endInt, segmentDataOffset, totalLength)
                    if (found > 0L) cuesFileOffset = found
                }
                ID_INFO -> {
                    val info = parseInfo(head, bodyStart, endInt)
                    if (info.first > 0L) timecodeScaleNs = info.first
                    if (!info.second.isNaN()) durationRaw = info.second
                }
                ID_TRACKS -> {
                    if (videoTrackNumber < 0L) {
                        val vt = parseVideoTrackNumber(head, bodyStart, endInt)
                        if (vt > 0L) videoTrackNumber = vt
                    }
                }
            }
            c.pos = endInt
        }

        val durationUs = if (!durationRaw.isNaN() && durationRaw > 0.0) {
            ((durationRaw * timecodeScaleNs.toDouble()) / 1000.0).toLong().coerceAtLeast(1L)
        } else {
            C.TIME_UNSET
        }
        return MkvHeadInfo(
            segmentDataOffset = segmentDataOffset,
            cuesFileOffset = cuesFileOffset,
            firstClusterOffset = firstClusterOffset,
            timecodeScaleNs = timecodeScaleNs,
            durationUs = durationUs,
            videoTrackNumber = videoTrackNumber,
        )
    }

    private fun Cursor.readCuesEnd(): Long? {
        if (readId() != ID_CUES) return null
        val size = readSize()?.takeIf { it >= 0L } ?: return null
        return pos + size
    }

    fun cuesElementLength(prefix: ByteArray): Long? = Cursor(prefix, 0, prefix.size).readCuesEnd()

    fun parseCues(
        cuesBytes: ByteArray,
        segmentDataOffset: Long,
        timecodeScaleNs: Long,
        videoTrackNumber: Long,
        firstClusterOffset: Long,
        durationUs: Long,
    ): MkvSeekIndex? {
        if (cuesBytes.size < 8) return null
        val c = Cursor(cuesBytes, 0, cuesBytes.size)
        // A valid prefix is not a complete seek index. Never cache it as one.
        val end = c.readCuesEnd()?.takeIf { it <= cuesBytes.size }?.toInt() ?: return null

        val times = LongArrayList(2048)
        val offs = LongArrayList(2048)
        var lastTimeUs = Long.MIN_VALUE

        val inner = Cursor(cuesBytes, c.pos, end)
        while (inner.remaining() > 0) {
            val pid = inner.readId() ?: return null
            val psize = inner.readSize() ?: return null
            if (psize < 0L || psize > inner.remaining()) return null
            val pEndInt = inner.pos + psize.toInt()
            if (pid == ID_CUE_POINT) {
                parseCuePoint(
                    bytes = cuesBytes,
                    start = inner.pos,
                    end = pEndInt,
                    segmentDataOffset = segmentDataOffset,
                    timecodeScaleNs = timecodeScaleNs,
                    videoTrackNumber = videoTrackNumber,
                )?.let { (ptsUs, fileOff) ->
                    if (ptsUs > lastTimeUs && fileOff >= segmentDataOffset) {
                        times.add(ptsUs)
                        offs.add(fileOff)
                        lastTimeUs = ptsUs
                    }
                }
            }
            inner.pos = pEndInt
        }

        if (times.size == 0) return null
        val cluster0 = if (firstClusterOffset > 0L) firstClusterOffset else offs.get(0)
        return MkvSeekIndex(
            timesUs = times.toArray(),
            offsets = offs.toArray(),
            firstClusterOffset = cluster0,
            durationUs = durationUs,
        )
    }

    private fun parseSeekHeadForCues(
        bytes: ByteArray,
        start: Int,
        end: Int,
        segmentDataOffset: Long,
        totalLength: Long,
    ): Long {
        val c = Cursor(bytes, start, end)
        while (c.remaining() > 0) {
            val id = c.readId() ?: break
            val size = c.readSize() ?: break
            if (size < 0L || c.pos + size > end.toLong()) break
            val subEnd = (c.pos + size).toInt()
            if (id == ID_SEEK) {
                var targetId = -1L
                var seekPos = -1L
                val s = Cursor(bytes, c.pos, subEnd)
                while (s.remaining() > 0) {
                    val fid = s.readId() ?: break
                    val fsize = s.readSize() ?: break
                    if (fsize < 0L || s.pos + fsize > subEnd.toLong()) break
                    val fLen = fsize.toInt()
                    when (fid) {
                        ID_SEEK_ID -> targetId = readUnsignedInt(bytes, s.pos, fLen)
                        ID_SEEK_POSITION -> seekPos = readUnsignedInt(bytes, s.pos, fLen)
                    }
                    s.pos += fLen
                }
                if (targetId == ID_CUES && seekPos >= 0L) {
                    val abs = segmentDataOffset + seekPos
                    if (totalLength <= 0L || abs < totalLength) return abs
                }
            }
            c.pos = subEnd
        }
        return -1L
    }

    private fun parseInfo(bytes: ByteArray, start: Int, end: Int): Pair<Long, Double> {
        var scale = -1L
        var dur = Double.NaN
        val c = Cursor(bytes, start, end)
        while (c.remaining() > 0) {
            val id = c.readId() ?: break
            val size = c.readSize() ?: break
            if (size < 0L || c.pos + size > end.toLong()) break
            val len = size.toInt()
            when (id) {
                ID_TIMECODE_SCALE -> scale = readUnsignedInt(bytes, c.pos, len)
                ID_DURATION -> dur = readFloat(bytes, c.pos, len)
            }
            c.pos += len
        }
        return scale to dur
    }

    private fun parseVideoTrackNumber(bytes: ByteArray, start: Int, end: Int): Long {
        val c = Cursor(bytes, start, end)
        while (c.remaining() > 0) {
            val id = c.readId() ?: break
            val size = c.readSize() ?: break
            if (size < 0L || c.pos + size > end.toLong()) break
            val subEnd = (c.pos + size).toInt()
            if (id == ID_TRACK_ENTRY) {
                var trackNum = -1L
                var trackType = -1L
                val t = Cursor(bytes, c.pos, subEnd)
                while (t.remaining() > 0) {
                    val fid = t.readId() ?: break
                    val fsize = t.readSize() ?: break
                    if (fsize < 0L || t.pos + fsize > subEnd.toLong()) break
                    val len = fsize.toInt()
                    when (fid) {
                        ID_TRACK_NUMBER -> trackNum = readUnsignedInt(bytes, t.pos, len)
                        ID_TRACK_TYPE -> trackType = readUnsignedInt(bytes, t.pos, len)
                    }
                    t.pos += len
                }
                if (trackType == 1L && trackNum > 0L) return trackNum
            }
            c.pos = subEnd
        }
        return -1L
    }

    private fun parseCuePoint(
        bytes: ByteArray,
        start: Int,
        end: Int,
        segmentDataOffset: Long,
        timecodeScaleNs: Long,
        videoTrackNumber: Long,
    ): Pair<Long, Long>? {
        var cueTime = -1L
        var bestClusterPos = -1L
        val c = Cursor(bytes, start, end)
        while (c.remaining() > 0) {
            val id = c.readId() ?: break
            val size = c.readSize() ?: break
            if (size < 0L || c.pos + size > end.toLong()) break
            val subEnd = (c.pos + size).toInt()
            when (id) {
                ID_CUE_TIME -> cueTime = readUnsignedInt(bytes, c.pos, size.toInt())
                ID_CUE_TRACK_POSITIONS -> {
                    var track = -1L
                    var clusterPos = -1L
                    val tp = Cursor(bytes, c.pos, subEnd)
                    while (tp.remaining() > 0) {
                        val tid = tp.readId() ?: break
                        val tsize = tp.readSize() ?: break
                        if (tsize < 0L || tp.pos + tsize > subEnd.toLong()) break
                        val len = tsize.toInt()
                        when (tid) {
                            ID_CUE_TRACK -> track = readUnsignedInt(bytes, tp.pos, len)
                            ID_CUE_CLUSTER_POSITION -> clusterPos = readUnsignedInt(bytes, tp.pos, len)
                        }
                        tp.pos += len
                    }
                    val matchesVideo = videoTrackNumber <= 0L || track == videoTrackNumber
                    if (matchesVideo && clusterPos >= 0L && bestClusterPos < 0L) {
                        bestClusterPos = clusterPos
                    }
                }
            }
            c.pos = subEnd
        }
        if (cueTime < 0L || bestClusterPos < 0L) return null
        val ptsUs = (cueTime * timecodeScaleNs) / 1000L
        return ptsUs to (segmentDataOffset + bestClusterPos)
    }

    private fun readUnsignedInt(bytes: ByteArray, offset: Int, length: Int): Long {
        if (length <= 0 || length > 8 || offset + length > bytes.size) return -1L
        var v = 0L
        for (i in 0 until length) {
            v = (v shl 8) or (bytes[offset + i].toLong() and 0xFFL)
        }
        return v
    }

    private fun readFloat(bytes: ByteArray, offset: Int, length: Int): Double {
        if (offset + length > bytes.size) return Double.NaN
        return when (length) {
            4 -> ByteBuffer.wrap(bytes, offset, 4).float.toDouble()
            8 -> ByteBuffer.wrap(bytes, offset, 8).double
            else -> Double.NaN
        }
    }

    private class Cursor(
        private val bytes: ByteArray,
        var pos: Int,
        private val end: Int,
    ) {
        fun remaining(): Int = end - pos

        fun skip(n: Long): Boolean {
            if (n < 0L || pos.toLong() + n > end.toLong()) return false
            pos += n.toInt()
            return true
        }

        fun readId(): Long? {
            if (pos >= end) return null
            val first = bytes[pos].toInt() and 0xFF
            if (first == 0) return null
            val len = Integer.numberOfLeadingZeros(first) - 24 + 1
            if (len !in 1..4 || pos + len > end) return null
            var v = first.toLong()
            for (i in 1 until len) {
                v = (v shl 8) or (bytes[pos + i].toLong() and 0xFFL)
            }
            pos += len
            return v
        }

        fun readSize(): Long? {
            if (pos >= end) return null
            val first = bytes[pos].toInt() and 0xFF
            if (first == 0) return null
            val len = Integer.numberOfLeadingZeros(first) - 24 + 1
            if (len !in 1..8 || pos + len > end) return null
            val mask = (1 shl (8 - len)) - 1
            var v = (first and mask).toLong()
            var allOnes = v == mask.toLong()
            for (i in 1 until len) {
                val b = bytes[pos + i].toInt() and 0xFF
                if (b != 0xFF) allOnes = false
                v = (v shl 8) or b.toLong()
            }
            pos += len
            return if (allOnes) UNKNOWN_SIZE else v
        }
    }

    private class LongArrayList(initialCapacity: Int) {
        private var data = LongArray(initialCapacity)
        var size: Int = 0
            private set

        fun add(v: Long) {
            if (size == data.size) {
                data = data.copyOf(data.size * 2)
            }
            data[size++] = v
        }

        fun get(i: Int): Long = data[i]

        fun toArray(): LongArray = data.copyOf(size)
    }
}

/**
 * [MatroskaExtractor] that never waits indefinitely for an `A_DTS` track's first sample.
 *
 * Media3 1.9+ withholds an `A_DTS` track's format, and `endTracks()` for the whole file, until that
 * track's first sample shows whether it is DTS-HD. An empty or late secondary track would therefore
 * fail preparation at end of input, or buffer every other track without limit until it turned up.
 *
 * Once the analysis window closes, or the input ends, tracks still waiting are declared as core DTS.
 * Analysis stays armed: a late track that turns out to be DTS-HD upgrades its format on its first
 * sample. `A_DTS/EXPRESS` tracks need no analysis and are declared as DTS Express up front.
 */
internal class BoundedDtsMatroskaExtractor(
    subtitleParserFactory: SubtitleParser.Factory,
    flags: Int = 0,
    allowDolbyVision: () -> Boolean = { true },
) : Extractor {
    private val delegate = DtsTrackingMatroskaExtractor(subtitleParserFactory, flags, allowDolbyVision)
    private var output: ExtractorOutput? = null
    private var tracksEnded = false

    @Throws(IOException::class)
    override fun sniff(input: ExtractorInput): Boolean = delegate.sniff(input)

    override fun init(output: ExtractorOutput) {
        this.output = output
        delegate.init(object : ExtractorOutput {
            override fun track(id: Int, type: Int): TrackOutput = output.track(id, type)

            // The delegate calls this again once every track it was waiting for has arrived.
            override fun endTracks() = endTracksOnce()

            override fun seekMap(seekMap: SeekMap) = output.seekMap(seekMap)
        })
    }

    @Throws(IOException::class)
    override fun read(input: ExtractorInput, seekPosition: PositionHolder): Int {
        val result = delegate.read(input, seekPosition)
        if (!tracksEnded && delegate.isWaitingForDts()) {
            // RESULT_SEEK is the Cues detour, where the position says nothing about media read.
            val windowClosed = result == Extractor.RESULT_END_OF_INPUT ||
                (result == Extractor.RESULT_CONTINUE && delegate.isPastAnalysisWindow(input.position))
            if (windowClosed) {
                delegate.outputWaitingFormats()
                endTracksOnce()
            }
        }
        return result
    }

    override fun seek(position: Long, timeUs: Long) = delegate.seek(position, timeUs)

    override fun release() = delegate.release()

    private fun endTracksOnce() {
        if (tracksEnded) return
        tracksEnded = true
        output?.endTracks()
    }

    private class DtsTrackingMatroskaExtractor(
        subtitleParserFactory: SubtitleParser.Factory,
        flags: Int,
        private val allowDolbyVision: () -> Boolean,
    ) : MatroskaExtractor(subtitleParserFactory, flags) {
        // Keyed by track number, so re-parsing the header after a load retry replaces entries.
        private val dtsTracks = SparseArray<Track>()
        private var timecodeScaleNs = DEFAULT_TIMECODE_SCALE_NS
        private var firstClusterPosition = C.INDEX_UNSET.toLong()
        private var firstClusterTimecode = C.TIME_UNSET
        private var latestClusterTimecode = C.TIME_UNSET

        // Media3 keeps the current track's BlockAddIDType private, so mirror it.
        private var blockAddIdType = 0L
        private var defaultDurationNs = 0L
        private var hasTruncatedDoviRecord = false

        fun isWaitingForDts(): Boolean =
            (0 until dtsTracks.size()).any { dtsTracks.valueAt(it).waitingForDtsAnalysis }

        fun isPastAnalysisWindow(position: Long): Boolean {
            if (firstClusterPosition == C.INDEX_UNSET.toLong()) return false
            if (position - firstClusterPosition >= DTS_ANALYSIS_MAX_BYTES) return true
            if (firstClusterTimecode == C.TIME_UNSET) return false
            val clusterSpanUs = (latestClusterTimecode - firstClusterTimecode) * timecodeScaleNs / 1_000L
            return clusterSpanUs >= DTS_ANALYSIS_MAX_CLUSTER_SPAN_US
        }

        fun outputWaitingFormats() {
            for (i in 0 until dtsTracks.size()) {
                val track = dtsTracks.valueAt(i)
                // Still the provisional AUDIO_DTS format: analysis is what would change it.
                if (track.waitingForDtsAnalysis) track.output?.format(checkNotNull(track.format))
            }
        }

        override fun startMasterElement(id: Int, contentPosition: Long, contentSize: Long) {
            super.startMasterElement(id, contentPosition, contentSize)
            if (id == ID_TRACK_ENTRY) {
                blockAddIdType = 0L
                defaultDurationNs = 0L
                hasTruncatedDoviRecord = false
            }
            if (id == ID_CLUSTER && firstClusterPosition == C.INDEX_UNSET.toLong()) {
                firstClusterPosition = contentPosition
            }
        }

        override fun integerElement(id: Int, value: Long) {
            super.integerElement(id, value)
            when (id) {
                ID_TIMECODE_SCALE -> timecodeScaleNs = value
                ID_BLOCK_ADD_ID_TYPE -> blockAddIdType = value
                ID_DEFAULT_DURATION -> defaultDurationNs = value
                ID_CLUSTER_TIMECODE -> {
                    if (firstClusterTimecode == C.TIME_UNSET) firstClusterTimecode = value
                    latestClusterTimecode = value
                }
            }
        }

        /**
         * `DolbyVisionConfig.parse` reads four bytes unconditionally, so storing a shorter
         * `dvcC`/`dvvC` would abort extraction of the whole file. Skip it instead.
         */
        override fun handleBlockAddIDExtraData(track: Track, input: ExtractorInput, contentSize: Int) {
            val isDoviRecord = blockAddIdType == BLOCK_ADD_ID_TYPE_DVCC || blockAddIdType == BLOCK_ADD_ID_TYPE_DVVC
            if (isDoviRecord && contentSize < MIN_DOVI_RECORD_BYTES) {
                hasTruncatedDoviRecord = true
                input.skipFully(contentSize)
                return
            }
            super.handleBlockAddIDExtraData(track, input, contentSize)
        }

        override fun endMasterElement(id: Int) {
            val track = if (id == ID_TRACK_ENTRY) getCurrentTrack(id) else null
            if (track != null) {
                val suppressed = DolbyVisionCompat.suppressedMkvDoviConfig(
                    codecId = track.codecId,
                    doviBytes = track.dolbyVisionConfigBytes,
                    allowDolbyVision = allowDolbyVision(),
                )
                if (suppressed != null) {
                    // dolbyVisionConfigBytes is @MonotonicNonNull in Media3; 4 zero bytes parses as
                    // profile 0, causing DolbyVisionConfig.parse() to return null and keep stock HEVC.
                    track.dolbyVisionConfigBytes = SUPPRESSED_DOVI_BYTES
                    runCatching {
                        Log.i(
                            "VelvetVideo",
                            "Using HEVC base layer for MKV DV profile=${suppressed.profile} compat=${suppressed.blCompatId}",
                        )
                    }
                }
            }
            super.endMasterElement(id)
            // Media3 1.9.5 initializes the Format here but sends it only at Tracks or Cues.
            // Use the original Long before Media3's int narrowing can wrap an invalid duration.
            if (track != null) {
                track.format?.let { track.format = withDefaultFrameRate(it, defaultDurationNs) }
            }
            if (track != null && hasTruncatedDoviRecord && track.dolbyVisionConfigBytes == null) {
                // The file says Dolby Vision but not which profile, so an HEVC base layer cannot be
                // assumed: keep the DV MIME type, which is unsupported whenever DV is off.
                track.format?.takeIf { MimeTypes.isVideo(it.sampleMimeType) }?.let {
                    track.format = it.buildUpon()
                        .setSampleMimeType(MimeTypes.VIDEO_DOLBY_VISION)
                        .setCodecs(null)
                        .build()
                }
            }
            if (track == null || !track.waitingForDtsAnalysis) return
            if (track.codecId == CODEC_ID_DTS_EXPRESS) {
                // Media3 declares this as core DTS too, but its samples have no core to find.
                track.format = checkNotNull(track.format).buildUpon()
                    .setSampleMimeType(MimeTypes.AUDIO_DTS_EXPRESS)
                    .build()
                track.waitingForDtsAnalysis = false
            } else {
                dtsTracks.put(track.number, track)
            }
        }
    }

    internal companion object {
        /**
         * Media read past the first cluster before giving up. Muxers interleave tracks far more
         * tightly than this, and it stays well under the 40 MiB low-RAM buffer cap.
         */
        const val DTS_ANALYSIS_MAX_BYTES: Long = 8L * 1024 * 1024

        /** The same limit in media time, so low-bitrate files don't download 8 MiB to start. */
        const val DTS_ANALYSIS_MAX_CLUSTER_SPAN_US: Long = 3_000_000L

        private const val DEFAULT_TIMECODE_SCALE_NS = 1_000_000L
        private const val ID_TIMECODE_SCALE = 0x2AD7B1
        private const val ID_CLUSTER = 0x1F43B675
        private const val ID_CLUSTER_TIMECODE = 0xE7
        private const val ID_TRACK_ENTRY = 0xAE
        private const val ID_DEFAULT_DURATION = 0x23E383
        private const val ID_BLOCK_ADD_ID_TYPE = 0x41E7
        private const val BLOCK_ADD_ID_TYPE_DVCC = 0x64766343L
        private const val BLOCK_ADD_ID_TYPE_DVVC = 0x64767643L
        private const val MIN_DOVI_RECORD_BYTES = 4
        private const val CODEC_ID_DTS_EXPRESS = "A_DTS/EXPRESS"
        private val SUPPRESSED_DOVI_BYTES = ByteArray(4)

        fun withDefaultFrameRate(format: Format, durationNs: Long): Format {
            if (durationNs !in 4_000_000L..100_000_000L || !MimeTypes.isVideo(format.sampleMimeType) ||
                format.frameRate > 0f
            ) return format
            return format.buildUpon().setFrameRate(1_000_000_000f / durationNs).build()
        }

        /** Keep Media3's hint ordering and configured delegates for both container fixes. */
        fun createDefaultExtractors(
            subtitleParserFactory: SubtitleParser.Factory,
            allowDolbyVision: () -> Boolean = { true },
            uri: Uri? = null,
            responseHeaders: Map<String, List<String>> = emptyMap(),
        ): Array<Extractor> {
            val factory = DefaultExtractorsFactory().setSubtitleParserFactory(subtitleParserFactory)
            val extractors = if (uri == null) factory.createExtractors() else factory.createExtractors(uri, responseHeaders)
            return extractors.map {
                when (it) {
                    is MatroskaExtractor ->
                        BoundedDtsMatroskaExtractor(subtitleParserFactory, allowDolbyVision = allowDolbyVision)
                    is AviExtractor -> VelvetAviExtractor(it)
                    else -> it
                }
            }.toTypedArray()
        }
    }
}

/**
 * Wraps [BoundedDtsMatroskaExtractor] with `FLAG_DISABLE_SEEK_FOR_CUES` and substitutes a
 * [DeferredCuesSeekMap] (either pre-populated from a VKC2 disk capsule's compact [MkvSeekIndex],
 * or deferred for background post-first-frame Cues hydration on cold `0:00` starts).
 */
internal class FastStartMatroskaExtractor(
    subtitleParserFactory: SubtitleParser.Factory,
    allowDolbyVision: () -> Boolean = { true },
    private val createDeferredSeekMap: (durationUs: Long, firstClusterOffset: Long) -> DeferredCuesSeekMap,
) : Extractor {
    private val delegate = BoundedDtsMatroskaExtractor(
        subtitleParserFactory,
        MatroskaExtractor.FLAG_DISABLE_SEEK_FOR_CUES,
        allowDolbyVision = allowDolbyVision,
    )
    private var lastReadPosition: Long = 0L

    @Throws(IOException::class)
    override fun sniff(input: ExtractorInput): Boolean = delegate.sniff(input)

    override fun init(output: ExtractorOutput) {
        delegate.init(object : ExtractorOutput {
            override fun track(id: Int, type: Int): TrackOutput = output.track(id, type)

            override fun endTracks() {
                output.endTracks()
            }

            override fun seekMap(seekMap: SeekMap) {
                if (!seekMap.isSeekable) {
                    val replacement = createDeferredSeekMap(seekMap.durationUs, lastReadPosition)
                    output.seekMap(replacement)
                } else {
                    output.seekMap(seekMap)
                }
            }
        })
    }

    @Throws(IOException::class)
    override fun read(input: ExtractorInput, seekPosition: PositionHolder): Int {
        lastReadPosition = input.position
        return delegate.read(input, seekPosition)
    }

    override fun seek(position: Long, timeUs: Long) {
        delegate.seek(position, timeUs)
    }

    override fun release() {
        delegate.release()
    }
}

/**
 * First-frame-priority [LoadControl] wrapping [DefaultLoadControl].
 *
 * On initial playback start (`!firstFrameRendered && !rebuffering`), allows ExoPlayer to enter
 * `STATE_READY` and decode/render Frame 0 as soon as [initialPlaybackUs] (~1 frame = 42 ms) is
 * buffered instead of stalling for 350–600 ms (~3.5–5.5 MiB) of 4K Dolby Vision bitstream.
 * That head start ends once Frame 0 renders. When the audio is an HDMI bitstream, the first start
 * waits for [INITIAL_BITSTREAM_BUFFER_US] instead, whether or not Frame 0 already shows, and that
 * ends once playback may start. After that, and on any rebuffer, delegates to [DefaultLoadControl]
 * (`BUFFER_FOR_PLAYBACK_AFTER_REBUFFER_MS = 3_000`, `MIN_BUFFER_MS = 15_000`, 40 MiB cap).
 */
internal class IgnitionLoadControl(
    private val delegate: DefaultLoadControl,
    private val initialPlaybackUs: Long = INITIAL_FIRST_FRAME_BUFFER_US,
    /**
     * Whether the playing audio track goes to an HDMI receiver as a bitstream. Asked on the playback
     * thread for each start decision, so it needs no reset on track switches, seeks or new items.
     */
    private val isHdmiBitstream: () -> Boolean = { false },
    private val minRecoveryBufferUs: Long = MIN_RECOVERY_BUFFER_US,
    private val maxRecoveryBufferBytes: Int = MAX_RECOVERY_BUFFER_BYTES,
) : LoadControl {
    @Volatile
    private var firstFrameRendered: Boolean = false

    /** Whether playback started, or was allowed to, since the last prepare. Playback thread only. */
    private var startAllowed: Boolean = false

    /** The last period to finish preparing. Playback thread only. */
    private var preparedPeriodId: MediaSource.MediaPeriodId? = null

    fun resetForNewItem() {
        firstFrameRendered = false
    }

    fun onFirstFrameRendered() {
        firstFrameRendered = true
    }

    /**
     * Playback started. Media3 doesn't ask [shouldStartPlayback] first when nothing is left to load,
     * or when loading has stopped. Playback thread only.
     */
    fun onPlaybackStarted() {
        startAllowed = true
    }

    override fun onPrepared(playerId: PlayerId) {
        firstFrameRendered = false
        startAllowed = false
        preparedPeriodId = null
        delegate.onPrepared(playerId)
    }

    override fun onTracksSelected(
        parameters: LoadControl.Parameters,
        trackGroups: TrackGroupArray,
        trackSelections: Array<out ExoTrackSelection?>,
    ) {
        preparedPeriodId = parameters.mediaPeriodId
        delegate.onTracksSelected(parameters, trackGroups, trackSelections)
    }

    override fun onStopped(playerId: PlayerId) {
        firstFrameRendered = false
        delegate.onStopped(playerId)
    }

    override fun onReleased(playerId: PlayerId) {
        firstFrameRendered = false
        delegate.onReleased(playerId)
    }

    override fun getAllocator(playerId: PlayerId): Allocator = delegate.getAllocator(playerId)

    override fun getBackBufferDurationUs(playerId: PlayerId): Long = delegate.getBackBufferDurationUs(playerId)

    override fun retainBackBufferFromKeyframe(playerId: PlayerId): Boolean =
        delegate.retainBackBufferFromKeyframe(playerId)

    override fun shouldContinueLoading(parameters: LoadControl.Parameters): Boolean {
        // Never allow DefaultLoadControl's byte cap (`prioritizeTimeOverSizeThresholds = false`)
        // to starve playback below the rebuffer recovery floor (which would permanently deadlock
        // `STATE_BUFFERING` when `shouldContinueLoading() == false && shouldStartPlayback() == false`).
        // A period still preparing always reports 0 buffered, so there the byte cap must hold.
        // A selected track with no samples also reports 0, for the whole file, so the override has a
        // hard cap of its own. That can't bring the deadlock back: once its byte cap is reached,
        // DefaultLoadControl.shouldStartPlayback() no longer waits for a buffered duration.
        if (parameters.bufferedDurationUs < minRecoveryBufferUs &&
            parameters.mediaPeriodId == preparedPeriodId &&
            delegate.getAllocator(parameters.playerId).totalBytesAllocated < maxRecoveryBufferBytes
        ) {
            return true
        }
        return delegate.shouldContinueLoading(parameters)
    }

    override fun shouldContinuePreloading(
        playerId: PlayerId,
        timeline: Timeline,
        mediaPeriodId: MediaSource.MediaPeriodId,
        bufferedDurationUs: Long,
    ): Boolean = delegate.shouldContinuePreloading(playerId, timeline, mediaPeriodId, bufferedDurationUs)

    override fun shouldStartPlayback(parameters: LoadControl.Parameters): Boolean {
        // The delegate also starts early for live streams and at its byte cap, so always ask it too.
        val start = hasInitialRunway(parameters) || delegate.shouldStartPlayback(parameters)
        if (start) startAllowed = true
        return start
    }

    private fun hasInitialRunway(parameters: LoadControl.Parameters): Boolean {
        if (parameters.rebuffering) return false
        if (isHdmiBitstream()) {
            // Media3 shows frame 0 while still buffering, so [firstFrameRendered] usually flips during
            // this longer wait. Ending the runway there would make it the delegate's 350 ms.
            return !startAllowed && parameters.bufferedDurationUs >= INITIAL_BITSTREAM_BUFFER_US
        }
        return !firstFrameRendered && parameters.bufferedDurationUs >= initialPlaybackUs
    }

    companion object {
        /** ~1 video frame at 24 fps (42 ms) for fast initial frame-0 release. */
        const val INITIAL_FIRST_FRAME_BUFFER_US: Long = 42_000L

        /**
         * Initial buffer for bitstream audio over HDMI, whose `AudioTrack` underruns when started on
         * a single video frame's worth of data. It equals the duration Media3 sizes passthrough
         * `AudioTrack` buffers from (`DefaultAudioTrackBufferSizeProvider`), and stays below the
         * 350 ms used after seeks.
         */
        const val INITIAL_BITSTREAM_BUFFER_US: Long = 250_000L

        /**
         * Minimum buffered duration that may load past the byte cap (e.g. 40 MiB on 32-bit Fire TV),
         * up to [MAX_RECOVERY_BUFFER_BYTES]: strictly above `BUFFER_FOR_PLAYBACK_AFTER_REBUFFER_MS`
         * (3,000 ms) so rebuffering can never deadlock against the byte cap.
         */
        const val MIN_RECOVERY_BUFFER_US: Long = 5_000_000L

        /**
         * Hard byte cap on loading below [MIN_RECOVERY_BUFFER_US]. It fits those 5 s at UHD Blu-ray's
         * 128 Mbps peak. Without it, a selected track with no samples would load the whole file into
         * memory, since Media3 reports the buffer of the least-buffered selected track.
         */
        const val MAX_RECOVERY_BUFFER_BYTES: Int = 80 * 1024 * 1024
    }
}
