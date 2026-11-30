package dev.bread.velvet

import org.json.JSONArray
import org.json.JSONObject
import java.time.LocalDate
import kotlin.math.min

/**
 * Ephemeral multi-episode playback queue and series metadata cache for the active series/anime
 * session. Owned by [MainActivity] on the main thread and pushed to the Zig engine via
 * `nativeSetPlaybackQueueJson`.
 */
class PlaybackSeriesQueue(
    initialContext: PlayContext,
    val tmdbId: Long,
) {
    data class NextEpisode(
        val season: Int,
        val episode: Int,
        val title: String,
        val overview: String,
        val stillPath: String?,
        val runtimeMins: Int?,
        val preResolved: Boolean = false,
    )

    data class PreResolvedTarget(
        val mediaId: String,
        val season: Int,
        val episode: Int,
        val context: PlayContext,
        val resolved: VelvetBrainClient.ResolvedStreams,
        val resolveId: Long = 0L,
    )

    val seriesId: String = initialContext.mediaId
    var showTitle: String = initialContext.item?.str("title")?.takeIf { it.isNotEmpty() } ?: initialContext.title
        private set
    var isAnime: Boolean = initialContext.kind == "anime" ||
        initialContext.mediaId.startsWith("anime:") ||
        hasAnimeGenre(initialContext.item)
        private set
    var backdropPath: String? =
        initialContext.item?.str("backdrop_path") ?: initialContext.item?.str("landscape_path")
        private set
    var seriesItem: JSONObject? = initialContext.item
        private set
    var originalLanguage: String? = initialContext.originalLanguage
        private set

    var currentSeason: Int = initialContext.season ?: 1
        private set
    var currentEpisode: Int = initialContext.episode ?: 1
        private set
    var episodeTitle: String = ""
        private set
    var currentStillPath: String? = null
        private set
    var ended: Boolean = false
    private var streamChapters: List<MkvChapterReader.Chapter> = emptyList()

    private val seasons: MutableList<JSONObject> = mutableListOf()
    private val episodesBySeason: MutableMap<Int, List<JSONObject>> = HashMap()
    var loadedSeason: Int = currentSeason
        private set

    private var preResolveInFlightKey: String? = null
    private var preResolved: PreResolvedTarget? = null

    fun seasonsCount(): Int = seasons.size

    fun episodesFor(season: Int): List<JSONObject> = episodesBySeason[season].orEmpty()

    /** Reuses fetched seasons, episode lists, and show metadata when advancing within the same show. */
    fun advanceTo(context: PlayContext): PlaybackSeriesQueue {
        currentSeason = context.season ?: currentSeason
        currentEpisode = context.episode ?: currentEpisode
        loadedSeason = currentSeason
        ended = false
        streamChapters = emptyList()
        preResolveInFlightKey = null
        preResolved = null
        if (context.originalLanguage != null) {
            originalLanguage = context.originalLanguage
        }
        if (context.item != null) {
            seriesItem = context.item
            context.item.str("title")?.takeIf { it.isNotEmpty() }?.let { showTitle = it }
            isAnime = isAnime || context.kind == "anime" || context.mediaId.startsWith("anime:") || hasAnimeGenre(context.item)
            backdropPath = context.item.str("backdrop_path") ?: context.item.str("landscape_path") ?: backdropPath
            TrackCatalog.normalizeLanguageTag(context.item.str("original_language"))?.let { originalLanguage = it }
        }
        refreshCurrentEpisodeMetadata()
        return this
    }

    fun setStreamChapters(chapters: List<MkvChapterReader.Chapter>) {
        streamChapters = chapters
    }

    fun mergeSeries(detail: JSONObject) {
        detail.optJSONObject("item")?.let { item ->
            seriesItem = item
            item.str("title")?.takeIf { it.isNotEmpty() }?.let { showTitle = it }
            isAnime = isAnime || item.str("kind") == "anime" || hasAnimeGenre(item)
            backdropPath = item.str("backdrop_path") ?: item.str("landscape_path") ?: backdropPath
            TrackCatalog.normalizeLanguageTag(item.str("original_language"))?.let { originalLanguage = it }
        }
        val parsedSeasons = detail.optJSONArray("seasons")?.objects().orEmpty()
            .sortedBy { s ->
                val num = s.optInt("season_number", 0)
                if (num == 0) Int.MAX_VALUE else num
            }
        if (parsedSeasons.isNotEmpty()) {
            seasons.clear()
            seasons.addAll(parsedSeasons)
        }
        val activeSeason = detail.intOrNull("active_season")
        val eps = detail.optJSONArray("episodes")?.objects().orEmpty()
        if (eps.isNotEmpty()) {
            val epSeason = activeSeason ?: eps.first().optInt("season", currentSeason)
            episodesBySeason[epSeason] = eps.sortedBy { it.optInt("episode", 0) }
            if (loadedSeason !in episodesBySeason && epSeason == currentSeason) {
                loadedSeason = epSeason
            }
        }
        refreshCurrentEpisodeMetadata()
    }

    fun mergeSeason(season: Int, seasonJson: JSONObject, selectLoadedSeason: Boolean = true) {
        val eps = seasonJson.optJSONArray("episodes")?.objects().orEmpty()
            .sortedBy { it.optInt("episode", 0) }
        episodesBySeason[season] = eps
        if (selectLoadedSeason) {
            loadedSeason = season
        }
        refreshCurrentEpisodeMetadata()
    }

    fun markEpisodeWatchedLocal(season: Int, episode: Int) {
        val list = episodesBySeason[season] ?: return
        val updated = list.map { ep ->
            if (ep.optInt("episode", -1) != episode) {
                ep
            } else {
                JSONObject(ep.toString()).put(
                    "progress",
                    JSONObject()
                        .put("season", season)
                        .put("episode", episode)
                        .put("percent", 100.0)
                        .put("watched", true),
                )
            }
        }
        episodesBySeason[season] = updated
    }

    private fun refreshCurrentEpisodeMetadata() {
        val ep = episodesBySeason[currentSeason]
            ?.firstOrNull { it.optInt("episode", -1) == currentEpisode }
        if (ep != null) {
            episodeTitle = ep.str("title").orEmpty()
            currentStillPath = ep.str("still_path") ?: currentStillPath
        } else {
            episodeTitle = ""
        }
    }

    /** Returns the next season number to pre-load in background when viewing a season finale. */
    fun nextSeasonToPreload(todayIso: String = LocalDate.now().toString()): Int? {
        val curList = episodesBySeason[currentSeason].orEmpty()
        val hasLaterInCurrent = curList.any {
            it.optInt("episode", 0) > currentEpisode && isAired(it, todayIso)
        }
        if (hasLaterInCurrent) return null

        val nextSeason = seasons
            .map { it to it.optInt("season_number", 0) }
            .filter { (s, num) -> num > 0 && num > currentSeason && isAired(s, todayIso) && s.optInt("episode_count", 1) > 0 }
            .minByOrNull { (_, num) -> num }
            ?: return null
        val sNum = nextSeason.second
        return if (sNum in episodesBySeason) null else sNum
    }

    /**
     * Resolves the next aired episode in sequence (rolling cleanly from `S(n)·E_last` into
     * `S(n+1)·E1`, never auto-advancing into Season 0 Specials or unaired future episodes).
     */
    fun nextEpisode(todayIso: String = LocalDate.now().toString()): NextEpisode? {
        val inSeason = episodesBySeason[currentSeason].orEmpty()
            .firstOrNull { it.optInt("episode", 0) > currentEpisode && isAired(it, todayIso) }
        if (inSeason != null) {
            val s = inSeason.optInt("season", currentSeason)
            val e = inSeason.optInt("episode", currentEpisode + 1)
            return NextEpisode(
                season = s,
                episode = e,
                title = inSeason.str("title") ?: "Episode $e",
                overview = inSeason.str("overview").orEmpty(),
                stillPath = inSeason.str("still_path"),
                runtimeMins = inSeason.intOrNull("runtime_mins"),
                preResolved = isPreResolved(seriesId, s, e),
            )
        }

        val nextPositiveSeasons = seasons
            .map { it to it.optInt("season_number", 0) }
            .filter { (s, num) -> num > 0 && num > currentSeason && isAired(s, todayIso) }
            .sortedBy { (_, num) -> num }

        for ((seasonSummary, sNum) in nextPositiveSeasons) {
            val loaded = episodesBySeason[sNum]
            if (loaded != null) {
                val firstEp = loaded.firstOrNull { it.optInt("episode", 0) > 0 && isAired(it, todayIso) }
                if (firstEp != null) {
                    val e = firstEp.optInt("episode", 1)
                    return NextEpisode(
                        season = sNum,
                        episode = e,
                        title = firstEp.str("title") ?: "Episode $e",
                        overview = firstEp.str("overview").orEmpty(),
                        stillPath = firstEp.str("still_path"),
                        runtimeMins = firstEp.intOrNull("runtime_mins"),
                        preResolved = isPreResolved(seriesId, sNum, e),
                    )
                }
                // Next season is loaded and has zero aired episodes yet -> finale for now.
                return null
            }
            if (seasonSummary.optInt("episode_count", 0) > 0) {
                // Season metadata exists, still waiting on background episode fetch.
                return null
            }
        }
        return null
    }

    fun nextEpisodeLabel(todayIso: String = LocalDate.now().toString()): String? {
        val nxt = nextEpisode(todayIso) ?: return null
        return "S${nxt.season} · E${nxt.episode} · ${nxt.title}"
    }

    fun hasExactCreditsChapter(durationSecs: Double): Boolean {
        if (durationSecs < MIN_DURATION_FOR_WINDOWS_SECS) return false
        return MkvChapterReader.findCreditsStartSecs(streamChapters, durationSecs) != null
    }

    fun creditsWindowSecs(durationSecs: Double): Double {
        if (durationSecs < MIN_DURATION_FOR_WINDOWS_SECS) return 0.0
        val chapterStart = MkvChapterReader.findCreditsStartSecs(streamChapters, durationSecs)
        if (chapterStart != null) {
            return (durationSecs - chapterStart).coerceIn(15.0, 300.0)
        }
        return if (isAnime) {
            min(ANIME_CREDITS_CAP_SECS, durationSecs * 0.12)
        } else {
            min(TV_CREDITS_CAP_SECS, durationSecs * 0.10)
        }
    }

    fun inCreditsWindow(
        positionSecs: Double,
        durationSecs: Double,
        todayIso: String = LocalDate.now().toString(),
    ): Boolean {
        val window = creditsWindowSecs(durationSecs)
        if (window <= 0.0 || nextEpisode(todayIso) == null) return false
        return (durationSecs - positionSecs) <= window
    }

    fun shouldPreResolve(
        positionSecs: Double,
        durationSecs: Double,
        todayIso: String = LocalDate.now().toString(),
    ): NextEpisode? {
        if (durationSecs < MIN_DURATION_FOR_WINDOWS_SECS) return null
        val leadWindow = maxOf(PRE_RESOLVE_WINDOW_SECS, creditsWindowSecs(durationSecs) + 25.0).coerceAtMost(210.0)
        if ((durationSecs - positionSecs) > leadWindow) return null
        val nxt = nextEpisode(todayIso) ?: return null
        val key = targetKey(seriesId, nxt.season, nxt.episode)
        if (key == preResolvedKey() || key == preResolveInFlightKey) return null
        return nxt
    }

    fun markPreResolveInFlight(season: Int, episode: Int) {
        preResolveInFlightKey = targetKey(seriesId, season, episode)
    }

    fun clearPreResolveInFlight(season: Int, episode: Int) {
        if (preResolveInFlightKey == targetKey(seriesId, season, episode)) {
            preResolveInFlightKey = null
        }
    }

    fun storePreResolved(
        season: Int,
        episode: Int,
        context: PlayContext,
        resolved: VelvetBrainClient.ResolvedStreams,
        resolveId: Long = 0L,
    ) {
        clearPreResolveInFlight(season, episode)
        preResolved = PreResolvedTarget(seriesId, season, episode, context, resolved, resolveId)
    }

    fun getPreResolved(mediaId: String, season: Int, episode: Int): PreResolvedTarget? {
        val target = preResolved ?: return null
        return target.takeIf {
            MediaIds.normalize(it.mediaId) == MediaIds.normalize(mediaId) &&
                it.season == season &&
                it.episode == episode
        }
    }

    fun buildContextFor(season: Int, episode: Int): PlayContext =
        PlayContext.of(seriesId, seriesItem, season, episode).withOriginalLanguage(originalLanguage)

    /** Bounded set of art keys for active overlays so mega-seasons stay light on decode & GLRAM. */
    fun visibleArtPaths(
        todayIso: String = LocalDate.now().toString(),
        anchorEpisode: Int? = null,
    ): List<String> {
        val keys = LinkedHashSet<String>(16)
        nextEpisode(todayIso)?.stillPath?.takeIf { it.isNotEmpty() }?.let { keys.add(it) }
        currentStillPath?.takeIf { it.isNotEmpty() }?.let { keys.add(it) }
        backdropPath?.takeIf { it.isNotEmpty() }?.let { keys.add(it) }
        val eps = episodesBySeason[loadedSeason].orEmpty()
        if (eps.isNotEmpty()) {
            val targetEp = anchorEpisode ?: if (loadedSeason == currentSeason) currentEpisode else eps.first().optInt("episode", 1)
            val anchorIdx = eps.indexOfFirst { it.optInt("episode", -1) == targetEp }.coerceAtLeast(0)
            val from = (anchorIdx - 4).coerceAtLeast(0)
            val to = (anchorIdx + 5).coerceAtMost(eps.lastIndex)
            for (i in from..to) {
                eps[i].str("still_path")?.takeIf { it.isNotEmpty() }?.let { keys.add(it) }
            }
        }
        return keys.take(MAX_OVERLAY_ART_KEYS)
    }

    fun toEngineJson(
        durationSecs: Double,
        todayIso: String = LocalDate.now().toString(),
        suppressCredits: Boolean = false,
    ): String {
        val next = nextEpisode(todayIso)
        val seasonsArr = JSONArray()
        for (s in seasons) {
            seasonsArr.put(
                JSONObject()
                    .put("season_number", s.optInt("season_number", 1))
                    .put("name", s.str("name") ?: "Season ${s.optInt("season_number", 1)}")
                    .put("overview", s.str("overview").orEmpty())
                    .put("episode_count", s.optInt("episode_count", 0))
                    .put("poster_path", s.str("poster_path") ?: JSONObject.NULL),
            )
        }
        val episodesArr = JSONArray()
        for (ep in episodesBySeason[loadedSeason].orEmpty()) {
            val obj = JSONObject()
                .put("season", ep.optInt("season", loadedSeason))
                .put("episode", ep.optInt("episode", 1))
                .put("title", ep.str("title") ?: "Episode ${ep.optInt("episode", 1)}")
                .put("overview", ep.str("overview").orEmpty())
                .put("runtime_mins", ep.intOrNull("runtime_mins") ?: JSONObject.NULL)
                .put("still_path", ep.str("still_path") ?: JSONObject.NULL)
                .put("progress", ep.optJSONObject("progress") ?: JSONObject.NULL)
            episodesArr.put(obj)
        }
        val nextObj = if (next != null) {
            JSONObject()
                .put("season", next.season)
                .put("episode", next.episode)
                .put("title", next.title)
                .put("overview", next.overview)
                .put("still_path", next.stillPath ?: JSONObject.NULL)
                .put("runtime_mins", next.runtimeMins ?: JSONObject.NULL)
                .put("pre_resolved", next.preResolved)
        } else {
            JSONObject.NULL
        }

        return JSONObject()
            .put("active", true)
            .put("series_id", seriesId)
            .put("show_title", showTitle)
            .put("is_anime", isAnime)
            .put("current_season", currentSeason)
            .put("current_episode", currentEpisode)
            .put("episode_title", episodeTitle)
            .put("credits_window_secs", if (suppressCredits) 0.0 else creditsWindowSecs(durationSecs))
            .put("credits_exact", hasExactCreditsChapter(durationSecs))
            .put("ended", ended)
            .put("current_still_path", currentStillPath ?: JSONObject.NULL)
            .put("backdrop_path", backdropPath ?: JSONObject.NULL)
            .put("seasons", seasonsArr)
            .put("loaded_season", loadedSeason)
            .put("episodes", episodesArr)
            .put("next_episode", nextObj)
            .toString()
    }

    private fun preResolvedKey(): String? =
        preResolved?.let { targetKey(it.mediaId, it.season, it.episode) }

    private fun isPreResolved(mediaId: String, season: Int, episode: Int): Boolean =
        targetKey(mediaId, season, episode) == preResolvedKey()

    companion object {
        const val INACTIVE_JSON = """{"active":false}"""
        private const val MIN_DURATION_FOR_WINDOWS_SECS = 120.0
        private const val TV_CREDITS_CAP_SECS = 75.0
        private const val ANIME_CREDITS_CAP_SECS = 115.0
        private const val PRE_RESOLVE_WINDOW_SECS = 90.0
        private const val MAX_OVERLAY_ART_KEYS = 16

        private fun hasAnimeGenre(item: JSONObject?): Boolean {
            val arr = item?.optJSONArray("genres") ?: return false
            for (i in 0 until arr.length()) {
                if (arr.optString(i, "").equals("anime", ignoreCase = true)) return true
            }
            return false
        }

        private fun targetKey(mediaId: String, season: Int, episode: Int): String =
            "${MediaIds.normalize(mediaId)}:$season:$episode"

        internal fun isAired(obj: JSONObject, todayIso: String): Boolean {
            val raw = obj.str("air_date")?.trim().orEmpty()
            if (raw.isEmpty()) return true
            val datePrefix = raw.take(10)
            return datePrefix <= todayIso
        }
    }
}
