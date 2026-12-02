package dev.bread.velvet

import org.json.JSONObject

/** A resolved stream can be abandoned before a player or bookmark exists. */
class PlaybackLease private constructor(val id: String) {
    private var released = false

    fun release(send: (JSONObject) -> Unit) {
        if (released) return
        released = true
        send(JSONObject().put("lease_id", id))
    }

    companion object {
        fun fromResponse(response: JSONObject?): PlaybackLease? =
            response?.str("lease_id")?.takeIf { it.isNotBlank() }?.let(::PlaybackLease)
    }
}
