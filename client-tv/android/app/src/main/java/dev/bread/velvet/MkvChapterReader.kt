package dev.bread.velvet

import okhttp3.Call
import okhttp3.Request
import java.nio.charset.StandardCharsets

/**
 * Lightweight, zero-dependency Matroska (MKV) EBML chapter reader.
 *
 * Fetches at most two tiny HTTP byte-range slices (<=64 KiB header + optional <=32 KiB tail
 * SeekHead target) to discover embedded ending/credits/ED chapters without touching the video
 * pipeline or delaying playback start. Non-MKV streams bail out after reading the first 4 bytes.
 */
object MkvChapterReader {
    data class Chapter(
        val startSecs: Double,
        val titles: List<String>,
    )

    private const val HEADER_PROBE_BYTES = 65_536
    private const val CHAPTERS_PROBE_BYTES = 32_768
    private const val MAX_CHAPTERS = 128

    // EBML / Matroska element IDs
    private const val ID_EBML = 0x1A45DFA3
    private const val ID_SEGMENT = 0x18538067
    private const val ID_SEEK_HEAD = 0x114D9B74
    private const val ID_SEEK = 0x4DBB
    private const val ID_SEEK_ID = 0x53AB
    private const val ID_SEEK_POSITION = 0x53AC
    private const val ID_CHAPTERS = 0x1043A770
    private const val ID_EDITION_ENTRY = 0x45B9
    private const val ID_CHAPTER_ATOM = 0xB6
    private const val ID_CHAPTER_TIME_START = 0x91
    private const val ID_CHAPTER_DISPLAY = 0x80
    private const val ID_CHAP_STRING = 0x85

    private const val UNKNOWN_SIZE = -1L

    private val EXACT_CREDITS_LABELS = setOf(
        "ed",
        "ed1",
        "ed2",
        "ed3",
        "ed 1",
        "ed 2",
        "ending",
        "ending theme",
        "ending song",
        "ending credits",
        "end credits",
        "credits",
        "outro",
        "closing",
        "closing theme",
        "closing credits",
        "staff roll",
        "end roll",
        "ed theme",
        "ed song",
        "エンディング",
        "edテーマ",
    )

    private val PREFIX_CREDITS_TOKENS = setOf(
        "ed",
        "ed1",
        "ed2",
        "ending",
        "credits",
        "outro",
        "closing",
    )

    private val PHRASE_CREDITS_SUBSTRINGS = listOf(
        "end credits",
        "ending credits",
        "ending theme",
        "ending song",
        "closing credits",
        "closing theme",
        "staff roll",
        "end roll",
        "エンディング",
    )

    private val NON_MKV_EXTENSIONS = setOf("mp4", "m4v", "mov", "m3u8", "mpd", "ts", "avi", "flv", "wmv")

    /**
     * Fetches MKV chapters from [url] using bounded HTTP Range requests through [callFactory].
     * Returns an empty list for non-MKV containers, missing chapters, or any I/O error.
     */
    fun fetchChapters(url: String, callFactory: Call.Factory): List<Chapter> {
        val pathPart = url.substringBefore('?').substringBefore('#')
        val ext = pathPart.substringAfterLast('/', "").substringAfterLast('.', "").lowercase()
        if (ext in NON_MKV_EXTENSIONS) return emptyList()
        val head = fetchRange(url, callFactory, 0L, HEADER_PROBE_BYTES - 1L) ?: return emptyList()
        val parsed = parseHeader(head)
        if (parsed.chapters.isNotEmpty()) return parsed.chapters
        val offset = parsed.chaptersAbsoluteOffset ?: return emptyList()
        if (offset < 0L) return emptyList()
        val slice = fetchRange(url, callFactory, offset, offset + CHAPTERS_PROBE_BYTES - 1L) ?: return emptyList()
        return parseChaptersElement(slice)
    }

    /**
     * Picks the earliest ending / ED / credits chapter start timestamp in the latter half of the
     * episode so Up Next triggers right when the ending music / credits roll begins.
     */
    fun findCreditsStartSecs(chapters: List<Chapter>, durationSecs: Double): Double? {
        if (durationSecs < 120.0 || chapters.isEmpty()) return null
        val minStart = durationSecs * 0.55
        val maxStart = durationSecs - 15.0
        var earliest: Double? = null
        for (ch in chapters) {
            val s = ch.startSecs
            val remaining = durationSecs - s
            if (s < minStart || s > maxStart || remaining > 300.0) continue
            if (ch.titles.any(::isCreditsTitle)) {
                if (earliest == null || s < earliest) earliest = s
            }
        }
        return earliest
    }

    internal fun isCreditsTitle(raw: String): Boolean {
        val cleaned = raw.trim().lowercase()
            .replace(Regex("^[0-9]{1,2}[.):\\-\\s]+"), "")
            .replace(Regex("\\s+"), " ")
            .trim()
        if (cleaned.isEmpty()) return false
        if (cleaned in EXACT_CREDITS_LABELS) return true
        if (PHRASE_CREDITS_SUBSTRINGS.any { cleaned.contains(it) }) return true
        val firstToken = cleaned.split(Regex("[^a-z0-9\\u3040-\\u30ff\\u4e00-\\u9fff]+"))
            .firstOrNull { it.isNotEmpty() }
            ?: return false
        if (firstToken in PREFIX_CREDITS_TOKENS) {
            // Require either exact token or separator right after it (never matches "edited" or "edge").
            return true
        }
        return false
    }

    internal data class HeaderScan(
        val chapters: List<Chapter>,
        val chaptersAbsoluteOffset: Long?,
    )

    internal fun parseHeader(data: ByteArray): HeaderScan {
        if (data.size < 12) return HeaderScan(emptyList(), null)
        val r = EbmlReader(data, 0, data.size)
        val ebmlId = r.readId() ?: return HeaderScan(emptyList(), null)
        if (ebmlId != ID_EBML) return HeaderScan(emptyList(), null)
        val ebmlSize = r.readSize() ?: return HeaderScan(emptyList(), null)
        if (ebmlSize < 0 || !r.skip(ebmlSize)) return HeaderScan(emptyList(), null)

        val segId = r.readId() ?: return HeaderScan(emptyList(), null)
        if (segId != ID_SEGMENT) return HeaderScan(emptyList(), null)
        val segSize = r.readSize() ?: return HeaderScan(emptyList(), null)
        val segDataStart = r.pos
        val segEnd = if (segSize == UNKNOWN_SIZE) data.size else minOf(data.size, (segDataStart.toLong() + segSize).coerceAtMost(data.size.toLong()).toInt())

        var seekChaptersRel: Long? = null
        while (r.pos < segEnd) {
            val elemStart = r.pos
            val id = r.readId() ?: break
            val size = r.readSize() ?: break
            val payloadStart = r.pos
            if (id == ID_CHAPTERS) {
                val payloadEnd = if (size == UNKNOWN_SIZE) {
                    segEnd
                } else {
                    val endLong = payloadStart.toLong() + size
                    if (endLong > data.size.toLong()) {
                        // Chapters started near the end of our 64 KiB probe; refetch at its exact offset.
                        return HeaderScan(emptyList(), elemStart.toLong())
                    }
                    endLong.toInt()
                }
                val chapters = parseChaptersPayload(data, payloadStart, payloadEnd)
                if (chapters.isNotEmpty()) return HeaderScan(chapters, null)
                r.pos = payloadEnd
            } else if (id == ID_SEEK_HEAD && size > 0 && payloadStart.toLong() + size <= segEnd.toLong()) {
                val found = parseSeekHeadForChapters(data, payloadStart, payloadStart + size.toInt())
                if (found != null && seekChaptersRel == null) seekChaptersRel = found
                r.pos = payloadStart + size.toInt()
            } else {
                if (size < 0) break
                val next = payloadStart.toLong() + size
                if (next >= segEnd.toLong()) break
                r.pos = next.toInt()
            }
        }
        val absOffset = seekChaptersRel?.let { segDataStart.toLong() + it }
        return HeaderScan(emptyList(), absOffset)
    }

    internal fun parseChaptersElement(data: ByteArray): List<Chapter> {
        val r = EbmlReader(data, 0, data.size)
        val id = r.readId() ?: return emptyList()
        if (id != ID_CHAPTERS) return emptyList()
        val size = r.readSize() ?: return emptyList()
        val end = if (size == UNKNOWN_SIZE) data.size else minOf(data.size, (r.pos.toLong() + size).coerceAtMost(data.size.toLong()).toInt())
        return parseChaptersPayload(data, r.pos, end)
    }

    private fun parseSeekHeadForChapters(data: ByteArray, start: Int, end: Int): Long? {
        val r = EbmlReader(data, start, end)
        while (r.pos < end) {
            val id = r.readId() ?: break
            val size = r.readSize() ?: break
            if (size < 0) break
            val payloadEnd = minOf(end, (r.pos.toLong() + size).coerceAtMost(end.toLong()).toInt())
            if (id == ID_SEEK) {
                val sr = EbmlReader(data, r.pos, payloadEnd)
                var targetId: Int? = null
                var targetPos: Long? = null
                while (sr.pos < payloadEnd) {
                    val sid = sr.readId() ?: break
                    val ssize = sr.readSize() ?: break
                    if (ssize < 0) break
                    val send = minOf(payloadEnd, (sr.pos.toLong() + ssize).coerceAtMost(payloadEnd.toLong()).toInt())
                    when (sid) {
                        ID_SEEK_ID -> targetId = readBigEndianInt(data, sr.pos, send)
                        ID_SEEK_POSITION -> targetPos = readBigEndianLong(data, sr.pos, send)
                    }
                    sr.pos = send
                }
                if (targetId == ID_CHAPTERS && targetPos != null) return targetPos
            }
            r.pos = payloadEnd
        }
        return null
    }

    private fun parseChaptersPayload(data: ByteArray, start: Int, end: Int): List<Chapter> {
        val out = mutableListOf<Chapter>()
        val r = EbmlReader(data, start, end)
        while (r.pos < end && out.size < MAX_CHAPTERS) {
            val id = r.readId() ?: break
            val size = r.readSize() ?: break
            val payloadEnd = if (size == UNKNOWN_SIZE) end else minOf(end, (r.pos.toLong() + size).coerceAtMost(end.toLong()).toInt())
            if (id == ID_EDITION_ENTRY) {
                parseEdition(data, r.pos, payloadEnd, out)
            }
            r.pos = payloadEnd
        }
        return out.sortedBy { it.startSecs }
    }

    private fun parseEdition(data: ByteArray, start: Int, end: Int, out: MutableList<Chapter>) {
        val r = EbmlReader(data, start, end)
        while (r.pos < end && out.size < MAX_CHAPTERS) {
            val id = r.readId() ?: break
            val size = r.readSize() ?: break
            val payloadEnd = if (size == UNKNOWN_SIZE) end else minOf(end, (r.pos.toLong() + size).coerceAtMost(end.toLong()).toInt())
            if (id == ID_CHAPTER_ATOM) {
                parseChapterAtom(data, r.pos, payloadEnd, out)
            }
            r.pos = payloadEnd
        }
    }

    private fun parseChapterAtom(data: ByteArray, start: Int, end: Int, out: MutableList<Chapter>) {
        val r = EbmlReader(data, start, end)
        var startNs: Long? = null
        val titles = mutableListOf<String>()
        while (r.pos < end) {
            val id = r.readId() ?: break
            val size = r.readSize() ?: break
            val payloadEnd = if (size == UNKNOWN_SIZE) end else minOf(end, (r.pos.toLong() + size).coerceAtMost(end.toLong()).toInt())
            when (id) {
                ID_CHAPTER_TIME_START -> startNs = readBigEndianLong(data, r.pos, payloadEnd)
                ID_CHAPTER_DISPLAY -> parseChapterDisplay(data, r.pos, payloadEnd, titles)
                ID_CHAPTER_ATOM -> if (out.size < MAX_CHAPTERS) parseChapterAtom(data, r.pos, payloadEnd, out)
            }
            r.pos = payloadEnd
        }
        if (startNs != null && startNs >= 0L && titles.isNotEmpty() && out.size < MAX_CHAPTERS) {
            out += Chapter(startSecs = startNs / 1_000_000_000.0, titles = titles)
        }
    }

    private fun parseChapterDisplay(data: ByteArray, start: Int, end: Int, titles: MutableList<String>) {
        val r = EbmlReader(data, start, end)
        while (r.pos < end) {
            val id = r.readId() ?: break
            val size = r.readSize() ?: break
            if (size < 0) break
            val payloadEnd = minOf(end, (r.pos.toLong() + size).coerceAtMost(end.toLong()).toInt())
            if (id == ID_CHAP_STRING && payloadEnd > r.pos) {
                val title = String(data, r.pos, payloadEnd - r.pos, StandardCharsets.UTF_8).trim()
                if (title.isNotEmpty()) titles += title
            }
            r.pos = payloadEnd
        }
    }

    private fun fetchRange(url: String, callFactory: Call.Factory, from: Long, to: Long): ByteArray? = runCatching {
        val req = Request.Builder()
            .url(url)
            .header("Range", "bytes=$from-$to")
            .get()
            .build()
        callFactory.newCall(req).execute().use { resp ->
            if (!resp.isSuccessful && resp.code != 206) return null
            // If server ignored Range on a non-zero offset (returned 200), do not read the whole file.
            if (from > 0L && resp.code != 206) return null
            val body = resp.body ?: return null
            val maxBytes = (to - from + 1L).coerceAtMost(HEADER_PROBE_BYTES.toLong()).toInt()
            val stream = body.byteStream()
            val buf = ByteArray(maxBytes)
            var total = 0
            while (total < maxBytes) {
                val n = stream.read(buf, total, maxBytes - total)
                if (n <= 0) break
                total += n
            }
            if (total == buf.size) buf else buf.copyOf(total)
        }
    }.getOrNull()

    private fun readBigEndianInt(data: ByteArray, start: Int, end: Int): Int? {
        val len = end - start
        if (len !in 1..4) return null
        var v = 0
        for (i in start until end) {
            v = (v shl 8) or (data[i].toInt() and 0xFF)
        }
        return v
    }

    private fun readBigEndianLong(data: ByteArray, start: Int, end: Int): Long? {
        val len = end - start
        if (len !in 1..8) return null
        var v = 0L
        for (i in start until end) {
            v = (v shl 8) or (data[i].toLong() and 0xFFL)
        }
        return v
    }

    private class EbmlReader(
        private val data: ByteArray,
        var pos: Int,
        private val limit: Int,
    ) {
        fun readId(): Int? {
            if (pos >= limit) return null
            val first = data[pos].toInt() and 0xFF
            if (first == 0) return null
            var width = 1
            var mask = 0x80
            while (width <= 4 && (first and mask) == 0) {
                mask = mask ushr 1
                width++
            }
            if (width > 4 || pos + width > limit) return null
            var v = first
            for (i in 1 until width) {
                v = (v shl 8) or (data[pos + i].toInt() and 0xFF)
            }
            pos += width
            return v
        }

        fun readSize(): Long? {
            if (pos >= limit) return null
            val first = data[pos].toInt() and 0xFF
            if (first == 0) return null
            var width = 1
            var mask = 0x80
            while (width <= 8 && (first and mask) == 0) {
                mask = mask ushr 1
                width++
            }
            if (width > 8 || pos + width > limit) return null
            val valueMask = mask - 1
            var v = (first and valueMask).toLong()
            var allOnes = valueMask.toLong()
            for (i in 1 until width) {
                v = (v shl 8) or (data[pos + i].toLong() and 0xFFL)
                allOnes = (allOnes shl 8) or 0xFFL
            }
            pos += width
            return if (v == allOnes) UNKNOWN_SIZE else v
        }

        fun skip(bytes: Long): Boolean {
            if (bytes < 0 || pos.toLong() + bytes > limit.toLong()) return false
            pos += bytes.toInt()
            return true
        }
    }
}
