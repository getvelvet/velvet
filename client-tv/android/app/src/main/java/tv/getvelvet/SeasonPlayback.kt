package tv.getvelvet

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

    fun attach(root: JSONObject) {
        val plan = root.optJSONObject("season_plan") ?: return
        val sources = plan.optJSONArray("sources") ?: return
        val candidates = root.optJSONArray("candidates") ?: return
        val primary = root.optJSONObject("auto_play")
        val pin = remembered(root)
        for (i in 0 until sources.length()) {
            val source = sources.optJSONObject(i) ?: continue
            val index = source.intOrNull("index") ?: continue
            val candidate = candidates.optJSONObject(index) ?: continue
            source.str("line")?.let { candidate.put("season_line", it) }
            if (!candidate.isNull("direct_url")) continue
            source.str("choice")?.let { key ->
                candidate.put("season_choice", key)
                source.str("pick_id")?.let { candidate.put("season_pick", it) }
                if (pin != null && source.opt("remembered") == true) {
                    candidate.put("season_pin", pin.id)
                        .put("season_revision", pin.revision).put("season_work", pin.work)
                }
            }
            // An automatic pick is always the first scored candidate. Do not
            // transfer its token to a different item with a similar label.
            if (index == 0 && primary != null && primary.str("id") == candidate.str("id") &&
                primary.str("info_hash") == candidate.str("info_hash") &&
                primary.str("debrid_provider") == candidate.str("debrid_provider") &&
                primary.intOrNull("file_idx") == candidate.intOrNull("file_idx") &&
                primary.str("filename") == candidate.str("filename") && primary.isNull("direct_url")
            ) root.put("auto_play", candidate)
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
