package tv.getvelvet

import org.json.JSONArray
import org.json.JSONObject
import java.time.LocalDate
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToLong

/**
 * Ephemeral multi-episode playback queue and series metadata cache for the active series/anime
 * session. Owned by [MainActivity] on the main thread and pushed to the Zig engine via
 * `nativeSetPlaybackQueueJson`.
 */
class PlaybackSeriesQueue(
    initialContext: PlayContext,
    val tmdbId: Long,
    private val elapsedMs: () -> Long = { System.nanoTime() / 1_000_000L },
) {
    data class NextEpisode(
        val season: Int,
        val episode: Int,
        val title: String,
        val overview: String,
        val stillPath: String?,
        val runtimeMins: Int?,
        val preResolved: Boolean = false,
        val watched: Boolean = false,
    )

    data class PreResolvedTarget(
        val mediaId: String,
        val season: Int,
        val episode: Int,
        val context: PlayContext,
        val resolved: VelvetBrainClient.ResolvedStreams,
        val resolveId: Long = 0L,
    )

    /**
     * Segment markers fetched ahead for the next episode, promoted by [advanceTo] when the
     * same episode starts. Chapters are reused only when the stream [url] matches exactly.
     */
    data class SegmentPrefetch(
        val mediaId: String,
        val season: Int,
        val episode: Int,
        val url: String? = null,
        val chapters: List<MkvChapterReader.Chapter>? = null,
        val external: VelvetBrainClient.EpisodeSegments? = null,
    )

    val seriesId: String = initialContext.mediaId
    private val isNativeWorkSeries: Boolean =
        seriesId.startsWith("al:") || seriesId.startsWith("work:")
    private val initialWorkId: Long? =
        if (isNativeWorkSeries) {
            (initialContext.wireWorkId
                ?: initialContext.item?.longOrNull("work_id")
                ?: seriesId.takeIf { it.startsWith("work:") }?.removePrefix("work:")?.toLongOrNull())
                ?.takeIf { it > 0L }
        } else {
            null
        }
    private var needsInitialSpineAnchor: Boolean =
        isNativeWorkSeries && initialContext.wireWorkId == null && initialContext.wireMediaId == null
    val workId: Long?
        get() = if (isNativeWorkSeries) (workIdForSeason(currentSeason) ?: initialWorkId) else null
    var showTitle: String = initialContext.item?.str("title")?.takeIf { it.isNotEmpty() } ?: initialContext.title
        private set
    var isAnime: Boolean = initialContext.kind == "anime" ||
        initialContext.mediaId.startsWith("anime:") ||
        initialContext.mediaId.startsWith("al:") ||
        initialContext.mediaId.startsWith("work:") ||
        hasAnimeGenre(initialContext.item)
        private set

    /** A wrestling show (the Brain tags it with the "Wrestling" genre): no Up Next countdown. */
    var isWrestling: Boolean = hasGenre(initialContext.item, WRESTLING_GENRE)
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

    /** The MKV chapter probe for the current episode has answered (or given up). */
    var chaptersSettled: Boolean = false
        private set
    private var externalSegments: VelvetBrainClient.EpisodeSegments = VelvetBrainClient.EpisodeSegments.EMPTY
    val suppressUpNext: Boolean get() = externalSegments.suppressUpNext

    /** The Brain's segment lookup for the current episode has answered (or given up). */
    var externalSettled: Boolean = false
        private set

    /** Highest precedence timeline response applied so far (0 = none, 1 = initial GET, 2 = duration-aware GET/POST). */
    private var externalTimelineRank: Int = 0

    /** True once a duration-aware timeline request (rank >= 2) has been fired for the current episode. */
    var timelineRefinedSent: Boolean = false

    /** Bumped whenever a segment source changes; part of the [resolvedSegments] & credits memo keys. */
    var segVersion: Int = 0
        private set
    private var segCacheDur = Int.MIN_VALUE
    private var segCacheVersion = -1
    private var segCache: List<MkvChapterReader.SkipSegment> = emptyList()
    private var creditsCacheDur = Int.MIN_VALUE
    private var creditsCacheVersion = -1
    private var creditsCacheExact = false
    private var creditsCacheWindowSecs = 0.0

    /** The current stream can seek (live or unseekable streams never offer a skip). */
    var seekable: Boolean = true

    /** Set when playback resumed mid-episode, so the engine never auto-skips on resume. */
    var suppressAutoSkip: Boolean = false

    private var segmentPrefetch: SegmentPrefetch? = null

    val segmentsSettled: Boolean get() = chaptersSettled && externalSettled

    private val seasons: MutableList<JSONObject> = mutableListOf()
    private val episodesBySeason: MutableMap<Int, List<JSONObject>> = HashMap()
    private var requestedSeason: Int? = null
    var loadedSeason: Int = currentSeason
        private set

    private var preResolveInFlightKey: String? = null
    private var preResolved: PreResolvedTarget? = null
    private var preResolvedAtMs = 0L

    fun seasonsCount(): Int = seasons.size

    fun episodesFor(season: Int): List<JSONObject> = episodesBySeason[season].orEmpty()

    private fun anchorSeasonForNative(): Int? =
        seasons.firstOrNull { s ->
            (initialWorkId != null && s.longOrNull("work_id") == initialWorkId) ||
                s.str("media_id") == seriesId
        }?.intOrNull("season_number")

    /**
     * Reuses fetched seasons, episode lists, and show metadata when advancing within the same
     * show. A [SegmentPrefetch] for the new episode is promoted (chapters only when
     * [streamUrl] matches the prefetched URL) and then cleared.
     */
    fun advanceTo(context: PlayContext, streamUrl: String? = null): PlaybackSeriesQueue {
        if (isNativeWorkSeries && context.wireWorkId == null && context.wireMediaId == null) {
            val anchored = anchorSeasonForNative()
            currentSeason = anchored ?: (context.season ?: currentSeason)
            needsInitialSpineAnchor = anchored == null
        } else {
            needsInitialSpineAnchor = false
            currentSeason = context.season ?: currentSeason
        }
        currentEpisode = context.episode ?: currentEpisode
        requestedSeason = null
        loadedSeason = currentSeason
        ended = false
        resetSegments()
        val prefetch = segmentPrefetch
        segmentPrefetch = null
        if (prefetch != null &&
            MediaIds.normalize(prefetch.mediaId) == MediaIds.normalize(seriesId) &&
            prefetch.season == currentSeason &&
            prefetch.episode == currentEpisode
        ) {
            prefetch.external?.let { setExternalSegments(it) }
            if (prefetch.chapters != null && prefetch.url != null && prefetch.url == streamUrl) {
                setStreamChapters(prefetch.chapters)
            }
        }
        preResolveInFlightKey = null
        preResolved = null
        if (context.originalLanguage != null) {
            originalLanguage = context.originalLanguage
        }
        if (context.item != null) {
            seriesItem = context.item
            context.item.str("title")?.takeIf { it.isNotEmpty() }?.let { showTitle = it }
            isAnime = isAnime || context.kind == "anime" || context.mediaId.startsWith("anime:") || hasAnimeGenre(context.item)
            isWrestling = isWrestling || hasGenre(context.item, WRESTLING_GENRE)
            backdropPath = context.item.str("backdrop_path") ?: context.item.str("landscape_path") ?: backdropPath
            if (originalLanguage == null) {
                TrackCatalog.normalizeLanguageTag(context.item.str("original_language"))?.let { originalLanguage = it }
            }
        }
        refreshCurrentEpisodeMetadata()
        return this
    }

    /** Stores the probed MKV chapters and marks the chapter source settled. */
    fun setStreamChapters(chapters: List<MkvChapterReader.Chapter>) {
        streamChapters = chapters
        chaptersSettled = true
        segVersion++
    }

    fun streamChaptersSnapshot(): List<MkvChapterReader.Chapter> = streamChapters

    /** The chapter probe finished without chapters (non-MKV, none, or an error). */
    fun markChaptersSettled() {
        if (chaptersSettled) return
        chaptersSettled = true
        segVersion++
    }

    /** Stores the Brain's segment markers and marks the external source settled. */
    fun setExternalSegments(segments: VelvetBrainClient.EpisodeSegments, rank: Int = 1) {
        if (rank < externalTimelineRank) return
        externalTimelineRank = rank
        externalSegments = segments
        externalSettled = true
        segVersion++
    }

    /** The Brain's lookup finished without markers (404, error, or nothing known). */
    fun markExternalSettled() {
        if (externalSettled) return
        externalSettled = true
        segVersion++
    }

    /** Timeout: stop waiting on either source. Returns true when anything changed. */
    fun forceSegmentsSettled(): Boolean {
        if (segmentsSettled) return false
        chaptersSettled = true
        externalSettled = true
        segVersion++
        return true
    }

    private fun resetSegments() {
        streamChapters = emptyList()
        chaptersSettled = false
        externalSegments = VelvetBrainClient.EpisodeSegments.EMPTY
        externalSettled = false
        externalTimelineRank = 0
        timelineRefinedSent = false
        seekable = true
        suppressAutoSkip = false
        segVersion++
    }

    /** True when segments for [season]/[episode] are already prefetched or being prefetched. */
    fun hasSegmentPrefetch(season: Int, episode: Int): Boolean =
        segmentPrefetch?.let { it.season == season && it.episode == episode } == true

    /** Starts (or restarts) a prefetch slot for the next episode, replacing any other one. */
    fun beginSegmentPrefetch(season: Int, episode: Int, url: String? = null) {
        val existing = segmentPrefetch
        segmentPrefetch = if (existing != null && existing.season == season && existing.episode == episode) {
            if (url != null && url != existing.url) existing.copy(url = url, chapters = null) else existing
        } else {
            SegmentPrefetch(seriesId, season, episode, url)
        }
    }

    fun storePrefetchedExternal(season: Int, episode: Int, segments: VelvetBrainClient.EpisodeSegments) {
        val slot = segmentPrefetch?.takeIf { it.season == season && it.episode == episode } ?: return
        segmentPrefetch = slot.copy(external = segments)
    }

    fun storePrefetchedChapters(season: Int, episode: Int, url: String, chapters: List<MkvChapterReader.Chapter>) {
        val slot = segmentPrefetch?.takeIf { it.season == season && it.episode == episode && it.url == url } ?: return
        segmentPrefetch = slot.copy(chapters = chapters)
    }

    internal fun segmentPrefetchFor(season: Int, episode: Int): SegmentPrefetch? =
        segmentPrefetch?.takeIf { it.season == season && it.episode == episode }

    /**
     * Intro / recap segments for this episode, at most one per kind, sorted by start.
     * Per kind, an MKV chapter beats the Brain's database; database spans must pass the same
     * bounds, end at least 15 s before the end, not overlap an MKV span by more than 1 s, and
     * are never `exact` (so never auto-skipped). Memoized on (whole seconds, [segVersion]):
     * steady-state playback ticks allocate nothing here.
     */
    fun resolvedSegments(durationSecs: Double): List<MkvChapterReader.SkipSegment> {
        val durKey = durationSecs.toInt()
        if (durKey == segCacheDur && segVersion == segCacheVersion) return segCache
        segCache = computeSegments(durationSecs)
        segCacheDur = durKey
        segCacheVersion = segVersion
        return segCache
    }

    private fun computeSegments(durationSecs: Double): List<MkvChapterReader.SkipSegment> {
        if (durationSecs < MkvChapterReader.MIN_SEGMENT_DURATION_SECS) return emptyList()
        val mkv = MkvChapterReader.findSkipSegments(streamChapters, durationSecs)
        fun pick(kind: MkvChapterReader.SegmentKind): MkvChapterReader.SkipSegment? {
            mkv.firstOrNull { it.kind == kind }?.let { return it }
            return externalSegments.segments
                .asSequence()
                .filter { !it.displayOnly && it.kind == kind }
                .filter { MkvChapterReader.withinSegmentBounds(kind, it.startSecs, it.endSecs, durationSecs) }
                .filter {
                    // Opening/recap must end >= 15s before EOF; credits/preview under post-credits
                    // stinger suppression may end closer to the stinger.
                    kind == MkvChapterReader.SegmentKind.CREDITS ||
                        kind == MkvChapterReader.SegmentKind.PREVIEW ||
                        it.endSecs <= durationSecs - 15.0
                }
                .filter { ext -> mkv.none { overlapSecs(ext.startSecs, ext.endSecs, it.startSecs, it.endSecs) > 1.0 } }
                .minByOrNull { it.startSecs }
                ?.let { MkvChapterReader.SkipSegment(kind, it.startSecs, it.endSecs, exact = false) }
        }
        val out = ArrayList<MkvChapterReader.SkipSegment>(MAX_SEGMENTS)
        out.addAll(
            MkvChapterReader.combineRecapAndIntro(
                pick(MkvChapterReader.SegmentKind.RECAP),
                pick(MkvChapterReader.SegmentKind.INTRO),
            ),
        )
        // When a post-credits stinger suppresses Up Next, offer manual Skip Credits / Skip Preview
        // instead of cutting across the stinger.
        if (externalSegments.suppressUpNext) {
            pick(MkvChapterReader.SegmentKind.CREDITS)?.let { out += it }
            pick(MkvChapterReader.SegmentKind.PREVIEW)?.let { out += it }
        }
        return out.take(MAX_SEGMENTS)
    }

    /** Normalized chapter tick fractions (0.02..0.98, max 16, min 1.5% spacing) for Fore-Edge scrub bar. */
    fun chapterTickFractions(durationSecs: Double): List<Double> {
        if (durationSecs < MIN_DURATION_FOR_WINDOWS_SECS) return emptyList()
        val rawStarts = ArrayList<Double>(24)
        for (ch in streamChapters) {
            if (ch.startSecs > 0.0) rawStarts += ch.startSecs
        }
        for (ch in externalSegments.chapters) {
            if (ch.startSecs > 0.0) rawStarts += ch.startSecs
        }
        if (rawStarts.isEmpty()) return emptyList()
        rawStarts.sort()
        val ticks = ArrayList<Double>(MAX_CHAPTER_TICKS)
        var last = -1.0
        for (s in rawStarts) {
            val u = s / durationSecs
            if (u < 0.02 || u > 0.98) continue
            if (last >= 0.0 && (u - last) < 0.015) continue
            ticks += round3(u)
            last = u
            if (ticks.size >= MAX_CHAPTER_TICKS) break
        }
        return ticks
    }

    /**
     * Index into [resolvedSegments] of the segment playing at [posSecs], or -1. Mirrors the
     * engine: `start <= pos < end - 1` with at least 2 s left, never in the credits window,
     * and only on a seekable stream.
     */
    fun segmentPhase(posSecs: Double, durationSecs: Double): Int {
        if (!seekable) return -1
        val segs = resolvedSegments(durationSecs)
        if (segs.isEmpty()) return -1
        if (inCreditsTail(posSecs, durationSecs)) return -1
        for (i in segs.indices) {
            val seg = segs[i]
            if (seg.startSecs <= posSecs && posSecs < seg.endSecs - 1.0 && seg.endSecs - posSecs >= 2.0) return i
        }
        return -1
    }

    fun activeSegment(posSecs: Double, durationSecs: Double): MkvChapterReader.SkipSegment? =
        resolvedSegments(durationSecs).getOrNull(segmentPhase(posSecs, durationSecs))

    private fun inCreditsTail(posSecs: Double, durationSecs: Double): Boolean {
        val window = creditsWindowSecs(durationSecs)
        return window > 0.0 && (durationSecs - posSecs) <= window
    }

    /** The Brain's outro start when it passes the same bounds as an MKV credits chapter. */
    private fun validatedExternalOutro(durationSecs: Double): Double? {
        val s = externalSegments.outroStartSecs ?: return null
        if (durationSecs < MIN_DURATION_FOR_WINDOWS_SECS) return null
        if (s < durationSecs * 0.55 || s > durationSecs - 15.0 || durationSecs - s > 300.0) return null
        return s
    }

    fun mergeSeries(detail: JSONObject) {
        detail.optJSONObject("item")?.let { item ->
            seriesItem = item
            item.str("title")?.takeIf { it.isNotEmpty() }?.let { showTitle = it }
            isAnime = isAnime || item.str("kind") == "anime" || hasAnimeGenre(item)
            isWrestling = isWrestling || hasGenre(item, WRESTLING_GENRE)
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
            if (needsInitialSpineAnchor) {
                needsInitialSpineAnchor = false
                val matchedSeason = anchorSeasonForNative()
                if (matchedSeason != null && matchedSeason != currentSeason) {
                    if (loadedSeason == currentSeason) {
                        loadedSeason = matchedSeason
                    }
                    currentSeason = matchedSeason
                }
            }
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

    /** Record intent before any fetch, including a return to a season already in this queue. */
    fun requestSeason(season: Int): Boolean {
        requestedSeason = season
        if (episodesFor(season).isEmpty()) return false
        loadedSeason = season
        return true
    }

    fun mergeSeason(season: Int, seasonJson: JSONObject, selectLoadedSeason: Boolean = true) {
        val eps = seasonJson.optJSONArray("episodes")?.objects().orEmpty()
            .sortedBy { it.optInt("episode", 0) }
        episodesBySeason[season] = eps
        // Late replies still populate the cache, but cannot move the episode tray.
        if (selectLoadedSeason && (requestedSeason == null || requestedSeason == season)) {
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
                watched = isEpisodeWatched(inSeason),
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
                        watched = isEpisodeWatched(firstEp),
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

    private fun refreshCreditsCache(durationSecs: Double) {
        val durKey = durationSecs.toInt()
        if (durKey == creditsCacheDur && segVersion == creditsCacheVersion) return
        creditsCacheDur = durKey
        creditsCacheVersion = segVersion
        if (durationSecs < MIN_DURATION_FOR_WINDOWS_SECS || externalSegments.suppressUpNext) {
            creditsCacheExact = false
            creditsCacheWindowSecs = 0.0
            return
        }
        val mkvStart = MkvChapterReader.findCreditsStartSecs(streamChapters, durationSecs)
        creditsCacheExact = mkvStart != null
        val chapterStart = mkvStart ?: validatedExternalOutro(durationSecs)
        creditsCacheWindowSecs = if (chapterStart != null) {
            (durationSecs - chapterStart).coerceIn(15.0, 300.0)
        } else if (isAnime) {
            min(ANIME_CREDITS_CAP_SECS, durationSecs * 0.12)
        } else {
            min(TV_CREDITS_CAP_SECS, durationSecs * 0.10)
        }
    }

    /** MKV-only on purpose: a database outro never arms the exact-credits auto-play countdown. */
    fun hasExactCreditsChapter(durationSecs: Double): Boolean {
        refreshCreditsCache(durationSecs)
        return creditsCacheExact
    }

    /** MKV credits chapter, else a validated database outro, else the runtime heuristic. */
    fun creditsWindowSecs(durationSecs: Double): Double {
        refreshCreditsCache(durationSecs)
        return creditsCacheWindowSecs
    }

    fun inCreditsWindow(
        positionSecs: Double,
        durationSecs: Double,
        todayIso: String = LocalDate.now().toString(),
        exitHysteresisSecs: Double = 0.0,
    ): Boolean {
        val window = creditsWindowSecs(durationSecs)
        if (window <= 0.0 || nextEpisode(todayIso) == null) return false
        return (durationSecs - positionSecs) <= window + exitHysteresisSecs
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

    var printGeneration: Long = 0
        private set

    fun forgetPreResolved() {
        printGeneration++
        preResolveInFlightKey = null
        preResolved = null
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
        requestedAtMs: Long = elapsedMs(),
    ) {
        clearPreResolveInFlight(season, episode)
        preResolvedAtMs = requestedAtMs
        preResolved = PreResolvedTarget(seriesId, season, episode, context, resolved, resolveId)
    }

    fun getPreResolved(mediaId: String, season: Int, episode: Int): PreResolvedTarget? {
        val target = preResolved ?: return null
        // Keep the key in shouldPreResolve so a long pause never polls the
        // providers. Play Next alone can fetch a new offer after expiry.
        if (target.resolved.json.has("season_plan") &&
            elapsedMs() - preResolvedAtMs !in 0L until SEASON_OFFER_TTL_MS
        ) return null
        return target.takeIf {
            MediaIds.normalize(it.mediaId) == MediaIds.normalize(mediaId) &&
                it.season == season &&
                it.episode == episode
        }
    }

    fun workIdForSeason(season: Int): Long? =
        seasons.firstOrNull { it.optInt("season_number", -1) == season }
            ?.longOrNull("work_id")
            ?.takeIf { it > 0L }

    fun seasonNameFor(season: Int): String? =
        seasons.firstOrNull { it.optInt("season_number", -1) == season }
            ?.str("name")

    fun buildContextFor(season: Int, episode: Int): PlayContext {
        val base = PlayContext.of(seriesId, seriesItem, season, episode).withOriginalLanguage(originalLanguage)
        if (!isNativeWorkSeries) return base
        val seasonObj = seasons.firstOrNull { it.optInt("season_number", -1) == season }
        return WorkDetailAdapter.bindSpinePart(
            base,
            adaptedDetail = null,
            seasonObjOverride = seasonObj,
            seasonIsSpineIndex = true,
        )
    }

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
        playbackId: String = "",
        buffering: Boolean = false,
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
                .put("rating", EpisodeRatings.valid(ep) ?: JSONObject.NULL)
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
                .put("watched", next.watched)
        } else {
            JSONObject.NULL
        }

        val segmentsArr = JSONArray()
        for (seg in resolvedSegments(durationSecs)) {
            segmentsArr.put(
                JSONObject()
                    .put("kind", seg.kind.wire)
                    .put("start", round3(seg.startSecs))
                    .put("end", round3(seg.endSecs))
                    .put("exact", seg.exact),
            )
        }

        val ticksArr = JSONArray()
        for (u in chapterTickFractions(durationSecs)) {
            ticksArr.put(u)
        }

        return JSONObject()
            .put("active", true)
            .put("series_id", seriesId)
            .put("show_title", showTitle)
            .put("is_anime", isAnime)
            .put("is_wrestling", isWrestling)
            .put("current_season", currentSeason)
            .put("current_episode", currentEpisode)
            .put("episode_title", episodeTitle)
            .put("credits_window_secs", if (suppressCredits || externalSegments.suppressUpNext) 0.0 else creditsWindowSecs(durationSecs))
            .put("credits_exact", !suppressCredits && !externalSegments.suppressUpNext && hasExactCreditsChapter(durationSecs))
            .put("suppress_up_next", externalSegments.suppressUpNext)
            .put("buffering", buffering)
            .put("ended", ended)
            .put("current_still_path", currentStillPath ?: JSONObject.NULL)
            .put("backdrop_path", backdropPath ?: JSONObject.NULL)
            .put("seasons", seasonsArr)
            .put("loaded_season", loadedSeason)
            .put("episodes", episodesArr)
            .put("next_episode", nextObj)
            .put("segments", segmentsArr)
            .put("ticks", ticksArr)
            .put("segments_settled", segmentsSettled)
            .put("seekable", seekable)
            .put("suppress_auto_skip", suppressAutoSkip)
            .apply { if (playbackId.isNotEmpty()) put("playback_id", playbackId) }
            .toString()
    }

    private fun preResolvedKey(): String? =
        preResolved?.let { targetKey(it.mediaId, it.season, it.episode) }

    private fun isPreResolved(mediaId: String, season: Int, episode: Int): Boolean =
        getPreResolved(mediaId, season, episode) != null

    /**
     * Applies an external `watched_changed` broadcast directly to loaded queue episodes so
     * Up Next, Post-Episode, and already-loaded Episode Tray rows reflect mark/unmark changes
     * live during playback without reloading the catalog or restarting playback.
     */
    fun applyWatchedChanged(
        mediaId: String,
        scope: String?,
        watched: Boolean,
        season: Int?,
        episode: Int?,
        workId: Long? = null,
        kind: String? = null,
        todayIso: String = LocalDate.now().toString(),
    ): Boolean {
        val normIncoming = MediaIds.normalize(mediaId)
        val normSeries = MediaIds.normalize(seriesId)

        // Native-work anime franchise spines can include a single-film part (`entity_kind == "movie"`).
        // Match it strictly by exact work_id or typed media_id first and map it to unit 1 of that
        // exact season only, never touching unrelated cours or ordinary movie:<tmdb> collisions.
        if (isNativeWorkSeries) {
            val matchedFilmSeason = seasons.firstOrNull { s ->
                s.str("entity_kind") == "movie" && (
                    (workId != null && workId > 0L && s.longOrNull("work_id") == workId) ||
                        s.str("media_id")?.let { MediaIds.normalize(it) == normIncoming } == true
                    )
            }?.intOrNull("season_number")
            if (matchedFilmSeason != null && (scope == "title" || scope == null || kind.equals("movie", ignoreCase = true))) {
                val eps = episodesBySeason[matchedFilmSeason].orEmpty()
                var changed = false
                for (ep in eps) {
                    if (ep.optInt("episode", -1) != 1) continue
                    val wasWatched = isEpisodeWatched(ep)
                    if (watched) {
                        if (!wasWatched) {
                            val existing = ep.optJSONObject("progress")
                            val updated = if (existing != null) JSONObject(existing.toString()) else JSONObject()
                            updated.put("watched", true).put("percent", 100.0)
                            ep.put("progress", updated)
                            changed = true
                        }
                    } else if (wasWatched) {
                        ep.remove("progress")
                        changed = true
                    }
                }
                return changed
            }
        }

        if (scope == "title" || kind.equals("movie", ignoreCase = true) ||
            mediaId.startsWith("movie:", ignoreCase = true)
        ) {
            return false
        }
        val workSeason = workId?.takeIf { it > 0L }?.let { wid ->
            seasons.firstOrNull { it.longOrNull("work_id") == wid }?.intOrNull("season_number")
        }
        val mediaSeason = seasons.firstOrNull { s ->
            s.str("media_id")?.let { MediaIds.normalize(it) == normIncoming } == true
        }?.intOrNull("season_number")
        val parsed = MediaRef.parse(mediaId)
        val sameTmdb = !isNativeWorkSeries && tmdbId > 0L && parsed.kind != "movie" && parsed.tmdbId == tmdbId
        val matchesShow = normIncoming == normSeries ||
            sameTmdb ||
            workSeason != null ||
            mediaSeason != null ||
            (isNativeWorkSeries && workId != null && workId == initialWorkId)
        if (!matchesShow) return false

        val targetSeason = if (isNativeWorkSeries) (workSeason ?: mediaSeason ?: season) else season
        val effectiveScope = scope ?: if (episode != null) "episode" else if (targetSeason != null) "season" else return false
        if (effectiveScope != "episode" && effectiveScope != "season") return false
        var changed = false
        for ((sNum, eps) in episodesBySeason) {
            if (targetSeason == null || sNum != targetSeason) continue
            for (ep in eps) {
                if (effectiveScope == "episode" && (episode == null || ep.optInt("episode", -1) != episode)) continue
                if (effectiveScope == "season" && watched && !isAired(ep, todayIso)) continue
                val wasWatched = isEpisodeWatched(ep)
                if (watched) {
                    if (!wasWatched) {
                        val existing = ep.optJSONObject("progress")
                        val updated = if (existing != null) JSONObject(existing.toString()) else JSONObject()
                        updated.put("watched", true).put("percent", 100.0)
                        ep.put("progress", updated)
                        changed = true
                    }
                } else if (wasWatched) {
                    ep.remove("progress")
                    changed = true
                }
            }
        }
        return changed
    }

    private fun isEpisodeWatched(ep: JSONObject): Boolean {
        val pr = ep.optJSONObject("progress") ?: return false
        return pr.optBoolean("watched", false) || pr.optDouble("percent", 0.0) >= 98.0
    }

    companion object {
        const val INACTIVE_JSON = """{"active":false}"""
        private const val MIN_DURATION_FOR_WINDOWS_SECS = 120.0
        private const val TV_CREDITS_CAP_SECS = 75.0
        private const val ANIME_CREDITS_CAP_SECS = 115.0
        private const val PRE_RESOLVE_WINDOW_SECS = 90.0
        // Beyond the longest lead window (210 s), inside Brain's five-minute offer lifetime.
        private const val SEASON_OFFER_TTL_MS = 240_000L
        private const val MAX_OVERLAY_ART_KEYS = 16
        private const val MAX_SEGMENTS = 4
        private const val MAX_CHAPTER_TICKS = 16

        private fun round3(v: Double): Double = (v * 1000.0).roundToLong() / 1000.0

        private fun overlapSecs(aStart: Double, aEnd: Double, bStart: Double, bEnd: Double): Double =
            min(aEnd, bEnd) - max(aStart, bStart)

        private const val WRESTLING_GENRE = "Wrestling"

        private fun hasAnimeGenre(item: JSONObject?): Boolean = hasGenre(item, "anime")

        private fun hasGenre(item: JSONObject?, genre: String): Boolean {
            val arr = item?.optJSONArray("genres") ?: return false
            for (i in 0 until arr.length()) {
                if (arr.optString(i, "").equals(genre, ignoreCase = true)) return true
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
