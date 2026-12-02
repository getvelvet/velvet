package dev.bread.velvet

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Wave 3A wire contracts: Connection Strip / Wall commands, Lights out, and recall-first search. */
class ConnectionsProtocolTest {
    @Test
    fun detailAndWallCommandsParseAndRejectJunk() {
        assertEquals(
            EngineCommand.LoadConnections("movie:693134"),
            EngineCommand.parse("""{"cmd":"load_connections","media_id":"movie:693134"}"""),
        )
        assertNull(EngineCommand.parse("""{"cmd":"load_connections","media_id":""}"""))
        assertEquals(
            EngineCommand.OpenConnection("person", "tmdb:person:947", "scored_by", "Hans Zimmer"),
            EngineCommand.parse(
                """{"cmd":"open_connection","kind":"person","id":"tmdb:person:947","role":"scored_by","name":"Hans Zimmer"}""",
            ),
        )
        // A search hop may leave the role to the brain.
        val hop = EngineCommand.parse("""{"cmd":"open_connection","kind":"studio","id":"tmdb:company:41077","name":"A24"}""")
            as EngineCommand.OpenConnection
        assertNull(hop.role)
        // A `similar_to` chip opens the origin work's own wall (`kind:"work"`).
        assertEquals(
            EngineCommand.OpenConnection("work", "movie:438631", "similar_to", "Dune"),
            EngineCommand.parse(
                """{"cmd":"open_connection","kind":"work","id":"movie:438631","role":"similar_to","name":"Dune"}""",
            ),
        )
        // Only node kinds a wall can show; never an unknown kind or a path trick.
        assertNull(EngineCommand.parse("""{"cmd":"open_connection","kind":"genre","id":"1"}"""))
        assertNull(EngineCommand.parse("""{"cmd":"open_connection","kind":"person","id":""}"""))
    }

    @Test
    fun lightsOutTakesTheLadderOffAndAfterMidnight() {
        // The TV ladder: 7:00 PM .. 2:00 AM in 15-minute rungs.
        for (mins in listOf(1140, 1155, 1350, 1380, 1410, 1425, 0, 15, 60, 120)) {
            assertEquals(EngineCommand.SetLightsOut(mins), EngineCommand.parse("""{"cmd":"set_lights_out","mins":$mins}"""))
        }
        // Any minute in the Brain's window is accepted (the phone may send 22:10).
        assertEquals(EngineCommand.SetLightsOut(1330), EngineCommand.parse("""{"cmd":"set_lights_out","mins":1330}"""))
        // Midnight written as 1440 is 0.
        assertEquals(EngineCommand.SetLightsOut(0), EngineCommand.parse("""{"cmd":"set_lights_out","mins":1440}"""))
        // Off is an explicit null.
        assertEquals(EngineCommand.SetLightsOut(null), EngineCommand.parse("""{"cmd":"set_lights_out","mins":null}"""))
        // Out of window or missing: dropped, never mistaken for Off.
        assertNull(EngineCommand.parse("""{"cmd":"set_lights_out","mins":600}"""))
        assertNull(EngineCommand.parse("""{"cmd":"set_lights_out","mins":241}"""))
        assertNull(EngineCommand.parse("""{"cmd":"set_lights_out","mins":1441}"""))
        assertNull(EngineCommand.parse("""{"cmd":"set_lights_out","mins":-1}"""))
        assertNull(EngineCommand.parse("""{"cmd":"set_lights_out"}"""))
        assertEquals(23 * 60, EngineCommand.DEFAULT_LIGHTS_OUT_MINS)
    }

    @Test
    fun lightsOutWindowNormalizes() {
        assertEquals(1020, EngineCommand.normalizeLightsOutMins(1020))
        assertEquals(1439, EngineCommand.normalizeLightsOutMins(1439))
        assertEquals(0, EngineCommand.normalizeLightsOutMins(1440))
        assertEquals(240, EngineCommand.normalizeLightsOutMins(240))
        assertNull(EngineCommand.normalizeLightsOutMins(1019))
        assertNull(EngineCommand.normalizeLightsOutMins(241))
    }

    @Test
    fun videoFitCommandParses() {
        assertEquals(EngineCommand.SetVideoFit(true), EngineCommand.parse("""{"cmd":"set_video_fit","mode":"fill"}"""))
        assertEquals(EngineCommand.SetVideoFit(false), EngineCommand.parse("""{"cmd":"set_video_fit","mode":"fit"}"""))
        assertNull(EngineCommand.parse("""{"cmd":"set_video_fit","mode":"stretch"}"""))
        assertNull(EngineCommand.parse("""{"cmd":"set_video_fit"}"""))
    }

    @Test
    fun householdPrefsBroadcastReachesEveryTv() {
        // Broadcast: no target_device_id, applies whatever this TV's id is.
        assertEquals(
            RemoteCommand.HouseholdPrefs(1350, 7),
            RemoteCommand.parse("""{"type":"household_prefs","lights_out_mins":1350,"rev":7}""", "tv-1"),
        )
        assertEquals(
            RemoteCommand.HouseholdPrefs(null, 8),
            RemoteCommand.parse("""{"type":"household_prefs","lights_out_mins":null,"rev":8}""", "tv-2"),
        )
        assertEquals(
            RemoteCommand.HouseholdPrefs(0, 9),
            RemoteCommand.parse("""{"type":"household_prefs","lights_out_mins":1440,"rev":9}""", "tv-1"),
        )
        // Missing key or out-of-window minute: ignored rather than read as Off.
        assertNull(RemoteCommand.parse("""{"type":"household_prefs","rev":10}""", "tv-1"))
        assertNull(RemoteCommand.parse("""{"type":"household_prefs","lights_out_mins":600,"rev":10}""", "tv-1"))
    }

    @Test
    fun householdPrefsReplyParses() {
        val set = HouseholdPrefsReply.parse("""{"lights_out_mins":1200,"rev":3,"is_default":false}""")
        assertEquals(HouseholdPrefsReply(1200, 3, false), set)
        val off = HouseholdPrefsReply.parse("""{"lights_out_mins":null,"rev":4}""")
        assertEquals(HouseholdPrefsReply(null, 4, false), off)
        val fresh = HouseholdPrefsReply.parse("""{"lights_out_mins":1380,"rev":0,"is_default":true}""")
        assertTrue(fresh.isDefault)
        assertThrowsAny { HouseholdPrefsReply.parse("""{"lights_out_mins":600,"rev":1}""") }
        assertThrowsAny { HouseholdPrefsReply.parse("not json") }
    }

    @Test
    fun householdSyncDecisions() {
        // Local storage round-trips Off through its sentinel; junk falls back to 11 PM.
        assertNull(HouseholdPrefsSync.decodeStored(HouseholdPrefsSync.encodeStored(null)))
        assertEquals(1200, HouseholdPrefsSync.decodeStored(HouseholdPrefsSync.encodeStored(1200)))
        assertEquals(0, HouseholdPrefsSync.decodeStored(HouseholdPrefsSync.encodeStored(0)))
        assertEquals(EngineCommand.DEFAULT_LIGHTS_OUT_MINS, HouseholdPrefsSync.decodeStored(700))
        // Newer or equal revs win; an older echo never does.
        assertTrue(HouseholdPrefsSync.shouldAdopt(incomingRev = 5, storedRev = 4))
        assertTrue(HouseholdPrefsSync.shouldAdopt(incomingRev = 5, storedRev = 5))
        assertFalse(HouseholdPrefsSync.shouldAdopt(incomingRev = 4, storedRev = 5))
        // Migrate this TV's own choice only into a Brain that has never been told one.
        val fresh = HouseholdPrefsReply(1380, 0, isDefault = true)
        assertTrue(HouseholdPrefsSync.shouldMigrate(fresh, localMins = 1200))
        assertTrue(HouseholdPrefsSync.shouldMigrate(fresh, localMins = null))
        assertFalse(HouseholdPrefsSync.shouldMigrate(fresh, localMins = 1380))
        assertFalse(HouseholdPrefsSync.shouldMigrate(HouseholdPrefsReply(1200, 3, isDefault = false), localMins = 1320))
        // Reconnect: an unconfirmed offline change is shared, not overwritten.
        val household = HouseholdPrefsReply(1260, 6, isDefault = false)
        assertEquals(HouseholdPrefsSync.ReconnectAction.SHARE_PENDING, HouseholdPrefsSync.reconnectAction(household, 1200, pending = true))
        assertEquals(HouseholdPrefsSync.ReconnectAction.SHARE_PENDING, HouseholdPrefsSync.reconnectAction(household, null, pending = true))
        assertEquals(HouseholdPrefsSync.ReconnectAction.ADOPT, HouseholdPrefsSync.reconnectAction(household, 1260, pending = true))
        assertEquals(HouseholdPrefsSync.ReconnectAction.ADOPT, HouseholdPrefsSync.reconnectAction(household, 1200, pending = false))
        assertEquals(HouseholdPrefsSync.ReconnectAction.MIGRATE, HouseholdPrefsSync.reconnectAction(fresh, 1200, pending = false))
        assertEquals(HouseholdPrefsSync.ReconnectAction.ADOPT, HouseholdPrefsSync.reconnectAction(fresh, 1380, pending = false))
        // Engine patch: explicit null for Off.
        assertEquals(JSONObject("""{"lights_out_mins":1200}""").toString(), HouseholdPrefsSync.engineSettingsJson(1200))
        assertTrue(JSONObject(HouseholdPrefsSync.engineSettingsJson(null)).isNull("lights_out_mins"))
    }

    private fun assertThrowsAny(block: () -> Unit) {
        val threw = try {
            block()
            false
        } catch (_: Exception) {
            true
        }
        assertTrue("expected an exception", threw)
    }

    @Test
    fun anEmptyRecallPaintsNothingAndLeavesProviderFailuresAudible() {
        // Zero works and zero hops: nothing to publish, so no empty rail flashes up.
        val empty = SearchPaint()
        assertNull(empty.onRecall(null, JSONArray(), JSONArray()))
        assertFalse(empty.recallShown)
        assertTrue("a failed provider search must still say so", empty.shouldNoticeFailure())

        // Hops alone are something to show; a failure then stays quiet behind them.
        val hopsOnly = SearchPaint()
        val hops = JSONArray("""[{"role":"directed_by","kind":"person","id":"tmdb:person:137427","name":"Denis Villeneuve"}]""")
        assertEquals(0, hopsOnly.onRecall(null, JSONArray(), hops)?.length())
        assertFalse(hopsOnly.shouldNoticeFailure())

        // Real local works paint, and a provider failure does not cover them with a notice.
        val works = JSONArray("""[{"id":"movie:329865","kind":"movie"}]""")
        val local = SearchPaint()
        assertEquals("movie:329865", local.onRecall(null, works, JSONArray())?.getJSONObject(0)?.getString("id"))
        assertFalse(local.shouldNoticeFailure())

        // Provider first, recall second: local works append behind what is already shown.
        val late = SearchPaint()
        val shown = late.onRemote(null, JSONArray("""[{"id":"movie:438631","kind":"movie"}]"""))
        val merged = late.onRecall(shown, works, JSONArray())!!.objects().map { it.getString("id") }
        assertEquals(listOf("movie:438631", "movie:329865"), merged)
        assertFalse(late.shouldNoticeFailure())
    }

    @Test
    fun remoteResultsAppendBehindLocalRecallWithoutMovingAnything() {
        val local = JSONArray(
            """[{"id":"movie:329865","kind":"movie","ids":{"tmdb":329865}},{"id":"movie:438631","kind":"movie"}]""",
        )
        val remote = JSONArray(
            """[{"id":"movie:438631","kind":"movie"},{"id":"tmdb-dup","kind":"movie","ids":{"tmdb":329865}},{"id":"movie:1","kind":"movie"}]""",
        )
        val merged = SearchRail.merge(local, remote).objects().map { it.getString("id") }
        assertEquals(listOf("movie:329865", "movie:438631", "movie:1"), merged)
        // Nothing local yet: the remote answer is the whole rail.
        assertEquals(3, SearchRail.merge(null, remote).length())
        assertEquals(3, SearchRail.merge(JSONArray(), remote).length())
    }

    @Test
    fun entityHopsRideTheSearchRailOnlyWhenThereAreAny() {
        val hops = JSONArray(
            """[{"role":"directed_by","kind":"person","id":"tmdb:person:137427","name":"Denis Villeneuve","titles":6,"label":"Director · Denis Villeneuve — 6 titles"}]""",
        )
        val withHops = JSONObject(
            SearchRail.compose(null, "villeneuve", JSONArray("""[{"id":"movie:1"}]"""), lead = true, entities = hops),
        )
        val rail = withHops.getJSONArray("rails").getJSONObject(0)
        assertEquals("search", rail.getString("id"))
        assertEquals("Denis Villeneuve", rail.getJSONArray("entities").getJSONObject(0).getString("name"))
        val without = JSONObject(SearchRail.compose(null, "x", JSONArray(), lead = true, entities = JSONArray()))
        assertFalse(without.getJSONArray("rails").getJSONObject(0).has("entities"))
        assertTrue(JSONObject(SearchRail.compose(null, "x", JSONArray(), lead = false)).has("rails"))
    }
}
