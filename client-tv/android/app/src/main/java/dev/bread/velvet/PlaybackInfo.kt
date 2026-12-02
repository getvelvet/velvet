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
     * at most [MAX_CHAPTERS], each titled by the first entry of its display list (may be empty).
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
            out += Chapter(ch.startSecs, clampTitle(ch.titles.firstOrNull().orEmpty()))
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

    private fun millis(secs: Double): Double = (secs * 1000.0).roundToLong() / 1000.0

    private fun clampTitle(raw: String): String {
        if (raw.length <= MAX_TITLE_CHARS) return raw
        var end = MAX_TITLE_CHARS
        if (Character.isHighSurrogate(raw[end - 1])) end--
        return raw.substring(0, end)
    }
}
