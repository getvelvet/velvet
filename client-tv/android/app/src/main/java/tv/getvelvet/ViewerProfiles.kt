package tv.getvelvet

import okhttp3.Request
import org.json.JSONArray
import org.json.JSONObject
import java.security.MessageDigest

/**
 * One uninterrupted stay on a viewer. Compare by reference when delivering async results:
 * returning to the same profile after a switch must not revive its old requests. A null
 * profile id means a verified pre-profiles Brain, never an unverified or failed lookup.
 */
internal class ViewerScope(
    val baseUrl: String,
    val fingerprint: String,
    val deviceId: String,
    val profileId: String?,
) {
    val guest get() = profileId == "guest"
    val viewerId get() = profileId ?: HOUSEHOLD

    // Neither a 32-bit URL hash nor a profile name is a safe namespace for personal data.
    val cacheKey: String? = if (guest) null else {
        val key = listOf(baseUrl, fingerprint, deviceId, profileId.orEmpty()).joinToString("\u0000")
        BrainIdentity.encodeHex(MessageDigest.getInstance("SHA-256").digest(key.toByteArray()))
    }

    /** Only for the private, no-redirect API client. Never install an interceptor on shared HTTP. */
    fun bind(request: Request): Request {
        val id = profileId ?: return request
        val prefix = "$baseUrl/api/v1/"
        val url = request.url.toString()
        if (!url.startsWith(prefix)) return request
        val route = url.substring(prefix.length).substringBefore('?')
        if (route !in PERSONAL_ROUTES && PERSONAL_PREFIXES.none { route.startsWith(it) }) return request
        // Episode timing data is shared, even when under a personalized catalog route.
        if (route.endsWith("/segments") || route.endsWith("/timeline")) return request
        return request.newBuilder()
            .header("X-Velvet-Device", deviceId)
            .header("X-Velvet-Profile", id)
            .build()
    }

    companion object {
        const val HOUSEHOLD = "household"

        private val PERSONAL_ROUTES = setOf(
            "home", "search", "recall", "playback/prefs", "saved", "watched", "progress",
            "radar", "profiles/select", "streams/resolve", "streams/play", "playback/outcome",
        )
        private val PERSONAL_PREFIXES = listOf(
            "feed/", "media/", "connections/", "series/", "works/", "history/", "pins/",
        )

        /** Preserve opaque id spelling, including legacy names. Refuse unsafe header values. */
        fun id(raw: Any?): String? = (raw as? String)?.takeIf {
            it.length in 1..128 && it.trim() == it && it.all { ch -> ch in ' '..'~' }
        }
    }
}

/** Keep avatar, policy and provider details out of the engine's compact history-action payloads. */
internal class ViewerProfiles private constructor(
    val activeId: String,
    private val defaultId: String,
    private val rows: JSONArray,
) {
    fun engineJson(reset: Boolean): String = JSONObject()
        .put("action", "profiles").put("ok", true)
        .put("profiles", rows).put("active_id", activeId).put("default_id", defaultId)
        .apply { if (reset) put("reset", true) }.toString()

    companion object {
        private const val MAX_ROWS = 18 // Everyone, 16 saved viewers, Guest

        fun parse(raw: String): ViewerProfiles {
            val body = JSONObject(raw)
            require(body.opt("ok") != false)
            val active = requireNotNull(ViewerScope.id(body.opt("active_id")))
            val default = requireNotNull(ViewerScope.id(body.opt("default_id")))
            val profiles = body.getJSONArray("profiles")
            // Validate the engine's wire limits before admitting a new scope. The shell and
            // renderer must agree on the same active row, even on a malformed response.
            require(profiles.length() in 1..MAX_ROWS)
            val ids = mutableSetOf<String>()
            val rows = JSONArray()
            for (i in 0 until profiles.length()) {
                val row = profiles.getJSONObject(i)
                val id = requireNotNull(ViewerScope.id(row.opt("id")))
                val name = requireNotNull(row.opt("name") as? String)
                require(ids.add(id) && name.toByteArray().size in 1..160)
                rows.put(JSONObject().put("id", id).put("name", name))
            }
            // A temporary Tonight viewer has no stored profile. Keep its exact id pickable as
            // the current row so the engine never mistakes it for the household.
            if (active !in ids) {
                val name = active.removePrefix("viewer:")
                require(active.startsWith("viewer:") && name.isNotEmpty())
                if (rows.length() == MAX_ROWS) {
                    // Reserve a slot for the active temporary viewer. Keep both built-ins
                    // and the room default. The full list returns on the next selection.
                    val lastNamed = (rows.length() - 1 downTo 0).first {
                        val id = rows.getJSONObject(it).getString("id")
                        id.startsWith("profile:") && id != default
                    }
                    rows.remove(lastNamed)
                }
                rows.put(JSONObject().put("id", active).put("name", name))
            }
            return ViewerProfiles(active, default, rows)
        }

        fun failure(confirmStop: Boolean = false, reset: Boolean = false): String =
            JSONObject().put("action", "profiles").put("ok", false).apply {
                if (confirmStop) put("confirm_stop", true)
                if (reset) put("reset", true)
            }.toString()
    }
}

internal object ReleaseRadar {
    val modes = setOf("copy", "season", "stop", "dismiss")

    fun parse(raw: String, mutation: EngineCommand.SetRadar? = null): String {
        val body = JSONObject(raw)
        require(body.opt("ok") != false)
        val items = body.getJSONArray("items")
        require(items.length() <= 256)
        val rows = JSONArray()
        for (i in 0 until items.length()) {
            val item = items.getJSONObject(i)
            val id = requireNotNull(item.opt("media_id") as? String)
            val mode = requireNotNull(item.opt("mode") as? String)
            val summary = item.opt("summary") as? String ?: ""
            val season = item.intOrNull("season")
            require(id.toByteArray().size in 1..256 && mode in modes && summary.toByteArray().size <= 320)
            require(season == null || season in 0..65535)
            rows.put(
                JSONObject().put("media_id", id)
                    .put("mode", mode)
                    .put("summary", summary)
                    .put("newly_ready", item.optBoolean("newly_ready", false))
                    .put("season", season),
            )
        }
        return result(mutation, rows)
    }

    fun result(mutation: EngineCommand.SetRadar?, items: JSONArray? = null): String =
        JSONObject().put("action", "radar").put("ok", items != null).apply {
            if (items != null) put("items", items)
            if (mutation != null) put("media_id", mutation.mediaId).put("mode", mutation.mode)
        }.toString()
}
