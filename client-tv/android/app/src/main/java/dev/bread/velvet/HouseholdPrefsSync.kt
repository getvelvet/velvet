package dev.bread.velvet

import org.json.JSONObject

/**
 * Lights out is a household preference: the Brain holds it (with a monotonically increasing
 * `rev`), every TV keeps a local copy so it works offline, and the phone remote edits the same
 * value. Pure decisions only (no Android types), so they run in JVM unit tests.
 */
object HouseholdPrefsSync {
    /** Stored in SharedPreferences as an Int; Off has no minute value, so it is this sentinel. */
    const val STORED_OFF = -1

    /** Local copy -> minutes (`null` = Off). Unknown or stale values fall back to 11:00 PM. */
    fun decodeStored(raw: Int): Int? = when (raw) {
        STORED_OFF -> null
        else -> EngineCommand.normalizeLightsOutMins(raw) ?: EngineCommand.DEFAULT_LIGHTS_OUT_MINS
    }

    fun encodeStored(mins: Int?): Int = mins ?: STORED_OFF

    /** A Brain value wins unless it is older than the last one this TV accepted. */
    fun shouldAdopt(incomingRev: Long, storedRev: Long): Boolean = incomingRev >= storedRev

    /**
     * On connect: the Brain has never been told a Lights out (`is_default`) but this TV has its
     * own choice, so it shares it, `only_if_default` so it never overwrites a household choice
     * that lands first.
     */
    fun shouldMigrate(reply: HouseholdPrefsReply, localMins: Int?): Boolean =
        reply.isDefault && localMins != EngineCommand.DEFAULT_LIGHTS_OUT_MINS

    /** What a (re)connect does with the Brain's reply. */
    enum class ReconnectAction {
        /** Take the household value (when its rev is not stale). */
        ADOPT,

        /** Post this TV's unconfirmed offline change; it is newer than what the Brain holds. */
        SHARE_PENDING,

        /** Seed a never-set Brain with this TV's choice, `only_if_default`. */
        MIGRATE,
    }

    fun reconnectAction(reply: HouseholdPrefsReply, localMins: Int?, pending: Boolean): ReconnectAction = when {
        pending && reply.lightsOutMins != localMins -> ReconnectAction.SHARE_PENDING
        shouldMigrate(reply, localMins) -> ReconnectAction.MIGRATE
        else -> ReconnectAction.ADOPT
    }

    /** The engine patch for one Lights out value: `{"lights_out_mins":1200}` / `null` for Off. */
    fun engineSettingsJson(mins: Int?): String =
        JSONObject().put("lights_out_mins", mins ?: JSONObject.NULL).toString()
}
