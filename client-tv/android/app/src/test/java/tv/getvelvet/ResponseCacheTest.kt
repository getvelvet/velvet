package tv.getvelvet

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class ResponseCacheTest {
    private var clock = 0L
    private val cache = ResponseCache({ clock })

    private fun put(key: String, vararg titles: String) = cache.put(key, "{$key}", titles.toSet(), cache.revision)

    @Test
    fun anAnswerIsServedUntilItIsNinetySecondsOld() {
        put("feed:trending")
        clock = 89_999
        assertEquals("{feed:trending}", cache.get("feed:trending"))
        // Reading it does not make it any younger.
        clock = 90_000
        assertNull(cache.get("feed:trending"))
    }

    @Test
    fun onlyTheTwentyMostRecentlyUsedAreKept() {
        for (n in 1..20) put("k$n")
        cache.get("k1")
        put("k21")
        assertNull(cache.get("k2"))
        for (n in listOf(1, 3, 20, 21)) assertEquals("{k$n}", cache.get("k$n"))
    }

    @Test
    fun progressForgetsEveryAnswerThatShowsThatTitle() {
        put("series:7", "show:7")
        put("season:7:2", "show:7")
        put("feed:popular_tv", "show:7", "show:9")
        put("feed:popular_movies", "movie:7")
        put("series:9", "show:9")
        cache.invalidate("show:7")
        for (gone in listOf("series:7", "season:7:2", "feed:popular_tv")) assertNull(cache.get(gone))
        assertEquals("{feed:popular_movies}", cache.get("feed:popular_movies"))
        assertEquals("{series:9}", cache.get("series:9"))
        cache.clear()
        assertNull(cache.get("series:9"))
    }

    @Test
    fun anAnswerAskedForBeforeAnInvalidationIsNotKept() {
        for (change in listOf<() -> Unit>({ cache.invalidate("show:7") }, { cache.clear() })) {
            val asked = cache.revision
            change()
            cache.put("series:7", "{}", setOf("show:7"), asked)
            assertNull(cache.get("series:7"))
        }
    }

    @Test
    fun titleTagsSeparateMoviesFromShowsAndJoinTheShowSpellings() {
        for (kind in listOf("series", "anime", "tv")) {
            assertEquals("show:7", ResponseCache.titleTag(kind, 7, "$kind:7"))
        }
        assertEquals("movie:7", ResponseCache.titleTag("movie", 7, "movie:7"))
        assertEquals("series:abc", ResponseCache.titleTag("series", null, "tv:abc"))
        val feed = JSONObject(
            """{"items":[{"id":"movie:7","kind":"movie"},{"id":"anime:9","ids":{"tmdb":9}},{"title":"no id"}]}""",
        )
        assertEquals(setOf("movie:7", "show:9"), ResponseCache.feedTitles(feed))
    }

    @Test
    fun livePersonalFeedsNeverReceiveACacheKey() {
        assertEquals("feed:popular_movies", ResponseCache.feedCacheKey("popular_movies", page = 1, append = false))
        assertNull(ResponseCache.feedCacheKey("popular_movies", page = 2, append = false))
        assertNull(ResponseCache.feedCacheKey("popular_movies", page = 1, append = true))
        for (feed in listOf(
            "history_movies", "history_tv", "history_anime",
            "saved_all", "saved_movies", "saved_tv", "saved_anime",
            "radar_all", "radar_movies", "radar_tv", "radar_anime",
            "library:all", "library:movies", "library:tv:az", "library:anime",
        )) {
            assertNull(feed, ResponseCache.feedCacheKey(feed, page = 1, append = false))
        }
    }
}
