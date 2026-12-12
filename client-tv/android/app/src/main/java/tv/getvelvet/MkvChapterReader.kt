package tv.getvelvet

import okhttp3.Call
import okhttp3.Request
import java.nio.charset.StandardCharsets
import java.text.Normalizer
import java.util.Locale
import kotlin.math.roundToLong

/**
 * Lightweight, zero-dependency Matroska (MKV) EBML chapter reader.
 *
 * Fetches at most two tiny HTTP byte-range slices (<=64 KiB header + optional <=32 KiB tail
 * SeekHead target) to discover embedded ending/credits/ED chapters without touching the video
 * pipeline or delaying playback start. Non-MKV streams bail out after reading the first 4 bytes.
 */
object MkvChapterReader {
    /**
     * One chapter atom of the selected edition. [endSecs] is the resolved end (explicit
     * `ChapterTimeEnd`, else the next sibling's start, else the parent's end) or null when
     * none is known; the file duration is never used as an implicit end. Untitled atoms are
     * kept (`titles` empty) so their starts still bound the previous sibling.
     */
    data class Chapter(
        val startSecs: Double,
        val endSecs: Double? = null,
        val titles: List<String>,
        val depth: Int = 0,
        /** True when [endSecs] came from an explicit `ChapterTimeEnd` (including zero-length/malformed). */
        val hasExplicitEnd: Boolean = false,
        /** False when parsed from a truncated/unknown-size `Chapters` payload; forbids inferring sibling ends. */
        val completeBoundary: Boolean = true,
    ) {
        constructor(startSecs: Double, titles: List<String>) : this(startSecs, null, titles, 0, false, true)
    }

    /** Wire values match the Brain's `segments[].kind` / `timeline[].kind` and the engine's queue JSON. */
    enum class SegmentKind(val wire: String) {
        RECAP("recap"),
        INTRO("intro"),
        CREDITS("credits"),
        PREVIEW("preview");

        companion object {
            /** Legacy `segments[]` and `skip_undo_kind` parser: only `recap` and `intro`. */
            fun fromWire(raw: String?): SegmentKind? =
                when (raw?.trim()?.lowercase(Locale.ROOT)) {
                    "recap" -> RECAP
                    "intro" -> INTRO
                    else -> null
                }

            /** Foundation 3A `timeline[]` parser: accepts opening, ending/credits, preview, and recap. */
            fun fromTimelineWire(raw: String?): SegmentKind? =
                when (raw?.trim()?.lowercase(Locale.ROOT)) {
                    "recap" -> RECAP
                    "intro", "opening", "op" -> INTRO
                    "credits", "outro", "ending", "ed" -> CREDITS
                    "preview", "next_episode_preview" -> PREVIEW
                    else -> null
                }
        }
    }

    /** A skippable span. [exact] is true only for MKV-chapter-derived segments (auto-skip eligible). */
    data class SkipSegment(
        val kind: SegmentKind,
        val startSecs: Double,
        val endSecs: Double,
        val exact: Boolean,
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
    private const val ID_CHAPTER_TIME_END = 0x92
    private const val ID_CHAPTER_FLAG_HIDDEN = 0x98
    private const val ID_CHAPTER_FLAG_ENABLED = 0x4598
    private const val ID_CHAPTER_SEGMENT_UID = 0x6E67
    private const val ID_EDITION_FLAG_HIDDEN = 0x45BD
    private const val ID_EDITION_FLAG_DEFAULT = 0x45DB
    private const val ID_EDITION_FLAG_ORDERED = 0x45DD
    private const val ID_CHAPTER_DISPLAY = 0x80
    private const val ID_CHAP_STRING = 0x85
    private const val ID_CHAP_LANGUAGE = 0x437C
    private const val ID_CHAP_LANGUAGE_IETF = 0x437D
    private const val ID_CHAP_COUNTRY = 0x437E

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

    // Precompiled once: the credits classifier runs on the playback tick path.
    private val CREDITS_TRACK_PREFIX = Regex("^[0-9]{1,2}[.):\\-\\s]+")
    private val WHITESPACE_RUN = Regex("\\s+")
    private val TOKEN_SPLIT = Regex("[^a-z0-9\\u3040-\\u30ff\\u4e00-\\u9fff]+")
    private val SEGMENT_TRACK_PREFIX = Regex("^(?:[0-9]{1,2}\\s*[.):\\-\\u2013\\u2014]\\s*|[0-9]{1,2}\\s+)")
    private val LEADING_BRACKETS = Regex("^[\\[(\\u3010\\u300c\\uff08{]+\\s*")
    private val TRAILING_BRACKETS = Regex("\\s*[\\])\\u3011\\u300d\\uff09}]+$")
    private val TRAILING_PUNCT = Regex("[\\s.:!\\u2026\\-]+$")
    private val INTRO_SEPARATOR_FORM = Regex("^(op|opening)\\s*\\d{0,2}\\s*[-:\\u2013\\u2014|]\\s*.+$")
    private val RECAP_PREFIX_FORM = Regex("^(previously on|last time on|zuvor bei)(\\b.*)?$")

    private val INTRO_LABELS = setOf(
        "op",
        "op1",
        "op2",
        "op3",
        "op 1",
        "op 2",
        "op 3",
        "opening",
        "opening theme",
        "opening song",
        "opening credits",
        "opening titles",
        "opening sequence",
        "opening animation",
        "intro",
        "title sequence",
        "main title",
        "main titles",
        "theme song",
        "オープニング",
        "오프닝",
        "片头",
        "vorspann",
        "générique de début",
        "générique d'ouverture",
        "generique de debut",
        "generique d'ouverture",
        "apertura",
    )

    private val RECAP_LABELS = setOf(
        "recap",
        "previously",
        "last time",
        "前回のあらすじ",
        "あらすじ",
        "rückblick",
        "résumé",
        "anteriormente",
    )

    private const val MIN_SEGMENT_SECS = 5.0
    private const val MAX_INTRO_SECS = 180.0
    private const val MAX_RECAP_SECS = 300.0
    internal const val MIN_SEGMENT_DURATION_SECS = 300.0

    private val NON_MKV_EXTENSIONS = setOf("mp4", "m4v", "mov", "m3u8", "mpd", "ts", "avi", "flv", "wmv")

    /**
     * Fetches MKV chapters from [url] using bounded HTTP Range requests through [callFactory].
     * Returns an empty list for non-MKV containers, missing chapters, or any I/O error.
     */
    /**
     * False for known non-Matroska extensions (`.mp4`, `.m3u8`, etc.) that never carry EBML chapters,
     * and for a brain addon relay, where chapters would cost extra range requests through the relay.
     */
    fun isProbeEligibleUrl(url: String): Boolean {
        if (BrainUrls.isAddonMediaUrl(url)) return false
        val pathPart = url.substringBefore('?').substringBefore('#')
        val ext = pathPart.substringAfterLast('/', "").substringAfterLast('.', "").lowercase()
        return ext !in NON_MKV_EXTENSIONS
    }

    fun fetchChapters(
        url: String,
        callFactory: Call.Factory,
        onCallCreated: ((Call) -> Unit)? = null,
    ): List<Chapter> {
        if (!isProbeEligibleUrl(url)) return emptyList()
        val head = fetchRange(url, callFactory, 0L, HEADER_PROBE_BYTES - 1L, onCallCreated) ?: return emptyList()
        val parsed = parseHeader(head)
        if (parsed.chapters.isNotEmpty()) return parsed.chapters
        val offset = parsed.chaptersAbsoluteOffset ?: return emptyList()
        if (offset < 0L) return emptyList()
        val slice = fetchRange(url, callFactory, offset, offset + CHAPTERS_PROBE_BYTES - 1L, onCallCreated) ?: return emptyList()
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
            .replace(CREDITS_TRACK_PREFIX, "")
            .replace(WHITESPACE_RUN, " ")
            .trim()
        if (cleaned.isEmpty()) return false
        if (cleaned in EXACT_CREDITS_LABELS) return true
        if (PHRASE_CREDITS_SUBSTRINGS.any { cleaned.contains(it) }) return true
        val firstToken = cleaned.split(TOKEN_SPLIT)
            .firstOrNull { it.isNotEmpty() }
            ?: return false
        if (firstToken in PREFIX_CREDITS_TOKENS) {
            // Require either exact token or separator right after it (never matches "edited" or "edge").
            return true
        }
        return false
    }

    /** NFKC + lowercase, minus a leading track number and surrounding brackets/trailing punctuation. */
    internal fun normalizeSegmentTitle(raw: String): String {
        var t = Normalizer.normalize(raw, Normalizer.Form.NFKC).lowercase(Locale.ROOT).trim()
        t = t.replace(SEGMENT_TRACK_PREFIX, "")
        t = t.replace(LEADING_BRACKETS, "").replace(TRAILING_BRACKETS, "")
        t = t.replace(TRAILING_PUNCT, "")
        return t.replace(WHITESPACE_RUN, " ").trim()
    }

    /** Classifies a chapter title as an intro/opening or a recap; null for anything else. */
    internal fun classifySegmentTitle(raw: String): SegmentKind? {
        val t = normalizeSegmentTitle(raw)
        if (t.isEmpty()) return null
        if (t in INTRO_LABELS || INTRO_SEPARATOR_FORM.matches(t)) return SegmentKind.INTRO
        if (t in RECAP_LABELS || RECAP_PREFIX_FORM.matches(t)) return SegmentKind.RECAP
        return null
    }

    private fun maxLengthFor(kind: SegmentKind): Double = when (kind) {
        SegmentKind.INTRO -> MAX_INTRO_SECS
        SegmentKind.RECAP -> MAX_RECAP_SECS
        SegmentKind.CREDITS -> 300.0
        SegmentKind.PREVIEW -> 120.0
    }

    /** Latest allowed start for a [kind] segment in an episode of [durationSecs]. */
    internal fun maxStartFor(kind: SegmentKind, durationSecs: Double): Double = when (kind) {
        SegmentKind.INTRO -> minOf(0.35 * durationSecs, 900.0)
        SegmentKind.RECAP -> minOf(0.25 * durationSecs, 480.0)
        SegmentKind.CREDITS, SegmentKind.PREVIEW -> durationSecs - 5.0
    }

    /** True when a [kind] span of [startSecs, endSecs) passes the shared length/start bounds. */
    internal fun withinSegmentBounds(kind: SegmentKind, startSecs: Double, endSecs: Double, durationSecs: Double): Boolean {
        if (durationSecs < MIN_SEGMENT_DURATION_SECS) return false
        if (startSecs.isNaN() || endSecs.isNaN() || startSecs < 0.0 || endSecs <= startSecs) return false
        val len = endSecs - startSecs
        return len >= MIN_SEGMENT_SECS && len <= maxLengthFor(kind) && startSecs <= maxStartFor(kind, durationSecs)
    }

    /**
     * Resolved end for `chapters[index]` in a start-sorted list: its own end, else the start of
     * the next chapter at the same or a shallower depth. Never the file duration.
     */
    private fun resolvedEnd(sorted: List<Chapter>, index: Int): Double? {
        val ch = sorted[index]
        if (ch.hasExplicitEnd) {
            return ch.endSecs?.takeIf { it > ch.startSecs }
        }
        ch.endSecs?.takeIf { it > ch.startSecs }?.let { return it }
        if (!ch.completeBoundary) return null
        for (j in index + 1 until sorted.size) {
            val next = sorted[j]
            if (next.depth <= ch.depth && next.startSecs > ch.startSecs) return next.startSecs
        }
        return null
    }

    /**
     * Intro / recap spans from titled MKV chapters, at most one per kind (the earliest valid),
     * sorted by start. Requires a >= 5 minute episode. All results are `exact`.
     */
    fun findSkipSegments(chapters: List<Chapter>, durationSecs: Double): List<SkipSegment> {
        if (durationSecs < MIN_SEGMENT_DURATION_SECS || chapters.isEmpty()) return emptyList()
        val sorted = chapters.sortedBy { it.startSecs }
        var intro: SkipSegment? = null
        var recap: SkipSegment? = null
        for (i in sorted.indices) {
            val ch = sorted[i]
            if (ch.titles.isEmpty()) continue
            val kind = ch.titles.firstNotNullOfOrNull { title ->
                if (isCreditsTitle(title)) null else classifySegmentTitle(title)
            } ?: continue
            if ((kind == SegmentKind.INTRO && intro != null) || (kind == SegmentKind.RECAP && recap != null)) continue
            val end = resolvedEnd(sorted, i) ?: continue
            if (!withinSegmentBounds(kind, ch.startSecs, end, durationSecs)) continue
            val tailGuard = if (kind == SegmentKind.INTRO) 60.0 else 15.0
            if (end > durationSecs - tailGuard) continue
            val seg = SkipSegment(kind, ch.startSecs, end, exact = true)
            if (kind == SegmentKind.INTRO) intro = seg else recap = seg
        }
        return combineRecapAndIntro(recap, intro)
    }

    /** Clips a recap that runs into the intro to end at the intro's start; drops it if < 5 s remain. */
    internal fun combineRecapAndIntro(recap: SkipSegment?, intro: SkipSegment?): List<SkipSegment> {
        var r = recap
        if (r != null && intro != null && r.endSecs > intro.startSecs && r.startSecs < intro.endSecs) {
            r = if (intro.startSecs - r.startSecs >= MIN_SEGMENT_SECS) r.copy(endSecs = intro.startSecs) else null
        }
        return listOfNotNull(r, intro).sortedBy { it.startSecs }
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
                val complete: Boolean
                val payloadEnd = if (size == UNKNOWN_SIZE) {
                    complete = false
                    segEnd
                } else {
                    val endLong = payloadStart.toLong() + size
                    if (endLong > data.size.toLong()) {
                        // Chapters started near the end of our 64 KiB probe; refetch at its exact offset.
                        return HeaderScan(emptyList(), elemStart.toLong())
                    }
                    complete = true
                    endLong.toInt()
                }
                val chapters = parseChaptersPayload(data, payloadStart, payloadEnd, complete)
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
        val complete = size != UNKNOWN_SIZE && r.pos.toLong() + size <= data.size.toLong()
        val end = if (size == UNKNOWN_SIZE) data.size else minOf(data.size, (r.pos.toLong() + size).coerceAtMost(data.size.toLong()).toInt())
        return parseChaptersPayload(data, r.pos, end, complete)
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

    private class EditionScan(
        val hidden: Boolean,
        val isDefault: Boolean,
        val ordered: Boolean,
        val atoms: List<AtomScan>,
    )

    private class AtomScan(
        val startNs: Long?,
        val endNs: Long?,
        val skip: Boolean,
        val titles: List<String>,
        val children: List<AtomScan>,
    )

    /** Mutable cap on parsed atoms across one Chapters element. */
    private class AtomBudget(var remaining: Int)

    private fun parseChaptersPayload(data: ByteArray, start: Int, end: Int, completeBoundary: Boolean = true): List<Chapter> {
        val editions = mutableListOf<EditionScan>()
        val budget = AtomBudget(MAX_CHAPTERS)
        val r = EbmlReader(data, start, end)
        while (r.pos < end && budget.remaining > 0) {
            val id = r.readId() ?: break
            val size = r.readSize() ?: break
            val payloadEnd = if (size == UNKNOWN_SIZE) end else minOf(end, (r.pos.toLong() + size).coerceAtMost(end.toLong()).toInt())
            if (id == ID_EDITION_ENTRY) {
                editions += parseEdition(data, r.pos, payloadEnd, budget)
            }
            r.pos = payloadEnd
        }
        val usable = editions.filter { !it.hidden && !it.ordered }
        val chosen = usable.firstOrNull { it.isDefault } ?: usable.firstOrNull() ?: return emptyList()
        val out = mutableListOf<Chapter>()
        flattenAtoms(chosen.atoms, depth = 0, parentEndSecs = null, completeBoundary = completeBoundary, out = out)
        val seen = HashSet<String>()
        return out
            .sortedWith(compareBy<Chapter> { it.startSecs }.thenBy { it.depth })
            .filter { ch ->
                val title = ch.titles.firstOrNull()?.let(::normalizeSegmentTitle).orEmpty()
                seen.add("${(ch.startSecs * 10.0).roundToLong()}|$title")
            }
    }

    private fun parseEdition(data: ByteArray, start: Int, end: Int, budget: AtomBudget): EditionScan {
        val r = EbmlReader(data, start, end)
        var hidden = false
        var isDefault = false
        var ordered = false
        val atoms = mutableListOf<AtomScan>()
        while (r.pos < end) {
            val id = r.readId() ?: break
            val size = r.readSize() ?: break
            val payloadEnd = if (size == UNKNOWN_SIZE) end else minOf(end, (r.pos.toLong() + size).coerceAtMost(end.toLong()).toInt())
            when (id) {
                ID_EDITION_FLAG_HIDDEN -> hidden = readBigEndianLong(data, r.pos, payloadEnd) == 1L
                ID_EDITION_FLAG_DEFAULT -> isDefault = readBigEndianLong(data, r.pos, payloadEnd) == 1L
                ID_EDITION_FLAG_ORDERED -> ordered = readBigEndianLong(data, r.pos, payloadEnd) == 1L
                ID_CHAPTER_ATOM -> if (budget.remaining > 0) atoms += parseChapterAtom(data, r.pos, payloadEnd, budget)
            }
            r.pos = payloadEnd
        }
        return EditionScan(hidden, isDefault, ordered, atoms)
    }

    private fun parseChapterAtom(data: ByteArray, start: Int, end: Int, budget: AtomBudget): AtomScan {
        budget.remaining--
        val r = EbmlReader(data, start, end)
        var startNs: Long? = null
        var endNs: Long? = null
        var hidden = false
        var enabled = true
        var hasSegmentUid = false
        val displays = mutableListOf<DisplayScan>()
        val children = mutableListOf<AtomScan>()
        while (r.pos < end) {
            val id = r.readId() ?: break
            val size = r.readSize() ?: break
            val payloadEnd = if (size == UNKNOWN_SIZE) end else minOf(end, (r.pos.toLong() + size).coerceAtMost(end.toLong()).toInt())
            when (id) {
                ID_CHAPTER_TIME_START -> startNs = readBigEndianLong(data, r.pos, payloadEnd)
                ID_CHAPTER_TIME_END -> endNs = readBigEndianLong(data, r.pos, payloadEnd)
                ID_CHAPTER_FLAG_HIDDEN -> hidden = readBigEndianLong(data, r.pos, payloadEnd) == 1L
                ID_CHAPTER_FLAG_ENABLED -> enabled = readBigEndianLong(data, r.pos, payloadEnd) != 0L
                ID_CHAPTER_SEGMENT_UID -> hasSegmentUid = true
                ID_CHAPTER_DISPLAY -> parseChapterDisplay(data, r.pos, payloadEnd)?.let { displays += it }
                ID_CHAPTER_ATOM -> if (budget.remaining > 0) children += parseChapterAtom(data, r.pos, payloadEnd, budget)
            }
            r.pos = payloadEnd
        }
        return AtomScan(startNs, endNs, hidden || !enabled || hasSegmentUid, orderDisplayTitles(displays), children)
    }

    /**
     * Emits usable atoms (and, recursively, their children) with resolved ends:
     * `ChapterTimeEnd ?: next sibling's start ?: parent's end ?: null`. A skipped atom
     * (hidden, disabled, or pointing into another segment) takes its children with it.
     */
    private fun flattenAtoms(
        atoms: List<AtomScan>,
        depth: Int,
        parentEndSecs: Double?,
        completeBoundary: Boolean,
        out: MutableList<Chapter>,
    ) {
        val usable = atoms
            .filter { !it.skip && it.startNs != null && it.startNs >= 0L }
            .sortedBy { it.startNs!! }
        for ((i, atom) in usable.withIndex()) {
            val startSecs = atom.startNs!! / 1_000_000_000.0
            val hasExplicitEnd = atom.endNs != null
            val endSecs: Double? = if (hasExplicitEnd) {
                // Preserve explicit ChapterTimeEnd verbatim (including zero-length/malformed)
                // so a 0s bookmark never silently expands into the next chapter's start.
                atom.endNs!! / 1_000_000_000.0
            } else if (completeBoundary) {
                var nextSiblingStart: Double? = null
                for (j in i + 1 until usable.size) {
                    val s = usable[j].startNs!! / 1_000_000_000.0
                    if (s > startSecs) {
                        nextSiblingStart = s
                        break
                    }
                }
                val parentEnd = parentEndSecs?.takeIf { it > startSecs }
                nextSiblingStart ?: parentEnd
            } else {
                null
            }
            out += Chapter(
                startSecs = startSecs,
                endSecs = endSecs,
                titles = atom.titles.toList(),
                depth = depth,
                hasExplicitEnd = hasExplicitEnd,
                completeBoundary = completeBoundary,
            )
            if (atom.children.isNotEmpty()) {
                flattenAtoms(atom.children, depth + 1, endSecs?.takeIf { it > startSecs }, completeBoundary, out)
            }
        }
    }

    /** One `ChapterDisplay`: its string plus the languages it declares (empty = unspecified). */
    internal data class DisplayScan(val title: String, val languages: List<String>)

    /**
     * `ChapLanguage` (ISO 639-2) and `ChapLanguageIETF` (BCP 47) may each repeat; when any IETF
     * tag is present it wins over every legacy code, as the Matroska spec says. `ChapCountry`
     * is read past but never decides anything.
     */
    private fun parseChapterDisplay(data: ByteArray, start: Int, end: Int): DisplayScan? {
        val r = EbmlReader(data, start, end)
        var title: String? = null
        val legacy = mutableListOf<String>()
        val ietf = mutableListOf<String>()
        while (r.pos < end) {
            val id = r.readId() ?: break
            val size = r.readSize() ?: break
            if (size < 0) break
            val payloadEnd = minOf(end, (r.pos.toLong() + size).coerceAtMost(end.toLong()).toInt())
            if (payloadEnd > r.pos) {
                val text = { String(data, r.pos, payloadEnd - r.pos, StandardCharsets.UTF_8).trim().trimEnd('\u0000') }
                when (id) {
                    ID_CHAP_STRING -> if (title == null) text().takeIf { it.isNotEmpty() }?.let { title = it }
                    ID_CHAP_LANGUAGE -> text().takeIf { it.isNotEmpty() }?.let { legacy += it }
                    ID_CHAP_LANGUAGE_IETF -> text().takeIf { it.isNotEmpty() }?.let { ietf += it }
                    ID_CHAP_COUNTRY -> Unit
                }
            }
            r.pos = payloadEnd
        }
        val t = title ?: return null
        return DisplayScan(t, ietf.ifEmpty { legacy })
    }

    /**
     * 0 explicit English (`eng`, `en`, `en-*`), 1 unspecified (the spec's implied `eng`),
     * 2 undetermined / multiple / no content (`und`, `mul`, `zxx`), 3 any other language.
     */
    internal fun displayLanguageRank(languages: List<String>): Int {
        if (languages.isEmpty()) return 1
        return languages.minOf { raw ->
            val tag = raw.trim().lowercase(Locale.ROOT).replace('_', '-')
            val primary = tag.substringBefore('-')
            when {
                primary == "eng" || primary == "en" -> 0
                primary == "und" || primary == "mul" || primary == "zxx" -> 2
                else -> 3
            }
        }
    }

    /**
     * The best display's title first (English, then unlabelled, then undetermined, then the
     * file's own first), with every other language's title kept after it so credits and
     * intro/recap matching still see all of them.
     */
    internal fun orderDisplayTitles(displays: List<DisplayScan>): List<String> {
        val ordered = displays.withIndex()
            .sortedWith(compareBy<IndexedValue<DisplayScan>> { displayLanguageRank(it.value.languages) }.thenBy { it.index })
            .map { it.value.title }
        return ordered.distinct()
    }

    private fun fetchRange(
        url: String,
        callFactory: Call.Factory,
        from: Long,
        to: Long,
        onCallCreated: ((Call) -> Unit)? = null,
    ): ByteArray? = runCatching {
        val req = Request.Builder()
            .url(url)
            .header("Range", "bytes=$from-$to")
            .get()
            .build()
        val call = callFactory.newCall(req)
        onCallCreated?.invoke(call)
        call.execute().use { resp ->
            if (!resp.isSuccessful && resp.code != 206) return null
            // If server ignored Range on a non-zero offset (returned 200), or returned a
            // different byte range than requested, do not parse mismatched bytes.
            if (from > 0L) {
                if (resp.code != 206) return null
                val contentRange = resp.header("Content-Range")?.trim()
                if (contentRange == null || !contentRange.startsWith("bytes $from-", ignoreCase = true)) {
                    return null
                }
            }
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
