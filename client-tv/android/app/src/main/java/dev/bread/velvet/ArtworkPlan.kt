package dev.bread.velvet

import org.json.JSONObject

/** Largest decoded width per artwork variant, sized for the 1920x1080 UI canvas. */
enum class ArtVariant(val field: String, val maxWidth: Int) {
    POSTER("poster_path", 300),
    LANDSCAPE("landscape_path", 480),
    BACKDROP("backdrop_path", 960),
    CLEARLOGO("clearlogo_path", 500);

    companion object {
        /** Brain paths look like `/api/v1/artwork/{variant}/{hash}.webp`. */
        fun fromPath(path: String): ArtVariant =
            entries.firstOrNull { "/artwork/${it.name.lowercase()}/" in path } ?: BACKDROP
    }
}

/** The key is the exact `*_path` string from the JSON, which is how the engine looks it up. */
data class ArtRequest(val key: String, val variant: ArtVariant)

object ArtworkPlan {
    /** The engine's texture cache holds 96 and evicts silently; stay under it. */
    const val MAX_PREFETCH = 80
    private const val CARDS_PER_RAIL = 14
    private const val HEROES_PER_RAIL = 3

    /** What to fetch before it is asked for, most visible first. */
    fun forHome(home: JSONObject): List<ArtRequest> {
        val rails = home.optJSONArray("rails")?.objects().orEmpty()
        val plan = LinkedHashMap<String, ArtRequest>()

        fun add(item: JSONObject, variant: ArtVariant) {
            val key = item.str(variant.field) ?: return
            plan.getOrPut(key) { ArtRequest(key, variant) }
        }

        // The first screen: its focused hero, then its cards.
        rails.firstOrNull()?.let { rail ->
            rail.optJSONArray("items")?.objects()?.firstOrNull()?.let {
                add(it, ArtVariant.BACKDROP)
                add(it, ArtVariant.CLEARLOGO)
            }
        }
        for (rail in rails) {
            val landscape = rail.str("card_style") == "landscape"
            for (item in rail.optJSONArray("items")?.objects().orEmpty().take(CARDS_PER_RAIL)) {
                add(item, if (landscape) ArtVariant.LANDSCAPE else ArtVariant.POSTER)
                if (landscape) add(item, ArtVariant.CLEARLOGO)
            }
        }
        for (rail in rails) {
            for (item in rail.optJSONArray("items")?.objects().orEmpty().take(HEROES_PER_RAIL)) {
                add(item, ArtVariant.BACKDROP)
                add(item, ArtVariant.CLEARLOGO)
            }
        }
        return plan.values.take(MAX_PREFETCH)
    }
}
