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
        val displaySeason: Int? = null,
        /** The work a special of an anime franchise belongs to. */
        val workId: Long? = null,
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
        isNativeWorkSeries && initialContext.season != 0 && initialContext.wireWorkId == null && initialContext.wireMediaId == null
    val workId: Long?
        get() = if (isNativeWorkSeries) (workIdForSeason(containerSeason) ?: initialWorkId) else null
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
    /** The work the playing special belongs to: the Specials list holds those of several. */
    private var currentSpecialWork: Long? = specialWorkOf(initialContext)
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
    val suppressUpNext: Boolean get() = externalSegments.suppressUpNext || morePartsFollow

    /** The playing file is an earlier part of a split episode: its end is not the episode's. */
    var morePartsFollow: Boolean = false
        set(value) {
            if (field == value) return
            field = value
            segVersion++
        }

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
    // Zero explicitly selects Specials. Only an unhinted resume can adopt an inline host.
    private var inferSpecialHost = initialContext.displaySeason == null
    var containerSeason: Int = initialContext.displaySeason ?: currentSeason
        private set
    var loadedSeason: Int = containerSeason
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
        if (isNativeWorkSeries && context.season != 0 && context.wireWorkId == null && context.wireMediaId == null) {
            val anchored = anchorSeasonForNative()
            currentSeason = anchored ?: (context.season ?: currentSeason)
            needsInitialSpineAnchor = anchored == null
        } else {
            needsInitialSpineAnchor = false
            currentSeason = context.season ?: currentSeason
        }
        currentEpisode = context.episode ?: currentEpisode
        currentSpecialWork = specialWorkOf(context)
        requestedSeason = null
        inferSpecialHost = context.displaySeason == null
        containerSeason = context.displaySeason ?: currentSeason
        loadedSeason = containerSeason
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
                    containerSeason = matchedSeason
                }
            }
        }
        val activeSeason = detail.intOrNull("active_season")
        val eps = detail.optJSONArray("episodes")?.objects().orEmpty()
        if (eps.isNotEmpty()) {
            val epSeason = activeSeason ?: eps.first().optInt("season", currentSeason)
            episodesBySeason[epSeason] = eps
            if (loadedSeason !in episodesBySeason && epSeason == containerSeason) {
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
        episodesBySeason[season] = eps
        // Late replies still populate the cache, but cannot move the episode tray.
        if (selectLoadedSeason && (requestedSeason == null || requestedSeason == season)) {
            loadedSeason = season
        }
        refreshCurrentEpisodeMetadata()
    }

    private fun specialWorkOf(context: PlayContext): Long? =
        context.effectiveWireWorkId?.takeIf { isNativeWorkSeries && context.season == 0 }

    private fun JSONObject.isCurrent(bucket: Int) =
        isUnit(currentSeason, currentEpisode, currentSpecialWork, listSeason = bucket)

    fun markEpisodeWatchedLocal(season: Int, episode: Int) {
        for ((bucket, list) in episodesBySeason) for (ep in list) {
            // The same special can be in its season's list and in Specials.
            if (isNativeWorkSeries && season == 0 && bucket != containerSeason &&
                (currentSpecialWork == null || ep.longOrNull("work_id") == null)
            ) continue
            if (!ep.isUnit(season, episode, currentSpecialWork, listSeason = bucket)) continue
            ep.put("progress", JSONObject().put("season", season).put("episode", episode)
                .put("percent", 100.0).put("watched", true))
        }
    }

    private fun refreshCurrentEpisodeMetadata() {
        if (inferSpecialHost && currentSeason == 0 && containerSeason == 0) {
            episodesBySeason.keys.filter { bucket ->
                bucket > 0 && episodesFor(bucket).any { it.isCurrent(bucket) }
            }.minOrNull()?.let { host ->
                containerSeason = host
                if (requestedSeason == null) loadedSeason = host
            }
        }
        val host = containerSeason
        val ep = episodesFor(host).firstOrNull { it.isCurrent(host) }
            ?: episodesBySeason.firstNotNullOfOrNull { (bucket, list) ->
                list.firstOrNull { it.isCurrent(bucket) }
            }
        if (ep != null) {
            episodeTitle = ep.str("title").orEmpty()
            currentStillPath = ep.str("still_path") ?: currentStillPath
        } else {
            episodeTitle = ""
        }
    }

    private fun currentIndex(list: List<JSONObject>) =
        list.indexOfFirst { it.isCurrent(containerSeason) }

    private fun followingSeason(todayIso: String): Int? = if (containerSeason <= 0) null else seasons.asSequence()
        .filter { it.optInt("episode_count", 1) > 0 && isAired(it, todayIso) }
        .map { it.optInt("season_number", 0) }
        .filter { it > containerSeason }
        .minOrNull()

    // Wrestling feeds can be newest-first. Documentaries and local lists
    // can share that genre while already being in playback order.
    private fun playbackOrder(season: Int): List<JSONObject> {
        val list = episodesFor(season)
        if (!isWrestling || season <= 0) return list
        val first = list.firstOrNull { it.optInt("season", season) == season } ?: return list
        val last = list.last { it.optInt("season", season) == season }
        val start = first.str("air_date")
        val end = last.str("air_date")
        val descending = if (!start.isNullOrBlank() && !end.isNullOrBlank() && start != end) {
            start > end
        } else first.optInt("episode") > last.optInt("episode")
        return if (descending) list.asReversed() else list
    }

    private fun laterEpisode(list: List<JSONObject>, index: Int, todayIso: String): JSONObject? =
        list.subList(index + 1, list.size)
            .firstOrNull { isAired(it, todayIso) }

    fun nextSeasonToPreload(todayIso: String = LocalDate.now().toString()): Int? {
        val list = playbackOrder(containerSeason)
        val index = currentIndex(list)
        if (index < 0 || laterEpisode(list, index, todayIso) != null) return null
        return followingSeason(todayIso)?.takeUnless { it in episodesBySeason }
    }

    fun nextEpisode(todayIso: String = LocalDate.now().toString()): NextEpisode? {
        val list = playbackOrder(containerSeason)
        val index = currentIndex(list)
        if (index < 0) return null
        val later = laterEpisode(list, index, todayIso)
        val bucket = if (later != null) containerSeason else followingSeason(todayIso) ?: return null
        val ep = later ?: playbackOrder(bucket).firstOrNull {
            !it.isCurrent(bucket) && isAired(it, todayIso)
        } ?: return null
        val s = ep.optInt("season", bucket)
        val e = ep.intOrNull("episode") ?: return null
        val work = ep.longOrNull("work_id")?.takeIf { isNativeWorkSeries && s == 0 }
        return NextEpisode(
            season = s, episode = e, displaySeason = bucket.takeIf { s == 0 }, workId = work,
            title = ep.str("title") ?: UnitLabels.fallbackTitle(s, e),
            overview = ep.str("overview").orEmpty(),
            stillPath = ep.str("still_path"),
            runtimeMins = ep.intOrNull("runtime_mins"),
            preResolved = getPreResolved(seriesId, s, e, work) != null,
            watched = isEpisodeWatched(ep),
        )
    }

    fun nextEpisodeLabel(todayIso: String = LocalDate.now().toString()): String? {
        val nxt = nextEpisode(todayIso) ?: return null
        if (UnitLabels.titleHasNumber(nxt.season, nxt.episode, nxt.title)) return nxt.title
        return "${UnitLabels.tag(nxt.season, nxt.episode)} · ${nxt.title}"
    }

    private fun refreshCreditsCache(durationSecs: Double) {
        val durKey = durationSecs.toInt()
        if (durKey == creditsCacheDur && segVersion == creditsCacheVersion) return
        creditsCacheDur = durKey
        creditsCacheVersion = segVersion
        if (durationSecs < MIN_DURATION_FOR_WINDOWS_SECS || suppressUpNext) {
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
        if (durationSecs < MIN_DURATION_FOR_WINDOWS_SECS || morePartsFollow) return null
        val leadWindow = maxOf(PRE_RESOLVE_WINDOW_SECS, creditsWindowSecs(durationSecs) + 25.0).coerceAtMost(210.0)
        if ((durationSecs - positionSecs) > leadWindow) return null
        val nxt = nextEpisode(todayIso) ?: return null
        val key = targetKey(seriesId, nxt.season, nxt.episode, nxt.workId)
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

    fun markPreResolveInFlight(season: Int, episode: Int, workId: Long? = null) {
        preResolveInFlightKey = targetKey(seriesId, season, episode, workId)
    }

    fun clearPreResolveInFlight(season: Int, episode: Int, workId: Long? = null) {
        if (preResolveInFlightKey == targetKey(seriesId, season, episode, workId)) {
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
        clearPreResolveInFlight(season, episode, specialWorkOf(context))
        preResolvedAtMs = requestedAtMs
        preResolved = PreResolvedTarget(seriesId, season, episode, context, resolved, resolveId)
    }

    fun getPreResolved(mediaId: String, season: Int, episode: Int, workId: Long? = null): PreResolvedTarget? {
        val target = preResolved ?: return null
        // Keep the key in shouldPreResolve so a long pause never polls the
        // providers. Play Next alone can fetch a new offer after expiry.
        if (target.resolved.json.has("season_plan") &&
            elapsedMs() - preResolvedAtMs !in 0L until SEASON_OFFER_TTL_MS
        ) return null
        return target.takeIf {
            MediaIds.normalize(it.mediaId) == MediaIds.normalize(mediaId) &&
                it.season == season &&
                it.episode == episode &&
                (season != 0 || workId == null || specialWorkOf(it.context) == workId)
        }
    }

    fun workIdForSeason(season: Int): Long? =
        seasons.firstOrNull { it.optInt("season_number", -1) == season }
            ?.longOrNull("work_id")
            ?.takeIf { it > 0L }

    /** The work to ask for the units of [season]. The Specials have none of their own. */
    fun listingWorkFor(season: Int): Long? =
        workIdForSeason(season) ?: workPartFor(season)?.longOrNull("listed_by")?.takeIf { it > 0L }

    fun workPartFor(season: Int): JSONObject? =
        seasons.firstOrNull { it.optInt("season_number", -1) == season }

    fun contextFor(next: NextEpisode): PlayContext =
        buildContextFor(next.season, next.episode, next.displaySeason, next.workId).copy(unitTitle = next.title)

    fun buildContextFor(season: Int, episode: Int, displaySeason: Int? = null, specialWorkId: Long? = null): PlayContext {
        val base = PlayContext.of(seriesId, seriesItem, season, episode).withOriginalLanguage(originalLanguage)
        if (!isNativeWorkSeries) return base.copy(displaySeason = displaySeason)
        val part = if (season == 0) displaySeason ?: containerSeason else season
        val seasonObj = seasons.firstOrNull { it.optInt("season_number", -1) == part }
            ?.takeUnless { part == 0 }
            ?: specialWorkId?.let { work -> seasons.firstOrNull { it.longOrNull("work_id") == work } }
        return WorkDetailAdapter.bindSpinePart(
            base.copy(displaySeason = displaySeason),
            adaptedDetail = null,
            seasonObjOverride = seasonObj,
            seasonIsSpineIndex = true,
            specialWorkId = specialWorkId,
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
            val anchorIdx = eps.indexOfFirst {
                if (anchorEpisode == null) it.isCurrent(loadedSeason) else it.isUnit(loadedSeason, anchorEpisode, null, loadedSeason)
            }.coerceAtLeast(0)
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
                .put("display_season", ep.intOrNull("display_season"))
                .putOpt("work_id", ep.longOrNull("work_id"))
                .put("episode", ep.optInt("episode", 1))
                .put("title", ep.str("title") ?: UnitLabels.fallbackTitle(ep.optInt("season", loadedSeason), ep.optInt("episode", 1)))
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
                .put("display_season", next.displaySeason)
                .putOpt("work_id", next.workId)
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
            .put("container_season", containerSeason)
            .put("current_episode", currentEpisode)
            .putOpt("current_work_id", currentSpecialWork)
            .put("episode_title", episodeTitle)
            .put("credits_window_secs", if (suppressCredits || suppressUpNext) 0.0 else creditsWindowSecs(durationSecs))
            .put("credits_exact", !suppressCredits && !suppressUpNext && hasExactCreditsChapter(durationSecs))
            .put("suppress_up_next", suppressUpNext)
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
        preResolved?.let { targetKey(it.mediaId, it.season, it.episode, specialWorkOf(it.context)) }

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
        val isMovieOrTitle = scope == "title" || kind.equals("movie", ignoreCase = true) ||
            mediaId.startsWith("movie:", ignoreCase = true)

        var workSeason: Int? = null
        var mediaSeason: Int? = null
        var filmSeason: Int? = null
        if (isNativeWorkSeries || !isMovieOrTitle) {
            val checkFilm = isNativeWorkSeries && (scope == "title" || scope == null || kind.equals("movie", ignoreCase = true))
            val validWorkId = workId?.takeIf { it > 0L }
            for (s in seasons) {
                val sNum = s.intOrNull("season_number") ?: continue
                val matchesWork = validWorkId != null && s.longOrNull("work_id") == validWorkId
                val matchesMedia = s.str("media_id")?.let { MediaIds.normalize(it) == normIncoming } == true
                if (matchesWork && workSeason == null) workSeason = sNum
                if (matchesMedia && mediaSeason == null) mediaSeason = sNum
                if (checkFilm && filmSeason == null && s.str("entity_kind") == "movie" && (matchesWork || matchesMedia)) {
                    filmSeason = sNum
                }
            }
        }

        val targetSeason: Int
        val effectiveScope: String
        val targetEpisode: Int?
        if (filmSeason != null) {
            // Single-film part inside an anime franchise spine: map strictly to unit 1 of its season.
            targetSeason = filmSeason
            effectiveScope = "episode"
            targetEpisode = 1
        } else {
            if (isMovieOrTitle) return false
            val parsed = MediaRef.parse(mediaId)
            val sameTmdb = !isNativeWorkSeries && tmdbId > 0L && parsed.kind != "movie" && parsed.tmdbId == tmdbId
            val matchesShow = normIncoming == normSeries ||
                sameTmdb ||
                workSeason != null ||
                mediaSeason != null ||
                // The host of a special need not be a part this viewer sees.
                (isNativeWorkSeries && workId != null && (workId == initialWorkId || season == 0))
            if (!matchesShow) return false
            targetSeason = (if (isNativeWorkSeries && season != 0) (workSeason ?: mediaSeason ?: season) else season) ?: return false
            effectiveScope = scope ?: if (episode != null) "episode" else "season"
            if (effectiveScope != "episode" && effectiveScope != "season") return false
            targetEpisode = episode
        }

        // A special is its own work's, in the list of the season that shows it and in Specials.
        val special = isNativeWorkSeries && targetSeason == 0
        val specialHost = workSeason ?: mediaSeason
        val specialWork = workId?.takeIf { it > 0L } ?: specialHost?.let(::workIdForSeason)
        if (special && specialHost == null && specialWork == null) return false
        var changed = false
        for ((bucket, eps) in episodesBySeason) for (ep in eps) {
            if (special) {
                val work = ep.longOrNull("work_id")
                if (if (work != null && specialWork != null) work != specialWork else bucket != specialHost) continue
            }
            if (ep.optInt("season", bucket) != targetSeason) continue
            if (effectiveScope == "episode" && (targetEpisode == null || ep.optInt("episode", -1) != targetEpisode)) continue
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

        private fun targetKey(mediaId: String, season: Int, episode: Int, specialWorkId: Long?): String =
            "${MediaIds.normalize(mediaId)}:$season:$episode" + if (season == 0 && specialWorkId != null) ":$specialWorkId" else ""

        internal fun isAired(obj: JSONObject, todayIso: String): Boolean {
            val raw = obj.str("air_date")?.trim().orEmpty()
            if (raw.isEmpty()) return true
            val datePrefix = raw.take(10)
            return datePrefix <= todayIso
        }
    }
}
