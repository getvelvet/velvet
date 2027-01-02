package tv.getvelvet

import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import org.json.JSONArray
import org.json.JSONObject
import java.net.Inet6Address
import java.net.InetAddress
import java.time.Instant
import java.time.format.DateTimeParseException
import java.time.temporal.ChronoUnit
import java.util.Collections
import java.util.IdentityHashMap
import java.util.Locale
import kotlin.math.roundToInt
import kotlin.math.roundToLong

// Pure wire-format helpers (no Android types, so they run in JVM unit tests).
// Canonical structs: crates/velvet-proto/src/lib.rs.

/** Android's `optString` turns JSON null into the text "null"; these do not. */
fun JSONObject.str(name: String): String? =
    if (isNull(name)) null else optString(name).takeIf { it.isNotEmpty() }

fun JSONObject.intOrNull(name: String): Int? {
    if (isNull(name)) return null
    val value = optDouble(name)
    return if (value.isNaN()) null else value.toInt()
}

fun JSONObject.doubleOrNull(name: String): Double? {
    if (isNull(name)) return null
    return optDouble(name).takeIf { !it.isNaN() && !it.isInfinite() }
}

fun JSONObject.longOrNull(name: String): Long? = doubleOrNull(name)?.toLong()

fun JSONArray.objects(): List<JSONObject> = (0 until length()).mapNotNull { optJSONObject(it) }

private fun parseObject(json: String): JSONObject? =
    try {
        JSONObject(json)
    } catch (_: org.json.JSONException) {
        null
    }

/** D-pad codes shared by the JNI ABI (`code`) and `velvet_proto::DpadAction` (`wire`). */
enum class DpadAction(val code: Int, val wire: String) {
    UP(0, "up"),
    DOWN(1, "down"),
    LEFT(2, "left"),
    RIGHT(3, "right"),
    SELECT(4, "select"),
    LONG_SELECT(5, "long_select"),
    BACK(6, "back"),
    HOME(7, "home"),
    PLAY_PAUSE(8, "play_pause"),
    TRAILER(9, "trailer"),

    /** Remote Next / Skip Forward during playback: the engine hops to the next chapter start. */
    MEDIA_NEXT(10, "media_next"),

    /** Remote Previous / Skip Backward during playback: chapter restart or previous chapter. */
    MEDIA_PREV(11, "media_prev"),

    /** Numeric keypad digits for TV PIN entry (match Zig DpadAction.digit_0..digit_9). */
    DIGIT_0(12, "digit_0"),
    DIGIT_1(13, "digit_1"),
    DIGIT_2(14, "digit_2"),
    DIGIT_3(15, "digit_3"),
    DIGIT_4(16, "digit_4"),
    DIGIT_5(17, "digit_5"),
    DIGIT_6(18, "digit_6"),
    DIGIT_7(19, "digit_7"),
    DIGIT_8(20, "digit_8"),
    DIGIT_9(21, "digit_9");

    companion object {
        fun fromWire(value: String?): DpadAction? = entries.firstOrNull { it.wire == value }
    }
}

/** A box in whole pixels, relative to the video's parent view. */
data class PixelBox(val left: Int, val top: Int, val width: Int, val height: Int)

/** Where a trailer plays, in the engine's 1920x1080 virtual coordinates. */
data class TrailerRect(val x: Float, val y: Float, val w: Float, val h: Float) {
    /** Scales onto a parent of this size, clipped to it. Null when nothing would be visible. */
    fun toPixels(parentWidth: Int, parentHeight: Int): PixelBox? {
        if (parentWidth <= 0 || parentHeight <= 0) return null
        fun scale(value: Float, virtual: Float, actual: Int) =
            (value.coerceIn(0f, virtual) * actual / virtual).roundToInt()
        val left = scale(x, VIRTUAL_WIDTH, parentWidth)
        val top = scale(y, VIRTUAL_HEIGHT, parentHeight)
        val width = scale(x + w, VIRTUAL_WIDTH, parentWidth) - left
        val height = scale(y + h, VIRTUAL_HEIGHT, parentHeight) - top
        return if (width > 0 && height > 0) PixelBox(left, top, width, height) else null
    }

    companion object {
        const val VIRTUAL_WIDTH = 1920f
        const val VIRTUAL_HEIGHT = 1080f

        /** `[x, y, w, h]`; anything else is null, which means fullscreen. */
        fun parse(array: JSONArray?): TrailerRect? {
            if (array == null || array.length() != 4) return null
            val v = FloatArray(4) { array.optDouble(it).toFloat() }
            if (v.any { !it.isFinite() } || v[2] <= 0f || v[3] <= 0f) return null
            return TrailerRect(v[0], v[1], v[2], v[3])
        }
    }
}

/** What a `library:*` feed is narrowed by, as the Brain's query parameters. Null asks for nothing. */
data class LibraryFilter(
    val watch: String? = null,
    val genre: String? = null,
    val tag: String? = null,
    val source: String? = null,
) {
    fun addTo(url: HttpUrl.Builder): HttpUrl.Builder = url.apply {
        watch?.let { addQueryParameter("watch", it) }
        genre?.let { addQueryParameter("genre", it) }
        tag?.let { addQueryParameter("tag", it) }
        source?.let { addQueryParameter("source", it) }
    }

    companion object {
        val NONE = LibraryFilter()

        fun parse(feed: String, o: JSONObject): LibraryFilter =
            if (!feed.startsWith("library:")) NONE
            else LibraryFilter(o.str("watch"), o.str("genre"), o.str("tag"), o.str("source"))
    }
}

/** Commands the Zig UI returns from `nativePollCommand()`. */
sealed interface EngineCommand {
    data class PlayMedia(
        val mediaId: String,
        val season: Int?,
        val episode: Int?,
        val startFromBeginning: Boolean = false,
        val resumeConfirmed: Boolean = false,
        val streamId: String? = null,
        val seasonIsSpine: Boolean = false,
        val displaySeason: Int? = null,
        /** The work a Season 0 special of an anime franchise belongs to. */
        val specialWorkId: Long? = null,
    ) : EngineCommand

    data class PreparePlay(
        val mediaId: String,
        val season: Int?,
        val episode: Int?,
        val seasonIsSpine: Boolean = false,
        val displaySeason: Int? = null,
        val specialWorkId: Long? = null,
    ) : EngineCommand

    data object CancelPreparePlay : EngineCommand

    data class PrefetchFocus(
        val mediaId: String,
        val kind: String,
        val tmdbId: Long?,
        val season: Int?,
        val episode: Int?,
    ) : EngineCommand

    data class FetchStreams(
        val mediaId: String,
        val season: Int?,
        val episode: Int?,
        val requestId: Int? = null,
        val seasonIsSpine: Boolean = false,
        val displaySeason: Int? = null,
        val specialWorkId: Long? = null,
    ) : EngineCommand

    data class ForgetPrint(val resolveId: Long) : EngineCommand

    data class PlayStream(
        val url: String,
        val title: String,
        val badge: String,
        val streamId: String?,
        val resolveId: Long? = null,
        val startFromBeginning: Boolean = false,
        val resumeConfirmed: Boolean = false,
    ) : EngineCommand

    /**
     * `muted == null` lets the shell decide: muted on dwell, audible after the Trailer key.
     * `rect == null` plays fullscreen.
     */
    data class PlayTrailer(
        val url: String?,
        val mediaId: String?,
        val muted: Boolean?,
        val rect: TrailerRect? = null,
    ) : EngineCommand

    data object StopTrailer : EngineCommand
    data class SetTrailerMuted(val muted: Boolean) : EngineCommand
    data class LoadFeed(
        val feed: String,
        val page: Int,
        val append: Boolean,
        val filter: LibraryFilter = LibraryFilter.NONE,
        /** Goes back with the answer, so the engine can tell it from an older request's. */
        val gen: Int = 0,
    ) : EngineCommand

    data class FetchLibraryFacets(val section: String) : EngineCommand

    /** Something was watched, so the Library may have other smart playlists to show now. */
    data object RefreshLibraryShelves : EngineCommand

    /** The videos behind a `collection:*` folder card. [gen] goes back with the answer. */
    data class LoadCollection(val id: String, val gen: Int) : EngineCommand

    /** The extras of the title on screen, read from the detail of [showId], [workId] or else [mediaId]. */
    data class LoadExtras(val mediaId: String, val showId: String?, val workId: Long?, val gen: Int) : EngineCommand
    data class LoadSeries(val tmdbId: Long, val mediaId: String?) : EngineCommand
    data class LoadSeason(val tmdbId: Long, val season: Int) : EngineCommand

    /** A show without a TMDb id: [showId] is an IMDb id or a local-only `lshow_…`. */
    data class LoadSeriesByShowId(val showId: String, val mediaId: String) : EngineCommand
    data class LoadSeasonByShowId(val showId: String, val season: Int) : EngineCommand
    /**
     * Work-native detail (AniList Franchise Spine). [fallbackTmdbId] is set for legacy
     * `anime:<tmdb>` cards: the shell loads the legacy TMDb series view only when the Brain
     * answers 404 (no AniList match, or the `anilist` plugin is disabled).
     */
    data class LoadWork(
        val mediaId: String,
        val workId: Long?,
        val fallbackTmdbId: Long? = null,
        /** Like [fallbackTmdbId], for `anime:tt…` cards. */
        val fallbackImdbId: String? = null,
    ) : EngineCommand
    data class LoadWorkSeason(val mediaId: String, val season: Int) : EngineCommand
    data object PlaybackToggle : EngineCommand
    data object PlaybackPlay : EngineCommand
    data class Seek(
        val secs: Double,
        val relative: Boolean,
        val playbackId: String? = null,
        val source: String? = null,
    ) : EngineCommand
    data object CycleAudio : EngineCommand
    data object CycleSubtitle : EngineCommand
    data class SelectSubtitle(val id: String) : EngineCommand
    data class SelectAudio(val id: String) : EngineCommand
    data object FetchExternalSubtitles : EngineCommand

    /** Rail escape for an auto-synced online subtitle: [original] is the NEW desired state. */
    data class SubtitleTiming(val original: Boolean) : EngineCommand
    data class Search(val query: String) : EngineCommand

    // Optional extensions beyond the required set.
    data object FetchPairing : EngineCommand
    data class LoadArt(val key: String) : EngineCommand
    data class SetSubtitleSettings(
        val style: CaptionStyle,
        val size: CaptionSize,
        val streamStyling: StreamStyling,
        val reducedMotion: Boolean,
        val defaultMode: SubtitleDefaultMode = SubtitleDefaultMode.ON,
        val language: SubtitleLanguagePref = SubtitleLanguagePref.DEVICE_DEFAULT,
        val opacity: CaptionOpacity = CaptionOpacity.DEFAULT,
        val position: CaptionPosition = CaptionPosition.DEFAULT,
        val speakerSfxStyling: Boolean = true,
        val color: CaptionColor = CaptionColor.WHITE,
        /** Missing on older engines, which always layered translations: Auto. */
        val translateForeign: Boolean = true,
    ) : EngineCommand {
        fun toCaptionSettings() = CaptionSettings(
            style = style,
            color = color,
            size = size,
            streamStyling = streamStyling,
            reducedMotion = reducedMotion,
            defaultMode = defaultMode,
            language = language,
            opacity = opacity,
            position = position,
            speakerSfxStyling = speakerSfxStyling,
            translateForeign = translateForeign,
        )
    }
    data class SetPlaybackSettings(
        val audioOutput: AudioOutputSetting,
        val volumeLeveling: Boolean = false,
        val audioLang: AudioLanguagePref,
        val seekStep: SeekStep,
        val instantTrailer: Boolean,
        val trailerSound: Boolean? = null,
        val autoPlayNext: Boolean = true,
        val reducedMotion: Boolean,
        val skipSegments: SkipSegmentsMode = SkipSegmentsMode.ASK,
        val matchFrameRate: Boolean? = null,
        val frameRateDelaySecs: Int? = null,
        val audioDelayMs: Int? = null,
        val ownedOnly: Boolean? = null,
        val chaptersEnabled: Boolean? = null,
        val defaultFelt: FeltDye? = null,
        val adaptiveColor: Boolean? = null,
        val posterSize: PosterSize? = null,
        val hideWatched: Boolean? = null,
        val blurUnwatchedEpisodes: Boolean? = null,
    ) : EngineCommand
    data class LoadPlaybackSeason(val mediaId: String, val season: Int) : EngineCommand
    data class PlayNextEpisode(
        val mediaId: String,
        val season: Int,
        val episode: Int,
        val markCurrentWatched: Boolean = false,
        val startFromBeginning: Boolean = true,
        val resumeConfirmed: Boolean = false,
        /** A Play Next press / countdown expiry on the queue's own next episode (may adopt). */
        val binge: Boolean = false,
        /** The playback id the binge was pressed on; a stale one never adopts. */
        val playbackId: String? = null,
        val displaySeason: Int? = null,
        val specialWorkId: Long? = null,
    ) : EngineCommand
    data class PlaybackOverlayState(
        val trayOpen: Boolean,
        val upNextVisible: Boolean,
        val postEpisodeActive: Boolean,
        val resumePromptOpen: Boolean = false,
        /** The engine is showing a Skip Intro / Skip Recap chip. */
        val skipVisible: Boolean = false,
        /** `"intro"` / `"recap"` while the engine offers to undo an auto/manual skip; else null. */
        val skipUndoKind: String? = null,
        /** Monotonic Undo offer sequence from the engine, used to bind phone Undo taps. */
        val skipUndoSeq: Int = 0,
        /** Bitmask of segment kinds (`1 << kind.ordinal`) currently consumed/dismissed in the engine. */
        val skipConsumedMask: Int = 0,
        /** Playback session ID this overlay snapshot belongs to, when reported by the engine. */
        val playbackId: String? = null,
    ) : EngineCommand
    data class SetNavSound(val sound: NavSound) : EngineCommand
    data class SetLibrarySort(val sort: LibrarySort) : EngineCommand
    data object ReconnectBrain : EngineCommand

    /** Settings › Remote & Brain › Brain address: open the manual address dialog. */
    data object EditBrainUrl : EngineCommand
    data object FetchServiceStatus : EngineCommand
    data object RefreshHome : EngineCommand
    data object ClearCache : EngineCommand
    data object ResetSettings : EngineCommand
    data class CaptionSafeRect(val rect: tv.getvelvet.CaptionSafeRect) : EngineCommand
    data class RemoveHistory(val mediaId: String) : EngineCommand
    /**
     * Mark Watched / Unwatched from Detail (`scope: title`), a season header (`season`) or an
     * episode chip (`episode`). The shell posts it to the Brain's `POST /api/v1/watched`.
     */
    data class MarkWatched(
        val mediaId: String,
        val kind: String,
        val title: String,
        val scope: String,
        val watched: Boolean,
        val season: Int? = null,
        val episode: Int? = null,
        val workId: Long? = null,
        val displaySeason: Int? = null,
    ) : EngineCommand {
        /** Calm confirmation copy for the shell's notice line. */
        val notice: String
            get() = when {
                !watched && scope == "season" -> "Marked season unwatched"
                !watched -> "Marked unwatched"
                scope == "season" -> "Marked season watched"
                else -> "Marked as watched"
            }

        /** The exact `POST /api/v1/watched` body (`velvet_proto::MarkWatchedRequest`). */
        fun requestBody(effectiveWorkId: Long? = workId): JSONObject = JSONObject()
            .put("media_id", mediaId)
            .put("kind", kind)
            .put("title", title)
            .put("watched", watched)
            .put("scope", scope)
            .apply {
                season?.let { put("season", it) }
                episode?.let { put("episode", it) }
                effectiveWorkId?.takeIf { it > 0 }?.let { put("work_id", it) }
            }
    }
    /** Detail or Series header Save / Saved toggle (`POST /api/v1/saved`). */
    data class SetSaved(
        val mediaId: String,
        val kind: String,
        val title: String,
        val saved: Boolean,
        val workId: Long? = null,
    ) : EngineCommand {
        val notice: String
            get() = if (saved) "Saved for later" else "Removed from Saved"

        fun requestBody(): JSONObject = JSONObject()
            .put("media_id", mediaId)
            .put("kind", kind)
            .put("title", title)
            .put("saved", saved)
            .apply {
                workId?.takeIf { it > 0 }?.let { put("work_id", it) }
            }
    }
    data class SelectProfile(
        val profileId: String,
        val expectedProfileId: String,
        val stopPlayback: Boolean,
        val pin: String? = null,
    ) : EngineCommand {
        fun requestBody(deviceId: String): JSONObject = JSONObject()
            .put("device_id", deviceId)
            .put("profile_id", profileId)
            .put("expected_profile_id", expectedProfileId)
            .put("stop_playback", stopPlayback)
            .apply {
                pin?.takeIf { it.isNotEmpty() }?.let { put("pin", it) }
            }

        override fun toString(): String =
            "SelectProfile(profileId=$profileId, expectedProfileId=$expectedProfileId, stopPlayback=$stopPlayback, pin=${if (pin.isNullOrEmpty()) "null" else "<redacted>"})"
    }

    data class SetRadar(
        val mediaId: String,
        val kind: String,
        val title: String,
        val mode: String,
        val workId: Long? = null,
        val season: Int? = null,
        val revision: String? = null,
        val milestone: String? = null,
    ) : EngineCommand {
        fun requestBody(): JSONObject = JSONObject()
            .put("media_id", mediaId).put("kind", kind).put("title", title).put("mode", mode)
            .apply {
                workId?.let { put("work_id", it) }
                season?.let { put("season", it) }
                revision?.let { put("revision", it) }
                milestone?.let { put("milestone", it) }
            }
    }
    /** Detail opened: fetch its Connection Strip. */
    data class LoadConnections(val mediaId: String) : EngineCommand
    /** A strip slot, wall sibling or Entity Hop was chosen: fetch that Connection Wall. */
    data class OpenConnection(val kind: String, val id: String, val role: String?, val name: String) : EngineCommand
    /**
     * Settings › Playback › Lights out: minutes after local midnight (`0` = midnight,
     * `1020..1439` the evening, `0..240` after midnight), or `null` for Off.
     */
    data class SetLightsOut(val mins: Int?) : EngineCommand

    /** Settings › System › Wrestling: the household opt-in (stored on the Brain). */
    data class SetWrestlingEnabled(val enabled: Boolean) : EngineCommand

    /** Projectionist Rail › Picture: zoom non-16:9 video to fill ([fill]) or show it whole. */
    data class SetVideoFit(val fill: Boolean) : EngineCommand
    data class RestoreHistory(val removalId: String, val mediaId: String) : EngineCommand
    data object StopPlayback : EngineCommand
    data object Exit : EngineCommand

    companion object {
        val MARK_SCOPES = setOf("title", "episode", "season")
        val MARK_KINDS = setOf("movie", "series", "anime")

        /** `mark_watched`: an id, a known scope with the numbers it needs, and an explicit verdict. */
        fun parseMarkWatched(o: JSONObject): MarkWatched? {
            val mediaId = o.str("media_id") ?: return null
            val scope = o.str("scope")?.takeIf { it in MARK_SCOPES } ?: return null
            val watched = o.opt("watched") as? Boolean ?: return null
            val season = o.intOrNull("season")?.takeIf { it >= 0 }
            val episode = o.intOrNull("episode")?.takeIf { it > 0 }
            if (scope == "season" && season == null) return null
            if (scope == "episode" && (season == null || episode == null)) return null
            val kind = o.str("kind")?.takeIf { it in MARK_KINDS } ?: MediaRef.parse(mediaId).kind
            return MarkWatched(
                mediaId = mediaId,
                kind = kind,
                title = o.str("title").orEmpty(),
                scope = scope,
                watched = watched,
                season = if (scope == "title") null else season,
                episode = if (scope == "episode") episode else null,
                displaySeason = o.intOrNull("display_season")?.takeIf { season == 0 && it >= 0 },
                workId = o.longOrNull("work_id")?.takeIf { it > 0 },
            )
        }

        /** `set_saved`: a media id and explicit desired `saved` boolean. */
        fun parseSetSaved(o: JSONObject): SetSaved? {
            val mediaId = o.str("media_id") ?: return null
            val saved = o.opt("saved") as? Boolean ?: return null
            val kind = o.str("kind")?.takeIf { it in MARK_KINDS } ?: MediaRef.parse(mediaId).kind
            return SetSaved(
                mediaId = mediaId,
                kind = kind,
                title = o.str("title").orEmpty(),
                saved = saved,
                workId = o.longOrNull("work_id")?.takeIf { it > 0 },
            )
        }

        /** `velvet_proto::EdgeNodeKind` values a wall can be about (`work`: MORE LIKE THIS). */
        val CONNECTION_KINDS = setOf("person", "studio", "collection", "work")

        /** Default `Lights out`: 11:00 PM (`velvet_proto::DEFAULT_LIGHTS_OUT_MINS`). */
        const val DEFAULT_LIGHTS_OUT_MINS = 23 * 60

        /**
         * A plausible bedtime in minutes after local midnight: `1020..1439` (5 PM onwards) or
         * `0..240` (until 4 AM). `1440` (24:00) normalizes to `0`; anything else is refused.
         */
        fun normalizeLightsOutMins(raw: Int): Int? = when (raw) {
            24 * 60 -> 0
            in 17 * 60 until 24 * 60 -> raw
            in 0..4 * 60 -> raw
            else -> null
        }

        private fun specialWork(o: JSONObject): Long? =
            o.longOrNull("work_id")?.takeIf { it > 0L && o.intOrNull("season") == 0 }

        fun parse(json: String): EngineCommand? {
            val o = parseObject(json) ?: return null
            val season = o.intOrNull("season")
            val episode = o.intOrNull("episode")
            return when (o.str("cmd")) {
                "play_media" -> o.str("media_id")?.let {
                    PlayMedia(
                        it,
                        season,
                        episode,
                        o.optBoolean("start_from_beginning", false),
                        o.optBoolean("resume_confirmed", false),
                        o.str("stream_id"),
                        o.optBoolean("season_is_spine", false),
                        o.intOrNull("display_season"),
                        specialWork(o),
                    )
                }
                "prepare_play" -> o.str("media_id")?.let {
                    PreparePlay(it, season, episode, o.optBoolean("season_is_spine", false), o.intOrNull("display_season"), specialWork(o))
                }
                "cancel_prepare_play" -> CancelPreparePlay
                "prefetch_focus" -> o.str("media_id")?.let {
                    PrefetchFocus(
                        mediaId = it,
                        kind = o.str("kind").orEmpty(),
                        tmdbId = o.longOrNull("tmdb_id")?.takeIf { id -> id > 0 },
                        season = season,
                        episode = episode,
                    )
                }
                "fetch_streams" -> o.str("media_id")?.let {
                    FetchStreams(
                        it, season, episode, o.intOrNull("request_id"), o.optBoolean("season_is_spine", false),
                        o.intOrNull("display_season"), specialWork(o),
                    )
                }
                "forget_print" -> o.pinInteger("resolve_id")?.let { ForgetPrint(it) }
                "play_stream" -> {
                    val url = o.str("url")
                    val streamId = o.str("stream_id")
                    if (url == null && streamId == null) {
                        null
                    } else {
                        PlayStream(
                            url.orEmpty(),
                            o.str("title").orEmpty(),
                            o.str("badge").orEmpty(),
                            streamId,
                            o.longOrNull("resolve_id"),
                            o.optBoolean("start_from_beginning", false),
                            o.optBoolean("resume_confirmed", false),
                        )
                    }
                }
                "play_trailer" -> {
                    val url = o.str("url")
                    val mediaId = o.str("media_id")
                    if (url == null && mediaId == null) {
                        null
                    } else {
                        PlayTrailer(
                            url,
                            mediaId,
                            if (o.isNull("muted")) null else o.optBoolean("muted"),
                            TrailerRect.parse(o.optJSONArray("rect")),
                        )
                    }
                }
                "stop_trailer" -> StopTrailer
                // No sensible default: guessing could blast audio out of a silent preview.
                "set_trailer_muted" -> (o.opt("muted") as? Boolean)?.let { SetTrailerMuted(it) }
                "load_feed" -> o.str("feed")?.let {
                    LoadFeed(
                        it,
                        (o.intOrNull("page") ?: 1).coerceAtLeast(1),
                        o.optBoolean("append", false),
                        LibraryFilter.parse(it, o),
                        o.intOrNull("gen") ?: 0,
                    )
                }
                "fetch_library_facets" -> o.str("section")?.let(::FetchLibraryFacets)
                "load_discovery" -> RefreshLibraryShelves.takeIf { o.optBoolean("after_watching") }
                "load_collection" -> o.str("id")?.let { LoadCollection(it, o.intOrNull("gen") ?: 0) }
                "load_extras" -> o.str("media_id")?.let {
                    LoadExtras(it, o.str("show_id"), o.longOrNull("work_id")?.takeIf { id -> id > 0L }, o.intOrNull("gen") ?: 0)
                }
                "load_series" -> {
                    val tmdbId = o.longOrNull("tmdb_id")?.takeIf { it > 0 }
                    val showId = MediaIds.commandShowId(o)
                    val mediaId = o.str("media_id")
                    when {
                        tmdbId != null -> LoadSeries(tmdbId, mediaId)
                        showId != null && mediaId != null -> LoadSeriesByShowId(showId, mediaId)
                        else -> null
                    }
                }
                "load_season" -> {
                    val tmdbId = o.longOrNull("tmdb_id")?.takeIf { it > 0 }
                    val showId = MediaIds.commandShowId(o)
                    when {
                        // Season 0 is the specials.
                        season == null || season < 0 -> null
                        tmdbId != null -> LoadSeason(tmdbId, season)
                        showId != null -> LoadSeasonByShowId(showId, season)
                        else -> null
                    }
                }
                "load_work" -> o.str("media_id")?.let {
                    LoadWork(
                        it,
                        o.longOrNull("work_id")?.takeIf { w -> w > 0L },
                        o.longOrNull("tmdb_id")?.takeIf { t -> t > 0L },
                        o.str("imdb_id")?.takeIf(MediaIds::isImdbId),
                    )
                }
                "load_work_season" -> {
                    val id = o.str("media_id")
                    if (id == null || season == null || season < 0) null else LoadWorkSeason(id, season)
                }
                "playback_toggle" -> PlaybackToggle
                "playback_play" -> PlaybackPlay
                "seek" -> o.doubleOrNull("secs")?.let {
                    // Absolute by default. A negative position is meaningless, so it is a skip.
                    Seek(
                        secs = it,
                        relative = o.optBoolean("relative", false) || it < 0,
                        playbackId = o.str("playback_id")?.takeIf { p -> p.isNotEmpty() },
                        source = o.str("source")?.takeIf { s -> s.isNotEmpty() },
                    )
                }
                "cycle_audio" -> CycleAudio
                "cycle_subtitle" -> CycleSubtitle
                "select_subtitle" -> o.str("id")?.let { SelectSubtitle(it) }
                "select_audio" -> o.str("id")?.let { SelectAudio(it) }
                "fetch_external_subtitles" -> FetchExternalSubtitles
                // No default: guessing would silently flip the viewer's timing choice.
                "subtitle_timing" -> (o.opt("original") as? Boolean)?.let { SubtitleTiming(it) }
                // An empty query is meaningful: it clears the results.
                "search" -> if (o.isNull("query")) null else Search(o.optString("query"))
                "fetch_pairing" -> FetchPairing
                "load_art" -> o.str("key")?.let { LoadArt(it) }
                "set_subtitle_settings" -> SetSubtitleSettings(
                    style = CaptionStyle.fromWire(o.str("style")) ?: CaptionStyle.MINIMAL,
                    size = CaptionSize.fromWire(o.str("size")) ?: CaptionSize.DEFAULT,
                    streamStyling = StreamStyling.fromWire(o.str("stream_styling")) ?: StreamStyling.VELVET,
                    reducedMotion = o.optBoolean("reduced_motion", false),
                    defaultMode = SubtitleDefaultMode.fromWire(o.str("default_mode")) ?: SubtitleDefaultMode.ON,
                    language = SubtitleLanguagePref.fromWire(o.str("lang")) ?: SubtitleLanguagePref.DEVICE_DEFAULT,
                    opacity = CaptionOpacity.fromWire(o.str("opacity")) ?: CaptionOpacity.DEFAULT,
                    position = CaptionPosition.fromWire(o.str("position")) ?: CaptionPosition.DEFAULT,
                    speakerSfxStyling = o.optBoolean("speaker_sfx", true),
                    color = CaptionColor.fromWire(o.str("color")) ?: CaptionColor.WHITE,
                    translateForeign = o.optBoolean("translate_foreign", true),
                )
                "set_playback_settings" -> SetPlaybackSettings(
                    audioOutput = AudioOutputSetting.fromWire(o.str("audio_output")) ?: AudioOutputSetting.AUTO,
                    volumeLeveling = o.optBoolean("volume_leveling", false),
                    audioLang = AudioLanguagePref.fromWire(o.str("audio_lang")) ?: AudioLanguagePref.ORIGINAL,
                    seekStep = SeekStep.fromSecs(o.intOrNull("seek_step_secs")) ?: SeekStep.DEFAULT,
                    instantTrailer = o.optBoolean("instant_trailer", false),
                    trailerSound = if (o.has("trailer_sound")) o.optBoolean("trailer_sound") else null,
                    autoPlayNext = o.optBoolean("auto_play_next", true),
                    reducedMotion = o.optBoolean("reduced_motion", false),
                    skipSegments = SkipSegmentsMode.fromWire(o.str("skip_segments")),
                    frameRateDelaySecs = if (o.has("frame_rate_delay_secs")) frameRateDelay(o.optInt("frame_rate_delay_secs")) else null,
                    audioDelayMs = if (o.has("audio_delay_ms")) audioDelay(o.optInt("audio_delay_ms")) else null,
                    ownedOnly = if (o.has("owned_only")) o.optBoolean("owned_only") else null,
                    matchFrameRate = if (o.has("match_frame_rate")) o.optBoolean("match_frame_rate") else null,
                    chaptersEnabled = if (o.has("chapters_enabled")) o.optBoolean("chapters_enabled") else null,
                    defaultFelt = o.str("default_felt")?.let { FeltDye.fromWire(it) },
                    adaptiveColor = if (o.has("adaptive_color")) o.optBoolean("adaptive_color") else null,
                    posterSize = o.str("poster_size")?.let { PosterSize.fromWire(it) },
                    hideWatched = if (o.has("hide_watched")) o.optBoolean("hide_watched") else null,
                    blurUnwatchedEpisodes = if (o.has("blur_unwatched_episodes")) o.optBoolean("blur_unwatched_episodes") else null,
                )
                "load_playback_season" -> {
                    val id = o.str("media_id")?.takeIf { it.isNotEmpty() }
                    if (id == null || season == null || season < 0) null else LoadPlaybackSeason(id, season)
                }
                "play_next_episode" -> {
                    val id = o.str("media_id")?.takeIf { it.isNotEmpty() }
                    if (id == null || season == null || season < 0 || episode == null || episode <= 0) {
                        null
                    } else {
                        PlayNextEpisode(
                            id,
                            season,
                            episode,
                            o.optBoolean("mark_current_watched", false),
                            o.optBoolean("start_from_beginning", true),
                            o.optBoolean("resume_confirmed", false),
                            binge = o.optBoolean("binge", false),
                            displaySeason = o.intOrNull("display_season"),
                            specialWorkId = specialWork(o),
                            playbackId = o.str("playback_id")?.takeIf { it.isNotEmpty() },
                        )
                    }
                }
                "playback_overlay_state" -> PlaybackOverlayState(
                    trayOpen = o.optBoolean("tray_open", false),
                    upNextVisible = o.optBoolean("up_next_visible", false),
                    postEpisodeActive = o.optBoolean("post_episode_active", false),
                    resumePromptOpen = o.optBoolean("resume_prompt_open", false),
                    skipVisible = o.optBoolean("skip_visible", false),
                    skipUndoKind = o.str("skip_undo_kind")?.trim()?.lowercase(Locale.ROOT)
                        ?.let { MkvChapterReader.SegmentKind.fromTimelineWire(it)?.wire },
                    skipUndoSeq = o.intOrNull("skip_undo_seq") ?: 0,
                    skipConsumedMask = o.intOrNull("skip_consumed_mask") ?: 0,
                    playbackId = o.str("playback_id")?.takeIf { p -> p.isNotEmpty() },
                )
                "set_nav_sound" -> SetNavSound(
                    sound = NavSound.fromWire(o.str("sound")) ?: NavSound.DEFAULT,
                )
                "set_library_sort" -> LibrarySort.fromWire(o.str("sort"))?.let { SetLibrarySort(it) }
                "reconnect_brain" -> ReconnectBrain
                "edit_brain_url" -> EditBrainUrl
                "fetch_service_status" -> FetchServiceStatus
                "refresh_home" -> RefreshHome
                "clear_cache" -> ClearCache
                "reset_settings" -> ResetSettings
                "caption_safe_rect" -> CaptionSafeRect(
                    tv.getvelvet.CaptionSafeRect(
                        left = o.doubleOrNull("left")?.toFloat() ?: 0f,
                        top = o.doubleOrNull("top")?.toFloat() ?: 96f,
                        right = o.doubleOrNull("right")?.toFloat() ?: 1920f,
                        bottom = o.doubleOrNull("bottom")?.toFloat() ?: 980f,
                        osdVisible = o.optBoolean("osd_visible", false),
                        hidden = o.optBoolean("hidden", false),
                    ),
                )
                "remove_history" -> o.str("media_id")?.let { RemoveHistory(it) }
                "mark_watched" -> parseMarkWatched(o)
                "set_saved" -> parseSetSaved(o)
                "select_profile" -> {
                    val rawPin = if (o.isNull("pin")) null else o.opt("pin")
                    if (rawPin != null && rawPin !is String) return null
                    val pin = (rawPin as? String)?.takeIf { it.isNotEmpty() }
                    SelectProfile(
                        ViewerScope.id(o.opt("profile_id")) ?: return null,
                        ViewerScope.id(o.opt("expected_profile_id")) ?: return null,
                        o.opt("stop_playback") as? Boolean ?: return null,
                        pin = pin,
                    )
                }
                "set_radar" -> SetRadar(
                    mediaId = o.str("media_id") ?: return null,
                    kind = o.str("kind") ?: return null,
                    title = o.opt("title") as? String ?: return null,
                    mode = o.str("mode")?.takeIf { it in ReleaseRadar.modes } ?: return null,
                    workId = o.optLong("work_id", 0L).takeIf { it > 0L },
                    season = season?.takeIf { it >= 0 },
                    revision = if (o.isNull("revision")) null else o.opt("revision") as? String ?: return null,
                    milestone = if (!o.has("milestone") || o.isNull("milestone")) {
                        null
                    } else {
                        (o.opt("milestone") as? String)?.takeIf { it == "found" || it == "ready" } ?: return null
                    },
                )
                "load_connections" -> o.str("media_id")?.takeIf { it.isNotEmpty() }?.let { LoadConnections(it) }
                "open_connection" -> {
                    val kind = o.str("kind")?.takeIf { it in CONNECTION_KINDS }
                    val id = o.str("id")?.takeIf { it.isNotEmpty() }
                    if (kind == null || id == null) {
                        null
                    } else {
                        OpenConnection(kind, id, o.str("role")?.takeIf { it.isNotEmpty() }, o.str("name").orEmpty())
                    }
                }
                // `null` is Off; a number must be a plausible bedtime, or it would silently move the evening.
                "set_lights_out" -> when {
                    !o.has("mins") -> null
                    o.isNull("mins") -> SetLightsOut(null)
                    else -> o.intOrNull("mins")?.let { normalizeLightsOutMins(it) }?.let { SetLightsOut(it) }
                }
                "set_wrestling_enabled" -> (o.opt("enabled") as? Boolean)?.let { SetWrestlingEnabled(it) }
                "set_video_fit" -> when (o.str("mode")) {
                    "fill" -> SetVideoFit(true)
                    "fit" -> SetVideoFit(false)
                    else -> null
                }
                "restore_history" -> {
                    val removalId = o.str("removal_id")
                    val mediaId = o.str("media_id")
                    if (removalId == null || mediaId == null) null else RestoreHistory(removalId, mediaId)
                }
                "stop" -> StopPlayback
                "exit" -> Exit
                else -> null
            }
        }
    }
}

enum class PlaybackAction(val wire: String) {
    PLAY("play"),
    PAUSE("pause"),
    TOGGLE("toggle"),
    SEEK("seek"),
    STOP("stop"),
    AUDIO_TRACK_NEXT("audio_track_next"),
    SUBTITLE_TRACK_NEXT("subtitle_track_next"),
    NEXT_EPISODE("next_episode");

    companion object {
        fun fromWire(value: String?): PlaybackAction? = entries.firstOrNull { it.wire == value }
    }
}

/** What a Brain says about Dolby Vision on this TV. */
sealed interface DolbyVisionPolicy {
    /** Turns Dolby Vision off, so it is safe to apply even from a row that may be stale. */
    val turnsOff: Boolean

    /** The explicit override, or null when the Brain has none. */
    data class Override(val value: Boolean?) : DolbyVisionPolicy {
        override val turnsOff get() = value == false
    }

    /** Older Brains send only the effective value, which may just echo what this TV registered. */
    data class Effective(val supported: Boolean) : DolbyVisionPolicy {
        override val turnsOff get() = !supported
    }
}

/** What a `device_list` frame says about this TV; the defaults mean it is not listed. */
data class OwnDeviceRow(
    val dolbyVision: DolbyVisionPolicy? = null,
    val roomRev: Long = 0L,
)

/**
 * Decides which `device_list` rows may set this TV's Dolby Vision policy on one socket.
 *
 * Brain answers this socket's own `register_device` with `device_registered`, carrying the
 * `room_rev` the registration created, before any list built from it. Until then a row can still be
 * a lingering previous socket's profile, and a list built earlier can be delivered even later.
 */
internal class RegistrationWatch {
    private var registeredRoomRev: Long? = null

    /** Feeds a `device_registered` revision; a repeated registration moves the floor up. */
    fun acknowledge(roomRev: Long) {
        registeredRoomRev = roomRev
    }

    /** The Dolby Vision policy to apply from [row], or null to keep the current one. */
    fun dolbyVisionFrom(row: OwnDeviceRow): DolbyVisionPolicy? {
        val policy = row.dolbyVision ?: return null
        // Not registered yet: the row may turn Dolby Vision off, but not on or back to the default.
        val floor = registeredRoomRev ?: return policy.takeIf { it.turnsOff }
        return policy.takeIf { row.roomRev >= floor }
    }
}

/** The subset of `velvet_proto::RemoteEvent` a TV acts on. */
sealed interface RemoteCommand {
    /** Device controls normally address the room. Honor an explicit viewer fence if present. */
    val viewerId: String? get() = null

    fun matches(activeId: String): Boolean = viewerId == null || viewerId == activeId

    /** Older personal broadcasts without a viewer id only describe the household. */
    sealed interface Scoped : RemoteCommand {
        override val viewerId: String?

        override fun matches(activeId: String): Boolean = (viewerId ?: ViewerScope.HOUSEHOLD) == activeId
    }

    /** A hint to re-read this device's authoritative selection, never an assignment by name. */
    data class DeviceAudience(val profileId: String?, val kind: String?, val name: String?) : RemoteCommand {
        /** A hint can hold a matching Play, but only the roster response can authorize it. */
        val expectedViewer: String? get() = when {
            profileId != null -> ViewerScope.id(profileId)
            kind == "guest" -> "guest"
            kind == "viewer" -> name?.trim()?.takeIf { it.isNotEmpty() }?.let { ViewerScope.id("viewer:${it.lowercase()}") }
            kind == "everyone" || kind == null -> ViewerScope.HOUSEHOLD
            else -> null
        }
    }
    data object ProfilesChanged : RemoteCommand

    data class Dpad(val action: DpadAction, val repeat: Boolean = false, override val viewerId: String? = null) : RemoteCommand
    data class PlayMedia(
        val mediaId: String,
        val season: Int?,
        val episode: Int?,
        val streamId: String?,
        /** Start here instead of the bookmark (a phone sending its playhead back). */
        val startSecs: Double? = null,
        override val viewerId: String? = null,
        val displaySeason: Int? = null,
    ) : RemoteCommand

    data class Control(val action: PlaybackAction, val seekSecs: Double?, override val viewerId: String? = null) : RemoteCommand

    /**
     * `velvet_proto::RemoteEvent::PlayheadMoved`: the playhead for one unit changed hands (the
     * household's reaches every screen, a named viewer's only the TVs whose lease it was). A
     * TV still playing that unit under [prevPlaybackId] (another screen's id) pauses.
     */
    data class PlayheadMoved(
        val mediaId: String,
        val season: Int?,
        val episode: Int?,
        val positionSecs: Double,
        val ownerName: String,
        val playbackId: String,
        val epoch: Long,
        val ownerDevice: String?,
        /** The lease this one replaced (older brains: null). */
        val prevPlaybackId: String? = null,
        override val viewerId: String? = null,
    ) : Scoped

    /** `watch_progress` (broadcast): another screen saved progress; refresh the shelf's copy. */
    data class ProgressUpdated(val progress: JSONObject, override val viewerId: String? = null) : Scoped
    /** `watched_changed` (broadcast): another screen marked or unmarked a title, episode, or season. */
    data class WatchedChanged(
        val mediaId: String,
        val kind: String?,
        val scope: String?,
        val workId: Long?,
        override val viewerId: String? = null,
        val watched: Boolean? = null,
        val season: Int? = null,
        val episode: Int? = null,
    ) : Scoped
    data class SearchText(val query: String, override val viewerId: String? = null) : RemoteCommand
    data class HistoryRemoved(val mediaId: String, override val viewerId: String? = null) : Scoped

    /** `saved_changed` (broadcast): another screen saved or unsaved a title. */
    data class SavedChanged(
        val mediaId: String,
        val canonicalKey: String,
        val saved: Boolean,
        override val viewerId: String? = null,
    ) : Scoped

    /** `velvet_proto::RemoteEvent::SkipSegment`: accept the TV's current [SkipOffer]. */
    data class SkipSegment(val playbackId: String, val offerId: String, override val viewerId: String? = null) : RemoteCommand

    /**
     * `household_prefs` (broadcast): the household's shared preferences changed on the Brain
     * (`lights_out_mins` null = Off). [rev] orders updates so a stale echo never wins.
     */
    data class HouseholdPrefs(val lightsOutMins: Int?, val rev: Long) : RemoteCommand

    data class PlaybackPrefs(val prefs: JSONObject, override val viewerId: String?) : Scoped
    data class RadarChanged(override val viewerId: String) : Scoped

    /** `wrestling_prefs` (broadcast): the household turned its Wrestling section on or off. */
    data class WrestlingPrefs(val enabled: Boolean, val rev: Long) : RemoteCommand

    /** `brain_connectivity` (broadcast): Brain's external internet reachability transitioned. */
    data class BrainConnectivity(val wanOnline: Boolean) : RemoteCommand

    companion object {
        /**
         * This TV's row in a `device_list` frame, or null for any other frame. Completely
         * independent of [DeviceAudience] viewer state.
         */
        fun parseOwnDeviceRow(json: String, deviceId: String): OwnDeviceRow? {
            val o = parseObject(json) ?: return null
            if (o.str("type") != "device_list") return null
            val device = o.optJSONArray("devices")?.objects()?.firstOrNull { it.str("device_id") == deviceId }
                ?: return OwnDeviceRow()
            return OwnDeviceRow(
                dolbyVision = DeviceProfiles.parseDolbyVisionPolicy(
                    device, device.optJSONObject("profile"), deviceId,
                ),
                roomRev = device.optLong("room_rev", 0L),
            )
        }

        /** The `room_rev` of a `device_registered` frame for [deviceId], or null for any other frame. */
        fun parseRegisteredRoomRev(json: String, deviceId: String): Long? {
            val o = parseObject(json) ?: return null
            if (o.str("type") != "device_registered" || o.str("device_id") != deviceId) return null
            return o.optLong("room_rev", 0L).takeIf { it > 0L }
        }

        /** Returns null for other devices' commands and for events a TV only ever sends. */
        fun parse(json: String, deviceId: String): RemoteCommand? {
            val o = parseObject(json) ?: return null
            val type = o.str("type")
            if (type == "profiles_changed") return ProfilesChanged
            if (type == "brain_connectivity") {
                val wanOnline = o.opt("wan_online") as? Boolean ?: return null
                return BrainConnectivity(wanOnline)
            }
            if (type == "device_list") {
                val device = o.optJSONArray("devices")?.objects()?.firstOrNull { it.str("device_id") == deviceId }
                    ?: return null
                val audience = device.optJSONObject("audience")
                return DeviceAudience(audience?.str("profile_id"), audience?.str("kind"), audience?.str("name"))
            }
            // Older Brains omit viewer_id. Never turn an explicitly malformed fence (including
            // JSON null) into a command for whichever viewer happens to be watching now.
            val viewer = if (!o.has("viewer_id")) null else ViewerScope.id(o.opt("viewer_id")) ?: return null
            if (type == "radar_changed") return viewer?.let { RadarChanged(it) }
            if (type == "history_removed") {
                return o.str("media_id")?.let { HistoryRemoved(it, viewer) }
            }
            if (type == "saved_changed") {
                val mediaId = o.str("media_id") ?: return null
                val saved = o.opt("saved") as? Boolean ?: return null
                val key = o.str("canonical_key") ?: mediaId
                return SavedChanged(mediaId = mediaId, canonicalKey = key, saved = saved, viewerId = viewer)
            }
            if (type == "playhead_moved") {
                val mediaId = o.str("media_id") ?: return null
                val playbackId = o.str("playback_id") ?: return null
                return PlayheadMoved(
                    mediaId = mediaId,
                    season = o.intOrNull("season"),
                    episode = o.intOrNull("episode"),
                    positionSecs = o.doubleOrNull("position_secs")?.takeIf { it.isFinite() && it >= 0 } ?: 0.0,
                    ownerName = o.str("owner_name") ?: "another screen",
                    playbackId = playbackId,
                    epoch = o.optLong("epoch", 0L),
                    ownerDevice = o.str("owner_device"),
                    prevPlaybackId = o.str("prev_playback_id"),
                    viewerId = viewer,
                )
            }
            if (type == "household_prefs") {
                if (!o.has("lights_out_mins")) return null
                val mins = if (o.isNull("lights_out_mins")) {
                    null
                } else {
                    o.intOrNull("lights_out_mins")?.let { EngineCommand.normalizeLightsOutMins(it) } ?: return null
                }
                return HouseholdPrefs(mins, o.optLong("rev", 0L))
            }
            if (type == "playback_prefs") return PlaybackPrefs(o, viewer)
            if (type == "wrestling_prefs") {
                val enabled = o.opt("enabled") as? Boolean ?: return null
                return WrestlingPrefs(enabled, o.optLong("rev", 0L))
            }
            if (type == "watch_progress") {
                return o.optJSONObject("progress")?.takeIf { it.str("media_id") != null }?.let { ProgressUpdated(it, viewer) }
            }
            if (type == "watched_changed") {
                val mediaId = o.str("media_id") ?: return null
                return WatchedChanged(
                    mediaId = mediaId,
                    kind = o.str("kind"),
                    scope = o.str("scope"),
                    workId = o.longOrNull("work_id")?.takeIf { it > 0L },
                    viewerId = viewer,
                    watched = if (o.opt("watched") is Boolean) o.getBoolean("watched") else null,
                    season = o.intOrNull("season"),
                    episode = o.intOrNull("episode"),
                )
            }
            if (o.str("target_device_id") != deviceId) return null
            return when (type) {
                "dpad" -> DpadAction.fromWire(o.str("action"))?.let { Dpad(it, o.optBoolean("repeat", false), viewer) }
                "play_media" -> o.str("media_id")?.let {
                    PlayMedia(
                        it,
                        o.intOrNull("season"),
                        o.intOrNull("episode"),
                        o.str("season_pick") ?: o.str("stream_id"),
                        o.doubleOrNull("start_secs")?.takeIf { s -> s.isFinite() && s >= 0 },
                        viewer,
                        o.intOrNull("display_season"),
                    )
                }
                "playback_control" -> PlaybackAction.fromWire(o.str("action"))?.let {
                    Control(it, o.doubleOrNull("seek_secs"), viewer)
                }
                "search_text" -> if (o.isNull("query")) null else SearchText(o.optString("query"), viewer)
                "skip_segment" -> {
                    val playbackId = o.str("playback_id")
                    val offerId = o.str("offer_id")
                    if (playbackId == null || offerId == null) null else SkipSegment(playbackId, offerId, viewer)
                }
                else -> null
            }
        }
    }
}

/**
 * `GET|POST /api/v1/household/prefs` reply: `{"lights_out_mins":1380|null,"rev":3,"is_default":false}`.
 * [isDefault] means nobody has chosen a Lights out yet (the Brain is on its 11 PM default).
 */
data class HouseholdPrefsReply(val lightsOutMins: Int?, val rev: Long, val isDefault: Boolean) {
    companion object {
        /** Throws on a body that is not prefs, so a broken reply never moves the evening. */
        fun parse(raw: String): HouseholdPrefsReply {
            val o = JSONObject(raw)
            require(o.has("lights_out_mins")) { "household prefs without lights_out_mins" }
            val mins = if (o.isNull("lights_out_mins")) {
                null
            } else {
                requireNotNull(o.intOrNull("lights_out_mins")?.let { EngineCommand.normalizeLightsOutMins(it) }) {
                    "household prefs lights_out_mins out of range"
                }
            }
            return HouseholdPrefsReply(mins, o.optLong("rev", 0L), o.optBoolean("is_default", false))
        }
    }
}

object BrainUrls {
    /** The Brain's own listen port, assumed when a bare host comes without one. */
    const val DEFAULT_PORT = 7420

    private const val ADDON_MEDIA_PATH = "/api/v1/addons/media/"

    /**
     * A stream the brain relays from an addon (`<brain>/api/v1/addons/media/<id>?t=…`), known by
     * its path on any host. Each byte of one may come through the relay from the addon's Usenet
     * provider, so the player asks it only for what playback needs.
     */
    fun isAddonMediaUrl(url: String?): Boolean =
        url?.toHttpUrlOrNull()?.encodedPath?.startsWith(ADDON_MEDIA_PATH) == true

    /**
     * Accepts "host", "host:port" or a full http(s) URL; returns it without a trailing slash,
     * query or fragment. A bare host without a scheme or port gets `http://` and `:7420`; an
     * explicit port, or a scheme's standard port, is kept. Rejects embedded whitespace,
     * control characters and backslashes, any scheme but http(s), and user info
     * (`user:pass@host`) so the address the TV shows is the one it actually talks to.
     */
    fun normalize(raw: String?): String? {
        val trimmed = raw?.trim().orEmpty()
        if (trimmed.isEmpty() || hasUnsafeChars(trimmed)) return null
        val parts = split(trimmed) ?: return null
        if (parts.authority.isEmpty() || '@' in parts.authority) return null
        val withScheme = if (parts.hasScheme) trimmed else "http://$trimmed"
        val url = withScheme.toHttpUrlOrNull() ?: return null
        if (url.username.isNotEmpty() || url.password.isNotEmpty()) return null
        val builder = url.newBuilder().query(null).fragment(null)
        if (!parts.hasScheme && !parts.explicitPort) builder.port(DEFAULT_PORT)
        return builder.build().toString().trimEnd('/')
    }

    internal data class Parts(val hasScheme: Boolean, val scheme: String, val authority: String, val explicitPort: Boolean)

    internal fun hasUnsafeChars(s: String): Boolean = s.any { it.isWhitespace() || it.isISOControl() || it == '\\' }

    /** The scheme (lower case, `http` when absent) and raw authority; null for a non-http(s) scheme. */
    internal fun split(s: String): Parts? {
        val schemeEnd = s.indexOf("://")
        val hasScheme = schemeEnd >= 0
        val scheme = if (hasScheme) s.substring(0, schemeEnd).lowercase(Locale.ROOT) else "http"
        if (scheme != "http" && scheme != "https") return null
        val rest = if (hasScheme) s.substring(schemeEnd + 3) else s
        val authority = rest.substringBefore('/').substringBefore('?').substringBefore('#')
        val hostPort = authority.substringAfterLast('@')
        val explicitPort = if (hostPort.startsWith('[')) {
            hostPort.substringAfter(']', "").startsWith(':')
        } else {
            ':' in hostPort
        }
        return Parts(hasScheme, scheme, authority, explicitPort)
    }

    /** Joins a brain-relative path onto the base; absolute http(s) URLs pass through. */
    fun resolve(base: String, path: String): String? {
        if (isHttp(path)) return path
        if ("://" in path) return null
        return "$base/${path.trimStart('/')}".toHttpUrlOrNull()?.toString()
    }

    /** The player only ever opens http(s), whatever the brain or engine hands over. */
    fun isHttp(url: String): Boolean =
        url.startsWith("http://", ignoreCase = true) || url.startsWith("https://", ignoreCase = true)

    /** True when [baseUrl] points to a local LAN/loopback Brain (not Tailscale CGNAT/IPv6 or WAN). */
    fun isLanUrl(baseUrl: String): Boolean {
        val rawHost = baseUrl.toHttpUrlOrNull()?.host?.trimEnd('.')?.lowercase() ?: return false
        val host = rawHost.removePrefix("[").removeSuffix("]")
        if (host == "localhost" || host == "::1" || host.endsWith(".local") ||
            host.endsWith(".lan") || host.endsWith(".home.arpa") || host.endsWith(".internal")
        ) return true
        if (host.endsWith(".ts.net")) return false
        if (':' in host) {
            // IPv6 literal: loopback handled above; allow link-local (fe80::/10) and ULA (fc00::/7)
            // except Tailscale's fd7a:115c:a1e0::/48 range. Public IPv6 is WAN.
            if (host.startsWith("fd7a:115c:a1e0:")) return false
            val firstGroup = host.substringBefore(':').toIntOrNull(16) ?: return false
            val isLinkLocal = (firstGroup and 0xFFC0) == 0xFE80
            val isUla = (firstGroup and 0xFE00) == 0xFC00
            return isLinkLocal || isUla
        }
        val parts = host.split('.')
        if (parts.size == 4) {
            val a = parts[0].toIntOrNull()
            val b = parts[1].toIntOrNull()
            val c = parts[2].toIntOrNull()
            val d = parts[3].toIntOrNull()
            if (a != null && b != null && c != null && d != null &&
                a in 0..255 && b in 0..255 && c in 0..255 && d in 0..255
            ) {
                return a == 127 || a == 10 || (a == 192 && b == 168) ||
                    (a == 172 && b in 16..31) || (a == 169 && b == 254)
            }
        }
        return '.' !in host
    }
}

/**
 * A Brain address typed by hand on the TV (Settings › Remote & Brain › Brain address). Stricter
 * than [BrainUrls.normalize], which also serves ADB provisioning and the debug loopback default:
 * it must fit the engine's display buffer, name a reachable LAN host (never this TV, an
 * unspecified, multicast or link-local address), and use `https://` for public addresses.
 * Pure: hostnames are checked against their resolved addresses with [checkResolved], which the
 * caller runs off the main thread. Raw input is never logged.
 */
object ManualBrainUrl {
    const val MAX_CHARS = 128

    enum class Reason(val message: String) {
        EMPTY("Enter your Brain’s address, like 192.168.1.50 or brain.local."),
        TOO_LONG("That address is too long."),
        BAD_CHARS("Remove spaces and special characters from the address."),
        BAD_SCHEME("Use an address that starts with http:// or https://."),
        USERINFO("Leave out user names and passwords."),
        MALFORMED("That doesn’t look like an address."),
        LOOPBACK("That address points at this TV. Use your Brain’s network address."),
        UNREACHABLE_KIND("That address can’t reach a Velvet Brain."),
        LINK_LOCAL("Use your Brain’s network address, not a link-local one."),
        BAD_PATH("That address has a path Velvet can’t use."),
        CLEARTEXT_PUBLIC("Public addresses need https://."),
        UNRESOLVED("Couldn’t find that address on your network."),
    }

    sealed interface Result {
        /** [needsResolve]: a hostname, so what it resolves to is vetted at connect time ([ManualBrainDns]). */
        data class Ok(val url: String, val needsResolve: Boolean) : Result

        data class Invalid(val reason: Reason) : Result
    }

    private val IPV4_LITERAL = Regex("^\\d{1,3}(\\.\\d{1,3}){3}$")

    fun parse(raw: String?): Result {
        val s = raw?.trim().orEmpty()
        if (s.isEmpty() || s.equals("http://", ignoreCase = true) || s.equals("https://", ignoreCase = true)) {
            return Result.Invalid(Reason.EMPTY)
        }
        if (s.length > MAX_CHARS) return Result.Invalid(Reason.TOO_LONG)
        if (BrainUrls.hasUnsafeChars(s)) return Result.Invalid(Reason.BAD_CHARS)
        val parts = BrainUrls.split(s) ?: return Result.Invalid(Reason.BAD_SCHEME)
        if ('@' in parts.authority) return Result.Invalid(Reason.USERINFO)
        if ('%' in parts.authority) {
            return Result.Invalid(if (parts.authority.startsWith('[')) Reason.LINK_LOCAL else Reason.MALFORMED)
        }
        val normalized = BrainUrls.normalize(s) ?: return Result.Invalid(Reason.MALFORMED)
        if (normalized.length > MAX_CHARS) return Result.Invalid(Reason.TOO_LONG)
        val url = normalized.toHttpUrlOrNull() ?: return Result.Invalid(Reason.MALFORMED)
        val path = url.encodedPath
        if (path != "/" && DiscoveredBrains.safePath(path) != path.trimEnd('/')) return Result.Invalid(Reason.BAD_PATH)

        val host = url.host.trimEnd('.')
        if (host.isEmpty()) return Result.Invalid(Reason.MALFORMED)
        if (host == "localhost" || host.endsWith(".localhost")) return Result.Invalid(Reason.LOOPBACK)
        val literal = ':' in host || IPV4_LITERAL.matches(host)
        if (!literal) return Result.Ok(normalized, needsResolve = true)
        // A literal parses without any DNS lookup.
        val address = runCatching { InetAddress.getByName(host) }.getOrNull() ?: return Result.Invalid(Reason.MALFORMED)
        checkAddress(url.scheme, address)?.let { return Result.Invalid(it) }
        return Result.Ok(normalized, needsResolve = false)
    }

    /**
     * Vets what a hostname from [parse] resolved to: none of them may be this TV or an
     * unusable kind of address, and cleartext `http://` may not reach a public one.
     */
    fun checkResolved(url: String, addresses: List<InetAddress>): Reason? {
        val parsed = url.toHttpUrlOrNull() ?: return Reason.MALFORMED
        return checkAddresses(parsed.scheme, addresses)
    }

    /** [checkResolved] for a known [scheme]; [ManualBrainDns] runs it at socket-connect time. */
    fun checkAddresses(scheme: String, addresses: List<InetAddress>): Reason? {
        if (addresses.isEmpty()) return Reason.UNRESOLVED
        for (address in addresses) checkAddress(scheme, address)?.let { return it }
        return null
    }

    private fun checkAddress(scheme: String, address: InetAddress): Reason? = when {
        address.isLoopbackAddress -> Reason.LOOPBACK
        address.isAnyLocalAddress || address.isMulticastAddress -> Reason.UNREACHABLE_KIND
        address is Inet6Address && address.isLinkLocalAddress -> Reason.LINK_LOCAL
        // 240.0.0.0/4 (reserved) and 255.255.255.255 (broadcast).
        address.address.size == 4 && (address.address[0].toInt() and 0xff) >= 240 -> Reason.UNREACHABLE_KIND
        scheme == "http" && PublicIp.isPublic(address) -> Reason.CLEARTEXT_PUBLIC
        else -> null
    }
}

/** "movie:474350" -> (movie, 474350); "al:154587" / "work:42" -> (anime, null). */
data class MediaRef(val kind: String, val tmdbId: Long?) {
    companion object {
        fun parse(mediaId: String): MediaRef {
            val parts = MediaIds.normalize(mediaId).split(':')
            val prefix = parts.firstOrNull().orEmpty()
            if (prefix == "al" || prefix == "work") {
                return MediaRef("anime", null)
            }
            val kind = prefix.takeIf { it == "movie" || it == "series" || it == "anime" } ?: "movie"
            return MediaRef(kind, parts.getOrNull(1)?.toLongOrNull())
        }
    }
}

/** One show can arrive as `series:<tmdb>`, `anime:<tmdb>` or TMDb's own `tv:<tmdb>`. */
/** Per-episode scores (0–10) passed through to TV episode cards; unrated / out-of-range drop. */
object EpisodeRatings {
    fun valid(o: JSONObject): Double? =
        o.doubleOrNull("rating")?.takeIf { it > 0.05 && it <= 10.0 }
}

object MediaIds {
    private val SERIES_PREFIXES = listOf("series:", "anime:", "tv:")
    private val IMDB_ID = Regex("tt[0-9]{1,12}")

    /** A show that only a `tvshow.nfo` on the Brain describes. */
    private val LOCAL_SHOW_ID = Regex("lshow_[0-9a-f]{16}")

    fun isImdbId(id: String): Boolean = IMDB_ID.matches(id)

    fun isLocalShowId(id: String): Boolean = LOCAL_SHOW_ID.matches(id)

    /** The show a `load_series` / `load_season` names when it has no TMDb id. */
    fun commandShowId(o: JSONObject): String? =
        o.str("show_id")?.takeIf(::isLocalShowId) ?: o.str("imdb_id")?.takeIf(::isImdbId)

    /** The id of a show without a TMDb one (`series:tt0944947`, `series:lshow_…`). */
    fun showWithoutTmdb(mediaId: String): String? =
        SERIES_PREFIXES.firstOrNull(mediaId::startsWith)?.let(mediaId::removePrefix)
            ?.takeIf { isImdbId(it) || isLocalShowId(it) }

    /** Work-graph ids (`al:<anilist>` / `work:<velvet work>`) open the AniList Franchise Spine. */
    fun isNativeWork(mediaId: String): Boolean {
        val raw = mediaId.removePrefix("al:").takeIf { it != mediaId }
            ?: mediaId.removePrefix("work:").takeIf { it != mediaId }
            ?: return false
        return raw.isNotEmpty() && raw.all { it in '0'..'9' }
    }

    /** The work a `work:<id>` names. An `al:` id does not say. */
    fun workIdOf(mediaId: String?): Long? =
        mediaId?.takeIf { it.startsWith("work:") }?.substringAfter(':')?.toLongOrNull()

    /**
     * A remote `play_media` for a native work with a season past the first names a Franchise
     * Spine part (the plan's "season 2" of the work), so the season is a spine index. A part's
     * own wire id always travels with wire season 1, which stays bound by identity.
     */
    fun namesSpinePart(mediaId: String, season: Int?, displaySeason: Int? = null): Boolean =
        isNativeWork(mediaId) && season != null && (season > 1 || (season == 0 && (displaySeason ?: 0) > 0))

    /** `tv:<id>` is what the catalog calls `series:<id>`. Anything else is unchanged. */
    fun normalize(mediaId: String): String =
        if (mediaId.startsWith("tv:")) "series:" + mediaId.removePrefix("tv:") else mediaId

    fun lookup(index: Map<String, JSONObject>, mediaId: String): JSONObject? =
        index[mediaId] ?: index[normalize(mediaId)]

    /**
     * The show again under the id the engine asked for, when the brain answered with another
     * one. The engine keeps using its own id, so that is what has to be findable. Null when
     * no alias is needed.
     */
    fun seriesAlias(requestedId: String?, item: JSONObject): JSONObject? {
        if (requestedId == null || requestedId == item.str("id")) return null
        if (SERIES_PREFIXES.none { requestedId.startsWith(it) }) return null
        val alias = JSONObject(item.toString()).put("id", requestedId)
        // The brain may describe an anime as a plain series.
        if (requestedId.startsWith("anime:")) alias.put("kind", "anime")
        return alias
    }

    /**
     * All local index keys that refer to the same title as [mediaId] (including `series:` /
     * `anime:` / `tv:` aliases for episodic titles, and TMDb-id forms when known).
     */
    fun aliasKeys(mediaId: String, tmdbId: Long? = null): Set<String> {
        val out = LinkedHashSet<String>()
        val trimmed = mediaId.trim()
        if (trimmed.isEmpty()) return out
        out += trimmed
        val normalized = normalize(trimmed)
        out += normalized
        val colon = normalized.indexOf(':')
        val prefix = if (colon > 0) normalized.substring(0, colon) else null
        val raw = if (colon > 0 && colon + 1 < normalized.length) normalized.substring(colon + 1) else null
        val episodic = prefix == "series" || prefix == "anime"
        if (episodic) {
            if (raw != null) {
                out += "series:$raw"
                out += "anime:$raw"
                out += "tv:$raw"
            }
            if (tmdbId != null && tmdbId > 0) {
                out += "series:$tmdbId"
                out += "anime:$tmdbId"
                out += "tv:$tmdbId"
            }
        } else if (prefix == "movie") {
            if (tmdbId != null && tmdbId > 0) {
                out += "movie:$tmdbId"
            }
        }
        return out
    }

    /**
     * Canonical title key for serializing mutations (progress posts vs. history removal) on the
     * same title: `movie:<raw>` for movies, `show:<raw>` for `series:` / `anime:` / `tv:`.
     */
    fun canonicalTitleKey(mediaId: String, tmdbId: Long? = null): String {
        val normalized = normalize(mediaId.trim())
        if (normalized.startsWith("al:") || normalized.startsWith("work:")) {
            return normalized
        }
        val ref = MediaRef.parse(normalized)
        val resolvedTmdb = tmdbId?.takeIf { it > 0 } ?: ref.tmdbId
        val raw = normalized.substringAfter(':', "").takeIf { it.isNotEmpty() }
        return when {
            ref.kind == "movie" -> "movie:${resolvedTmdb ?: raw ?: normalized}"
            resolvedTmdb != null -> "show:$resolvedTmdb"
            raw != null -> "show:$raw"
            else -> normalized
        }
    }
}

/**
 * Replies the shell writes itself. A failed request still has to be answered, or the engine
 * waits on its loading state. Shapes follow `client-tv/engine/src/core/json_parse.zig`.
 */
object EnginePayloads {
    /**
     * The answer to a failed `load_feed`, `load_series` or `load_season`. It deliberately
     * does not parse, which is what puts the engine in its failed, retryable state. An empty
     * page or season would parse as a real, empty result.
     */
    const val REQUEST_FAILED = ""

    /** The answer to a `load_collection` whose folder is gone or not for this viewer, which no retry helps. */
    const val COLLECTION_MISSING = """{"missing":true}"""

    /** The same for the `load_extras` of such a title. */
    const val NO_EXTRAS = """{"extras":[]}"""

    /** [catalog], a JSON object, read again only because something was watched: what is on screen stays good. */
    fun afterWatching(catalog: String): String = """{"after_watching":true,""" + catalog.substringAfter('{')

    /** Idempotent close for the engine's source picker; no-op when already closed. */
    const val CLOSE_PICKER = """{"close":true}"""

    /** Idempotent close for the engine's Resume / Start Fresh modal; no-op when already closed. */
    const val CLOSE_RESUME_PROMPT = """{"close":true}"""

    fun resumePrompt(context: PlayContext, streamId: String? = null, subtitle: String? = null): String {
        val progress = context.item?.optJSONObject("progress")
        val posSecs = context.resumeSecs()
        val durSecs = progress?.doubleOrNull("duration_secs")?.takeIf { it > 0.0 }
            ?: context.item?.intOrNull("runtime_mins")?.takeIf { it > 0 }?.let { it * 60.0 }
        val pct = progress?.doubleOrNull("percent")
            ?: if (durSecs != null && durSecs > 1.0 && posSecs > 0.0) (posSecs / durSecs) * 100.0 else 0.0
        val resolvedSubtitle = subtitle ?: context.subtitle
        return JSONObject()
            .put("media_id", context.mediaId)
            .put("title", context.title)
            .apply {
                if (resolvedSubtitle != null) put("subtitle", resolvedSubtitle)
                context.displaySeason?.let { put("display_season", it) }
                if (context.season != null) put("season", context.season)
                if (context.episode != null) put("episode", context.episode)
                if (context.season == 0) context.effectiveWireWorkId?.let { put("work_id", it) }
                if (streamId != null) put("stream_id", streamId)
                put("position_secs", posSecs)
                if (durSecs != null) put("duration_secs", durSecs)
                put("percent", pct)
            }
            .toString()
    }

    fun noStreams(
        mediaId: String,
        title: String? = null,
        season: Int? = null,
        episode: Int? = null,
        requestId: Int? = null,
    ): String = JSONObject()
        .put("media_id", mediaId)
        .apply {
            if (title != null) put("title", title)
            if (season != null) put("season", season)
            if (episode != null) put("episode", episode)
            if (requestId != null) put("request_id", requestId)
        }
        .put("unsolicited", false)
        .put("elapsed_ms", 0)
        .put("candidates", JSONArray())
        .toString()

    /**
     * A `SeriesDetailResponse` showing [season]'s episodes. It has to be one message: after
     * a detail for another season, the engine ignores a separate reply for this one.
     */
    fun detailShowingSeason(detail: JSONObject, season: Int, seasonResponse: JSONObject): String =
        JSONObject(detail.toString())
            .put("active_season", season)
            .put("episodes", seasonResponse.optJSONArray("episodes") ?: JSONArray())
            .toString()

    fun historyRemoveSuccess(mediaId: String, removalId: String, removedRows: Int): String = JSONObject()
        .put("action", "remove")
        .put("ok", true)
        .put("media_id", mediaId)
        .put("removal_id", removalId)
        .put("removed_rows", removedRows)
        .toString()

    fun historyRemoveFailure(mediaId: String): String = JSONObject()
        .put("action", "remove")
        .put("ok", false)
        .put("media_id", mediaId)
        .toString()

    fun historyRestoreSuccess(
        mediaId: String,
        removalId: String,
        restoredRows: Int,
        latestProgress: JSONObject?,
    ): String = JSONObject()
        .put("action", "restore")
        .put("ok", true)
        .put("media_id", mediaId)
        .put("removal_id", removalId)
        .put("restored_rows", restoredRows)
        .put("latest_progress", latestProgress ?: JSONObject.NULL)
        .toString()

    fun historyRestoreFailure(mediaId: String, removalId: String): String = JSONObject()
        .put("action", "restore")
        .put("ok", false)
        .put("media_id", mediaId)
        .put("removal_id", removalId)
        .toString()

    fun historyExternalRemove(mediaId: String): String = JSONObject()
        .put("action", "external_remove")
        .put("ok", true)
        .put("media_id", mediaId)
        .toString()

    /** The Brain's verdict on a `mark_watched`; `ok: false` rolls the engine's optimistic mark back. */
    fun markWatchedResult(command: EngineCommand.MarkWatched, ok: Boolean): String = JSONObject()
        .put("action", "mark_watched")
        .put("ok", ok)
        .put("media_id", command.mediaId)
        .put("scope", command.scope)
        .put("watched", command.watched)
        .apply {
            command.season?.let { put("season", it) }
            command.episode?.let { put("episode", it) }
            // Two works of a franchise can each have an S00E01 in flight.
            command.workId?.let { put("work_id", it) }
        }
        .toString()

    /** The Brain's verdict on a `set_saved`; `ok: false` rolls the engine's optimistic toggle back. */
    fun setSavedResult(command: EngineCommand.SetSaved, ok: Boolean): String = JSONObject()
        .put("action", "set_saved")
        .put("ok", ok)
        .put("media_id", command.mediaId)
        .put("saved", command.saved)
        .toString()

    /** Cross-screen `saved_changed` WebSocket broadcast forwarded into the engine. */
    fun externalSavedChanged(mediaId: String, saved: Boolean): String = JSONObject()
        .put("action", "external_saved")
        .put("ok", true)
        .put("media_id", mediaId)
        .put("saved", saved)
        .toString()

    /** Cross-screen or playback-completed title `watched` update forwarded into the engine. */
    fun externalWatchedChanged(
        mediaId: String,
        watched: Boolean,
        latestProgress: JSONObject? = null,
    ): String = JSONObject()
        .put("action", "external_watched")
        .put("ok", true)
        .put("media_id", mediaId)
        .put("scope", "title")
        .put("watched", watched)
        .apply {
            if (latestProgress != null) put("latest_progress", latestProgress)
        }
        .toString()

    /** Something of [mediaId] was watched or unwatched: a Library filtered by watch state reloads. */
    fun watchChanged(mediaId: String): String = JSONObject()
        .put("action", "watch_changed")
        .put("ok", true)
        .put("media_id", mediaId)
        .toString()

    /** Where another screen is in the folder video or extra [mediaId], for the list it is shown in. */
    fun clipProgress(mediaId: String, progress: JSONObject): String = JSONObject()
        .put("action", "clip_progress")
        .put("ok", true)
        .put("media_id", mediaId)
        .put("latest_progress", progress)
        .toString()

    /** Target media ID for a movie playback watched echo: the played film itself, never a parent franchise. */
    fun movieWatchedEchoTarget(context: PlayContext): String? =
        if (context.effectiveWireKind == "movie") context.effectiveWireMediaId else null
}

/** `POST /api/v1/saved` answer. */
data class SetSavedReply(val ok: Boolean, val mediaId: String, val canonicalKey: String, val saved: Boolean) {
    companion object {
        fun parse(body: String): SetSavedReply {
            val o = JSONObject(body)
            return SetSavedReply(
                ok = o.optBoolean("ok", false),
                mediaId = o.str("media_id").orEmpty(),
                canonicalKey = o.str("canonical_key").orEmpty(),
                saved = o.optBoolean("saved", false),
            )
        }
    }
}

/** `POST /api/v1/watched` answer: `{ "ok": true, "watched": true, "updated": 3 }`. */
data class MarkWatchedReply(val ok: Boolean, val watched: Boolean, val updated: Int) {
    companion object {
        fun parse(body: String): MarkWatchedReply {
            val o = JSONObject(body)
            return MarkWatchedReply(
                ok = o.optBoolean("ok", false),
                watched = o.optBoolean("watched", false),
                updated = o.intOrNull("updated") ?: 0,
            )
        }
    }
}

object StreamPayloads {
    /** One video seek point scoped to this play, never a complete index for the disk cache. */
    internal data class MkvResume(val timeMs: Long, val clusterOffset: Long, val totalLength: Long)

    internal fun mkvResume(response: JSONObject?): MkvResume? {
        val point = response?.optJSONObject("mkv_resume") ?: return null
        // Avoid optLong's coercion of malformed strings and fractional JSON numbers.
        fun integer(value: Any?): Long? = when (value) {
            is Int -> value.toLong()
            is Long -> value
            else -> null
        }
        return MkvResume(
            integer(point.opt("time_ms")) ?: return null,
            integer(point.opt("cluster_offset")) ?: return null,
            integer(response.opt("size_bytes")) ?: return null,
        )
    }

    private const val PLACEHOLDER = "velvet-stream:"

    private const val MAX_ENGINE_CANDIDATES = 36

    /** Authoritative target/correlation metadata stamped onto engine-bound stream payloads. */
    data class EngineMeta(
        val mediaId: String,
        val title: String?,
        val season: Int?,
        val episode: Int?,
        val requestId: Int?,
        val resolveId: Long,
        val unsolicited: Boolean,
        val resumeSecs: Double? = null,
        val durationSecs: Double? = null,
        val percent: Double? = null,
    )

    /**
     * Debrid candidates often have no `direct_url` until `/streams/play`. The engine only
     * echoes a URL back in `play_stream`, so give those a placeholder that names the candidate.
     * Also trims the list sent to the UI engine to the top ranked candidates so huge scrapes
     * (400-1000+ streams) stay instant and never overflow the TV layout arena.
     */
    fun prepareForEngine(responseJson: String, meta: EngineMeta? = null): String {
        val root = parseObject(responseJson) ?: return responseJson
        return prepareForEngine(root, meta)
    }

    /**
     * Same preparation from an already-parsed [JSONObject] without re-parsing the raw string
     * or mutating [root] (so caller lookups still see every candidate and real `direct_url`s).
     */
    fun prepareForEngine(root: JSONObject, meta: EngineMeta? = null): String {
        fun withPlaceholder(candidate: JSONObject): JSONObject {
            val id = candidate.str("id")
            if (id == null || candidate.str("direct_url") != null) return candidate
            val copy = JSONObject()
            val keys = candidate.keys()
            while (keys.hasNext()) {
                val k = keys.next()
                if (k != "season_choice") copy.put(k, candidate.get(k))
            }
            val pick = candidate.str("season_pick") ?: id
            copy.put("id", pick)
            copy.put("direct_url", PLACEHOLDER + pick)
            return copy
        }
        val out = JSONObject()
        val keys = root.keys()
        while (keys.hasNext()) {
            val k = keys.next()
            if (k != "season_plan" && k != "auto_fallback_indices") out.put(k, root.get(k))
        }
        if (SeasonPlayback.remembered(root) != null) out.put("can_forget_print", true)
        if (meta != null) {
            out.put("media_id", meta.mediaId)
            if (meta.title != null) out.put("title", meta.title) else out.remove("title")
            if (meta.season != null) out.put("season", meta.season) else out.remove("season")
            if (meta.episode != null) out.put("episode", meta.episode) else out.remove("episode")
            if (meta.requestId != null) out.put("request_id", meta.requestId) else out.remove("request_id")
            out.put("resolve_id", meta.resolveId)
            out.put("unsolicited", meta.unsolicited)
            if (meta.resumeSecs != null) out.put("resume_secs", meta.resumeSecs) else out.remove("resume_secs")
            if (meta.durationSecs != null) out.put("duration_secs", meta.durationSecs) else out.remove("duration_secs")
            if (meta.percent != null) out.put("percent", meta.percent) else out.remove("percent")
        }
        root.optJSONObject("auto_play")?.let { out.put("auto_play", withPlaceholder(it)) }
        val orig = root.optJSONArray("candidates")
        if (orig != null) {
            val trimmed = JSONArray()
            val limit = minOf(orig.length(), MAX_ENGINE_CANDIDATES)
            for (i in 0 until limit) {
                val candidate = orig.optJSONObject(i) ?: continue
                trimmed.put(withPlaceholder(candidate))
            }
            out.put("candidates", trimmed)
        }
        return out.toString()
    }

    /** Finds the candidate a `play_stream` command or a remote `stream_id` refers to. */
    fun findCandidate(response: JSONObject?, url: String?, streamId: String?): JSONObject? {
        response ?: return null
        val wanted = streamId ?: url?.takeIf { it.startsWith(PLACEHOLDER) }?.removePrefix(PLACEHOLDER)
        val all = response.optJSONArray("candidates")?.objects().orEmpty()
        val primary = response.optJSONObject("auto_play")
        if (wanted != null) {
            fun matches(c: JSONObject): Boolean =
                if (wanted.startsWith("season:")) c.str("season_pick") == wanted else c.str("id") == wanted
            val candidates = all.filter(::matches)
            return if (candidates.isEmpty()) primary?.takeIf(::matches) else candidates.singleOrNull()
        }
        return url?.let { u -> (all + listOfNotNull(primary)).firstOrNull { it.str("direct_url") == u } }
    }

    /** e.g. "4K · DV · HEVC · AC3 5.1 · Optical native". */
    fun badge(candidate: JSONObject, audioOutput: AudioOutput): String {
        val parsed = candidate.optJSONObject("parsed") ?: JSONObject()
        val parts = mutableListOf<String>()
        when (val resolution = parsed.intOrNull("resolution") ?: 0) {
            0 -> Unit
            2160 -> parts += "4K"
            else -> parts += "${resolution}p"
        }
        for (key in listOf("hdr", "codec")) {
            parsed.str(key)?.takeIf { it != "UNKNOWN" && it != "SDR" }?.let { parts += it }
        }
        parsed.str("audio")?.takeIf { it != "UNKNOWN" }?.let { audio ->
            parts += listOfNotNull(audio, parsed.str("channels")).joinToString(" ")
        }
        if (audioOutput == AudioOutput.OPTICAL_SPDIF) {
            when (candidate.str("optical_badge")) {
                "optical_native" -> parts += "Optical native"
                "optical_downmix" -> parts += "Optical downmix"
                "optical_heavy" -> parts += "Optical heavy downmix"
            }
        }
        return parts.joinToString(" · ")
    }

    /**
     * Body for `POST /api/v1/streams/play`. velvet-proto has no struct for it yet, so the
     * selector fields are sent flat (what the architecture doc names) plus the whole candidate.
     */
    fun playRequest(
        candidate: JSONObject,
        context: PlayContext,
        deviceId: String,
        startSecs: Double? = null,
        skipHeadBytes: Long? = null,
        resumeByteOffset: Long? = null,
        manualChoice: Boolean = false,
        expectedPlaybackId: String? = null,
        /** Only that exact lease on this TV: a newer play here wins too (switches and rollbacks). */
        strictExpected: Boolean = false,
        /** Rises with every switch, recovery and rollback: the Brain never lets an earlier one replace a later one. */
        switchSeq: Long? = null,
    ): JSONObject {
        val wireMediaId = context.effectiveWireMediaId
        val (wireSeason, wireEpisode) = ProgressReports.wireUnit(context)
        val body = JSONObject()
            .put("media_id", wireMediaId)
            .put("device_id", deviceId)
            .put("stream_id", candidate.str("id"))
            .putOpt("season", wireSeason)
            .putOpt("episode", wireEpisode)
        if (context.isNativeWork && wireEpisode != null && wireEpisode > 0) {
            body.put("unit", wireEpisode)
        }
        if (startSecs != null && startSecs.isFinite() && startSecs >= 0.0) {
            body.put("start_secs", startSecs)
            // Older Brains still use seconds for LAN ignition.
            val startMs = (startSecs * 1000).toLong()
            if (startMs > 0L && resumeByteOffset == null) body.put("start_position_ms", startMs)
        }
        if (manualChoice) body.put("manual_choice", true)
        if (!expectedPlaybackId.isNullOrBlank()) {
            body.put("expected_playback_id", expectedPlaybackId)
            if (strictExpected) body.put("strict_expected_playback_id", true)
            if (switchSeq != null) body.put("switch_seq", switchSeq)
        }
        // Register a generic direct link without forwarding optional scraper metadata. A hash
        // in either the request or the nested candidate would request a new debrid resolution.
        // The Brain must still validate local file identities, adapters and addon tickets.
        val direct = candidate.str("direct_url")?.takeIf(BrainUrls::isHttp)
        if (direct != null) {
            val id = candidate.str("id").orEmpty()
            val hash = candidate.str("info_hash").orEmpty()
            if (!id.startsWith("local:") && !id.startsWith("adapter:") && ":play:" !in id &&
                !hash.startsWith("loc:") && !hash.startsWith("adp:")
            ) return body.put("direct_url", direct)
        }
        if (skipHeadBytes != null && skipHeadBytes > 0L) {
            body.put("skip_head_bytes", skipHeadBytes)
        }
        if (resumeByteOffset != null && resumeByteOffset > 0L) {
            body.put("resume_byte_offset", resumeByteOffset)
        }
        for (key in listOf("info_hash", "file_idx", "provider")) {
            if (!candidate.isNull(key)) body.put(key, candidate.get(key))
        }
        candidate.str("season_choice")?.let { body.put("season_choice", it) }
        return body.put("candidate", candidate)
    }

    fun playableUrl(response: JSONObject): String? =
        listOf("lan_stream_url", "url", "direct_url", "stream_url")
            .firstNotNullOfOrNull { response.str(it) }
            ?.takeIf { BrainUrls.isHttp(it) }

    /** Route classification returned by Brain (`local`, `brain_online`, `direct_online`, or `unknown`). */
    fun streamRoute(response: JSONObject?): String = when (val route = response?.str("stream_route")) {
        "local", "brain_online", "direct_online" -> route
        else -> "unknown"
    }

    /** True for local library files and LAN media-server adapter candidates that do not require internet. */
    fun isLocalOrAdapterCandidate(candidate: JSONObject): Boolean {
        val id = candidate.str("id").orEmpty()
        val hash = candidate.str("info_hash").orEmpty()
        return id.startsWith("local:") || id.startsWith("adapter:") ||
            hash.startsWith("loc:") || hash.startsWith("adp:")
    }

    /** An automatic addon pick can spend an indexer download. Require a real boolean for every pick. */
    fun isAutoPlayEligible(candidate: JSONObject): Boolean =
        candidate.opt("cached") == true && candidate.optInt("score", 0) > 0 &&
            candidate.optInt("veto", 0) == 0 && candidate.str("veto_line").isNullOrBlank()

    /**
     * The Brain's optional fallback restriction indexes the original ranked array, before
     * dropping malformed entries or trimming the picker. It cannot promote a manual-only
     * source or change the primary. Only an absent field permits the legacy retry pool.
     */
    fun selectAutoPlayFallbacks(
        primary: JSONObject?,
        response: JSONObject,
        maxFallbacks: Int,
    ): List<JSONObject> {
        val candidates = response.optJSONArray("candidates") ?: return emptyList()
        if (!response.has("auto_fallback_indices")) {
            return selectAutoPlayFallbacks(primary, candidates.objects(), maxFallbacks)
        }
        val indices = response.optJSONArray("auto_fallback_indices") ?: return emptyList()
        if (indices.length() == 0) return emptyList()
        val allowed = BooleanArray(candidates.length())
        for (i in 0 until indices.length()) {
            val value = (indices.opt(i) as? Number)?.toDouble() ?: return emptyList()
            val index = value.toInt()
            if (index !in allowed.indices || value != index.toDouble()) return emptyList()
            allowed[index] = true
        }
        val ranked = allowed.indices.mapNotNull { if (allowed[it]) candidates.optJSONObject(it) else null }
        return selectAutoPlayFallbacks(primary, ranked, maxFallbacks)
    }

    /**
     * Picks up to [maxFallbacks] ranked fallback candidates after [primary], skipping duplicates
     * that resolve to the same stream (matching `id`, `direct_url`, or `(info_hash, debrid_provider)`).
     * Different scrapers (`torz`, `torrentio`, `comet`) routinely return the exact same torrent hash
     * under different candidate IDs (and with or without `file_idx`), so deduplicating only by `id`
     * wastes fallback attempts retrying the same failing file.
     */
    fun selectAutoPlayFallbacks(
        primary: JSONObject?,
        candidates: List<JSONObject>,
        maxFallbacks: Int,
    ): List<JSONObject> {
        if (maxFallbacks <= 0) return emptyList()
        val seenIds = HashSet<String>()
        val seenUrls = HashSet<String>()
        val seenBareHashes = HashSet<String>()
        val seenHashFileIndices = HashMap<String, MutableSet<Int>>()

        fun baseHashKey(candidate: JSONObject): String? {
            val hash = candidate.str("info_hash")?.trim()?.lowercase(Locale.ROOT)?.takeIf { it.isNotEmpty() }
                ?: return null
            val debrid = candidate.str("debrid_provider")?.trim()?.lowercase(Locale.ROOT).orEmpty()
            return "$debrid:$hash"
        }

        fun directUrlKey(candidate: JSONObject): String? =
            candidate.str("direct_url")?.trim()?.takeIf { it.isNotEmpty() }

        fun isDuplicateHash(candidate: JSONObject): Boolean {
            val base = baseHashKey(candidate) ?: return false
            val fileIdx = candidate.intOrNull("file_idx")
            if (fileIdx == null) {
                // An untargeted candidate duplicates any earlier untargeted candidate or
                // default-file (`file_idx == 0`) candidate on the same (debrid, info_hash).
                return base in seenBareHashes || (seenHashFileIndices[base]?.contains(0) == true)
            }
            if (seenHashFileIndices[base]?.contains(fileIdx) == true) return true
            // Cross-scraper duplicates on single-file torrents commonly pair one scraper with no
            // `file_idx` and another with `file_idx == 0`; distinct explicit non-zero indices in a
            // multi-file torrent refer to different files and must NOT be dropped.
            return fileIdx == 0 && base in seenBareHashes
        }

        fun record(candidate: JSONObject) {
            candidate.str("id")?.let { seenIds.add(it) }
            directUrlKey(candidate)?.let { seenUrls.add(it) }
            val base = baseHashKey(candidate) ?: return
            val fileIdx = candidate.intOrNull("file_idx")
            if (fileIdx == null) {
                seenBareHashes.add(base)
            } else {
                seenHashFileIndices.getOrPut(base) { HashSet() }.add(fileIdx)
            }
        }

        if (primary != null) record(primary)

        val picked = ArrayList<JSONObject>(maxFallbacks)
        for (candidate in candidates) {
            if (picked.size >= maxFallbacks) break
            // Match Brain auto-play eligibility. Manual picks still see the full response.
            if (!isAutoPlayEligible(candidate)) continue
            val id = candidate.str("id") ?: continue
            val url = directUrlKey(candidate)
            if (id in seenIds || (url != null && url in seenUrls) || isDuplicateHash(candidate)) {
                continue
            }
            record(candidate)
            picked.add(candidate)
        }
        return picked
    }

    /**
     * Best available release filename for subtitle matching: prefers the debrid-resolved file
     * name from `/api/v1/streams/play`, then the candidate's `filename`, then the first line
     * of `raw_title`. Returns null when none is non-blank.
     */
    fun releaseFilename(candidate: JSONObject?, playResponse: JSONObject? = null): String? {
        playResponse?.str("filename")?.trim()?.takeIf { it.isNotEmpty() }?.let { return it }
        candidate?.str("filename")?.trim()?.takeIf { it.isNotEmpty() }?.let { return it }
        return candidate?.str("raw_title")
            ?.lineSequence()
            ?.map { it.trim() }
            ?.firstOrNull { it.isNotEmpty() }
    }
}

/** How an episode is named on screen. Its `episode` always goes to the Brain as it came. */
object UnitLabels {
    /** From here up are anime files the Brain could not match, under numbers of its own. */
    private const val UNMATCHED_UNIT_BASE = 60_000
    private val TITLE_NUMBER = Regex("""^S\d+E\d+(?= |$)""")

    /** An anime work's second TMDb show numbers its specials from 10001, its third from 20001. */
    fun specialNumber(episode: Int): Int = episode % 10_000

    private fun titleNumber(title: String?): String? = title?.let(TITLE_NUMBER::find)?.value

    /** The title says which episode this is. Its unit number is only the Brain's handle on the file. */
    fun titleHasNumber(season: Int, episode: Int, title: String?): Boolean =
        season != 0 && (episode >= UNMATCHED_UNIT_BASE || titleNumber(title) != null)

    /** `S1 · E5`, for a place that does not show the title next to it. */
    fun tag(season: Int, episode: Int, title: String? = null): String = when {
        season == 0 -> "Special · E${specialNumber(episode)}"
        else -> titleNumber(title) ?: if (episode >= UNMATCHED_UNIT_BASE) "Episode" else "S$season · E$episode"
    }

    /** What to call an episode the Brain sent no title for. */
    fun fallbackTitle(season: Int, episode: Int): String = when {
        season == 0 -> "Special ${specialNumber(episode)}"
        episode >= UNMATCHED_UNIT_BASE -> "Episode"
        else -> "Episode $episode"
    }
}

/**
 * Whether this episode row is that unit. S00E01 and S01E01 are two, and so are the S00E01 of two
 * works of a franchise, where both rows name theirs.
 */
internal fun JSONObject.isUnit(season: Int, episode: Int, workId: Long?, listSeason: Int = -1): Boolean =
    optInt("season", listSeason) == season && optInt("episode", -1) == episode &&
        (season != 0 || workId == null || (longOrNull("work_id") ?: workId) == workId)

/**
 * Whether this saved position can be the one of [workId], which plays as [mediaId]. Only a special
 * asks: the S00E01 of another work of the franchise has the same numbers. An `al:` id and a
 * `work:` id can be of one work, so such a pair tells nothing.
 */
internal fun JSONObject.isProgressOf(workId: Long?, mediaId: String): Boolean {
    val named = str("media_id")
    val work = longOrNull("work_id") ?: MediaIds.workIdOf(named)
    if (work != null && workId != null) return work == workId
    return named == null || named == mediaId || !(named.startsWith("al:") && mediaId.startsWith("al:"))
}

/** What is being resolved or played: enough to resolve streams and report progress. */
data class PlayContext(
    val mediaId: String,
    val kind: String,
    val title: String,
    val season: Int?,
    val episode: Int?,
    val item: JSONObject?,
    val originalLanguage: String? = null,
    /** Spine part wire identity (e.g. cour 2's `al:<id>` / `work:<id>` / `"movie"`) kept distinct from UI `mediaId`/`season`. */
    val wireMediaId: String? = null,
    val wireWorkId: Long? = null,
    val wireKind: String? = null,
    val wireTitle: String? = null,
    /** Bound to this resolve, including manual sources and automatic retries. Never a hint for another resolve. */
    val resolvedLanguages: ResolvedLanguages? = null,
    val displaySeason: Int? = null,
    /** The title its list gives this episode. A file the Brain could not match has its real number there. */
    val unitTitle: String? = null,
) {
    val effectiveWireMediaId: String get() = wireMediaId ?: mediaId
    val effectiveWireKind: String get() = wireKind ?: kind
    val effectiveWireTitle: String get() = wireTitle ?: title
    val isNativeWork: Boolean
        get() = effectiveWireMediaId.startsWith("al:") || effectiveWireMediaId.startsWith("work:") ||
            mediaId.startsWith("al:") || mediaId.startsWith("work:")
    val effectiveWireWorkId: Long?
        get() = if (isNativeWork) {
            (wireWorkId ?: item?.longOrNull("work_id"))?.takeIf { it > 0L }
        } else {
            null
        }

    /** The same unit of the same title. Every work of a franchise can have its own S00E01. */
    fun isSameUnit(other: PlayContext): Boolean {
        if (MediaIds.normalize(mediaId) != MediaIds.normalize(other.mediaId)) return false
        if (season != other.season || episode != other.episode) return false
        if (season != 0) return true
        val work = effectiveWireWorkId
        val otherWork = other.effectiveWireWorkId
        return if (work != null && otherWork != null) work == otherWork
        else MediaIds.normalize(effectiveWireMediaId) == MediaIds.normalize(other.effectiveWireMediaId)
    }

    /** One name for this unit on this TV, with the work a special belongs to. */
    val unitKey: String
        get() = "${MediaIds.normalize(mediaId)}|$season|$episode" +
            if (season == 0) "|${effectiveWireWorkId ?: MediaIds.normalize(effectiveWireMediaId)}" else ""

    /** Upgrades [originalLanguage] when Brain hydration supplies a valid language tag. */
    fun withOriginalLanguage(lang: String?): PlayContext {
        val normalized = TrackCatalog.normalizeLanguageTag(lang) ?: return this
        return if (normalized == originalLanguage) this else copy(originalLanguage = normalized)
    }

    fun withResolveResponse(response: JSONObject): PlayContext =
        withOriginalLanguage(response.opt("original_language") as? String)
            .copy(resolvedLanguages = ResolvedLanguages.parse(response))

    val subtitle: String?
        get() = when {
            season == null || episode == null -> null
            else -> UnitLabels.tag(season, episode, unitTitle)
        }

    /** True when the shell resolved a real display title from metadata rather than falling back to [mediaId]. */
    val hasKnownTitle: Boolean
        get() = item?.str("title") != null

    /** Modal header label matching the Zig engine's episode format (`Show · S1 E59`). */
    val pickerTitle: String
        get() = when {
            season == null || episode == null -> title
            season == 0 -> "$title · SP${UnitLabels.specialNumber(episode)}"
            UnitLabels.titleHasNumber(season, episode, unitTitle) -> "$title · ${UnitLabels.tag(season, episode, unitTitle)}"
            else -> "$title · S$season E$episode"
        }

    /** Saved position to resume from, or 0 for a fresh start. */
    fun resumeSecs(): Double = bookmarkSecs().let { if (it > 30) it else 0.0 }

    /** This unit's saved position as stored, however small, or 0 without one. */
    fun bookmarkSecs(): Double {
        val progress = item?.optJSONObject("progress") ?: return 0.0
        if (progress.optBoolean("watched")) return 0.0
        if (kind != "movie" &&
            (progress.intOrNull("season") != season || progress.intOrNull("episode") != episode)
        ) {
            return 0.0
        }
        if (season == 0 && !progress.isProgressOf(effectiveWireWorkId, effectiveWireMediaId)) return 0.0
        return progress.doubleOrNull("position_secs") ?: 0.0
    }

    /** Body for `POST /api/v1/streams/resolve` (`velvet_proto::StreamResolveRequest`). */
    fun resolveRequest(
        deviceId: String,
        preferredAudioLang: String? = null,
        preferredSubtitleLang: String? = null,
        audioMode: String? = null,
    ): JSONObject {
        val ids = item?.optJSONObject("ids")
            ?: JSONObject()
                .put("tmdb", MediaRef.parse(mediaId).tmdbId ?: JSONObject.NULL)
                .put("imdb", JSONObject.NULL)
                .put("trakt", JSONObject.NULL)
        val wireId = effectiveWireMediaId
        val wireK = effectiveWireKind
        val wireT = effectiveWireTitle
        val workId = effectiveWireWorkId
        val (wireSeason, wireEpisode) = ProgressReports.wireUnit(this)
        return JSONObject()
            .put("media_id", wireId)
            .put("ids", ids)
            .put("kind", wireK)
            .put("title", wireT)
            .put("year", item?.intOrNull("year") ?: JSONObject.NULL)
            .put("season", wireSeason ?: JSONObject.NULL)
            .put("episode", wireEpisode ?: JSONObject.NULL)
            .put("device_id", deviceId)
            .apply {
                if (!preferredAudioLang.isNullOrBlank()) put("preferred_audio_lang", preferredAudioLang)
                if (!preferredSubtitleLang.isNullOrBlank()) put("preferred_subtitle_lang", preferredSubtitleLang)
                if (!originalLanguage.isNullOrBlank()) put("original_language", originalLanguage)
                if (workId != null && workId > 0L) {
                    put("work_id", workId)
                    if (wireEpisode != null && wireEpisode > 0) put("unit", wireEpisode)
                }
                if (!audioMode.isNullOrBlank()) put("audio_mode", audioMode)
            }
    }

    /**
     * Body for `POST /api/v1/subtitles/search` (`velvet_proto::SubtitleSearchRequest`). The
     * playing release's [infoHash] / [fileIdx] let the brain find its byte truth (OpenSubtitles
     * hash match) and lease Cue-Clock auto-sync for exactly that file.
     */
    fun subtitleSearchRequest(
        languages: List<String>,
        filename: String? = null,
        infoHash: String? = null,
        fileIdx: Int? = null,
    ): JSONObject {
        val ids = item?.optJSONObject("ids")
        val imdb = ids?.str("imdb")
        val tmdb = ids?.longOrNull("tmdb") ?: MediaRef.parse(mediaId).tmdbId
        return JSONObject()
            .put("kind", kind)
            .put("imdb_id", imdb ?: JSONObject.NULL)
            .put("tmdb_id", tmdb ?: JSONObject.NULL)
            .put("season", season ?: JSONObject.NULL)
            .put("episode", episode ?: JSONObject.NULL)
            .put("languages", JSONArray(languages))
            .apply {
                val cleaned = filename?.trim()?.takeIf { it.isNotEmpty() }
                if (cleaned != null) put("filename", cleaned)
                val hash = infoHash?.trim()?.takeIf { it.isNotEmpty() }
                if (hash != null) {
                    put("info_hash", hash)
                    if (fileIdx != null && fileIdx >= 0) put("file_idx", fileIdx)
                }
            }
    }

    companion object {
        /** Series without an explicit episode continue where the viewer was, else S1E1. */
        fun of(mediaId: String, item: JSONObject?, season: Int?, episode: Int?): PlayContext {
            val kind = item?.str("kind") ?: MediaRef.parse(mediaId).kind
            val upNext = item?.optJSONObject("up_next")
            val progress = item?.optJSONObject("progress")
            val episodic = kind != "movie"
            val origLang = TrackCatalog.normalizeLanguageTag(item?.str("original_language"))
                ?: if (kind == "anime" || mediaId.startsWith("anime:") || mediaId.startsWith("al:") || mediaId.startsWith("work:")) "ja" else null
            val defaultSource = if (season == null && episode == null) upNext ?: progress else progress
            return PlayContext(
                mediaId = mediaId,
                kind = kind,
                title = item?.str("title") ?: mediaId,
                season = season ?: if (episodic) defaultSource?.intOrNull("season") ?: 1 else null,
                episode = episode ?: if (episodic) defaultSource?.intOrNull("episode") ?: 1 else null,
                displaySeason = upNext?.intOrNull("display_season")?.takeIf {
                    season == null && episode == null && upNext.intOrNull("season") == 0 && it >= 0
                },
                item = item,
                originalLanguage = origLang,
            )
        }
    }
}

/**
 * A title can have several bookmarks even though the shell indexes just one MediaItem.
 * Main thread only. Native parts use their own ID and season 1, with season 0 reserved for specials.
 */
class EpisodeProgress {
    private data class Key(val title: String, val season: Int, val episode: Int)
    private data class Bookmark(
        val progress: JSONObject?,
        val playedAt: Instant,
        val snapshotAt: Instant? = null,
        val fromArrival: Boolean = false,
        val clearedAt: Instant? = null,
        val retired: Set<Instant> = emptySet(),
    )
    private val byEpisode = HashMap<Key, Bookmark>()
    // Links a native media_id (e.g. "al:70001") to its canonical "work:<id>" once known.
    private val nativeWorkByMedia = HashMap<String, String>()

    private fun workTitles(mediaId: String, workId: Long?, recordAlias: Boolean = false): List<String> {
        val canonical = workId?.takeIf { it > 0L }?.let { "work:$it" } ?: nativeWorkByMedia[mediaId]
        if (canonical == null) return listOf(mediaId)
        if (recordAlias && mediaId != canonical) nativeWorkByMedia[mediaId] = canonical
        val titles = LinkedHashSet<String>(3)
        titles += canonical
        titles += mediaId
        for ((alias, mapped) in nativeWorkByMedia) {
            if (mapped == canonical) titles += alias
        }
        return titles.toList()
    }

    /** One name for a show under every spelling. A local-only one has just its own id. */
    private fun showTitle(mediaId: String?, tmdbId: Long?): String? =
        tmdbId?.let(ResponseCache::showTag)
            ?: mediaId?.let(MediaIds::showWithoutTmdb)?.takeIf(MediaIds::isLocalShowId)?.let { "show:$it" }

    private fun keys(context: PlayContext, recordAlias: Boolean = false): List<Key> {
        if (context.effectiveWireKind == "movie") return emptyList()
        val (season, episode) = ProgressReports.wireUnit(context)
        if (season == null || episode == null) return emptyList()
        val titles = if (context.isNativeWork) {
            // An unbound spine index cannot identify a different work.
            if (context.season != 1 && context.season != 0 && context.wireMediaId == null && context.wireWorkId == null) return emptyList()
            workTitles(context.effectiveWireMediaId, context.effectiveWireWorkId, recordAlias)
        } else {
            listOf(showTitle(context.mediaId, tmdbIdOf(context)) ?: return emptyList())
        }
        return titles.map { Key(it, season, episode) }
    }

    private fun outranks(candidate: Bookmark, best: Bookmark): Boolean {
        if (candidate.progress != null && candidate.playedAt in best.retired) return false
        if (best.progress != null && best.playedAt in candidate.retired) return true
        val candidateSnap = if (candidate.fromArrival) candidate.snapshotAt else null
        val bestSnap = if (best.fromArrival) best.snapshotAt else null
        if (candidateSnap != null && bestSnap != null) {
            if (candidateSnap != bestSnap) return candidateSnap.isAfter(bestSnap)
            if (candidate.progress == null && best.progress != null) return true
            if (candidate.progress != null && best.progress == null) return false
            return candidate.playedAt.isAfter(best.playedAt)
        }
        val candidateTime = candidateSnap ?: candidate.playedAt
        val bestTime = bestSnap ?: best.playedAt
        if (candidateTime != bestTime) return candidateTime.isAfter(bestTime)
        return candidate.progress == null && best.progress != null
    }

    private fun resolve(keys: List<Key>): Bookmark? {
        var best: Bookmark? = null
        var maxSnapshot: Instant? = null
        var maxCleared: Instant? = null
        var retired: MutableSet<Instant>? = null
        var count = 0
        for (key in keys) {
            val candidate = byEpisode[key] ?: continue
            count++
            maxSnapshot = maxInstant(maxSnapshot, candidate.snapshotAt)
            maxCleared = maxInstant(maxCleared, candidate.clearedAt)
            if (candidate.retired.isNotEmpty()) {
                (retired ?: LinkedHashSet<Instant>().also { retired = it }).addAll(candidate.retired)
            }
            if (best == null || outranks(candidate, best)) {
                best = candidate
            }
        }
        val winner = best ?: return null
        if (count == 1) return winner
        if (winner.fromArrival && winner.snapshotAt != null) {
            for (key in keys) {
                val other = byEpisode[key] ?: continue
                if (other === winner || other.progress == null || other.playedAt == Instant.EPOCH) continue
                if (other.fromArrival && other.snapshotAt != null && winner.snapshotAt.isAfter(other.snapshotAt)) {
                    val dominated = if (winner.progress == null) {
                        maxCleared == null || !other.playedAt.isBefore(maxCleared)
                    } else {
                        other.playedAt.isAfter(winner.playedAt)
                    }
                    if (dominated) {
                        (retired ?: LinkedHashSet<Instant>().also { retired = it }).add(other.playedAt)
                    }
                }
            }
        }
        return winner.copy(
            snapshotAt = maxSnapshot,
            clearedAt = maxCleared,
            retired = retired ?: emptySet(),
        )
    }

    /** Only a live arrival answers the exact unit in up_next, including an explicit clear. */
    fun rememberArrivals(rails: List<JSONObject>, generatedAt: String?, writes: ProgressRemovalGate) {
        val snapshot = parseTime(generatedAt)
        for (rail in rails) {
            val railId = rail.str("id")
            if (railId != "newly_ready_tv" && railId != "newly_ready_anime") continue
            for (item in rail.optJSONArray("items")?.objects().orEmpty()) {
                val id = item.str("id") ?: continue
                val next = item.optJSONObject("up_next") ?: continue
                val season = next.intOrNull("season")?.takeIf { it >= 0 } ?: continue
                val episode = next.intOrNull("episode")?.takeIf { it > 0 } ?: continue
                val unit = arrivalUnit(PlayContext.of(id, item, season, episode), next.longOrNull("work_id"))
                val keys = keys(unit, recordAlias = true)
                if (keys.isEmpty() || keys.first().season != season || !item.has("progress")) continue
                if (keys.any { byEpisode[it]?.progress?.let(writes::isPending) == true }) continue
                val known = resolve(keys)
                if (snapshot != null && known?.snapshotAt != null && snapshot.isBefore(known.snapshotAt)) continue
                val progress = item.optJSONObject("progress")
                if (progress != null) {
                    if (progress.intOrNull("season") != season || progress.intOrNull("episode") != episode) continue
                    // Binding took a place away that is another work's.
                    if (unit.item?.optJSONObject("progress") == null || !fits(progress, unit)) continue
                    rememberArrivalBookmark(keys, progress, snapshot, known)
                } else if (item.isNull("progress")) {
                    rememberArrivalClear(keys, snapshot, known)
                }
            }
        }
    }

    /** A card can offer the special of another work of its franchise, which has its own S00E01. */
    private fun arrivalUnit(card: PlayContext, workId: Long?): PlayContext =
        if (card.season != 0 || workId == null || workId <= 0L || workId == card.effectiveWireWorkId) card
        else WorkDetailAdapter.bindSpinePart(card, null, specialWorkId = workId)

    /** Whether [progress] can be of the work [context] plays. Only specials share their numbers. */
    private fun fits(progress: JSONObject, context: PlayContext): Boolean =
        context.season != 0 || progress.isProgressOf(context.effectiveWireWorkId, context.effectiveWireMediaId)

    private fun rememberArrivalBookmark(
        keys: List<Key>,
        progress: JSONObject,
        snapshot: Instant?,
        known: Bookmark?,
    ) {
        val at = playedAt(progress)
        if (known != null) {
            val strictlyNewerSnapshot = snapshot != null && known.snapshotAt != null && snapshot.isAfter(known.snapshotAt)
            if (!known.fromArrival && known.progress != null) {
                // Keep a local/season write that postdates this Home snapshot unless Home
                // already carries at least the same non-retired receipt.
                if (snapshot != null && snapshot.isBefore(known.playedAt)) {
                    if (at in known.retired || at.isBefore(known.playedAt)) return
                } else if (snapshot == null || (known.snapshotAt != null && !strictlyNewerSnapshot)) {
                    if (at in known.retired || at.isBefore(known.playedAt)) return
                }
            } else if (!strictlyNewerSnapshot) {
                if (at in known.retired) return
                if (known.progress == null) {
                    if (snapshot != null && known.snapshotAt != null) return
                    if (known.clearedAt != null && at.isBefore(known.clearedAt)) return
                } else if (at.isBefore(known.playedAt)) {
                    return
                }
            }
        }
        val retired = LinkedHashSet(known?.retired.orEmpty())
        retired.remove(at)
        if (known?.progress != null && known.playedAt != Instant.EPOCH && known.playedAt.isAfter(at)) {
            retired.add(known.playedAt)
        }
        val entry = Bookmark(
            progress = progress,
            playedAt = at,
            snapshotAt = maxInstant(known?.snapshotAt, snapshot),
            fromArrival = true,
            clearedAt = known?.clearedAt,
            retired = retired,
        )
        for (key in keys) byEpisode[key] = entry
    }

    private fun rememberArrivalClear(
        keys: List<Key>,
        snapshot: Instant?,
        known: Bookmark?,
    ) {
        if (known != null && !known.fromArrival && known.progress != null &&
            snapshot != null && (snapshot == known.snapshotAt || snapshot.isBefore(known.playedAt))
        ) {
            return
        }
        val clearedAt = maxInstant(known?.clearedAt, snapshot)
        val retired = LinkedHashSet(known?.retired.orEmpty())
        if (known?.progress != null && known.playedAt != Instant.EPOCH &&
            (clearedAt == null || !known.playedAt.isBefore(clearedAt))
        ) {
            retired.add(known.playedAt)
        }
        // Retain the clear and any retired future-dated receipt so a prepared resolve or cached
        // season can't put it back, while still permitting genuinely new rewatches at today's clock.
        val entry = Bookmark(
            progress = null,
            playedAt = clearedAt ?: Instant.EPOCH,
            snapshotAt = maxInstant(known?.snapshotAt, snapshot),
            fromArrival = true,
            clearedAt = clearedAt,
            retired = retired,
        )
        for (key in keys) byEpisode[key] = entry
    }

    /** Takes a `SeriesDetailResponse.episodes` or `SeasonEpisodesResponse.episodes` array. */
    fun rememberAll(tmdbId: Long?, episodes: JSONArray?, mediaId: String? = null) {
        for (episode in episodes?.objects().orEmpty()) {
            val progress = episode.optJSONObject("progress") ?: continue
            remember(tmdbId, episode.intOrNull("season"), episode.intOrNull("episode"), progress, mediaId)
        }
    }

    /** A report this TV just made may be newer than what the brain has answered with. */
    fun remember(tmdbId: Long?, season: Int?, episode: Int?, progress: JSONObject, mediaId: String? = null) {
        val title = showTitle(mediaId, tmdbId)
        if (title == null || season == null || episode == null) return
        remember(listOf(Key(title, season, episode)), progress)
    }

    fun remember(context: PlayContext, progress: JSONObject, localWrite: Boolean = false) {
        val keys = keys(context, recordAlias = true)
        if (keys.isNotEmpty()) remember(keys, progress, localWrite)
    }

    fun rememberWork(mediaId: String, workId: Long?, episode: Int, progress: JSONObject) {
        val season = if (progress.intOrNull("season") == 0) 0 else 1
        remember(workTitles(mediaId, workId, recordAlias = true).map { Key(it, season, episode) }, progress)
    }

    private fun remember(keys: List<Key>, progress: JSONObject, localWrite: Boolean = false) {
        val known = resolve(keys)
        // This TV produced the report after displaying Home. Its clock can run behind
        // Brain's. Order the local echo accordingly without changing the wire timestamp
        // or promoting delayed season reads and progress from another screen.
        val reportedAt = playedAt(progress)
        val at = if (localWrite && known?.snapshotAt != null) maxOf(reportedAt, known.snapshotAt) else reportedAt
        var retired = known?.retired.orEmpty()
        if (known != null) {
            if (!localWrite && at in retired) return
            if (known.clearedAt != null && at.isBefore(known.clearedAt)) return
            if (known.progress != null && at.isBefore(known.playedAt)) {
                // The episode we just played can have an imported timestamp ahead of
                // both clocks. Don't let a prepared play or repeated Home restore it.
                if (!localWrite || !known.fromArrival) return
                retired = retired + known.playedAt
            }
        }
        val keepArrival = !localWrite && known != null && known.fromArrival && known.progress != null && at == known.playedAt
        val entry = Bookmark(
            progress = progress,
            playedAt = at,
            snapshotAt = known?.snapshotAt,
            fromArrival = keepArrival,
            clearedAt = known?.clearedAt,
            retired = retired,
        )
        for (key in keys) byEpisode[key] = entry
    }

    /** The context with this episode's own progress, so [PlayContext.resumeSecs] can see it. */
    fun apply(context: PlayContext): PlayContext {
        val known = resolve(keys(context)) ?: return context
        val season = context.season ?: return context
        if (known.progress?.let { fits(it, context) } == false) return context
        val current = context.item?.optJSONObject("progress")?.takeIf {
            it.intOrNull("season") == season && it.intOrNull("episode") == context.episode
        }
        if (current === known.progress) return context
        if (current != null) {
            val currentAt = playedAt(current)
            if (currentAt !in known.retired &&
                (known.clearedAt == null || currentAt.isAfter(known.clearedAt)) &&
                currentAt.isAfter(known.playedAt)
            ) {
                return context
            }
        }
        val progress = known.progress?.let {
            if (context.isNativeWork && season != 1) {
                JSONObject(it.toString()).put("season", season)
                    .apply { if (season == 0) putOpt("work_id", context.effectiveWireWorkId) }
            } else {
                it
            }
        }
        val item = context.item?.let { JSONObject(it.toString()) } ?: JSONObject()
        if (progress != null) item.put("progress", progress) else item.remove("progress")
        return context.copy(item = item)
    }

    /** Undo acknowledges a write but preserves the old play time. It supersedes an empty
     * arrival for just this episode, even before the refreshed Home reaches the TV. */
    fun restore(mediaId: String, workId: Long?, tmdbId: Long?, progress: JSONObject) {
        val episode = progress.intOrNull("episode") ?: return
        val keys = if (MediaIds.isNativeWork(mediaId)) {
            val season = if (progress.intOrNull("season") == 0) 0 else 1
            workTitles(mediaId, workId, recordAlias = true).map { Key(it, season, episode) }
        } else {
            val season = progress.intOrNull("season") ?: return
            listOf(Key(showTitle(mediaId, tmdbId) ?: return, season, episode))
        }
        for (key in keys) if (byEpisode[key]?.progress == null) byEpisode.remove(key)
        remember(keys, progress)
    }

    /** Purges all cached per-episode progress for a show. */
    fun forget(tmdbId: Long?, mediaId: String? = null) {
        val title = showTitle(mediaId, tmdbId) ?: return
        byEpisode.keys.removeAll { it.title == title }
    }

    fun forgetWork(mediaId: String, workId: Long?) {
        val titles = workTitles(mediaId, workId).toSet()
        byEpisode.keys.removeAll { it.title in titles }
    }

    fun clear() {
        byEpisode.clear()
        nativeWorkByMedia.clear()
    }

    private fun maxInstant(a: Instant?, b: Instant?): Instant? = when {
        a == null -> b
        b == null -> a
        b.isAfter(a) -> b
        else -> a
    }

    private fun playedAt(progress: JSONObject): Instant = parseTime(progress.str("last_played")) ?: Instant.EPOCH

    private fun parseTime(value: String?): Instant? = try {
        value?.let { Instant.parse(it) }
    } catch (_: DateTimeParseException) {
        null
    }

    companion object {
        fun tmdbIdOf(context: PlayContext): Long? {
            // Native `al:` / `work:` items stay on work-native routes even when they carry a TMDb alias.
            if (context.isNativeWork) return null
            return context.item?.optJSONObject("ids")?.longOrNull("tmdb") ?: MediaRef.parse(context.mediaId).tmdbId
        }
    }
}

/**
 * Pure-JVM helper for keeping local title indexes, per-episode progress, and [ResponseCache]
 * consistent when watch history is removed or restored, preventing stale progress resurrection
 * across `series:` / `anime:` / `tv:` aliases.
 */
object LocalHistoryCleaner {
    data class ResolvedTarget(
        val kind: String,
        val tmdbId: Long?,
        val aliases: Set<String>,
        val titleTag: String,
        val canonicalKey: String,
        val workId: Long?,
    )

    private fun workIdOf(mediaId: String?, item: JSONObject?): Long? {
        val id = if (mediaId?.startsWith("work:") == true) MediaIds.workIdOf(mediaId)
        else item?.longOrNull("work_id")
        return id?.takeIf { it > 0 }
    }

    fun resolveTarget(
        mediaId: String,
        mediaIndex: Map<String, JSONObject>,
        browsedItems: Map<String, JSONObject>,
        searchItems: List<JSONObject> = emptyList(),
    ): ResolvedTarget {
        val ref = MediaRef.parse(mediaId)
        val initialAliases = MediaIds.aliasKeys(mediaId, ref.tmdbId)
        val existing = initialAliases.firstNotNullOfOrNull { mediaIndex[it] ?: browsedItems[it] }
            ?: searchItems.firstOrNull { item -> item.str("id")?.let { it in initialAliases } == true }
        val kind = existing?.str("kind") ?: ref.kind
        // A native part uses its own episode numbers. Its TMDb ID can describe the entire
        // franchise, so never use that ID to clear or restore another part's history.
        val tmdbId = if (MediaIds.isNativeWork(mediaId)) null
        else existing?.optJSONObject("ids")?.longOrNull("tmdb") ?: ref.tmdbId
        val aliases = MediaIds.aliasKeys(mediaId, tmdbId)
        val titleTag = ResponseCache.titleTag(kind, tmdbId, mediaId)
        val canonicalKey = MediaIds.canonicalTitleKey(mediaId, tmdbId)
        return ResolvedTarget(kind, tmdbId, aliases, titleTag, canonicalKey, workIdOf(mediaId, existing))
    }

    // Saved can follow a verified work across native and legacy cards. History also needs
    // matching episode coordinates and can only use aliases within one numbering scheme.
    internal fun matchesSavedItem(key: String?, item: JSONObject, target: ResolvedTarget): Boolean =
        matchesItem(key, item, target) ||
            (target.workId != null && target.workId == workIdOf(item.str("id") ?: key, item))

    private fun matchesItem(
        key: String?,
        item: JSONObject,
        target: ResolvedTarget,
    ): Boolean {
        if (key != null && key in target.aliases) return true
        val id = item.str("id")
        if (id != null && (id in target.aliases || MediaIds.normalize(id) in target.aliases)) return true
        val mediaId = id ?: key
        if (mediaId != null && MediaIds.isNativeWork(mediaId)) {
            return MediaIds.isNativeWork(target.canonicalKey) && target.workId != null &&
                target.workId == workIdOf(mediaId, item)
        }
        val targetTmdb = target.tmdbId ?: return false
        val itemRef = id?.let { MediaRef.parse(it) }
        val itemKind = item.str("kind") ?: itemRef?.kind ?: return false
        val sameCategory = (target.kind == "movie") == (itemKind == "movie")
        if (!sameCategory) return false
        val itemTmdb = item.optJSONObject("ids")?.longOrNull("tmdb") ?: itemRef?.tmdbId
        return itemTmdb == targetTmdb
    }

    fun clearLocalProgress(
        mediaId: String,
        mediaIndex: MutableMap<String, JSONObject>,
        browsedItems: MutableMap<String, JSONObject>,
        searchResults: JSONArray?,
        episodeProgress: EpisodeProgress,
        responses: ResponseCache,
    ): ResolvedTarget {
        val searchItems = searchResults?.objects().orEmpty()
        val target = resolveTarget(mediaId, mediaIndex, browsedItems, searchItems)
        for ((key, item) in mediaIndex) {
            if (matchesItem(key, item, target)) {
                item.remove("progress")
                item.remove("up_next")
                item.put("watched", false)
            }
        }
        for ((key, item) in browsedItems) {
            if (matchesItem(key, item, target)) {
                item.remove("progress")
                item.remove("up_next")
                item.put("watched", false)
            }
        }
        for (item in searchItems) {
            if (matchesItem(null, item, target)) {
                item.remove("progress")
                item.remove("up_next")
                item.put("watched", false)
            }
        }
        if (MediaIds.isNativeWork(mediaId)) {
            episodeProgress.forgetWork(mediaId, target.workId)
        } else if (target.kind != "movie") {
            episodeProgress.forget(target.tmdbId, mediaId)
        }
        responses.invalidate(target.titleTag)
        if (target.tmdbId == null && target.kind != "movie") {
            for (alias in target.aliases) {
                if (alias != target.titleTag) responses.invalidate(alias)
            }
        }
        return target
    }

    fun restoreLocalProgress(
        mediaId: String,
        latestProgress: JSONObject?,
        mediaIndex: MutableMap<String, JSONObject>,
        browsedItems: MutableMap<String, JSONObject>,
        searchResults: JSONArray?,
        episodeProgress: EpisodeProgress,
        responses: ResponseCache,
    ): ResolvedTarget {
        val searchItems = searchResults?.objects().orEmpty()
        val target = resolveTarget(mediaId, mediaIndex, browsedItems, searchItems)
        if (latestProgress != null) {
            val movieWatched = if (target.kind == "movie") latestProgress.optBoolean("watched", false) else null
            for ((key, item) in mediaIndex) {
                if (matchesItem(key, item, target)) {
                    item.put("progress", latestProgress)
                    if (movieWatched != null) item.put("watched", movieWatched)
                }
            }
            for ((key, item) in browsedItems) {
                if (matchesItem(key, item, target)) {
                    item.put("progress", latestProgress)
                    if (movieWatched != null) item.put("watched", movieWatched)
                }
            }
            for (item in searchItems) {
                if (matchesItem(null, item, target)) {
                    item.put("progress", latestProgress)
                    if (movieWatched != null) item.put("watched", movieWatched)
                }
            }
            if (target.kind != "movie") {
                episodeProgress.restore(mediaId, target.workId, target.tmdbId, latestProgress)
            }
        }
        responses.invalidate(target.titleTag)
        if (target.tmdbId == null && target.kind != "movie") {
            for (alias in target.aliases) {
                if (alias != target.titleTag) responses.invalidate(alias)
            }
        }
        return target
    }
}

/**
 * Serializes history removal behind any in-flight `postProgress` for the same canonical title key
 * (`movie:<raw>` or `show:<raw>`), so a late progress post can never race and resurrect a removal.
 * Main thread only.
 */
class ProgressRemovalGate {
    private val inFlightCounts = HashMap<String, Int>()
    // The same report object is echoed into EpisodeProgress before it is posted. A write to
    // one episode must not hide a fresh clear for a different episode of the same show.
    private val pendingReports = Collections.newSetFromMap(IdentityHashMap<JSONObject, Boolean>())
    private val pendingRemovals = HashMap<String, ArrayDeque<() -> Unit>>()
    private val pendingAllWaiters = ArrayDeque<() -> Unit>()

    fun isPending(report: JSONObject): Boolean = report in pendingReports

    fun onProgressStarted(canonicalKey: String, report: JSONObject? = null) {
        if (report != null) pendingReports.add(report)
        inFlightCounts[canonicalKey] = (inFlightCounts[canonicalKey] ?: 0) + 1
    }

    fun onProgressFinished(canonicalKey: String, report: JSONObject? = null) {
        if (report != null) pendingReports.remove(report)
        val current = inFlightCounts[canonicalKey] ?: return
        if (current <= 1) {
            inFlightCounts.remove(canonicalKey)
            val waiters = pendingRemovals.remove(canonicalKey)
            if (waiters != null) {
                while (waiters.isNotEmpty()) {
                    waiters.removeFirst().invoke()
                }
            }
        } else {
            inFlightCounts[canonicalKey] = current - 1
        }
        if (inFlightCounts.isEmpty() && pendingAllWaiters.isNotEmpty()) {
            val allWaiters = ArrayList(pendingAllWaiters)
            pendingAllWaiters.clear()
            for (action in allWaiters) action()
        }
    }

    fun runAfterProgress(canonicalKey: String, action: () -> Unit) {
        if ((inFlightCounts[canonicalKey] ?: 0) > 0) {
            pendingRemovals.getOrPut(canonicalKey) { ArrayDeque() }.addLast(action)
        } else {
            action()
        }
    }

    /**
     * Runs [action] immediately if no progress write is in flight, or once all currently in-flight
     * progress writes finish (used to prevent `history_*` feed reloads from racing `POST /progress`).
     */
    fun runAfterAllProgress(action: () -> Unit) {
        if (inFlightCounts.isEmpty()) {
            action()
        } else {
            pendingAllWaiters.addLast(action)
        }
    }

    fun hasInFlight(canonicalKey: String): Boolean = (inFlightCounts[canonicalKey] ?: 0) > 0

    fun hasAnyInFlight(): Boolean = inFlightCounts.isNotEmpty()

    fun hasPendingRemoval(canonicalKey: String): Boolean =
        pendingRemovals[canonicalKey]?.isNotEmpty() == true

    fun clear() {
        inFlightCounts.clear()
        pendingReports.clear()
        pendingRemovals.clear()
        pendingAllWaiters.clear()
    }
}

object ProgressReports {
    private const val WATCHED_PERCENT_TV = 90.0
    private const val WATCHED_PERCENT_ANIME = 88.0

    /** The Brain marks an episode watched by percent alone, so an earlier part stays below that. */
    private const val EARLIER_PART_MAX_PERCENT = 85.0

    /** An earlier part's bookmark never sits on its very end, where nothing is left to play. */
    private const val EARLIER_PART_TAIL_SECS = 5.0

    /** Monotonic within a process and above any earlier process's values (wall-clock seeded). */
    private val eventSeq = java.util.concurrent.atomic.AtomicLong(System.currentTimeMillis())

    fun nextEventSeq(): Long = eventSeq.incrementAndGet()

    /** Resolve, play and progress use the same work-local coordinates, even for inline specials. */
    fun wireUnit(context: PlayContext): Pair<Int?, Int?> {
        if (!context.isNativeWork) return context.season to context.episode
        if (context.effectiveWireKind == "movie") return null to null
        return (if (context.season == 0) 0 else 1) to context.episode
    }

    /**
     * Fences a report under the brain's playhead lease (`docs/HANDOFF.md`): a superseded
     * writer is answered `applied: false` and changes nothing. Without a `playback_id`
     * (a direct stream that never went through `/streams/play`) it stays a legacy report.
     */
    fun fence(report: JSONObject, playbackId: String?, eventSeq: Long, deviceId: String?): JSONObject {
        val out = JSONObject(report.toString())
        if (!playbackId.isNullOrBlank()) {
            out.put("playback_id", playbackId)
            out.put("event_seq", eventSeq)
        }
        if (!deviceId.isNullOrBlank()) out.put("device_id", deviceId)
        return out
    }

    /** `velvet_proto::WatchProgress`, or null when there is nothing worth saving. */
    fun build(
        context: PlayContext,
        positionSecs: Double,
        durationSecs: Double,
        ended: Boolean = false,
        now: Instant = Instant.now(),
        forceWatched: Boolean = false,
        guest: Boolean = false,
        morePartsFollow: Boolean = false,
    ): JSONObject? {
        val duration = durationSecs.takeIf { it.isFinite() && it > 0.0 } ?: 0.0
        if (!guest && (duration == 0.0 || (!ended && !forceWatched && positionSecs < 5))) return null
        val earlierPart = morePartsFollow && !forceWatched
        val position = when {
            guest -> positionSecs.takeIf { it.isFinite() && it >= 0.0 } ?: 0.0
            earlierPart -> positionSecs.coerceIn(0.0, (duration - EARLIER_PART_TAIL_SECS).coerceAtLeast(0.0))
            ended -> duration
            else -> positionSecs.coerceIn(0.0, duration)
        }
        val percent = if (guest) 0.0 else (position / duration * 100)
            .coerceIn(0.0, if (earlierPart) EARLIER_PART_MAX_PERCENT else 100.0)
        val wireMediaId = context.effectiveWireMediaId
        val wireKind = context.effectiveWireKind
        val wireTitle = context.effectiveWireTitle
        val (unitSeason, unitEpisode) = wireUnit(context)
        val wireSeason: Any = unitSeason ?: JSONObject.NULL
        val wireEpisode: Any = unitEpisode ?: JSONObject.NULL
        val threshold = if (wireKind == "anime" || context.isNativeWork) WATCHED_PERCENT_ANIME else WATCHED_PERCENT_TV
        return JSONObject()
            .put("media_id", wireMediaId)
            .put("kind", wireKind)
            .put("title", wireTitle)
            .put("season", wireSeason)
            .put("episode", wireEpisode)
            .put("position_secs", position)
            .put("duration_secs", duration)
            .put("percent", percent)
            .put("watched", !guest && (forceWatched || percent >= threshold))
            .put("last_played", now.truncatedTo(ChronoUnit.MILLIS).toString())
    }
}

/** The episode position and the seek within its file can differ at a part boundary. */
class PartBookmark(val bookmarkSecs: Double, val candidateId: String, val startSecs: Double) {
    fun report() = JSONObject().put("candidate_id", candidateId).put("start_secs", startSecs)

    companion object {
        fun from(response: JSONObject?): PartBookmark? {
            val part = response?.optJSONObject("resume_part") ?: return null
            val id = (part.opt("candidate_id") as? String)?.takeIf { it.isNotBlank() } ?: return null
            val at = part.doubleOrNull("bookmark_secs")?.takeIf { it >= 0 } ?: return null
            val start = part.doubleOrNull("start_secs")?.takeIf { it >= 0 } ?: return null
            return PartBookmark(at, id, start)
        }
    }
}

/**
 * One household copy of an episode stored as several files
 * (`StreamResolveResponse.episode_parts`), at the file that plays.
 */
class EpisodeParts private constructor(
    private val total: Int,
    private val files: List<Pair<Int, JSONObject>>,
    private val index: Int,
) {
    /** The number in the file name, from 1. */
    val number: Int get() = files[index].first
    val candidate: JSONObject get() = files[index].second
    val candidateId: String get() = candidate.getString("id")
    val label: String get() = "Part $number of $total"

    /** The same copy at its next file, or null when this is the last one. */
    val next: EpisodeParts? get() = if (index < files.lastIndex) EpisodeParts(total, files, index + 1) else null

    fun at(candidateId: String?): EpisodeParts? =
        files.indexOfFirst { it.second.str("id") == candidateId }.takeIf { it >= 0 }?.let { EpisodeParts(total, files, it) }

    companion object {
        /** Every split copy in [response], each at its first file. */
        fun all(response: JSONObject?): List<EpisodeParts> =
            response?.optJSONArray("episode_parts")?.objects().orEmpty().mapNotNull { copy ->
                val files = copy.optJSONArray("parts")?.objects().orEmpty().mapNotNull { part ->
                    val number = part.intOrNull("part")?.takeIf { it > 0 } ?: return@mapNotNull null
                    val id = part.str("candidate_id") ?: return@mapNotNull null
                    StreamPayloads.findCandidate(response, null, id)?.let { number to it }
                }
                if (files.size < 2) return@mapNotNull null
                EpisodeParts(maxOf(copy.optInt("total"), files.last().first), files, 0)
            }

        /** The copy [candidate] belongs to, at that file. Null for an ordinary source. */
        fun of(response: JSONObject?, candidate: JSONObject?): EpisodeParts? =
            candidate?.str("id")?.let { id -> all(response).firstNotNullOfOrNull { it.at(id) } }
    }
}

/**
 * One query's paint order on the TV: local recall, then the brain's full search. A recall
 * with no works and no Entity Hops paints nothing (no flash of an empty rail before the
 * provider answers), and a failed provider search still speaks up unless recall actually
 * put something on screen for this query.
 */
class SearchPaint {
    var recallShown = false
        private set
    var remoteShown = false
        private set

    /** The rail to publish for a recall answer, or null when it has nothing to show. */
    fun onRecall(shown: JSONArray?, works: JSONArray, entities: JSONArray): JSONArray? {
        if (works.length() == 0 && entities.length() == 0) return null
        recallShown = true
        return if (remoteShown && shown != null) SearchRail.merge(shown, works) else works
    }

    /** The rail after the brain's full search: titles already shown keep their place. */
    fun onRemote(shown: JSONArray?, results: JSONArray): JSONArray {
        remoteShown = true
        return SearchRail.merge(shown, results)
    }

    /** True when a failed provider search should say so: nothing is on screen for the query. */
    fun shouldNoticeFailure(): Boolean = !recallShown && !remoteShown
}

/**
 * Search results reach the engine as an extra rail. The engine jumps to search whenever that
 * rail is first, so it only leads when the results are new; later refreshes put it last.
 */
object SearchRail {
    const val ID = "search"

    /**
     * Local recall first, then the brain's full search: remote titles already shown keep their
     * place and only new ones are appended, so the focused poster never moves.
     */
    fun merge(local: JSONArray?, remote: JSONArray): JSONArray {
        if (local == null || local.length() == 0) return remote
        val out = JSONArray()
        val seen = HashSet<String>()
        for (item in local.objects() + remote.objects()) {
            val keys = identityKeys(item)
            if (keys.any { it in seen }) continue
            seen.addAll(keys)
            out.put(item)
        }
        return out
    }

    /** A catalog id, plus `kind:tmdb` so `movie:1` and a work-backed copy of it collapse. */
    private fun identityKeys(item: JSONObject): List<String> = buildList {
        item.str("id")?.let { add(it) }
        val tmdb = item.optJSONObject("ids")?.longOrNull("tmdb")
        val kind = item.str("kind")
        if (tmdb != null && kind != null) add("$kind:tmdb:$tmdb")
    }

    fun compose(
        homeJson: String?,
        query: String,
        results: JSONArray,
        lead: Boolean,
        now: Instant = Instant.now(),
        entities: JSONArray? = null,
    ): String {
        val home = homeJson?.let { parseObject(it) }
            ?: JSONObject()
                .put("generated_at", now.truncatedTo(ChronoUnit.MILLIS).toString())
                .put("brain_name", "Velvet Brain")
        val search = JSONObject()
            .put("id", ID)
            .put("section", ID)
            .put("title", "Search: $query")
            .put("card_style", "poster")
            .put("items", results)
        // Entity Hops ride the search rail so the engine shows them beside these results.
        if (entities != null && entities.length() > 0) search.put("entities", entities)
        val others = home.optJSONArray("rails")?.objects().orEmpty().filter { it.str("id") != ID }
        val ordered = if (lead) listOf(search) + others else others + search
        return home.put("rails", JSONArray(ordered)).toString()
    }
}

/**
 * `velvet_proto::DeviceTelemetry`: what the player is really decoding, carried in
 * `device_state` so the brain, and any agent asking it, can see codecs, size and failures
 * without ADB. Built by [PlaybackTelemetryTracker]; a new instance only when something changed.
 */
data class PlaybackTelemetry(
    /** The video sample MIME type, e.g. `video/hevc` or `video/dolby-vision`. */
    val videoCodec: String? = null,
    /** The audio sample MIME type, e.g. `audio/ac3` or `audio/eac3-joc`. */
    val audioCodec: String? = null,
    /** [AudioOutput.wire]. */
    val audioOutput: String? = null,
    val width: Int? = null,
    val height: Int? = null,
    val droppedFrames: Long = 0,
    /** `ERROR_CODE_...: detail` from the last failed feature, with URLs and secrets removed. */
    val lastError: String? = null,
    /** Wall-clock millis of the last change; 0 for never. */
    val updatedAtMs: Long = 0,
) {
    /**
     * What `device_state` change detection compares: everything but the timestamp, with the
     * dropped-frame count bucketed so a slowly rising counter cannot force a send per tick.
     */
    val changeKey: String =
        "$videoCodec|$audioCodec|$audioOutput|${width}x$height|${droppedFrameBucket(droppedFrames)}|$lastError"

    /** Nulls are written out, as in the canonical example; `dropped_frames` never is. */
    fun toJson(buffer: PlaybackBuffer? = null): JSONObject = JSONObject()
        .put("video_codec", videoCodec ?: JSONObject.NULL)
        .put("audio_codec", audioCodec ?: JSONObject.NULL)
        .put("audio_output", audioOutput ?: JSONObject.NULL)
        .put("width", width ?: JSONObject.NULL)
        .put("height", height ?: JSONObject.NULL)
        .put("dropped_frames", droppedFrames.coerceAtLeast(0))
        .put("last_error", lastError ?: JSONObject.NULL)
        .put("updated_at", if (updatedAtMs > 0) isoInstant(updatedAtMs) else JSONObject.NULL)
        .apply { if (buffer != null) put("buffer", buffer.toJson()) }

    companion object {
        /** 0 for none, then one bucket per order of magnitude: 1-9, 10-99, 100-999... */
        fun droppedFrameBucket(dropped: Long): Int {
            if (dropped <= 0) return 0
            var bucket = 1
            var rest = dropped
            while (rest >= 10) {
                rest /= 10
                bucket++
            }
            return bucket
        }

        /** The proto's `Option<u16>`: anything outside 1..65535 is unknown, not an error. */
        fun dimension(pixels: Int): Int? = pixels.takeIf { it in 1..65_535 }

        /** RFC 3339 UTC, which chrono's `DateTime<Utc>` parses: `2026-11-28T18:00:00Z`. */
        fun isoInstant(epochMs: Long): String = Instant.ofEpochMilli(epochMs).toString()
    }
}

/**
 * What a failed `/api/v1/streams/play` does to the rest of an automatic play's fallback queue
 * (docs/AIOSTREAMS.md, section 2). Queued candidates are grouped by their `provider` (the addon
 * or scraper id). Codes outside the table, and failures with no code, leave the queue as it was.
 */
object AutoFallbackPolicy {
    enum class Effect {
        /** Drop every queued candidate from the failed provider; other providers continue. */
        SKIP_PROVIDER,

        /** Keep at most one more candidate from the failed provider; other providers continue. */
        ONE_MORE_FROM_PROVIDER,

        /** Drop online candidates; keep only local library / LAN adapter backups. */
        LOCAL_ONLY,

        /** Drop the whole queue. */
        STOP,

        /** Today's behaviour: try the next candidate in order. */
        UNCHANGED,
    }

    fun effectOf(code: String?): Effect = when (code) {
        // An expired link costs nothing to skip, and sources from other providers may still be good.
        "ADDON_RATE_LIMITED", "ADDON_RETRY_PAUSED", "ADDON_ACCOUNT", "ADDON_BASE_URL_MISMATCH",
        "PLAYBACK_EXPIRED",
        -> Effect.SKIP_PROVIDER
        "ADDON_NOT_READY", "ADDON_SOURCE_GONE", "ADDON_STREAM_UNSUPPORTED", "ADDON_P2P_REFUSED",
        "ADDON_PLAYBACK_FAILED",
        -> Effect.ONE_MORE_FROM_PROVIDER
        "BRAIN_NO_INTERNET" -> Effect.LOCAL_ONLY
        "ADDON_PLAYBACK_BUSY", "PIN_CONFLICT", "CONTENT_BLOCKED", "SUPERSEDED" -> Effect.STOP
        else -> Effect.UNCHANGED
    }

    /**
     * The queue to keep after a candidate from [failedProvider] failed with [code].
     * [retriedProviders] remembers which providers already spent their one extra try in this
     * automatic play; it is updated in place and must be cleared when the play is.
     */
    fun <T> prune(
        code: String?,
        failedProvider: String?,
        queue: List<T>,
        retriedProviders: MutableSet<String>,
        isLocal: (T) -> Boolean = { false },
        providerOf: (T) -> String?,
    ): List<T> {
        val provider = failedProvider?.trim()?.takeIf { it.isNotEmpty() }
        fun sameProvider(item: T) = provider != null && providerOf(item)?.trim() == provider
        return when (effectOf(code)) {
            Effect.UNCHANGED -> queue
            Effect.LOCAL_ONLY -> queue.filter(isLocal)
            Effect.STOP -> emptyList()
            Effect.SKIP_PROVIDER -> queue.filterNot(::sameProvider)
            Effect.ONE_MORE_FROM_PROVIDER -> {
                if (provider == null) return queue
                if (!retriedProviders.add(provider)) return queue.filterNot(::sameProvider)
                var kept = false
                queue.filter { item ->
                    if (!sameProvider(item)) {
                        true
                    } else if (!kept) {
                        kept = true
                        true
                    } else {
                        false
                    }
                }
            }
        }
    }

    fun prune(
        code: String?,
        failed: JSONObject,
        queue: List<JSONObject>,
        retriedProviders: MutableSet<String>,
        skipDebrid: Boolean = false,
        debrid: String? = null,
    ): List<JSONObject> {
        if (skipDebrid && ServiceNotices.providerFailure(code)) {
            val id = debrid ?: failed.str("debrid_provider") ?: return queue
            return queue.filterNot { it.str("debrid_provider") == id }
        }
        return prune(
        code = code,
        failedProvider = failed.str("provider"),
        queue = queue,
        retriedProviders = retriedProviders,
        isLocal = StreamPayloads::isLocalOrAdapterCandidate,
    ) { it.str("provider") }
    }

    /** The notice shown when a play fails and nothing is left to try. */
    fun failureNotice(code: String?, serverMessage: String?, hint: String?, fallbackMessage: String?): String = when {
        code == "BRAIN_NO_INTERNET" -> "Velvet Brain has no internet. Check your router."
        code == "SUPERSEDED" -> serverMessage ?: "Playback moved to another device."
        code == "CONTENT_BLOCKED" -> serverMessage ?: "Not available on this profile."
        code == "TORBOX_MONTHLY_LIMIT" && serverMessage != null -> listOfNotNull(serverMessage, hint).joinToString(" ")
        serverMessage != null -> listOfNotNull("Could not open that source: $serverMessage", hint).joinToString(" ")
        else -> "Could not open that source: ${fallbackMessage ?: "no playable URL"}"
    }
}

/** Short, log-safe descriptions of playback failures. */
object PlaybackErrors {
    private const val MAX_CHARS = 200
    private val URL = Regex("""(?i)\b(?:https?|wss?|rtmp|ftp)://\S+""")

    // `t`, `c` and `sync` carry brain media capabilities on relative URIs that escape [URL].
    private val SECRET = Regex(
        """(?i)\b(token|access_token|apikey|api_key|key|auth|password|secret|sig|signature|t|c|sync)=[^\s&;,]+""",
    )
    private val WHITESPACE = Regex("""\s+""")

    /**
     * `ERROR_CODE_IO_BAD_HTTP_STATUS: Response code: 403`. Stream URLs carry debrid tokens,
     * so URLs and `key=value` secrets are removed before anything is kept or logged.
     */
    fun describe(codeName: String, vararg details: String?): String {
        val detail = details.asSequence()
            .filterNotNull()
            .map { sanitize(it) }
            .filter { it.isNotEmpty() && it != codeName }
            .distinct()
            .joinToString(" · ")
        val text = if (detail.isEmpty()) codeName else "$codeName: $detail"
        return if (text.length <= MAX_CHARS) text else text.take(MAX_CHARS - 1).trimEnd() + "…"
    }

    /**
     * The one log line for a player error: the code name and the sanitized description. The raw
     * exception is never logged, since its cause chain carries the stream URL.
     */
    fun logLine(codeName: String, vararg details: String?): String = "Playback error ${describe(codeName, *details)}"

    fun sanitize(text: String): String =
        SECRET.replace(URL.replace(text, "<url>")) { "${it.groupValues[1]}=<redacted>" }
            .replace(WHITESPACE, " ")
            .trim()
}

/**
 * `velvet_proto::SkipOffer`: what the phone remote may accept with a `skip_segment` event.
 * [offerId] pins the exact segment (or undo) so a stale tap never skips the wrong thing.
 */
data class SkipOffer(
    val playbackId: String,
    val offerId: String,
    val kind: String,
    val label: String,
    val isUndo: Boolean = false,
) {
    fun toJson(): JSONObject = JSONObject()
        .put("playback_id", playbackId)
        .put("offer_id", offerId)
        .put("kind", kind)
        .put("label", label)
        .apply { if (isUndo) put("is_undo", true) }
}

/** `velvet_proto::RemoteEvent::DeviceState` and the key that decides when it is resent. */
object DeviceStates {
    fun build(
        deviceId: String,
        deviceName: String,
        screen: String,
        nowPlaying: JSONObject?,
        telemetry: PlaybackTelemetry?,
        buffer: PlaybackBuffer? = null,
    ): JSONObject = JSONObject()
        .put("type", "device_state")
        .put("device_id", deviceId)
        .put("device_name", deviceName)
        .put("screen", screen)
        .put("now_playing", nowPlaying ?: JSONObject.NULL)
        // `#[serde(default, skip_serializing_if = "Option::is_none")]` on the brain: omitted, not null.
        .apply { if (telemetry != null) put("telemetry", telemetry.toJson(buffer.takeIf { nowPlaying != null })) }

    /** `velvet_proto::NowPlayingState`. */
    /**
     * The id `now_playing` names: the wire id the brain leased the play under (an anime part's
     * own `al:` id rather than its franchise), so a catch finds that lease.
     */
    fun nowPlayingMediaId(context: PlayContext?): String = context?.effectiveWireMediaId.orEmpty()

    fun nowPlaying(
        mediaId: String,
        title: String,
        subtitle: String?,
        positionSecs: Double,
        durationSecs: Double,
        paused: Boolean,
        badge: String,
        nextEpisode: String? = null,
        audioTrack: String? = null,
        subtitleTrack: String? = null,
        skipOffer: SkipOffer? = null,
        playbackId: String? = null,
        season: Int? = null,
        episode: Int? = null,
        displaySeason: Int? = null,
    ): JSONObject = JSONObject()
        .put("media_id", mediaId)
        .put("title", title)
        .put("subtitle", subtitle ?: JSONObject.NULL)
        .put("position_secs", positionSecs)
        .put("duration_secs", durationSecs)
        .put("paused", paused)
        .put("stream_badge", badge)
        .apply {
            if (!playbackId.isNullOrBlank()) put("playback_id", playbackId)
            if (season != null) put("season", season)
            if (episode != null) put("episode", episode)
            if (season == 0 && displaySeason != null && displaySeason >= 0) put("display_season", displaySeason)
            if (!nextEpisode.isNullOrBlank()) put("next_episode", nextEpisode)
            if (!audioTrack.isNullOrBlank()) put("audio_track", audioTrack)
            if (!subtitleTrack.isNullOrBlank()) put("subtitle_track", subtitleTrack)
            if (skipOffer != null) put("skip_offer", skipOffer.toJson())
        }

    /** A change in any of these goes out at once; otherwise the periodic tick carries it. */
    fun changeKey(
        screen: String,
        paused: Boolean,
        title: String,
        badge: String,
        durationSecs: Double,
        telemetry: PlaybackTelemetry?,
        nextEpisode: String? = null,
        audioTrack: String? = null,
        subtitleTrack: String? = null,
        skipOffer: SkipOffer? = null,
        playbackId: String? = null,
    ): String = "$screen|$paused|$title|$badge|${durationSecs.toInt()}|${telemetry?.changeKey}|${playbackId.orEmpty()}|${nextEpisode.orEmpty()}|$audioTrack|$subtitleTrack" +
        (if (skipOffer != null) "|${skipOffer.playbackId}|${skipOffer.offerId}" else "")
}

/**
 * One-line JSON for the `VelvetState` logcat tag, so an agent on ADB can follow the TV with
 * `adb logcat -s VelvetState:I` and parse each line instead of grepping prose.
 */
object VelvetStateLines {
    fun line(event: String, fields: Map<String, Any?>, nowMs: Long = System.currentTimeMillis()): String {
        val o = JSONObject().put("event", event).put("at", PlaybackTelemetry.isoInstant(nowMs))
        for ((key, value) in fields) o.put(key, value ?: JSONObject.NULL)
        return o.toString()
    }
}

/** A healthy answer to `GET /health`. [brainId] is the brain's persistent `brain_id`, if it sent one. */
data class HealthReply(val brainId: String? = null, val wan: String? = null)

/**
 * What counts as a brain answering `GET /health`: a 2xx JSON object that says exactly
 * `"status": "ok"`. A missing status (`{}`), any other status, or a `brain_id` that isn't a
 * usable string means it isn't a brain the TV may adopt.
 */
object HealthReplies {
    fun parse(success: Boolean, body: String?): HealthReply? {
        if (!success || body == null) return null
        val o = parseObject(body) ?: return null
        if (o.opt("status") != "ok") return null
        val brainId = when (val raw = o.opt("brain_id")) {
            null, JSONObject.NULL -> null
            is String -> DiscoveredBrains.cleanId(raw) ?: return null
            else -> return null
        }
        val wan = when (val raw = o.opt("wan")) {
            "online", "offline", "unknown" -> raw as String
            else -> null
        }
        return HealthReply(brainId, wan)
    }

    fun isHealthy(success: Boolean, body: String?): Boolean = parse(success, body) != null

    /**
     * [found] once [reply] has vouched for it, or null when the reply came from a different
     * brain. If the mDNS record and `/health` both name a brain ID, they have to match. An ID
     * only `/health` reports gets adopted, so the saved brain stays pinned to it.
     */
    fun verify(found: DiscoveredBrain, reply: HealthReply): DiscoveredBrain? = when {
        reply.brainId == null -> found
        found.id == null -> found.copy(id = reply.brainId)
        found.id == reply.brainId -> found
        else -> null
    }
}

/**
 * Adapts a work-native `WorkDetailResponse` (`/api/v1/works/{id}` or `/api/v1/works/by-media/{id}`)
 * into the `SeriesDetailResponse` / `SeasonEpisodesResponse` shapes consumed by the Zig TV engine,
 * `ArtworkPlan`, and `PlaybackSeriesQueue`.
 *
 * Each franchise spine entry becomes a 1-based season carrying its own `work_id` and `media_id`
 * so multi-cour Franchise Spine playback, Episode Tray, and Up Next auto-advance resolve against
 * the exact cour without requiring TMDb IDs.
 */
object WorkDetailAdapter {
    private const val UNAIRED_SENTINEL_DATE = "2999-12-31"

    fun toSeriesDetailJson(
        workDetail: JSONObject,
        fallbackMediaId: String? = null,
        allUnitsOverride: JSONArray? = null,
    ): JSONObject {
        val workId = workDetail.longOrNull("work_id") ?: 0L
        val activeWorkId = workDetail.longOrNull("active_work_id") ?: workId
        val rawItem = workDetail.optJSONObject("item")
        val item = if (rawItem != null) JSONObject(rawItem.toString()) else JSONObject()
        val preserveFallback = fallbackMediaId != null &&
            (fallbackMediaId.startsWith("al:") || fallbackMediaId.startsWith("work:"))
        val mediaId = if (preserveFallback) {
            fallbackMediaId
        } else {
            item.str("id")
                ?: fallbackMediaId
                ?: workDetail.longOrNull("anilist_id")?.let { "al:$it" }
                ?: "work:$workId"
        }
        item.put("id", mediaId)
        if (workId > 0L) item.put("work_id", workId)
        if (item.str("kind") == null) item.put("kind", "anime")

        val spine = workDetail.optJSONArray("spine")?.objects().orEmpty()
        val seasonsArr = JSONArray()
        val seasonIndexByWorkId = HashMap<Long, Int>()
        var activeSeason = 1

        if (spine.isNotEmpty()) {
            spine.forEachIndexed { idx, entry ->
                val seasonNum = idx + 1
                val entryWorkId = entry.longOrNull("work_id") ?: workId
                seasonIndexByWorkId[entryWorkId] = seasonNum
                if (entryWorkId == activeWorkId) activeSeason = seasonNum
                val entryMediaId = entry.str("media_id")
                    ?: entry.longOrNull("anilist_id")?.let { "al:$it" }
                    ?: "work:$entryWorkId"
                val epCount = entry.intOrNull("episode_count")
                    ?: if (entryWorkId == activeWorkId) workDetail.intOrNull("total_units") ?: 0 else 0
                val seasonObj = JSONObject()
                    .put("season_number", seasonNum)
                    .put("work_id", entryWorkId)
                    .put("media_id", entryMediaId)
                    .put("entity_kind", entry.str("entity_kind") ?: "cour")
                    // Rail label (shared franchise prefix stripped, e.g. "Season 2"); the full
                    // work title rides along for playback and stream resolve.
                    .put("name", entry.str("label") ?: entry.str("title") ?: "Part $seasonNum")
                    .put("work_title", entry.str("title") ?: JSONObject.NULL)
                    .put("overview", "")
                    .put("episode_count", epCount)
                    .putOpt("rating", entry.doubleOrNull("rating"))
                    .put("poster_path", entry.str("poster_path") ?: JSONObject.NULL)
                    .put("watched_count", entry.optInt("watched_count", 0))
                    .put("in_progress_episode", entry.intOrNull("in_progress_unit") ?: JSONObject.NULL)
                    .put("is_optional", entry.optBoolean("is_optional", false))
                seasonsArr.put(seasonObj)
            }
        } else if (!onlySpecials(workDetail)) {
            seasonIndexByWorkId[activeWorkId] = 1
            val epCount = workDetail.intOrNull("total_units")
                ?: workDetail.optJSONArray("units")?.length()
                ?: 0
            seasonsArr.put(
                JSONObject()
                    .put("season_number", 1)
                    .put("work_id", activeWorkId)
                    .put("media_id", mediaId)
                    .put("entity_kind", workDetail.str("entity_kind") ?: if (item.str("kind") == "movie") "movie" else "cour")
                    .put("name", item.str("title") ?: "Season 1")
                    .put("overview", "")
                    .put("episode_count", epCount)
                    .put("poster_path", item.str("poster_path") ?: JSONObject.NULL)
                    .put("watched_count", 0)
                    .put("in_progress_episode", JSONObject.NULL),
            )
        }
        // Older Brains send no count, and keep every special between the episodes. The tab is no
        // part of the franchise, so it has no work of its own, only the one to ask for the list.
        val specials = workDetail.optInt("specials_count", 0)
        if (specials > 0) {
            seasonsArr.put(
                JSONObject()
                    .put("season_number", 0)
                    .put("listed_by", activeWorkId)
                    .put("name", "Specials")
                    .put("overview", "")
                    .put("episode_count", specials)
                    .put("watched_count", JSONObject.NULL),
            )
            if (onlySpecials(workDetail)) activeSeason = 0
        }

        fun partKind(number: Int) = seasonsArr.optJSONObject(number - 1)?.str("entity_kind")
        val episodesArr = adaptUnits(allUnitsOverride ?: workDetail.optJSONArray("units"), activeSeason, partKind(activeSeason), activeWorkId)
        val out = JSONObject()
            .put("item", item)
            .put("seasons", seasonsArr)
            .put("active_season", activeSeason)
            .put("episodes", episodesArr)
            // Tells the engine this is the AniList spine (season switches stay work-native) and,
            // for a legacy `anime:<tmdb>` open, which request it answers.
            .put("work_native", true)
        if (fallbackMediaId != null) out.put("request_media_id", fallbackMediaId)
        workDetail.optJSONArray("extras")?.let { out.put("extras", it) }

        workDetail.optJSONObject("next_up")?.let { nu ->
            val nuWorkId = nu.longOrNull("work_id") ?: activeWorkId
            val nuSeason = seasonIndexByWorkId[nuWorkId] ?: activeSeason
            val nuUnit = nu.optInt("unit", 1).coerceAtLeast(1)
            val special = nuSeason == 0 || nu.isAttachedSpecial(partKind(nuSeason))
            out.put(
                "next_up",
                JSONObject()
                    .put("season", if (special) 0 else nuSeason)
                    .putOpt("display_season", nu.intOrNull("display_season") ?: nuSeason.takeIf { special })
                    .putOpt("work_id", nuWorkId.takeIf { special && it > 0L })
                    .put("episode", nuUnit)
                    .put("title", nu.str("title") ?: UnitLabels.fallbackTitle(if (special) 0 else nuSeason, nuUnit))
                    .put("resume_secs", nu.doubleOrNull("resume_secs") ?: 0.0)
                    .put("is_resume", nu.optBoolean("is_resume", false)),
            )
        }
        return out
    }

    /** Nothing but specials to list: the page opens on them. */
    fun onlySpecials(workDetail: JSONObject): Boolean =
        workDetail.optInt("total_units", -1) == 0 && workDetail.optInt("specials_count", 0) > 0

    /** Season zero is the Specials list, whichever works its [units] belong to. */
    fun toSeasonEpisodesJson(
        units: JSONArray?,
        seasonNumber: Int,
        rootMediaId: String,
        name: String? = null,
        overview: String = "",
        entityKind: String? = null,
        workId: Long? = null,
    ): JSONObject {
        val episodesArr = adaptUnits(units, seasonNumber, entityKind, workId)
        return JSONObject()
            .put("media_id", rootMediaId)
            .put("tmdb_id", 0)
            .put("season", seasonNumber)
            .put("season_number", seasonNumber)
            .put("name", name ?: if (seasonNumber == 0) "Specials" else "Part $seasonNumber")
            .put("overview", overview)
            .put("episodes", episodesArr)
    }

    fun toSeasonEpisodesJson(workDetail: JSONObject, seasonNumber: Int, rootMediaId: String): JSONObject {
        val rawItem = workDetail.optJSONObject("item")
        return toSeasonEpisodesJson(
            units = workDetail.optJSONArray("units"),
            seasonNumber = seasonNumber,
            rootMediaId = rootMediaId,
            name = rawItem?.str("title") ?: "Part $seasonNumber",
            overview = rawItem?.str("overview").orEmpty(),
            entityKind = workDetail.optJSONArray("spine")?.optJSONObject(seasonNumber - 1)?.str("entity_kind")
                ?: workDetail.str("entity_kind"),
        )
    }

    /**
     * Binds a UI [PlayContext] (`rootMediaId`, display `season`, `episode` = unit) to the selected
     * spine entry's actual wire identity (`work_id`, `media_id`, `kind`, `title`) so resolve,
     * debrid play, and progress reports always address the real cour/film work.
     *
     * When [seasonIsSpineIndex] is true (Series Detail or `PlaybackSeriesQueue`), `base.season` is
     * treated as a 1-based spine index. When false (Continue Watching / Browse / Home card plays,
     * where native cards carry wire `season = 1`), the spine entry is matched by identity
     * (`media_id` or `work_id`) so resuming a sequel cour never rebinds to cour 1.
     *
     * A special picked in the Specials list belongs to [specialWorkId], which need not even be a
     * part this viewer sees.
     */
    fun bindSpinePart(
        base: PlayContext,
        adaptedDetail: JSONObject?,
        seasonObjOverride: JSONObject? = null,
        seasonIsSpineIndex: Boolean = false,
        specialWorkId: Long? = null,
    ): PlayContext {
        if (!base.isNativeWork) return base
        val seasons = adaptedDetail?.optJSONArray("seasons")?.objects().orEmpty()
        val seasonObj = when {
            base.season == 0 && specialWorkId != null && (base.displaySeason ?: 0) <= 0 ->
                seasons.firstOrNull { it.longOrNull("work_id") == specialWorkId }
                    ?: seasonObjOverride?.takeIf { it.longOrNull("work_id") == specialWorkId }
                    ?: JSONObject().put("work_id", specialWorkId)
            seasonObjOverride != null -> seasonObjOverride
            seasonIsSpineIndex -> {
                val targetSeason = (if (base.season == 0) base.displaySeason else base.season)
                    ?.takeIf { it > 0 } ?: adaptedDetail?.intOrNull("active_season") ?: 1
                seasons.firstOrNull { it.optInt("season_number", -1) == targetSeason }
            }
            else -> {
                val baseWorkId = base.effectiveWireWorkId
                seasons.firstOrNull { s ->
                    s.str("media_id") == base.mediaId ||
                        (baseWorkId != null && s.longOrNull("work_id") == baseWorkId)
                }
            }
        } ?: return base
        val spineSeasonNum = seasonObj.intOrNull("season_number") ?: base.season ?: 1
        val episodeSeason = if (base.season == 0) 0 else spineSeasonNum
        val partWorkId = seasonObj.longOrNull("work_id")?.takeIf { it > 0L }
        val partMediaId = seasonObj.str("media_id")
            ?: partWorkId?.let { "work:$it" }
            ?: base.mediaId
        val partKind = if (seasonObj.str("entity_kind") == "movie") "movie" else "anime"
        val partTitle = seasonObj.str("work_title")?.takeIf { it.isNotEmpty() }
            ?: seasonObj.str("name")?.takeIf { it.isNotEmpty() }
            ?: base.title

        val switchedEntry = partMediaId != base.mediaId ||
            (partWorkId != null && partWorkId != base.item?.longOrNull("work_id"))
        val updatedItem = base.item?.let { JSONObject(it.toString()) } ?: JSONObject()
        if (partWorkId != null) updatedItem.put("work_id", partWorkId)
        // Never inherit the root card's TMDb/IMDb IDs when rebinding to a different spine entry.
        if (switchedEntry) updatedItem.put("ids", JSONObject())
        val otherWork = partMediaId != base.mediaId && (partWorkId == null || partWorkId != base.effectiveWireWorkId)
        if (base.season == 0) {
            // The card's progress can be of another work's special with the same number.
            updatedItem.optJSONObject("progress")?.let { saved ->
                val named = saved.str("media_id")
                val owner = saved.longOrNull("work_id") ?: MediaIds.workIdOf(named)
                    ?: seasons.firstOrNull { named != null && it.str("media_id") == named }?.longOrNull("work_id")
                val ours = when {
                    owner != null && partWorkId != null -> owner == partWorkId
                    // A card can resume another work of its franchise, and names it in `up_next`.
                    otherWork -> named == partMediaId || (named != base.mediaId &&
                        base.item?.optJSONObject("up_next")?.let { it.longOrNull("work_id") == partWorkId && it.isUnit(0, base.episode ?: -1, partWorkId) } == true)
                    else -> saved.isProgressOf(partWorkId, base.mediaId)
                }
                if (!ours) updatedItem.remove("progress")
            }
        } else if (switchedEntry && seasonIsSpineIndex && otherWork) {
            // A sequel card's wire S1E2 is not Part 1's S1E2 on the detail screen.
            updatedItem.remove("progress")
        }
        if (base.episode != null) {
            val epProgress = adaptedDetail?.optJSONArray("episodes")
                ?.objects()
                ?.firstOrNull {
                    it.isUnit(episodeSeason, base.episode, partWorkId) &&
                        (episodeSeason != 0 || it.has("work_id") || adaptedDetail.optInt("active_season") == spineSeasonNum)
                }
                ?.optJSONObject("progress")
            if (epProgress != null) {
                val pCopy = JSONObject(epProgress.toString())
                    .put("season", episodeSeason)
                    .put("episode", base.episode)
                if (episodeSeason == 0) pCopy.putOpt("work_id", partWorkId)
                updatedItem.put("progress", pCopy)
            } else if (episodeSeason != 0 && !seasonIsSpineIndex && partKind != "movie") {
                val existingProgress = updatedItem.optJSONObject("progress")
                val existingSeason = existingProgress?.intOrNull("season")
                if (existingProgress != null &&
                    existingProgress.intOrNull("episode") == base.episode &&
                    (existingSeason == 1 || existingSeason == null) &&
                    existingSeason != spineSeasonNum
                ) {
                    val pCopy = JSONObject(existingProgress.toString())
                        .put("season", spineSeasonNum)
                    updatedItem.put("progress", pCopy)
                }
            }
        }
        return base.copy(
            season = if (partKind == "movie") base.season else episodeSeason,
            displaySeason = if (episodeSeason == 0) base.displaySeason ?: spineSeasonNum else base.displaySeason,
            item = updatedItem,
            wireMediaId = partMediaId,
            wireWorkId = partWorkId,
            wireKind = partKind,
            wireTitle = partTitle,
        )
    }

    // Standalone AniList SPECIAL entries own ordinary season-one units. An attached
    // special shares a cour with regular episodes and uses canonical season zero.
    private fun JSONObject.isAttachedSpecial(entityKind: String?): Boolean =
        intOrNull("season") == 0 || (str("unit_kind") == "special" &&
            (entityKind != "special" || intOrNull("display_season") != null))

    private fun adaptUnits(units: JSONArray?, seasonNumber: Int, entityKind: String?, workId: Long?): JSONArray {
        val out = JSONArray()
        for (u in units?.objects().orEmpty()) {
            val epNum = u.optInt("unit", 1).coerceAtLeast(1)
            val special = seasonNumber == 0 || u.isAttachedSpecial(entityKind)
            val season = if (special) 0 else seasonNumber
            val aired = u.optBoolean("is_aired", true)
            val airDate: Any = if (!aired) {
                UNAIRED_SENTINEL_DATE
            } else {
                u.str("air_date") ?: JSONObject.NULL
            }
            val progressObj: Any = u.optJSONObject("progress")?.let { p ->
                JSONObject(p.toString())
                    .put("season", season)
                    .put("episode", epNum)
            } ?: JSONObject.NULL
            val ep = JSONObject()
                .put("season", season)
                .putOpt("unit_kind", u.str("unit_kind"))
                .putOpt("display_season", u.intOrNull("display_season") ?: seasonNumber.takeIf { special })
                .putOpt("work_id", (u.longOrNull("work_id") ?: workId)?.takeIf { special && it > 0L })
                .put("episode", epNum)
                .put("title", u.str("title") ?: UnitLabels.fallbackTitle(season, epNum))
                .put("overview", u.str("overview").orEmpty())
                .put("air_date", airDate)
                .put("runtime_mins", u.intOrNull("runtime_mins") ?: JSONObject.NULL)
                .put("rating", EpisodeRatings.valid(u) ?: JSONObject.NULL)
                .put("still_path", u.str("still_path") ?: JSONObject.NULL)
                .put("progress", progressObj)
            out.put(ep)
        }
        return out
    }
}

/**
 * Pure JVM-testable serializer for `velvet_proto::timeline::TimelineInput`
 * (`POST /api/v1/works/{id}/units/{u}/timeline?actual_duration_ms=...` and
 * `POST /api/v1/series/{tmdb}/season/{s}/episode/{e}/segments?actual_duration_ms=...`).
 */
object TimelinePayloads {
    private const val MAX_CHAPTERS = 256
    private const val MAX_TITLE_UTF8_BYTES = 256

    private val POST_CREDITS_RE = Regex(
        """\b(post[- ]?credits?|after[- ]?credits?|epilogue|stinger|c[- ]?part|omake)\b""",
        RegexOption.IGNORE_CASE,
    )
    private val PREVIEW_RE = Regex(
        """\b(preview|next\s+episode|next\s+time)\b""",
        RegexOption.IGNORE_CASE,
    )
    private val RECAP_RE = Regex(
        """\b(recap|previously|last\s+time)\b""",
        RegexOption.IGNORE_CASE,
    )
    private val INTRO_RE = Regex(
        """\b(op|op\s*\d|opening|opening\s+theme|intro|title\s+sequence)\b""",
        RegexOption.IGNORE_CASE,
    )
    private val CREDITS_RE = Regex(
        """\b(ed|ed\s*\d|ending|ending\s+theme|credits|end\s+credits|outro|closing|staff\s+roll)\b""",
        RegexOption.IGNORE_CASE,
    )

    fun classifyChapterKind(title: String): String? {
        val cleaned = title.trim()
        if (cleaned.isEmpty()) return null
        return when {
            POST_CREDITS_RE.containsMatchIn(cleaned) -> "post_credits"
            PREVIEW_RE.containsMatchIn(cleaned) -> "preview"
            RECAP_RE.containsMatchIn(cleaned) -> "recap"
            CREDITS_RE.containsMatchIn(cleaned) -> "credits"
            INTRO_RE.containsMatchIn(cleaned) -> "intro"
            else -> null
        }
    }

    /**
     * Emits a valid `velvet_proto::timeline::TimelineInput` JSON body (`chapters` with required
     * `index`, `title`, `start_ms`, `end_ms`, and optional `kind`). Note that `actual_duration_ms`
     * is carried as a URL query parameter on the Brain routes, NOT inside this JSON body.
     */
    fun buildBody(chapters: List<MkvChapterReader.Chapter>, durationSecs: Double): JSONObject {
        val durationMs = (durationSecs * 1000.0).roundToLong().coerceAtLeast(0L)
        val chArr = JSONArray()
        var index = 0
        for (i in chapters.indices) {
            if (index >= MAX_CHAPTERS) break
            val ch = chapters[i]
            val startMs = (ch.startSecs * 1000.0).roundToLong().coerceAtLeast(0L)
            val fallbackEndSecs = chapters.getOrNull(i + 1)?.startSecs ?: durationSecs
            val rawEndSecs = ch.endSecs?.takeIf { it > ch.startSecs } ?: fallbackEndSecs
            var endMs = (rawEndSecs * 1000.0).roundToLong().coerceAtLeast(0L)
            if (durationMs > 0L && endMs > durationMs) endMs = durationMs
            if (endMs <= startMs) continue

            val rawTitle = ch.titles.firstOrNull().orEmpty()
            val sanitizedTitle = truncateSanitizedUtf8(rawTitle, MAX_TITLE_UTF8_BYTES)
            val obj = JSONObject()
                .put("index", index)
                .put("title", sanitizedTitle)
                .put("start_ms", startMs)
                .put("end_ms", endMs)
            classifyChapterKind(sanitizedTitle)?.let { obj.put("kind", it) }
            chArr.put(obj)
            index++
        }
        return JSONObject().put("chapters", chArr)
    }

    /** Strips ASCII control chars and trims to at most [maxBytes] UTF-8 bytes on a clean codepoint boundary. */
    private fun truncateSanitizedUtf8(raw: String, maxBytes: Int): String {
        val sb = StringBuilder(minOf(raw.length, maxBytes))
        var utf8Bytes = 0
        var idx = 0
        val len = raw.length
        while (idx < len) {
            val cp = Character.codePointAt(raw, idx)
            val charCount = Character.charCount(cp)
            idx += charCount
            if (Character.isISOControl(cp)) continue
            val cpBytes = when {
                cp <= 0x7F -> 1
                cp <= 0x7FF -> 2
                cp <= 0xFFFF -> 3
                else -> 4
            }
            if (utf8Bytes + cpBytes > maxBytes) break
            sb.appendCodePoint(cp)
            utf8Bytes += cpBytes
        }
        return sb.toString().trim()
    }
}

/** The fenced playhead lease, TV side (`docs/HANDOFF.md`). */
object Playheads {
    /**
     * True when [moved] hands the unit this TV is playing to some other screen: same title and
     * episode, another `playback_id`, and not this TV. [mediaIds] lists every id the playing
     * title goes by (catalog id and wire id).
     */
    fun shouldYield(
        moved: RemoteCommand.PlayheadMoved,
        deviceId: String,
        mediaIds: Collection<String>,
        season: Int?,
        episode: Int?,
        ourPlaybackId: String?,
    ): Boolean {
        if (moved.ownerDevice != null && moved.ownerDevice == deviceId) return false
        if (!ourPlaybackId.isNullOrBlank() && moved.playbackId == ourPlaybackId) return false
        // When the brain names the lease that was replaced, only the playback under it lost
        // anything. On a Wave 3B brain (`viewerId != null`), `prevPlaybackId == null` means a
        // fresh first acquisition replaced no existing lease (e.g. a separate viewer's play on
        // the same unit), so a TV that already holds its own lease must not yield.
        if (!ourPlaybackId.isNullOrBlank()) {
            if (moved.prevPlaybackId != null) {
                if (moved.prevPlaybackId != ourPlaybackId) return false
            } else if (moved.viewerId != null) {
                return false
            }
        }
        val movedId = MediaIds.normalize(moved.mediaId)
        if (mediaIds.none { MediaIds.normalize(it) == movedId }) return false
        return moved.season == season && moved.episode == episode
    }

    /**
     * True when [moved] hands the unit back to this TV's own playback (an Undo restored its
     * lease): it holds the playhead again under the same id, so it stops being yielded and
     * plays on — no new resolve, no new lease.
     */
    fun returnsHere(moved: RemoteCommand.PlayheadMoved, ourPlaybackId: String?): Boolean =
        !ourPlaybackId.isNullOrBlank() && moved.playbackId == ourPlaybackId
}

/** `POST /api/v1/progress` replies `{ok, applied, reason, owner_name}`. Older brains send only `ok`. */
data class ProgressAck(val applied: Boolean, val reason: String?, val ownerName: String?) {
    /** Another screen holds this title's lease: nothing was written, and this TV should yield. */
    val superseded: Boolean get() = !applied && reason == "superseded"

    /**
     * The lease is still this TV's; only this one report was late, replayed or unsequenced
     * and changed nothing. Never a reason to yield.
     */
    val stale: Boolean get() = !applied && reason == "stale"

    companion object {
        fun parse(body: String?): ProgressAck {
            val o = body?.let { parseObject(it) } ?: return ProgressAck(true, null, null)
            return ProgressAck(o.optBoolean("applied", true), o.str("reason"), o.str("owner_name"))
        }
    }
}

/**
 * The TV after it lost the lease on what it is still showing (`docs/HANDOFF.md`). Its own
 * position is stale from then on. It writes no copy of it on pause, Back or stop, it takes the
 * other screen's newer progress, and a resume starts where that screen got to, not where the
 * TV paused. Main thread only.
 */
class YieldedPlayhead {
    /** The TV playback that yielded: its brain `playback_id`, or its local session id. */
    var playbackId: String? = null
        private set

    /** Who has it now, when the brain said. */
    var ownerName: String? = null
        private set

    private var positionSecs: Double? = null
    private var watched = false
    private var mediaIds: Set<String> = emptySet()
    private var unit: Pair<Int?, Int?> = null to null
    private var lastPlayed: Instant = Instant.EPOCH

    /**
     * [playbackId] yielded its unit to another screen, last seen at [positionSecs] (null when
     * only a `superseded` reply said so). A repeat for the same playback keeps what it knew.
     */
    fun yieldTo(
        playbackId: String,
        mediaIds: Collection<String>,
        season: Int?,
        episode: Int?,
        positionSecs: Double?,
        ownerName: String?,
    ) {
        if (this.playbackId != playbackId) {
            clear()
            this.playbackId = playbackId
            this.mediaIds = mediaIds.map(MediaIds::normalize).toSet()
            unit = season to episode
        }
        if (positionSecs != null && positionSecs.isFinite() && positionSecs >= 0) {
            this.positionSecs = positionSecs
            watched = false
        }
        if (ownerName != null) this.ownerName = ownerName
    }

    fun isYielded(playbackId: String?): Boolean = !playbackId.isNullOrBlank() && playbackId == this.playbackId

    /**
     * Takes a `watch_progress` broadcast when it is the yielded unit's and no older than the
     * last one taken. Returns true when it moved where a resume starts.
     */
    fun accept(progress: JSONObject): Boolean {
        if (playbackId == null) return false
        val id = progress.str("media_id") ?: return false
        if (MediaIds.normalize(id) !in mediaIds) return false
        if (progress.intOrNull("season") != unit.first || progress.intOrNull("episode") != unit.second) return false
        val position = progress.doubleOrNull("position_secs")?.takeIf { it.isFinite() && it >= 0 } ?: return false
        val at = try {
            progress.str("last_played")?.let { Instant.parse(it) } ?: Instant.EPOCH
        } catch (_: DateTimeParseException) {
            Instant.EPOCH
        }
        if (at.isBefore(lastPlayed)) return false
        lastPlayed = at
        positionSecs = position
        watched = progress.optBoolean("watched")
        return true
    }

    /**
     * Where resuming the yielded playback starts: the other screen's place (from the top once
     * it finished), or null when unknown and the shelf's saved progress should decide.
     */
    fun resumeAt(): Double? = if (watched) 0.0 else positionSecs

    fun clear() {
        playbackId = null
        ownerName = null
        positionSecs = null
        watched = false
        mediaIds = emptySet()
        unit = null to null
        lastPlayed = Instant.EPOCH
    }
}

/**
 * Where other screens last left each episode and film, as the Library's watch filters see it.
 * A playing screen reports every few seconds, and only a few of those reports move a title
 * between Unwatched, In Progress and watched.
 */
internal class RemoteWatchStates {
    private enum class State { NOT_STARTED, STARTED, WATCHED }

    private val titles = HashMap<String, HashMap<Pair<Int?, Int?>, State>>()

    /** True when [progress] moves its unit to another state, or is the first heard of it. */
    fun changedBy(mediaId: String, progress: JSONObject): Boolean {
        val percent = progress.doubleOrNull("percent") ?: 0.0
        val state = when {
            progress.optBoolean("watched") -> State.WATCHED
            // The Brain's own rule for a resume point, `has_resume_point`.
            percent > 1.0 || (progress.doubleOrNull("duration_secs") == null && percent == 0.0 &&
                (progress.doubleOrNull("position_secs") ?: 0.0) > 0.0) -> State.STARTED
            else -> State.NOT_STARTED
        }
        val units = titles.getOrPut(MediaIds.canonicalTitleKey(mediaId)) { HashMap() }
        return units.put(progress.intOrNull("season") to progress.intOrNull("episode"), state) != state
    }

    /** The last report on each folder video and extra, and the [clipRevision] it brought. */
    private val clipReports = HashMap<String, Pair<JSONObject, Long>>()

    /** Counts the reports in [noteClip]. Read it before asking the Brain for a list of clips. */
    var clipRevision = 0L
        private set

    fun noteClip(mediaId: String, progress: JSONObject) {
        clipReports[MediaIds.normalize(mediaId)] = progress to ++clipRevision
    }

    /** True when [progress] was sent before the last report on the clip [mediaId]. */
    fun isOutdatedClip(mediaId: String, progress: JSONObject): Boolean =
        clipReports[MediaIds.normalize(mediaId)]?.let { (last, _) -> isLater(last, progress) } == true

    /**
     * Brings the clips of [body] up to the reports that came after it was asked for, at [clipRevision]
     * [asked]: the Brain may have answered before it heard of them. True when that changed any.
     */
    fun freshenClips(body: JSONObject, asked: Long): Boolean {
        if (clipReports.isEmpty()) return false
        var changed = false
        for (list in arrayOf("items", "extras")) {
            for (clip in body.optJSONArray(list)?.objects().orEmpty()) {
                val id = clip.str("media_id") ?: clip.str("id") ?: continue
                val (report, at) = clipReports[MediaIds.normalize(id)] ?: continue
                if (at <= asked || isLater(clip.optJSONObject("progress"), report)) continue
                clip.put("progress", report)
                changed = true
            }
        }
        return changed
    }

    /** Both dated, and [progress] after [report]. */
    private fun isLater(progress: JSONObject?, report: JSONObject): Boolean {
        fun at(o: JSONObject?) = o?.str("last_played")?.let { runCatching { Instant.parse(it) }.getOrNull() }
        return (at(progress) ?: return false) > (at(report) ?: return false)
    }

    /** Something other than a report from another screen changed [mediaId]. */
    fun forget(mediaId: String) {
        titles.remove(MediaIds.canonicalTitleKey(mediaId))
        clipReports.remove(MediaIds.normalize(mediaId))
    }

    fun clear() {
        titles.clear()
        clipReports.clear()
    }
}

internal object ServiceNotices {
    fun incomplete(body: JSONObject) = body.has("resolve_status") || body.has("degraded_providers")

    fun pickerJson(raw: String, streamId: String?): String {
        if (streamId == null || raw.isEmpty()) return raw
        return JSONObject(raw).apply {
            remove("resolve_status")
            remove("degraded_providers")
        }.toString()
    }

    val names = mapOf("realdebrid" to "Real-Debrid", "premiumize" to "Premiumize",
        "torbox" to "TorBox", "alldebrid" to "AllDebrid")
    fun providerFailure(code: String?) = code in setOf("UPSTREAM_ERROR", "PROVIDER_TIMEOUT", "PROVIDER_UNREACHABLE",
        "PROVIDER_AUTH_FAILED", "PROVIDER_EXPIRED", "PROVIDER_RATE_LIMITED", "PROVIDER_QUOTA", "TORBOX_MONTHLY_LIMIT")

    fun resolve(body: JSONObject): String? {
        if (body.optString("resolve_status") == "brain_offline") return "Velvet Brain can’t reach the internet."
        val issue = body.optJSONArray("degraded_providers")?.optJSONObject(0) ?: return null
        val provider = names[issue.optString("provider")] ?: "A source service"
        return when (issue.optString("reason")) {
            "expired" -> "$provider subscription has expired."
            "quota_exceeded" -> "$provider has reached its download limit."
            "auth_failed" -> "$provider needs to be reconnected."
            "rate_limited" -> "$provider is limiting requests. Try again shortly."
            "unreachable" -> "$provider can’t be reached."
            "timeout", "slow" -> "$provider is slow. Try again shortly."
            else -> "$provider couldn’t check every source."
        }
    }
}
