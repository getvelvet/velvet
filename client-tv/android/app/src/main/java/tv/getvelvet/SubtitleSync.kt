package tv.getvelvet

import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import org.json.JSONObject
import kotlin.math.abs

/**
 * Cue-Clock subtitle auto-sync, client half (Wave 2A contract §4). Pure and JVM-testable: the
 * sidecar URL choice, the `GET /api/v1/subtitles/sync` status, the Projectionist Rail copy and
 * the `sync_timing` decoration of the tracks JSON.
 *
 * A sync id is a capability: it is never logged, and neither is any URL that carries it.
 */
object SubtitleSync {
    const val TIMED_COPY = "Timed to this file"
    const val ORIGINAL_COPY = "Original timing"

    /** Below this the correction is noise, so the copy carries no number. */
    const val MIN_SHOWN_OFFSET_MS = 50L

    /** Status polls per synced attach, about [POLL_INTERVAL_MS] apart. */
    const val MAX_POLLS = 40
    const val POLL_INTERVAL_MS = 1_000L

    /** A busy Brain keeps the question open, so ask on past the first 22 tries, but rarely. */
    fun pollDelayMs(tries: Int): Long = if (tries < 22) POLL_INTERVAL_MS else 10 * POLL_INTERVAL_MS

    /** A lease whose timing is refused is asked about again, but not for ever. */
    const val MAX_REFUSALS = 3

    /** The Brain no longer stands by this timing (or never did): not an outage worth retrying. */
    internal fun refusesTiming(error: Throwable?): Boolean =
        error is BrainHttpFailure && (error.status == 404 || error.status == 410)

    private const val EN_DASH = '–'

    enum class State(val wire: String) {
        PENDING("pending"),
        TIMED("timed"),
        UNCHANGED("unchanged"),
        UNAVAILABLE("unavailable"),
        ;

        companion object {
            fun fromWire(raw: String?): State? = entries.firstOrNull { it.wire == raw }
        }
    }

    data class Status(val state: State, val offsetMs: Long? = null, val fromFpsMilli: Int? = null, val variant: String? = null)

    /**
     * A synced sidecar finished loading after its status poll had already given up (the
     * upstream subtitle download can outlast [MAX_POLLS]): its decision is frozen now, so it
     * earns one more status cycle, but only while it is still the active synced track, the
     * viewer has not switched to original timing, nothing has been decided yet, and its timing
     * has not been refused [MAX_REFUSALS] times over.
     */
    fun reasksAfterLoad(
        loadedSyncId: String?,
        activeSyncId: String?,
        pollingSyncId: String?,
        pollFinished: Boolean,
        status: Status?,
        original: Boolean,
        refusals: Int,
    ): Boolean =
        loadedSyncId != null && pollingSyncId == null && pollFinished && !original &&
            refusals <= MAX_REFUSALS && loadedSyncId == activeSyncId && (status == null || status.state == State.PENDING)

    /** `{"available":…,"original":…}` under the tracks JSON's top-level `sync_timing`. */
    data class Timing(val available: Boolean, val original: Boolean) {
        companion object {
            val NONE = Timing(available = false, original = false)
        }
    }

    /**
     * The inventory row for the embedded track on screen. A container track number is an identity:
     * known, it alone decides, and no other track in the same language stands in for it. Without
     * one the language has to single a row out, and a track untagged on either side matches any.
     */
    fun embeddedRow(rows: List<JSONObject>, trackNumber: Int?, lang: String): JSONObject? {
        val timed = rows.filter { it.str("origin") == "embedded" && isValidSyncId(it.str("sync_id")) }
        if (trackNumber != null) return timed.singleOrNull { it.optInt("track_idx", -1) == trackNumber }
        val wanted = TrackCatalog.baseLanguage(lang)
        return timed.singleOrNull {
            val tagged = TrackCatalog.baseLanguage(it.str("lang"))
            wanted == null || tagged == null || tagged == wanted
        }
    }

    /** Lease ids are opaque; anything else is dropped rather than put into a URL. */
    fun isValidSyncId(raw: String?): Boolean =
        raw != null && raw.length in 8..128 &&
            raw.all { it in '0'..'9' || it in 'a'..'z' || it in 'A'..'Z' || it == '-' || it == '_' }

    /** The sidecar to attach: `url?sync=<id>` unless there is no lease or the viewer chose original timing, plus optional `companion=auto`. */
    fun sidecarUrl(
        url: String,
        syncId: String?,
        originalTiming: Boolean,
        companionAuto: Boolean = false,
    ): String {
        val addSync = syncId != null && !originalTiming
        if (!addSync && !companionAuto) return url
        val parsed = url.toHttpUrlOrNull() ?: return url
        val builder = parsed.newBuilder()
        if (addSync) builder.setQueryParameter("sync", syncId)
        if (companionAuto) builder.setQueryParameter("companion", "auto")
        return builder.build().toString()
    }

    /**
     * Session memory key for "original timing" on the playing file: the release (hash + file
     * index), else its served filename, else the stream path. Held in memory only.
     */
    fun fileKey(infoHash: String?, fileIdx: Int?, releaseFilename: String?, url: String): String {
        val hash = infoHash?.trim()?.lowercase()?.takeIf { it.isNotEmpty() }
        if (hash != null) return "h:$hash:${fileIdx ?: -1}"
        val name = releaseFilename?.trim()?.takeIf { it.isNotEmpty() }
        if (name != null) return "f:$name"
        return "u:" + url.substringBefore('#').substringBefore('?')
    }

    /** Parses the status body; null for an unknown state. Offset and fps only mean something when `timed`. */
    fun parseStatus(json: JSONObject): Status? {
        val state = State.fromWire(json.str("state")) ?: return null
        if (state != State.TIMED) return Status(state)
        return Status(
            state,
            variant = json.str("variant")?.takeIf(::isValidSyncId),
            offsetMs = json.longOrNull("offset_ms"),
            fromFpsMilli = json.intOrNull("from_fps_milli")?.takeIf { it > 0 },
        )
    }

    /** `+1.4s` / `–0.8s`: seconds, one decimal, U+2013 EN DASH for negatives. */
    fun formatOffset(offsetMs: Long): String {
        val tenths = (abs(offsetMs) + 50L) / 100L
        val sign = if (offsetMs < 0) EN_DASH.toString() else "+"
        return "$sign${tenths / 10}.${tenths % 10}s"
    }

    /** 23976 → `23.976`, 24000 → `24`, 25000 → `25`, 29970 → `29.97`. */
    fun formatFps(fpsMilli: Int): String {
        val whole = fpsMilli / 1000
        val frac = fpsMilli % 1000
        if (frac == 0) return whole.toString()
        return "$whole." + frac.toString().padStart(3, '0').trimEnd('0')
    }

    /**
     * The active external track's detail line, or null to leave today's detail untouched
     * (pending, unchanged, unavailable, unknown, or no lease).
     */
    fun timingCopy(status: Status?, original: Boolean): String? {
        if (original) return ORIGINAL_COPY
        if (status?.state != State.TIMED) return null
        val fps = status.fromFpsMilli
        if (fps != null && fps > 0) return "$TIMED_COPY · from ${formatFps(fps)} fps"
        val offset = status.offsetMs
        if (offset == null || abs(offset) < MIN_SHOWN_OFFSET_MS) return TIMED_COPY
        return "$TIMED_COPY · ${formatOffset(offset)}"
    }

    /**
     * Applies the copy and `sync_timing` to a built catalog. [activeExternalId] is the selected
     * external track's catalog id; [hasLease] says whether it has a sync id at all, so "original
     * timing" is only offered where timing to the file is possible.
     */
    fun decorate(
        catalog: TrackCatalog.BuiltCatalog,
        activeExternalId: String?,
        hasLease: Boolean,
        status: Status?,
        originalChosen: Boolean,
    ): TrackCatalog.BuiltCatalog {
        val original = activeExternalId != null && hasLease && originalChosen
        val copy = if (activeExternalId != null && hasLease) timingCopy(status, original) else null
        if (copy == null) return catalog.copy(syncTiming = Timing.NONE)
        return catalog.copy(
            subtitleTracks = catalog.subtitleTracks.map {
                if (it.id == activeExternalId) it.copy(detail = copy) else it
            },
            syncTiming = Timing(available = true, original = original),
        )
    }
}
