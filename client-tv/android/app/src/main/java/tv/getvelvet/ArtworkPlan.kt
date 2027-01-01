package tv.getvelvet

import org.json.JSONArray
import org.json.JSONObject

/** Largest decoded width per artwork variant, sized for the 1920x1080 UI canvas. */
enum class ArtVariant(val field: String, val maxWidth: Int) {
    POSTER("poster_path", 300),
    LANDSCAPE("landscape_path", 640),
    BACKDROP("backdrop_path", 1280),
    CLEARLOGO("clearlogo_path", 720);

    companion object {
        /** Brain paths look like `/api/v1/artwork/{variant}/{hash}.webp`. */
        fun fromPath(path: String): ArtVariant =
            entries.firstOrNull { "/artwork/${it.name.lowercase()}/" in path } ?: BACKDROP
    }
}

/** The key is the exact `*_path` string from the JSON, which is how the engine looks it up. */
data class ArtRequest(val key: String, val variant: ArtVariant)

/** What to fetch before it is asked for, most visible first. */
object ArtworkPlan {
    /** The engine's texture cache holds 160 and evicts silently; stay under it. */
    const val MAX_PREFETCH = 128

    /** One feed page or series screen: under half the cache, so home art is not all pushed out. */
    const val MAX_SCREEN_PREFETCH = 64

    private const val CARDS_PER_RAIL = 14
    private const val HEROES_PER_RAIL = 3
    private const val VISIBLE_CARDS = 7
    /** The engine's poster grid, which is what a feed page fills. */
    private const val FEED_COLUMNS = 6
    private const val VISIBLE_RAILS = 2

    private class Plan {
        private val requests = LinkedHashMap<String, ArtRequest>()

        fun add(key: String?, variant: ArtVariant) {
            if (key != null) requests.getOrPut(key) { ArtRequest(key, variant) }
        }

        fun add(item: JSONObject, variant: ArtVariant) = add(item.str(variant.field), variant)

        fun take(limit: Int): List<ArtRequest> = requests.values.take(limit)
    }

    fun forHome(home: JSONObject): List<ArtRequest> {
        val rails = home.optJSONArray("rails")?.objects().orEmpty().map { rail ->
            (rail.str("card_style") == "landscape") to rail.optJSONArray("items")?.objects().orEmpty()
        }
        val plan = Plan()

        fun card(item: JSONObject, landscape: Boolean) {
            val variant = when {
                !landscape -> ArtVariant.POSTER
                item.str("landscape_path") != null -> ArtVariant.LANDSCAPE
                item.str("backdrop_path") != null -> ArtVariant.BACKDROP
                else -> ArtVariant.POSTER
            }
            plan.add(item, variant)
            if (landscape) plan.add(item, ArtVariant.CLEARLOGO)
        }

        fun hero(item: JSONObject) {
            plan.add(item, ArtVariant.BACKDROP)
            plan.add(item, ArtVariant.CLEARLOGO)
        }

        val firstScreen = rails.take(VISIBLE_RAILS)
        // The focused hero.
        rails.firstOrNull()?.second?.firstOrNull()?.let(::hero)
        // The first screen, row by row and left to right.
        for ((landscape, items) in firstScreen) {
            items.take(VISIBLE_CARDS).forEach { card(it, landscape) }
        }
        // The heroes one or two presses away.
        firstScreen.getOrNull(0)?.second?.take(HEROES_PER_RAIL)?.forEach(::hero)
        firstScreen.getOrNull(1)?.second?.firstOrNull()?.let(::hero)
        // Continue Watching in every other section: those cards are unreadable without logos.
        for ((landscape, items) in rails) {
            if (landscape) items.take(VISIBLE_CARDS).forEach { card(it, true) }
        }
        // The logo that shows as soon as focus lands on any other rail.
        for ((_, items) in rails) items.firstOrNull()?.let { plan.add(it, ArtVariant.CLEARLOGO) }
        for ((landscape, items) in rails) items.take(CARDS_PER_RAIL).forEach { card(it, landscape) }
        for ((_, items) in rails) items.take(HEROES_PER_RAIL).forEach(::hero)
        return plan.take(MAX_PREFETCH)
    }

    /** One `FeedPageResponse`. */
    fun forFeedPage(feedJson: JSONObject, columns: Int = FEED_COLUMNS): List<ArtRequest> {
        val cols = columns.coerceAtLeast(1)
        val items = feedJson.optJSONArray("items")?.objects().orEmpty()
        val plan = Plan()
        fun hero(item: JSONObject) {
            plan.add(item, ArtVariant.BACKDROP)
            plan.add(item, ArtVariant.CLEARLOGO)
        }
        items.firstOrNull()?.let(::hero)
        // Row one left to right, then row two.
        items.take(cols * VISIBLE_RAILS).forEach { plan.add(it, ArtVariant.POSTER) }
        items.take(HEROES_PER_RAIL).forEach(::hero)
        items.take(cols).forEach { plan.add(it, ArtVariant.CLEARLOGO) }
        items.forEach { plan.add(it, ArtVariant.POSTER) }
        items.forEach { plan.add(it, ArtVariant.CLEARLOGO) }
        return plan.take(MAX_SCREEN_PREFETCH)
    }

    /** A `SeriesDetailResponse`: the show, the active season's stills, then its season posters. */
    fun forSeries(seriesJson: JSONObject): List<ArtRequest> {
        val plan = Plan()
        seriesJson.optJSONObject("item")?.let {
            plan.add(it, ArtVariant.BACKDROP)
            plan.add(it, ArtVariant.CLEARLOGO)
        }
        val episodes = seriesJson.optJSONArray("episodes")?.objects().orEmpty()
        // Long seasons open around the episode that is up next, so start there.
        val nextUp = seriesJson.optJSONObject("next_up")
        val start = nextUp?.let { next ->
            episodes.indexOfFirst {
                it.intOrNull("season") == next.intOrNull("season") &&
                    it.intOrNull("episode") == next.intOrNull("episode")
            }
        }?.coerceAtLeast(0) ?: 0
        for (episode in episodes.drop(start) + episodes.take(start)) {
            plan.add(episode.str("still_path"), ArtVariant.LANDSCAPE)
        }
        for (season in seriesJson.optJSONArray("seasons")?.objects().orEmpty()) {
            plan.add(season, ArtVariant.POSTER)
        }
        return plan.take(MAX_SCREEN_PREFETCH)
    }

    /** The videos of a folder card, or the extras of a title, which carry no still yet. */
    fun forClips(clips: JSONArray?): List<ArtRequest> {
        val plan = Plan()
        for (clip in clips?.objects().orEmpty()) plan.add(clip.str("still_path"), ArtVariant.LANDSCAPE)
        return plan.take(MAX_SCREEN_PREFETCH)
    }

    /** A `SeasonEpisodesResponse`. */
    fun forSeason(seasonJson: JSONObject): List<ArtRequest> {
        val plan = Plan()
        for (episode in seasonJson.optJSONArray("episodes")?.objects().orEmpty()) {
            plan.add(episode.str("still_path"), ArtVariant.LANDSCAPE)
        }
        return plan.take(MAX_SCREEN_PREFETCH)
    }
}
