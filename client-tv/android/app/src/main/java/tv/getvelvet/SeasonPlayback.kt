package tv.getvelvet

import org.json.JSONArray
import org.json.JSONObject

/** Attach sparse Brain evidence by response position. Keep the opaque choice
 * with the original candidate off the render thread, out of Zig commands. */
internal object SeasonPlayback {
    data class Remembered(val work: Long, val id: Long, val revision: Long) {
        fun clearBody(): JSONObject = JSONObject().put("cut", "default").put(
            "expected", JSONObject().put("pin_id", id).put("revision", revision),
        )
    }

    fun remembered(root: JSONObject): Remembered? {
        val plan = root.optJSONObject("season_plan") ?: return null
        val pin = plan.optJSONObject("remembered") ?: return null
        val work = plan.pinInteger("work_id")?.takeIf { it > 0 } ?: return null
        val id = pin.pinInteger("pin_id")?.takeIf { it > 0 } ?: return null
        val revision = pin.pinInteger("revision")?.takeIf { it >= 0 } ?: return null
        return Remembered(work, id, revision)
    }

    // Radar or a remembered choice can promote any ranked row. Supplier IDs may repeat, and
    // two rows can name the same file, so only an unambiguous full identity can carry a token.
    private fun primaryIndex(primary: JSONObject, candidates: JSONArray): Int? {
        if (!primary.isNull("direct_url")) return null
        val required = listOf("id", "debrid_provider", "info_hash")
        if (required.any { (primary.opt(it) as? String).isNullOrBlank() }) return null
        if (primary.isNull("file_idx")) {
            if ((primary.opt("filename") as? String).isNullOrBlank()) return null
        } else if (primary.pinInteger("file_idx")?.let { it in 0..0xffff_ffffL } != true) return null
        val fields = required + listOf("provider", "file_idx", "filename", "size_bytes")
        return (0 until candidates.length()).singleOrNull { index ->
            val row = candidates.optJSONObject(index) ?: return@singleOrNull false
            row.isNull("direct_url") && fields.all { key -> row.opt(key) == primary.opt(key) }
        }
    }

    fun attach(root: JSONObject) {
        val plan = root.optJSONObject("season_plan") ?: return
        val sources = plan.optJSONArray("sources") ?: return
        val candidates = root.optJSONArray("candidates") ?: return
        val primary = root.optJSONObject("auto_play")
        val primaryIndex = primary?.let { primaryIndex(it, candidates) }
        val pin = remembered(root)
        for (i in 0 until sources.length()) {
            val source = sources.optJSONObject(i) ?: continue
            val index = source.pinInteger("index")?.takeIf { it in 0L until candidates.length().toLong() }?.toInt() ?: continue
            val candidate = candidates.optJSONObject(index) ?: continue
            attachSource(candidate, source, pin)
            // Preserve the Brain's eligibility, score and manual order. Only copy season evidence.
            if (index == primaryIndex) attachSource(primary, source, pin)
        }
    }

    private fun attachSource(candidate: JSONObject, source: JSONObject, pin: Remembered?) {
        source.str("line")?.let { candidate.put("season_line", it) }
        if (!candidate.isNull("direct_url")) return
        source.str("choice")?.let { key ->
            candidate.put("season_choice", key)
            source.str("pick_id")?.let { candidate.put("season_pick", it) }
            if (pin != null && source.opt("remembered") == true) {
                candidate.put("season_pin", pin.id)
                    .put("season_revision", pin.revision).put("season_work", pin.work)
            }
        }
    }

    fun bound(candidate: JSONObject): Boolean =
        candidate.str("season_choice") != null && candidate.pinInteger("season_pin") != null

    fun acknowledged(candidate: JSONObject, reply: JSONObject, context: PlayContext): Boolean {
        val hit = reply.optJSONObject("pin_hit") ?: return false
        val spec = hit.optJSONObject("pin") ?: return false
        val file = hit.optJSONObject("file") ?: return false
        val unit = hit.optJSONObject("unit") ?: return false
        val play = reply.str("playback_id") ?: return false
        val key = PinFileKey.automatic(candidate) ?: return false
        return reply.str("pin_playback_id")?.replace("-", "") == play &&
            spec.pinInteger("work_id") == candidate.pinInteger("season_work") &&
            spec.pinInteger("pin_id") == candidate.pinInteger("season_pin") &&
            spec.pinInteger("revision") == candidate.pinInteger("season_revision") &&
            spec.str("cut") == "default" && spec.str("provider_id") == key.supplier &&
            spec.str("info_hash") == key.hash && unit.str("unit_kind") == "episode" &&
            unit.intOrNull("unit") == context.episode &&
            (if (context.isNativeWork) unit.isNull("season_num") else unit.intOrNull("season_num") == context.season) &&
            key.matches(file)
    }
}
