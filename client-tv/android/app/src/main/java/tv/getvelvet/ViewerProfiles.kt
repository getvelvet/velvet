package tv.getvelvet

import okhttp3.Request
import org.json.JSONArray
import org.json.JSONObject
import java.net.URLEncoder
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
    val hasStoredProfile get() = profileId == HOUSEHOLD ||
        (profileId != null && profileId.startsWith("profile:") && profileId.length > "profile:".length)
    val canMonitor get() = hasStoredProfile
    val viewerId get() = profileId ?: HOUSEHOLD
    // Temporary viewer ids can contain the viewer's name. Only HTTP headers require ASCII.
    val profileHeader = profileId?.let { id ->
        if (id.all { it.code < 128 }) id else "utf8:" + URLEncoder.encode(id, "UTF-8").replace("+", "%20")
    }

    // Neither a 32-bit URL hash nor a profile name is a safe namespace for personal data.
    val cacheKey: String? = if (guest) null else {
        val key = listOf(baseUrl, fingerprint, deviceId, profileId.orEmpty()).joinToString("\u0000")
        BrainIdentity.encodeHex(MessageDigest.getInstance("SHA-256").digest(key.toByteArray()))
    }

    /** Only for the private, no-redirect API client. Never install an interceptor on shared HTTP. */
    fun bind(request: Request): Request {
        val id = profileHeader ?: return request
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
            "home", "discovery", "anime/discovery", "search", "recall", "playback/prefs", "saved",
            "watched", "progress", "radar", "profiles/select", "streams/resolve", "streams/play",
            "playback/outcome", "system/status", "library/facets",
        )
        private val PERSONAL_PREFIXES = listOf(
            "feed/", "media/", "connections/", "series/", "works/", "history/", "pins/",
            "library/collection/",
        )

        /** Preserve legacy names within the engine's 128-byte profile id buffer. */
        fun id(raw: Any?): String? = (raw as? String)?.takeIf {
            it.length in 1..128 && it.trim() == it && it.none(Char::isISOControl) &&
                (it.all { ch -> ch.code < 128 } ||
                    (it.startsWith("viewer:") && it.toByteArray().size <= 128 && Charsets.UTF_8.newEncoder().canEncode(it)))
        }
    }
}

/** Check both the wire identity and the uninterrupted stay on this viewer. A queued command
 * from before a switch must not become valid again when the same viewer returns. */
internal fun RemoteCommand.acceptedFor(active: ViewerScope?, receivedFor: ViewerScope? = active): Boolean =
    when (this) {
        is RemoteCommand.DeviceAudience, RemoteCommand.ProfilesChanged,
        is RemoteCommand.HouseholdPrefs, is RemoteCommand.WrestlingPrefs -> true
        else -> active != null && active === receivedFor && matches(active.viewerId)
    }

internal val RemoteCommand.isStop get() = this is RemoteCommand.Control && action == PlaybackAction.STOP

/** A room can switch before its roster request returns. Keep at most one Play for the
 * announced viewer. It can run only after that exact audience is confirmed by the Brain. */
internal class PendingRoomPlay {
    private var expected: String? = null
    private var play: RemoteCommand.PlayMedia? = null

    fun announce(target: String?, active: String?) {
        if (target != expected) play = null
        expected = target?.takeIf { it != active || expected != null }
    }

    fun hold(command: RemoteCommand): Boolean {
        val target = expected ?: return false
        if (command.isStop && command.matches(target)) play = null
        if (command !is RemoteCommand.PlayMedia) return false
        if (command.viewerId == target) play = command
        return true
    }

    fun confirm(active: ViewerScope?): RemoteCommand.PlayMedia? {
        val next = play?.takeIf { it.acceptedFor(active) }
        clear()
        return next
    }

    fun cancel() { play = null }
    fun clear() {
        expected = null
        cancel()
    }
}

internal data class ViewerPolicy(
    val matching: String,
    val audioMode: String,
    val audioLanguage: String?,
    val subtitleLanguage: String?,
    val policyRev: Long = 0L,
)

/** Keep avatar, policy and provider details out of the engine's compact history-action payloads. */
internal class ViewerProfiles private constructor(
    val activeId: String,
    private val defaultId: String,
    private val rows: JSONArray,
    val policy: ViewerPolicy?,
    val parentalPinConfigured: Boolean,
    val parentalPinLength: Int?,
    val activeRestricted: Boolean,
) {
    fun engineJson(reset: Boolean): String = JSONObject()
        .put("action", "profiles").put("ok", true)
        .put("profiles", rows).put("active_id", activeId).put("default_id", defaultId)
        .put("parental_pin_configured", parentalPinConfigured)
        .put("active_restricted", activeRestricted)
        .apply {
            if (parentalPinLength != null) put("parental_pin_length", parentalPinLength)
            if (reset) put("reset", true)
        }.toString()

    companion object {
        private const val MAX_ROWS = 18 // Everyone, 16 saved viewers, Guest

        private fun isSourcePolicyUnrestricted(policy: JSONObject?): Boolean {
            if (policy == null) return true
            if (!policy.optBoolean("allow_external_sources", true)) return false
            if (!policy.optBoolean("allow_catalog_search", true)) return false
            if (!policy.isNull("allowed_local_libraries")) return false
            if (!policy.isNull("allowed_adapter_libraries")) return false
            return true
        }

        fun parse(raw: String): ViewerProfiles {
            val body = JSONObject(raw)
            require(body.opt("ok") != false)
            val active = requireNotNull(ViewerScope.id(body.opt("active_id")))
            val default = requireNotNull(ViewerScope.id(body.opt("default_id")))
            val profiles = body.getJSONArray("profiles")
            val parentalPinConfigured = body.optBoolean("parental_pin_configured", false)
            val parentalPinLength = body.intOrNull("parental_pin_length")?.takeIf { it in 1..12 }
            val explicitActiveRestricted = if (body.has("active_restricted") && !body.isNull("active_restricted")) {
                body.optBoolean("active_restricted", false)
            } else {
                null
            }
            // Validate the engine's wire limits before admitting a new scope. The shell and
            // renderer must agree on the same active row, even on a malformed response.
            val temporary = active.startsWith("viewer:")
            if (temporary) require(active.length > "viewer:".length)
            val limit = if (temporary) MAX_ROWS + 1 else MAX_ROWS
            require(profiles.length() in 1..limit)
            val ids = mutableSetOf<String>()
            val rows = JSONArray()
            var policy: ViewerPolicy? = null
            var activeRowRestricted = false
            for (i in 0 until profiles.length()) {
                val row = profiles.getJSONObject(i)
                val id = requireNotNull(ViewerScope.id(row.opt("id")))
                if (id == active) policy = ViewerPolicy(
                    row.str("source_matching") ?: "balanced", row.str("audio_mode") ?: "sub",
                    row.str("audio_language"), row.str("subtitle_language"),
                    row.optLong("policy_rev", 0L).coerceAtLeast(0L),
                )
                val name = requireNotNull(row.opt("name") as? String)
                require(ids.add(id) && name.isNotBlank() && name.toByteArray().size <= 160)
                val projected = JSONObject().put("id", id).put("name", name)
                val color = row.opt("color") as? String
                if (FeltDye.entries.any { it.wire == color }) projected.put("color", color)
                val isKids = row.optBoolean("is_kids", false)
                val pinRequired = row.optBoolean("pin_required", false)
                val pinLength = row.intOrNull("pin_length")?.takeIf { it in 1..12 }
                val maxMaturity = row.str("max_maturity")
                val unratedPolicy = row.str("unrated_policy") ?: "allow"
                val sourcePolicyUnrestricted = isSourcePolicyUnrestricted(row.optJSONObject("source_policy"))
                val restricted = row.optBoolean("restricted", false) ||
                    isKids ||
                    maxMaturity != null ||
                    unratedPolicy != "allow" ||
                    !sourcePolicyUnrestricted
                if (isKids) projected.put("is_kids", true)
                if (pinRequired) projected.put("pin_required", true)
                if (pinLength != null) projected.put("pin_length", pinLength)
                if (restricted) projected.put("restricted", true)
                if (id == active) activeRowRestricted = restricted
                rows.put(projected)
            }
            // A temporary Tonight viewer has no stored profile. Keep its exact id pickable as
            // the current row so the engine never mistakes it for the household.
            if (active !in ids) {
                require(temporary && rows.length() < limit)
                rows.put(JSONObject().put("id", active).put("name", active.removePrefix("viewer:")))
            }
            return ViewerProfiles(
                activeId = active,
                defaultId = default,
                rows = rows,
                policy = policy,
                parentalPinConfigured = parentalPinConfigured,
                parentalPinLength = parentalPinLength,
                activeRestricted = explicitActiveRestricted ?: activeRowRestricted,
            )
        }

        fun failure(
            confirmStop: Boolean = false,
            reset: Boolean = false,
            pinError: String? = null,
            retryAfterSecs: Int? = null,
            attemptsLeft: Int? = null,
            pinLength: Int? = null,
        ): String = JSONObject().put("action", "profiles").put("ok", false).apply {
            if (confirmStop) put("confirm_stop", true)
            if (reset) put("reset", true)
            if (!pinError.isNullOrEmpty()) put("pin_error", pinError)
            if (retryAfterSecs != null && retryAfterSecs >= 0) put("retry_after", retryAfterSecs)
            if (attemptsLeft != null && attemptsLeft >= 0) put("attempts_left", attemptsLeft)
            if (pinLength != null && pinLength in 1..12) put("pin_length", pinLength)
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
            val episode = item.intOrNull("episode")
            val state = item.opt("state") as? String
            val confidence = item.opt("confidence") as? String
            val found = item.intOrNull("found")
            val total = item.intOrNull("total")
            require(id.toByteArray().size in 1..256 && mode in modes && summary.toByteArray().size <= 320)
            require(season == null || season in 0..65535)
            require(episode == null || episode in 0..65535)
            require(state == null || state.toByteArray().size <= 16)
            require(confidence == null || confidence.toByteArray().size <= 16)
            require(found == null || found in 0..65535)
            require(total == null || total in 0..65535)
            rows.put(
                JSONObject().put("media_id", id)
                    .put("mode", mode)
                    .put("summary", summary)
                    .put("newly_ready", item.optBoolean("newly_ready", false))
                    .put("newly_found", item.optBoolean("newly_found", false))
                    .put("arrived", item.optBoolean("arrived", false))
                    .putOpt("revision", item.opt("revision") as? String)
                    .put("season", season)
                    .putOpt("episode", episode)
                    .putOpt("state", state)
                    .putOpt("confidence", confidence)
                    .putOpt("found", found)
                    .putOpt("total", total),
            )
        }
        val outcome = (body.opt("outcome") as? String)?.takeIf { it.toByteArray().size <= 32 }
        val coverage = body.optJSONObject("coverage")?.let {
            val tier = it.opt("tier") as? String ?: return@let null
            val summary = it.opt("summary") as? String ?: return@let null
            if (tier.toByteArray().size > 16 || summary.toByteArray().size > 160) return@let null
            JSONObject().put("tier", tier).put("summary", summary)
        }
        return result(mutation, rows, outcome, coverage)
    }

    fun result(
        mutation: EngineCommand.SetRadar?,
        items: JSONArray? = null,
        outcome: String? = null,
        coverage: JSONObject? = null,
    ): String =
        JSONObject().put("action", "radar").put("ok", items != null).apply {
            if (items != null) put("items", items).putOpt("outcome", outcome).putOpt("coverage", coverage)
            if (mutation != null) {
                put("media_id", mutation.mediaId).put("mode", mutation.mode).putOpt("season", mutation.season)
            }
        }.toString()
}
