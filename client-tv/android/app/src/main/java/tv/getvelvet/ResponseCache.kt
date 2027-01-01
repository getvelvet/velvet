package tv.getvelvet

import org.json.JSONObject

/**
 * The brain's recent answers for first feed pages and series screens, so switching back to one
 * is instant. It holds raw JSON only, because the shell edits what it parses. Least recently
 * used out first, and nothing is served once it is [ttlMs] old. Main thread only.
 */
class ResponseCache(
    private val now: () -> Long,
    private val capacity: Int = DEFAULT_CAPACITY,
    private val ttlMs: Long = DEFAULT_TTL_MS,
) {
    private class Entry(val json: String, val titles: Set<String>, val storedAt: Long)

    private val entries = object : LinkedHashMap<String, Entry>(32, 0.75f, true) {
        override fun removeEldestEntry(eldest: Map.Entry<String, Entry>) = size > capacity
    }

    /** Changes whenever something is invalidated. Read it before asking the brain. */
    var revision = 0L
        private set

    fun get(key: String): String? {
        val entry = entries[key] ?: return null
        if (now() - entry.storedAt >= ttlMs) {
            entries.remove(key)
            return null
        }
        return entry.json
    }

    /**
     * [titles] are the [titleTag]s whose progress the answer shows. An answer to a question
     * asked before an invalidation may predate it, so it is not kept.
     */
    fun put(key: String, json: String, titles: Set<String>, askedAtRevision: Long) {
        if (askedAtRevision == revision) entries[key] = Entry(json, titles, now())
    }

    /** Whether any answer kept here shows [title]. */
    fun shows(title: String): Boolean = entries.values.any { title in it.titles }

    /** A title's progress changed: forget every answer that shows it. */
    fun invalidate(title: String) {
        revision++
        entries.values.removeAll { title in it.titles }
    }

    fun clear() {
        revision++
        entries.clear()
    }

    companion object {
        const val DEFAULT_CAPACITY = 20
        const val DEFAULT_TTL_MS = 90_000L

        fun feedKey(feed: String) = "feed:$feed"

        /** First non-append page of a regular feed; `history_`, `saved_`, `radar_`, and `library:` feeds always bypass the cache. */
        fun feedCacheKey(feed: String, page: Int, append: Boolean): String? =
            feedKey(feed).takeIf {
                page == 1 && !append &&
                    !feed.startsWith("history_") &&
                    !feed.startsWith("saved_") &&
                    !feed.startsWith("radar_") &&
                    !feed.startsWith("library:")
            }

        fun seriesKey(tmdbId: Long) = "series:$tmdbId"

        fun seasonKey(tmdbId: Long, season: Int) = "season:$tmdbId:$season"

        fun workKey(mediaId: String) = "work:${MediaIds.normalize(mediaId)}"

        /** Movies and shows number separately on TMDb; `series`, `anime` and `tv` are one. */
        fun titleTag(kind: String, tmdbId: Long?, mediaId: String): String = when {
            tmdbId == null -> MediaIds.normalize(mediaId)
            kind == "movie" -> "movie:$tmdbId"
            else -> showTag(tmdbId)
        }

        fun showTag(tmdbId: Long) = "show:$tmdbId"

        /** The tags for a feed page's items. */
        fun feedTitles(feed: JSONObject): Set<String> =
            buildSet {
                for (item in feed.optJSONArray("items")?.objects().orEmpty()) {
                    val id = item.str("id") ?: continue
                    val ref = MediaRef.parse(id)
                    if (MediaIds.isNativeWork(id)) add(MediaIds.normalize(id))
                    add(titleTag(
                        item.str("kind") ?: ref.kind,
                        item.optJSONObject("ids")?.longOrNull("tmdb") ?: ref.tmdbId,
                        id,
                    ))
                }
            }
    }
}
