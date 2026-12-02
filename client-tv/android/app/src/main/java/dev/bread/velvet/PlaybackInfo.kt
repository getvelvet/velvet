package dev.bread.velvet

import org.json.JSONArray
import org.json.JSONObject
import kotlin.math.roundToLong

/**
 * Pure builder for `nativeSetPlaybackInfoJson` (Wave 2A contract §1): the playing item's chapter
 * list (movies and episodes alike) and its Print. No Android types, so it runs in JVM tests.
 *
 * ```
 * {"chapters":[{"start":0.0,"title":"Prologue"},...],"print":"4K · DV · ..."|null,"print_verified":bool}
 * ```
 */
object PlaybackInfoPayloads {
    /** The engine never receives more than this many chapters. */
    const val MAX_CHAPTERS = 128

    /** A start within this many seconds of the previous kept start is the same chapter. */
    const val DEDUPE_WINDOW_SECS = 0.5

    /** Display clamps at 48 characters; this only bounds a hostile container's payload. */
    private const val MAX_TITLE_CHARS = 256

    data class Chapter(val startSecs: Double, val title: String)

    /** Sent at every playback start, stop and item change, before anything is known. */
    val RESET_JSON: String = build(emptyList(), print = null, printVerified = false)

    /**
     * Engine chapters from the MKV reader's list (hidden/disabled atoms are already gone):
     * ascending by start, starts within [DEDUPE_WINDOW_SECS] of the previous kept start dropped,
     * at most [MAX_CHAPTERS], each titled by the first entry of its display list (the reader puts
     * English first), with generic foreign labels normalized ([normalizeGenericChapterTitle]).
     */
    fun chapters(raw: List<MkvChapterReader.Chapter>): List<Chapter> {
        val sorted = raw
            .filter { it.startSecs.isFinite() && it.startSecs >= 0.0 }
            .sortedWith(compareBy<MkvChapterReader.Chapter> { it.startSecs }.thenBy { it.depth })
        val out = ArrayList<Chapter>(minOf(sorted.size, MAX_CHAPTERS))
        var lastKept = Double.NEGATIVE_INFINITY
        for (ch in sorted) {
            if (out.size >= MAX_CHAPTERS) break
            if (ch.startSecs - lastKept < DEDUPE_WINDOW_SECS) continue
            out += Chapter(ch.startSecs, normalizeGenericChapterTitle(clampTitle(ch.titles.firstOrNull().orEmpty())))
            lastKept = ch.startSecs
        }
        return out
    }

    /** The Print as the engine may render it, or null when there is none. */
    fun cleanPrint(raw: String?): String? = TrackCatalog.sanitizeForEngine(raw).takeIf { it.isNotEmpty() }

    /** `why & 1`: the Print was read from the file rather than the release name. */
    fun printVerified(why: Long?): Boolean = why != null && (why and 1L) == 1L

    /**
     * The engine's playback-state badge (contract §5: the *paused* OSD carries the Print).
     * While the film plays the route badge stays, because it names what actually reaches the
     * room (an optical downmix, say) and the Print names the file. A track note shown for 3 s
     * after cycling ([shown] differs from [routeBadge]) also wins.
     */
    fun osdBadge(print: String?, media: Boolean, paused: Boolean, routeBadge: String, shown: String): String =
        if (print != null && media && paused && shown == routeBadge) print else shown

    fun build(chapters: List<Chapter>, print: String?, printVerified: Boolean): String {
        val list = JSONArray()
        for (c in chapters.take(MAX_CHAPTERS)) {
            list.put(JSONObject().put("start", millis(c.startSecs)).put("title", c.title))
        }
        val shown = cleanPrint(print)
        return JSONObject()
            .put("chapters", list)
            .put("print", shown ?: JSONObject.NULL)
            .put("print_verified", shown != null && printVerified)
            .toString()
    }

    /** "Capitolo 5", "Chapitre 05", "Kapitel 5", "Глава 5", "Ch. 04", "第5章" … */
    private val GENERIC_CHAPTER = Regex(
        "^(?:chapter|chap|ch|capitolo|cap|chapitre|kapitel|kap|kapitola|kapittel|cap[ií]tulo|hoofdstuk|" +
            "rozdzia[łl]|глава|розділ|luku|fejezet|b[öo]l[üu]m|chương|κεφάλαιο|チャプター|챕터|章节|章節)" +
            "[\\s.:#_-]*0*(\\d{1,4})$",
        setOf(RegexOption.IGNORE_CASE),
    )
    private val CJK_ORDINAL_CHAPTER = Regex("^第\\s*0*(\\d{1,4})\\s*[章节節話话]$")

    /** "00:05:00.000", "5:00", "01:02:03,250": a container's placeholder, not a name. */
    private val TIMESTAMP_TITLE = Regex("^\\d{1,2}:\\d{2}(?::\\d{2})?(?:[.,]\\d{1,9})?$")

    /**
     * Muxers and rippers label chapters in the source's language ("Capitolo 5", "Kapitel 05")
     * or with the chapter's own timestamp. Both carry no name, so the first becomes the English
     * "Chapter N" the engine already treats as generic and the second becomes empty; real names
     * pass through untouched.
     */
    fun normalizeGenericChapterTitle(raw: String): String {
        val t = raw.trim()
        if (t.isEmpty()) return ""
        if (TIMESTAMP_TITLE.matches(t)) return ""
        val n = (GENERIC_CHAPTER.matchEntire(t) ?: CJK_ORDINAL_CHAPTER.matchEntire(t))
            ?.groupValues?.get(1)?.toIntOrNull()
            ?: return raw
        return "Chapter $n"
    }

    private fun millis(secs: Double): Double = (secs * 1000.0).roundToLong() / 1000.0

    private fun clampTitle(raw: String): String {
        if (raw.length <= MAX_TITLE_CHARS) return raw
        var end = MAX_TITLE_CHARS
        if (Character.isHighSurrogate(raw[end - 1])) end--
        return raw.substring(0, end)
    }
}
