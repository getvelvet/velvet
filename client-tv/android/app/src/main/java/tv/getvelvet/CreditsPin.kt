package tv.getvelvet

import android.os.SystemClock
import java.time.Instant
import org.json.JSONObject

/** A native work's unit is relative to that work. The tray's season is a spine index. */
internal data class PinTarget(val work: Long, val episode: Int, val media: String, val season: Int) {
    fun unit() = JSONObject().put("unit_kind", "episode").put("season_num", JSONObject.NULL).put("unit", episode)

    companion object {
        fun from(context: PlayContext): PinTarget? {
            val media = context.effectiveWireMediaId
            val work = context.effectiveWireWorkId ?: return null
            if (context.effectiveWireKind == "movie" ||
                (media != "work:$work" && !(media.startsWith("al:") && (media.substringAfter(':').toLongOrNull() ?: 0) > 0))
            ) return null
            return PinTarget(work, context.episode?.takeIf { it > 0 } ?: return null, media, context.season ?: return null)
        }
    }
}

private fun JSONObject.integer(key: String): Long? = when (val value = opt(key)) {
    is Int -> value.toLong()
    is Long -> value
    else -> null
}

private fun normalizedPath(raw: String): String? {
    if (raw.toByteArray().size > 1024 || raw.any { it.isISOControl() }) return null
    val parts = raw.replace('\\', '/').split('/').dropWhile { it.isEmpty() || it == "." }
    if (parts.isEmpty() || parts.any { it.isEmpty() || it == "." || it == ".." }) return null
    return parts.joinToString("/")
}

/** Scraper names, basenames of nested files and pack sizes cannot identify a pinned file. */
internal data class PinFileKey(val supplier: String, val hash: String, val index: Long, val path: String, val bytes: Long) {
    companion object {
        private val hashPattern = Regex("[a-f0-9]{40}")

        fun automatic(candidate: JSONObject): PinFileKey? {
            if (!candidate.isNull("direct_url") || candidate.opt("cached") != true ||
                (candidate.integer("score") ?: 0) <= 0 || (candidate.has("veto") && candidate.integer("veto") != 0L)
            ) return null
            val supplier = (candidate.opt("debrid_provider") as? String)?.takeIf { it.isNotBlank() } ?: return null
            val hash = (candidate.opt("info_hash") as? String)?.lowercase()?.takeIf(hashPattern::matches) ?: return null
            val index = candidate.integer("file_idx")?.takeIf { it in 0..Int.MAX_VALUE.toLong() } ?: return null
            val path = normalizedPath(candidate.opt("filename") as? String ?: return null) ?: return null
            val bytes = candidate.integer("size_bytes")?.takeIf { it > 0 } ?: return null
            return PinFileKey(supplier, hash, index, path, bytes)
        }
    }
}

internal data class PinScope(
    val playbackId: String,
    val queueGeneration: Int,
    val resolveId: Long,
    val target: PinTarget,
    val file: PinFileKey,
) {
    fun matches(hit: JSONObject?): Boolean {
        val pin = hit?.optJSONObject("pin") ?: return false
        val unit = hit.optJSONObject("unit") ?: return false
        val selected = hit.optJSONObject("file") ?: return false
        return pin.integer("work_id") == target.work && pin.opt("cut") == "default" &&
            pin.opt("provider_id") == file.supplier && pin.opt("info_hash") == file.hash &&
            unit.opt("unit_kind") == "episode" && unit.isNull("season_num") && unit.integer("unit") == target.episode.toLong() &&
            selected.opt("state") == "verified" && selected.integer("file_idx") == file.index &&
            selected.opt("file_path") == file.path && selected.integer("byte_length") == file.bytes
    }
}

/** Only the handle and exact identity survive the stage response. Never retain either supplier URL. */
internal class CreditsPin private constructor(
    val scope: PinScope,
    private val handle: String,
    private val pinId: Long,
    private val revision: Long,
    private val deadline: Instant,
    private val startedMs: Long,
    private val lease: PlaybackLease?,
) {
    fun remainingMs(now: Instant = Instant.now(), elapsed: Long = SystemClock.elapsedRealtime()): Long =
        minOf(deadline.toEpochMilli() - now.toEpochMilli(), 30_000 - (elapsed - startedMs))

    fun release(send: (JSONObject) -> Unit) = lease?.release(send)

    fun confirmation(): JSONObject = with(scope.file) {
        val selection = JSONObject().put("pin_id", pinId).put("revision", revision).put("info_hash", hash)
            .put("file_idx", index).put("file_path", path).put("byte_length", bytes)
        JSONObject().put("stage_id", handle).put("work_id", scope.target.work)
            .put("target", scope.target.unit()).put("selection", selection)
    }

    /** LAN ignition is a different URL. Only the committed direct link owns these headers. */
    fun headers(response: JSONObject, url: String): okhttp3.Headers? = runCatching {
        val result = okhttp3.Headers.Builder()
        if (url == response.opt("direct_url") && !response.isNull("headers")) {
            val pairs = response.getJSONArray("headers")
            for (i in 0 until pairs.length()) {
                val pair = pairs.getJSONArray(i)
                require(pair.length() == 2)
                val name = pair.get(0) as String
                require(name.lowercase() !in setOf("host", "content-length", "transfer-encoding", "range", "connection"))
                result.add(name, pair.get(1) as String)
            }
        }
        result.build()
    }.getOrNull()

    fun acknowledged(response: JSONObject): Boolean {
        val hit = response.optJSONObject("pin_hit") ?: return false
        val pin = hit.optJSONObject("pin") ?: return false
        return scope.matches(hit) && pin.integer("pin_id") == pinId && pin.integer("revision") == revision &&
            (response.opt("playback_id") as? String)?.isNotBlank() == true &&
            (lease == null || PlaybackLease.fromResponse(response)?.id?.let { it != lease.id } == true)
    }

    companion object {
        fun read(scope: PinScope, response: JSONObject, startedMs: Long, now: Instant = Instant.now()): CreditsPin? {
            val handle = (response.opt("stage_id") as? String)?.takeIf { it.isNotBlank() } ?: return null
            val hit = response.optJSONObject("pin_hit") ?: return null
            if (!scope.matches(hit)) return null
            val pin = hit.getJSONObject("pin")
            val id = pin.integer("pin_id")?.takeIf { it > 0 } ?: return null
            val revision = pin.integer("revision")?.takeIf { it >= 0 } ?: return null
            val primary = response.optJSONObject("primary") ?: return null
            if (primary.opt("provider_id") != scope.file.supplier ||
                !BrainUrls.isHttp(primary.opt("direct_url") as? String ?: return null)
            ) return null
            val resolved = runCatching { Instant.parse(response.getString("resolved_at")) }.getOrNull() ?: return null
            if (resolved > now || resolved <= now.minusSeconds(30)) return null
            var deadline = resolved.plusSeconds(30)
            if (!primary.isNull("expires_at")) {
                val expiry = runCatching { Instant.parse(primary.getString("expires_at")) }.getOrNull() ?: return null
                deadline = minOf(deadline, expiry)
            }
            if (deadline <= now) return null
            return CreditsPin(scope, handle, id, revision, deadline, startedMs, PlaybackLease.fromResponse(response))
                .takeIf { it.remainingMs(now) > 0 }
        }
    }
}
