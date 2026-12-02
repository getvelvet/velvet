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
        // Only node kinds a wall can show; never a work or a path trick.
        assertNull(EngineCommand.parse("""{"cmd":"open_connection","kind":"work","id":"1"}"""))
        assertNull(EngineCommand.parse("""{"cmd":"open_connection","kind":"person","id":""}"""))
    }

    @Test
    fun lightsOutAcceptsOnlyTheFourPicks() {
        for (mins in listOf(1350, 1380, 1410, 1440)) {
            assertEquals(EngineCommand.SetLightsOut(mins), EngineCommand.parse("""{"cmd":"set_lights_out","mins":$mins}"""))
        }
        assertNull(EngineCommand.parse("""{"cmd":"set_lights_out","mins":1400}"""))
        assertNull(EngineCommand.parse("""{"cmd":"set_lights_out"}"""))
        assertEquals(23 * 60, EngineCommand.DEFAULT_LIGHTS_OUT_MINS)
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
