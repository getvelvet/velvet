package dev.bread.velvet

import org.json.JSONArray
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

class ArtworkPlanV2Test {
    private fun art(variant: String, name: String) = "/api/v1/artwork/$variant/$name.webp"

    private fun title(n: Any) = JSONObject()
        .put("poster_path", art("poster", "p$n"))
        .put("landscape_path", art("landscape", "l$n"))
        .put("backdrop_path", art("backdrop", "b$n"))
        .put("clearlogo_path", art("clearlogo", "c$n"))

    private fun array(items: List<JSONObject>) = JSONArray(items)

    private fun List<ArtRequest>.keys(variant: ArtVariant) = filter { it.variant == variant }.map { it.key }

    @Test
    fun feedPageLoadsPostersLogosAndThreeBackdrops() {
        val plan = ArtworkPlan.forFeedPage(JSONObject().put("items", array((0 until 10).map { title(it) })))
        assertEquals(listOf(art("backdrop", "b0"), art("clearlogo", "c0")), plan.take(2).map { it.key })
        assertEquals((0 until 10).map { art("poster", "p$it") }, plan.keys(ArtVariant.POSTER))
        assertEquals((0 until 10).map { art("clearlogo", "c$it") }, plan.keys(ArtVariant.CLEARLOGO))
        assertEquals((0 until 3).map { art("backdrop", "b$it") }, plan.keys(ArtVariant.BACKDROP))
        assertTrue(plan.keys(ArtVariant.LANDSCAPE).isEmpty())
        assertEquals(plan.size, plan.map { it.key }.toSet().size)

        val big = ArtworkPlan.forFeedPage(JSONObject().put("items", array((0 until 60).map { title(it) })))
        assertEquals(ArtworkPlan.MAX_SCREEN_PREFETCH, big.size)
        assertTrue(ArtworkPlan.forFeedPage(JSONObject("{}")).isEmpty())
    }

    private fun episodes(season: Int, count: Int) = array(
        (1..count).map {
            JSONObject().put("season", season).put("episode", it).put("still_path", art("landscape", "s$it"))
        },
    )

    @Test
    fun seriesLoadsShowArtSeasonPostersAndStillsStartingAtNextUp() {
        val series = JSONObject()
            .put("item", title("show"))
            .put("seasons", array(listOf(
                JSONObject().put("poster_path", art("poster", "season1")),
                JSONObject().put("poster_path", JSONObject.NULL),
                JSONObject().put("poster_path", art("poster", "season3")),
            )))
            .put("episodes", episodes(2, 12).put(JSONObject().put("season", 2).put("episode", 13).put("still_path", JSONObject.NULL)))
            .put("next_up", JSONObject().put("season", 2).put("episode", 9))
        val plan = ArtworkPlan.forSeries(series)
        assertEquals(listOf(art("backdrop", "bshow"), art("clearlogo", "cshow")), plan.take(2).map { it.key })
        assertEquals(art("landscape", "s9"), plan[2].key)
        assertEquals(ArtVariant.LANDSCAPE, plan[2].variant)
        assertEquals(listOf(art("poster", "season1"), art("poster", "season3")), plan.keys(ArtVariant.POSTER))
        assertEquals((1..12).map { art("landscape", "s$it") }.toSet(), plan.keys(ArtVariant.LANDSCAPE).toSet())
        assertEquals("the show's own poster and card art are not on this screen", 16, plan.size)
    }

    @Test
    fun seasonLoadsOnlyItsStills() {
        val plan = ArtworkPlan.forSeason(JSONObject().put("season", 3).put("episodes", episodes(3, 4)))
        assertEquals((1..4).map { ArtRequest(art("landscape", "s$it"), ArtVariant.LANDSCAPE) }, plan)
        assertEquals(
            ArtworkPlan.MAX_SCREEN_PREFETCH,
            ArtworkPlan.forSeason(JSONObject().put("episodes", episodes(1, 100))).size,
        )
    }

    @Test
    fun everyContinueWatchingLogoSurvivesACrowdedHome() {
        fun rail(style: String, name: String) = JSONObject()
            .put("card_style", style)
            .put("items", array((0 until 20).map { title("$name-$it") }))
        // The anime Continue Watching rail sits behind enough posters to fill the whole budget.
        val rails = listOf(rail("landscape", "movies")) + (0 until 8).map { rail("poster", "r$it") } +
            rail("landscape", "anime")
        val plan = ArtworkPlan.forHome(JSONObject().put("rails", array(rails)))
        assertEquals(ArtworkPlan.MAX_PREFETCH, plan.size)
        val logos = plan.take(30).map { it.key }
        for (n in 0 until 7) assertTrue("anime logo $n", art("clearlogo", "canime-$n") in logos)
    }
}
