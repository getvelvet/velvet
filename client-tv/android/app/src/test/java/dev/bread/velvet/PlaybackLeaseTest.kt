package dev.bread.velvet

import okhttp3.ResponseBody.Companion.toResponseBody
import org.json.JSONObject
import org.junit.Assert.*
import org.junit.Test

class PlaybackLeaseTest {
    @Test fun aResolvedStreamCanBeAbandonedWithoutProgressOrAPlayer() {
        val lease = requireNotNull(PlaybackLease.fromResponse(JSONObject().put("lease_id", "lease")))
        val sent = mutableListOf<JSONObject>()
        lease.release { sent.add(it) }
        lease.release { sent.add(it) }

        assertEquals(1, sent.size)
        assertEquals("lease", sent.single().getString("lease_id"))
        assertEquals(1, sent.single().length())
        assertNull(PlaybackLease.fromResponse(JSONObject()))
    }

    @Test fun playbackAndPinFailuresKeepOnlyBoundedCleanBrainCopy() {
        val json = JSONObject()
            .put("error", "TorBox has reached its monthly download limit.")
            .put("code", "TORBOX_MONTHLY_LIMIT")
            .put("hint", " Try another source.\n")
            .toString()
        for (path in listOf("/api/v1/streams/play", "/api/v1/pins/1/resolve")) {
            val error = BrainHttpFailure.read(429, path, json.toResponseBody())
            assertEquals("TorBox has reached its monthly download limit.", error.message)
            assertEquals("TORBOX_MONTHLY_LIMIT", error.code)
            assertEquals("Try another source.", error.hint)
        }
        val path = "/api/v1/streams/play"
        assertEquals("HTTP 502", BrainHttpFailure.read(502, path, "broken".toResponseBody()).message)
        assertEquals("HTTP 502", BrainHttpFailure.read(502, path, "x".repeat(4097).toResponseBody()).message)
        val dirty = JSONObject().put("error", "\u202e" + "x".repeat(300)).toString()
        assertEquals("x".repeat(240), BrainHttpFailure.read(502, path, dirty.toResponseBody()).message)
    }
}
