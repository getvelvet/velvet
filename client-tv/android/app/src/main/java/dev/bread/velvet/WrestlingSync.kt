package dev.bread.velvet

import org.json.JSONArray
import org.json.JSONObject

/**
 * Stage 4B: the household's opt-in Wrestling section.
 *
 * The flag lives on the Brain (`GET|POST /api/v1/wrestling/settings`, pushed as
 * `{"type":"wrestling_prefs","enabled":true,"rev":2}`), never in household prefs. While it is
 * off this TV makes zero `/api/v1/wrestling/discovery` requests and hands the engine the exact
 * discovery catalog it always did.
 */
object WrestlingSync {
    const val SECTION = "wrestling"

    /** A Brain value wins unless it is older than the last one this TV accepted. */
    fun shouldAdopt(incomingRev: Long, storedRev: Long): Boolean = incomingRev >= storedRev

    /**
     * Does this flag change drop the current search results and Entity Hops? Turning the section
     * off does: hits found while it was on can be Wrestling titles or promotion hops, so they are
     * cleared before Home is republished instead of lingering until the next query.
     */
    fun dropsSearchOnChange(wasEnabled: Boolean, enabled: Boolean): Boolean = wasEnabled && !enabled

    /** The engine settings patch for the flag (`setSettingsJson`). */
    fun engineSettingsJson(enabled: Boolean): String = JSONObject().put("wrestling_enabled", enabled).toString()

    /**
     * The discovery catalog the engine sees: [catalogJson] unchanged (byte for byte) when there
     * are no wrestling categories to add, else its non-wrestling categories plus [wrestling].
     */
    fun mergeDiscovery(catalogJson: String, wrestling: JSONArray?): String {
        if (wrestling == null || wrestling.length() == 0) return catalogJson
        val catalog = runCatching { JSONObject(catalogJson) }.getOrNull() ?: return catalogJson
        val base = catalog.optJSONArray("categories") ?: JSONArray()
        val merged = JSONArray()
        for (i in 0 until base.length()) {
            val obj = base.optJSONObject(i) ?: continue
            if (obj.optString("section") != SECTION) merged.put(obj)
        }
        for (i in 0 until wrestling.length()) {
            val obj = wrestling.optJSONObject(i) ?: continue
            if (obj.optString("section") == SECTION) merged.put(obj)
        }
        return catalog.put("categories", merged).toString()
    }
}

/** `GET|POST /api/v1/wrestling/settings` reply: `{"enabled":true,"rev":3}`. */
data class WrestlingPrefsReply(val enabled: Boolean, val rev: Long) {
    companion object {
        /** Throws on a body that is not wrestling prefs, so a broken reply never flips the drawer. */
        fun parse(raw: String): WrestlingPrefsReply {
            val o = JSONObject(raw)
            val enabled = requireNotNull(o.opt("enabled") as? Boolean) { "wrestling prefs without a boolean enabled" }
            return WrestlingPrefsReply(enabled, o.optLong("rev", 0L))
        }
    }
}
