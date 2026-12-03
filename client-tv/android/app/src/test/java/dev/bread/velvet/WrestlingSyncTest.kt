package dev.bread.velvet

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test

class WrestlingSyncTest {
    private val catalog = """{"categories":[{"id":"trending","section":"movies"},{"id":"anime_season","section":"anime"}],"x":1}"""

    @Test
    fun offOrEmptyHandsTheEngineTheCatalogByteForByte() {
        assertSame(catalog, WrestlingSync.mergeDiscovery(catalog, null))
        assertSame(catalog, WrestlingSync.mergeDiscovery(catalog, JSONArray()))
    }

    @Test
    fun onAppendsOnlyWrestlingCategoriesAndReplacesStaleOnes() {
        val stale = JSONObject(catalog)
        stale.getJSONArray("categories").put(JSONObject().put("id", "old").put("section", "wrestling"))
        val incoming = JSONArray()
            .put(JSONObject().put("id", "this_week").put("section", "wrestling"))
            .put(JSONObject().put("id", "sneaky").put("section", "movies"))
        val merged = JSONObject(WrestlingSync.mergeDiscovery(stale.toString(), incoming))
        val ids = merged.getJSONArray("categories").let { arr -> (0 until arr.length()).map { arr.getJSONObject(it).getString("id") } }
        assertEquals(listOf("trending", "anime_season", "this_week"), ids)
        assertEquals(1, merged.getInt("x"))
    }

    @Test
    fun turningTheSectionOffDropsStaleSearchHitsAndHops() {
        assertTrue(WrestlingSync.dropsSearchOnChange(wasEnabled = true, enabled = false))
        assertFalse(WrestlingSync.dropsSearchOnChange(wasEnabled = false, enabled = true))
        assertFalse(WrestlingSync.dropsSearchOnChange(wasEnabled = false, enabled = false))
        assertFalse(WrestlingSync.dropsSearchOnChange(wasEnabled = true, enabled = true))
    }

    @Test
    fun revOrderingAndEnginePatch() {
        assertTrue(WrestlingSync.shouldAdopt(3, 3))
        assertTrue(WrestlingSync.shouldAdopt(4, 3))
        assertFalse(WrestlingSync.shouldAdopt(2, 3))
        assertEquals("""{"wrestling_enabled":true}""", WrestlingSync.engineSettingsJson(true))
    }

    @Test
    fun repliesNeedABooleanFlag() {
        assertEquals(WrestlingPrefsReply(true, 4), WrestlingPrefsReply.parse("""{"enabled":true,"rev":4}"""))
        assertEquals(WrestlingPrefsReply(false, 0), WrestlingPrefsReply.parse("""{"enabled":false}"""))
        assertThrows(IllegalArgumentException::class.java) { WrestlingPrefsReply.parse("""{"enabled":"yes","rev":1}""") }
    }

    @Test
    fun engineAndRemoteCommandsParse() {
        assertEquals(EngineCommand.SetWrestlingEnabled(true), EngineCommand.parse("""{"cmd":"set_wrestling_enabled","enabled":true}"""))
        assertEquals(EngineCommand.SetWrestlingEnabled(false), EngineCommand.parse("""{"cmd":"set_wrestling_enabled","enabled":false}"""))
        assertNull(EngineCommand.parse("""{"cmd":"set_wrestling_enabled","enabled":1}"""))
        assertNull(EngineCommand.parse("""{"cmd":"set_wrestling_enabled"}"""))
        assertEquals(
            RemoteCommand.WrestlingPrefs(true, 2),
            RemoteCommand.parse("""{"type":"wrestling_prefs","enabled":true,"rev":2}""", "tv-1"),
        )
        assertNull(RemoteCommand.parse("""{"type":"wrestling_prefs","rev":2}""", "tv-1"))
    }

    @Test
    fun aWrestlingShowIsFlaggedForThePlayer() {
        fun context(genres: List<String>) = PlayContext(
            mediaId = "series:4656",
            kind = "series",
            title = "Raw",
            season = 34,
            episode = 15,
            item = JSONObject().put("id", "series:4656").put("title", "Raw").put("genres", JSONArray(genres)),
        )
        assertTrue(PlaybackSeriesQueue(context(listOf("Reality", "Wrestling")), 4656L).isWrestling)
        assertFalse(PlaybackSeriesQueue(context(listOf("Drama")), 4656L).isWrestling)
    }
}
