@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.app.Activity
import android.app.AlertDialog
import android.content.Context
import android.content.Intent
import android.content.SharedPreferences
import android.graphics.Color
import android.graphics.drawable.GradientDrawable
import android.hardware.display.DisplayManager
import android.media.MediaCodecInfo
import android.media.MediaCodecList
import android.media.MediaFormat
import android.net.ConnectivityManager
import android.net.Network
import android.net.NetworkCapabilities
import android.net.NetworkRequest
import android.os.Build
import android.os.Bundle
import android.os.Handler
import android.os.Looper
import android.os.MessageQueue
import android.os.SystemClock
import android.text.InputFilter
import android.text.InputType
import android.util.Log
import android.util.TypedValue
import android.view.Display
import android.view.Gravity
import android.view.KeyEvent
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.view.ViewGroup.LayoutParams.WRAP_CONTENT
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.TextView
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.ui.AspectRatioFrameLayout
import okhttp3.Call
import okhttp3.OkHttpClient
import org.json.JSONArray
import org.json.JSONObject
import java.io.File
import java.net.InetAddress
import java.time.LocalDate
import java.util.UUID
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import kotlin.math.abs
import kotlin.math.roundToLong

/**
 * Wires remote input, the brain, the player and the engine together. Layer order, bottom up:
 * video `SurfaceView`, translucent engine `GLSurfaceView`, then window views (subtitles,
 * notices, or the fallback canvas when there is no engine).
 */
class MainActivity :
    Activity(),
    VelvetBrainClient.Listener,
    VelvetPlaybackController.Listener,
    VelvetEngineView.Listener {

    private val main = Handler(Looper.getMainLooper())

    private lateinit var profile: VelvetDeviceProfile

    /** This device's own decoder, whatever the display; see [DeviceProfiles.hasDolbyVisionDecoder]. */
    private var hasDolbyVisionDecoder = true

    /** The Brain's explicit Dolby Vision override, or null while it follows [profile]. */
    private var dolbyVisionOverride: Boolean? = null
    private lateinit var brain: VelvetBrainClient
    private var enrollmentDialog: AlertDialog? = null
    private var brainUrlDialog: AlertDialog? = null

    /** Bumped on every manual-address submit, auto reset and dismiss; orphans stale lookups/probes. */
    private var brainUrlEpoch = 0
    private val brainUrlExecutor = Executors.newSingleThreadExecutor { r ->
        Thread(r, "velvet-brain-url").apply { isDaemon = true }
    }
    private lateinit var artwork: ArtworkLoader
    private lateinit var playback: VelvetPlaybackController
    private lateinit var root: FrameLayout
    private lateinit var subtitles: VelvetSubtitleView
    private lateinit var notice: TextView
    internal val noticeText: String? get() = notice.text?.toString()?.takeIf { notice.visibility == View.VISIBLE }

    internal val subtitleView: VelvetSubtitleView get() = subtitles
    internal val playbackMode: VelvetPlaybackController.Mode get() = playback.mode
    internal val visibleNoticeText: String?
        get() = if (notice.visibility == View.VISIBLE) notice.text?.toString() else null

    /** Low-latency UI tile-navigation sound player; tests may replace it to observe cues. */
    internal var navSounds: NavSoundSink? = null

    internal val currentNavSound: NavSound get() = loadNavSound()
    internal val currentLibrarySort: LibrarySort
        get() = LibrarySort.fromWire(preferences().getString(PREF_LIBRARY_SORT, null)) ?: LibrarySort.DEFAULT

    internal val currentPlaybackSettings: PlaybackSettings get() = loadPlaybackSettings()

    internal val currentProfile: VelvetDeviceProfile get() = profile

    /** The Dolby Vision support Brain ranks with: display-aware, unless overridden. */
    internal val currentEffectiveDolbyVision: Boolean
        get() = dolbyVisionOverride ?: profile.supportsDolbyVision

    /**
     * Whether the player may open a Dolby Vision decoder. It never depends on the display, so a
     * profile rebuilt offline or on a legacy Brain cannot leave it stale.
     */
    private val allowDolbyVisionDecoder: Boolean get() = dolbyVisionOverride ?: hasDolbyVisionDecoder

    internal val currentPlayerDolbyVision: Boolean get() = playback.currentAllowDolbyVision

    private var lastBrainStatus: VelvetBrainClient.Status? = null
    private var seekStepSecs: Double = SeekStep.DEFAULT.secs.toDouble()

    /** Where UI data goes; null while the fallback canvas is showing. Tests record it here. */
    @Volatile
    internal var engine: EngineLink? = null

    /** The same engine as a view, for lifecycle calls. */
    private var engineView: VelvetEngineView? = null
    private var fallback: VelvetFallbackView? = null
    private var fallbackState = VelvetFallbackView.State()

    private var brainUrl = ""
    private var artworkBase = ""
    private var started = false

    // ---- LAN brain discovery (see BrainDiscovery) ----
    private var brainSource = BrainSource.DEFAULT

    /** The saved brain's advertised name; rediscovery prefers a brain that still has it. */
    private var brainName: String? = null
    private var brainId: String? = null

    /** Created on first use, so a TV with an explicit brain never touches NsdManager. */
    private var brainDiscovery: BrainDiscovery? = null

    /** The current brain has answered since [connect]. */
    private var brainReachable = false

    /** The current brain has failed to answer since [connect], and has not answered since. */
    private var brainFailed = false

    /** Last `GET /api/v1/system/update` body handed to the engine (`""` = no About notice). */
    private var brainUpdateJson = ""
    private var serviceStatusJson = ""
    private var serviceCheckedAt: Long? = null
    private var serviceGeneration = 0

    private fun clearServices() {
        serviceGeneration++
        serviceCheckedAt = null
        serviceStatusJson = ""
        engine?.setServiceStatusJson("")
    }

    private fun fetchServices() {
        if (brain.viewer == null) return
        val now = SystemClock.elapsedRealtime()
        if (serviceCheckedAt?.let { now - it < 60_000 } == true) return
        serviceCheckedAt = now
        val generation = ++serviceGeneration
        brain.fetchServiceStatus { raw ->
            if (generation != serviceGeneration || isDestroyed) return@fetchServiceStatus
            serviceStatusJson = BrainUpdateCheck.engineJson(raw)
            if (serviceStatusJson.isBlank()) serviceCheckedAt = null
            engine?.setServiceStatusJson(serviceStatusJson)
        }
    }

    /** Deferred, silent Brain release check (see [BrainUpdateCheck]); never on the cold-start path. */
    private val brainUpdateCheck = Runnable {
        if (isDestroyed) return@Runnable
        fetchServices()
        brain.fetchUpdateStatus { body ->
            if (isDestroyed) return@fetchUpdateStatus
            brainUpdateJson = BrainUpdateCheck.engineJson(body)
            engine?.setBrainUpdateJson(brainUpdateJson)
        }
    }
    private var lookingNoticeShown = false

    /** Bumped by [stopBrainDiscovery]; orphans `/health` probes still in flight. */
    private var discoveryGeneration = 0

    /** A verified brain not adopted yet, in case the current one still answers. */
    private var heldBrain: DiscoveredBrain? = null

    /** A brain chosen while a feature was playing, adopted once it stops. */
    private var deferredBrain: DiscoveredBrain? = null
    private var rescanPending = false
    private var rescanDelayMs = RESCAN_MIN_MS

    /** Shown once the adopted brain actually answers. */
    private var announceOnConnect: String? = null

    /** The [PREF_PROVISION_SEQ] this activity has caught up with. */
    private var seenProvisionSeq = 0L

    /** A [recreate] is on its way; nothing else needs re-reading until it arrives. */
    private var recreating = false

    /**
     * Last probed audio routing snapshot used by [buildProfile]. Kept cached so [syncSavedSettings]
     * only triggers [recreate] when the saved [PREF_AUDIO_OUTPUT] override actually changes, never
     * on incidental HDMI/Bluetooth hotplug transitions.
     */
    private var cachedAudioRoute: AudioRouteCapabilities? = null
    private var appliedAudioOverride: String? = null
    private var probeAudioOnNextStart = false
    private var audioHotplugHandle: AudioRouteProbe.HotplugHandle? = null
    private var displayListener: DisplayManager.DisplayListener? = null

    /** An HDMI audio or display change waits for playback to end before the profile is rebuilt. */
    private var pendingProfileRefresh = false
    private val debouncedProfileRefresh = Runnable { handleDebouncedProfileRefresh() }

    /**
     * Hears [ProvisioningReceiver] commit while the activity is started. It's a field because
     * SharedPreferences only holds its listeners weakly.
     */
    private val provisionListener = SharedPreferences.OnSharedPreferenceChangeListener { _, key ->
        if (key == PREF_PROVISION_SEQ) catchUpWithProvisioning()
    }

    private val rescan = Runnable {
        rescanPending = false
        startBrainDiscovery()
    }

    private val discoveryListener = object : BrainDiscovery.Listener {
        override fun onBrainDiscovered(brain: DiscoveredBrain) = onLanBrain(brain)

        override fun onScanFinished(outcome: BrainDiscovery.ScanOutcome, brainsFound: Int) =
            onLanScanFinished(outcome, brainsFound)
    }

    private var homeText: String? = null
    private var homeLive = false // the Brain sent `homeText` in this session, not the cache
    private var radarHomePending = false
    private var home: JSONObject? = null
    private var searchResults: Pair<String, JSONArray>? = null
    /** Entity Hops from local recall for the query in [searchResults]. */
    private var searchEntities: Pair<String, JSONArray>? = null
    private val mediaIndex = HashMap<String, JSONObject>()
    private val remoteWatchStates = RemoteWatchStates()
    /** Folder videos and extras seen so far. */
    private val clipIds = HashSet<String>()

    /** Titles from feeds and series screens. A home refresh rebuilds the index, not these. */
    private val browsedItems = object : LinkedHashMap<String, JSONObject>(64, 0.75f, true) {
        override fun removeEldestEntry(eldest: Map.Entry<String, JSONObject>) = size > MAX_BROWSED_ITEMS
    }
    private val episodeProgress = EpisodeProgress()
    private val responses = ResponseCache(SystemClock::elapsedRealtime)
    private val progressGate = ProgressRemovalGate()

    /** Set once another screen takes the lease on what this TV is showing (`docs/HANDOFF.md`). */
    private val yielded = YieldedPlayhead()
    /** Canonical title keys currently removing or removed on this TV (suppresses self-echo WS broadcasts). */
    private val inFlightHistoryRemovals = LinkedHashMap<String, String>()
    private val recentSelfRemovals = HashMap<String, Long>()
    private var discoveryLoaded = false
    /** The last base `/api/v1/discovery` body applied to the engine (reconnect revalidation compares it). */
    private var baseDiscoveryRaw: String? = null
    /** True while a `/api/v1/anime/discovery` fetch or its 4 s cold-DB retry is active. */
    private var animeDiscoveryPending = false
    /** True when `connect()` cancelled an in-flight/retrying anime discovery merge for [baseDiscoveryRaw]. */
    private var animeDiscoveryInterrupted = false
    /** Re-reads left for this catalog while an addon's manifest is still loading in the Brain. */
    private var addonWarmRetriesLeft = 0
    private val addonWarmRetry = Runnable { loadDiscovery(warmRetry = true) }
    /** True while a catalog asked for to be applied whole, not only for its smart playlists, is on its way. */
    private var fullDiscoveryInFlight = false
    private var libraryShelvesRefreshGeneration = 0

    // Stage 4B opt-in Wrestling section. Off: the engine sees the exact Brain catalog and this TV
    // never requests `/api/v1/wrestling/discovery`.
    private var wrestlingEnabled = false
    private var wrestlingRev = 0L
    private var wrestlingCategories: JSONArray? = null
    private var wrestlingDiscoveryGeneration = 0
    private var lastDiscoveryJson: String? = null
    private var hybridLibrary = false

    private data class ResolvedSourceSet(
        val resolveId: Long,
        val context: PlayContext,
        val response: JSONObject,
        val initialStartSecs: Double? = null,
    )

    /** The most recent resolve, which `play_stream` commands pick from. */
    private var sources: ResolvedSourceSet? = null
    private var nextResolveId = 0L

    /** Remaining ranked candidates to auto-try if #1 is a fake/corrupt/unplayable container. */
    private val autoPlayFallbacks = ArrayDeque<JSONObject>()

    /** Providers that already spent their one extra try in the current automatic play. */
    private val autoPlayRetriedProviders = HashSet<String>()
    private var autoPlayContext: PlayContext? = null

    /** The split copies among the automatic play's sources. */
    private var autoPlayParts: List<EpisodeParts> = emptyList()

    /** Also covers reports still in flight and Brains predating resume_part. */
    private val partBookmarks = HashMap<String, PartBookmark>()

    /** The part that just played out, while the next one is opening and the player has no session. */
    private class FinishedPart(val session: VelvetPlaybackController.Session, val durationSecs: Double)
    private var finishedPart: FinishedPart? = null
    private val autoFallbackPosition = AutoFallbackPosition()
    private var autoFallbackSession: VelvetPlaybackController.Session? = null
    private var matchFrameRate = false
    private var frameRateDelaySecs = 0
    private var cadenceFrameRate = 0f
    private var originalDisplayModeId: Int? = null
    private var autoPlayProtectedBookmarkSecs = 0.0
    private var autoPlayProtectedSkipOffsetSecs = 0.0
    private var autoPlayFallbackGen = -1
    private var activeCandidate: JSONObject? = null
    private var activeManualChoice = false

    /** The working source a manual switch replaced, and everything needed to play it again. */
    private class PreviousSource(
        val session: VelvetPlaybackController.Session,
        val context: PlayContext,
        val candidate: JSONObject,
        val manualChoice: Boolean,
        val startSecs: Double,
        val durationSecs: Double,
    )

    private val rollback = SourceRollback<PreviousSource>()

    /** The session [rollback] watches: the new source, then the restored one. */
    private var rollbackSession: VelvetPlaybackController.Session? = null

    /** A revert waiting for the TV to come back from behind another window. */
    private var deferredRevert: (() -> Unit)? = null
    private val rollbackTicker = Runnable { tickRollback() }

    /** Counts every switch, recovery and rollback this TV asks for (see [StreamPayloads.playRequest]). */
    private var switchSeq = 0L

    /** The Brain's newest lease for the source on trial, when a recovery got one it could not attach. */
    private var unstartedPlaybackId: String? = null
    private var recoveryReauthSessionKey: String? = null

    private data class RecoveryHoldState(
        val generation: Int,
        val session: VelvetPlaybackController.Session,
        val candidate: JSONObject?,
        var startedAtMs: Long,
        var cause: OutageCause,
        val errorCode: Int,
        val errorCodeName: String,
        val describedError: String,
        val httpStatus: Int?,
        val isBrainOrigin: Boolean,
        val initialBrainUrl: String,
        var autoResumeExpired: Boolean = false,
        var resuming: Boolean = false,
        /** Diagnosed as the source's own failure while the TV was paused: settle it on Play. */
        var sourceFailed: Boolean = false,
    )

    private var tvLanConnected = true
    private var networkCallback: ConnectivityManager.NetworkCallback? = null
    private var recoveryHoldGen = 0
    private var activeRecoveryHold: RecoveryHoldState? = null
    private val recoveryRetryRunnable = Runnable { runRecoveryTick() }
    private val recoveryCapRunnable = Runnable { onRecoveryAutoResumeExpired() }
    /** The latest `load_feed` still in flight (used to drop stale History pages on removal). */
    private var inFlightFeed: EngineCommand.LoadFeed? = null
    private var inFlightFeedCall: okhttp3.Call? = null

    private data class PrepareKey(val mediaId: String, val season: Int?, val episode: Int?, val specialWorkId: Long? = null) {
        fun canShareResolveWith(target: PrepareKey): Boolean =
            mediaId == target.mediaId && specialWorkId == target.specialWorkId &&
                (season == null || target.season == null || season == target.season) &&
                (episode == null || target.episode == null || episode == target.episode)
    }

    private data class PreparedPlay(
        val key: PrepareKey,
        val resolveId: Long,
        val context: PlayContext,
        val resolved: VelvetBrainClient.ResolvedStreams,
        val createdAtMs: Long,
    )

    private var prepareGeneration = 0
    private var preparedPlay: PreparedPlay? = null
    private var prepareInFlightKey: PrepareKey? = null
    private var prepareInFlightWireMediaId: String? = null
    private var preparePlayCall: Call? = null
    private var pendingPreparedAttach: ((Long, PlayContext, VelvetBrainClient.ResolvedStreams) -> Unit)? = null
    private var retryPreparedResolve: (() -> Unit)? = null
    private var focusPrefetchCall: Call? = null
    private var focusPrefetchGeneration = 0
    private val recentFocusPrefetchAtMs = HashMap<String, Long>()

    // Bumping a generation orphans the matching in-flight request.
    private var playGeneration = 0
    private var sourcesGeneration = 0
    private var trailerGeneration = 0
    private var searchGeneration = 0
    // These outlive cancelPending(): pressing play must not strand a screen that is loading.
    private var feedGeneration = 0
    /** A newer wall request orphans an older wall's answers. */
    private var wallGeneration = 0
    private var feedAppendGeneration = 0
    private var libraryFacetsGeneration = 0
    private var libraryFacetsCall: okhttp3.Call? = null
    private val collectionRequest = ClipRequest()
    private val extrasRequest = ClipRequest()
    private var seriesGeneration = 0
    private var seasonGeneration = 0
    private var seriesRefreshGeneration = 0
    private var playbackQueueGeneration = 0
    private var historyGeneration = 0
    private var detailNavGeneration = 0
    private var discoveryCheckGeneration = 0
    private var catalogDiscoveryGeneration = 0
    private enum class PendingPlay { AUTOMATIC, MANUAL }
    private var pendingPlay: PendingPlay? = null
    private val playPending get() = pendingPlay != null
    private val workSpineByMediaId = HashMap<String, Map<Int, Long>>()
    private val workDetailCache = HashMap<String, JSONObject>()
    private val workSeasonEpisodesCache = HashMap<Pair<String, Int>, JSONArray>()

    private var playbackQueue: PlaybackSeriesQueue? = null
    private var playbackOverlayTrayOpen = false
    private var playbackOverlayUpNext = false
    private var playbackOverlayPostEpisode = false
    private var lastPushedQueueDurationSecs = 0.0
    private var lastPushedQueueBuffering = false
    private var lastCreditsWindowEntered = false

    /** Per-playback id the phone remote echoes back with `skip_segment`, so stale taps miss. */
    private var playbackSessionId = ""
    private var playbackStartElapsedMs = 0L
    private var playClickAtMs = 0L
    private var brainPlayReplyAtMs = 0L
    private var postBootWarmScheduled = false
    private var postBootWarmDone = false

    /** Set by a memory-pressure release, so nothing rebuilds the player until the next resume. */
    private var prewarmSuppressed = false
    private val prewarmWhenIdle = MessageQueue.IdleHandler {
        if (!isDestroyed && resumed) playback.prewarmPlayer()
        false
    }
    private var engineGlReady = false
    private var pendingInitialArtPlan: List<ArtRequest>? = null
    private var playbackOutcomeReported = false
    private var playbackFirstFrameTtffMs: Long? = null

    /**
     * A Play Next press or countdown expiry captured at commit time (Sol B1/B4), scoped to the
     * outgoing session, its playback id and the play generation. Consumed by [startPlayback] to
     * adopt the successor into the same player; anything stale falls back to a fresh start.
     */
    private class BingeCommit(
        val generation: Int,
        val outgoing: VelvetPlaybackController.Session,
        val playbackId: String,
        /** True for the context of the successor this commit was pressed for, and nothing else. */
        val targets: (PlayContext) -> Boolean,
    )
    private var bingeCommit: BingeCommit? = null
    private var pinAttempt: PinScope? = null
    private var stagedPin: CreditsPin? = null
    private var confirmingPin: CreditsPin? = null

    private fun discardStage() {
        pinAttempt = null
        stagedPin?.release(brain::releasePlaybackLease)
        stagedPin = null
    }

    private fun releasePins() {
        discardStage()
        confirmingPin?.release(brain::releasePlaybackLease)
        confirmingPin = null
    }

    /** Playback info (contract §1): chapters of the playing item, for movies and episodes. */
    private var playbackInfoChapters: List<PlaybackInfoPayloads.Chapter> = emptyList()

    /** Bumped at every start, stop and item change; orphans an in-flight movie chapter probe. */
    @Volatile private var playbackInfoGeneration = 0
    private var playbackInfoActive = false

    /** Files (see [SubtitleSync.fileKey]) whose viewer chose original subtitle timing, this app session. */
    private val originalTimingFiles = HashSet<String>()

    /** Cue-Clock statuses by sync id for the current item. Ids are capabilities: never logged. */
    private val subtitleSyncStatus = HashMap<String, SubtitleSync.Status>()

    /** Sync ids whose poll cycle finished (decided, unknown, or out of tries) for this item. */
    private val subtitleSyncPolled = HashSet<String>()

    /** How often the Brain has refused the timing it reported, by sync id, for this item. */
    private val subtitleSyncRefusals = HashMap<String, Int>()

    /** The lease the Brain was last asked about: it goes on reading that one's soundtrack. */
    private var subtitleSyncAsked: String? = null
    private var syncPollId: String? = null
    private var syncPollTries = 0
    private var syncPollGeneration = 0
    private var syncPollInFlight = false
    private var syncPollExpedite = false
    private val syncPollTask = Runnable { runSubtitleSyncPoll() }

    /** Catalog id whose re-attach (timing switch) is still landing; see [pushPlaybackTracks]. */
    private var timingSwitchHoldId: String? = null
    private var timingSwitchHoldUntil = 0L
    private val timingSwitchHoldTimeout = Runnable {
        if (timingSwitchHoldId == null) return@Runnable
        releaseTimingSwitchHold()
        if (playback.mode == VelvetPlaybackController.Mode.MEDIA && !playback.isHoldingMediaForFallback) {
            pushPlaybackTracks(playback.currentTrackCatalog())
        }
    }

    /** Last [PlaybackSeriesQueue.segmentPhase] and [PlaybackSeriesQueue.segVersion] pushed to the engine. */
    private var lastSegmentPhase = -1
    private var lastSegmentVersion = -1
    private var playbackOverlaySkipVisible = false
    private var playbackOverlaySkipUndoKind: String? = null
    private var playbackOverlaySkipUndoSeq = 0
    private var playbackOverlaySkipConsumedMask = 0
    private var lastSkipOffer: SkipOffer? = null
    private var skipSegmentsMode = SkipSegmentsMode.ASK
    private var episodeAdvanceTarget: PrepareKey? = null
    private var replacingEpisodePlayback = false
    private var forcedWatchedSession: VelvetPlaybackController.Session? = null
    internal var todayProvider: () -> String = { LocalDate.now().toString() }
    private val chapterExecutor = Executors.newSingleThreadExecutor { r ->
        Thread(r, "velvet-chapters").apply { isDaemon = true }
    }
    @Volatile private var activeChapterCall: okhttp3.Call? = null
    private var deferredChapterProbe: Runnable? = null
    private val chapterHttp by lazy {
        PlaybackHttp.callFactory(
            brainUrl = { brainUrl },
            // Derive from PlaybackHttp.sharedBaseClient so chapter probes reuse ExoPlayer's
            // warmed connection pool and TLS trust context instead of running a duplicate TLS handshake.
            base = PlaybackHttp.sharedBaseClient.newBuilder()
                .connectTimeout(5, TimeUnit.SECONDS)
                .readTimeout(5, TimeUnit.SECONDS)
                .callTimeout(5, TimeUnit.SECONDS)
                .build(),
            manualBrain = ::isManualBrain,
            manualResolver = { brainHostResolver(it) },
        )
    }

    private fun cancelActiveChapterProbe() {
        deferredChapterProbe?.let { main.removeCallbacks(it) }
        deferredChapterProbe = null
        activeChapterCall?.cancel()
        activeChapterCall = null
    }

    /**
     * Defers a CDN MKV chapter HTTP Range probe until [onFirstFrameRendered] so ExoPlayer owns the
     * initial CDN connection and keyframe burst uncontested; a fallback timer still fires it if
     * first frame is slow (e.g., audio-only or stalled start).
     */
    private fun scheduleChapterProbeAfterFirstFrame(probe: () -> Unit) {
        deferredChapterProbe?.let { main.removeCallbacks(it) }
        val task = object : Runnable {
            override fun run() {
                if (deferredChapterProbe !== this) return
                deferredChapterProbe = null
                if (!isDestroyed) probe()
            }
        }
        deferredChapterProbe = task
        main.postDelayed(task, DEFERRED_CHAPTER_PROBE_FALLBACK_MS)
    }

    private fun flushDeferredChapterProbe() {
        val task = deferredChapterProbe ?: return
        main.removeCallbacks(task)
        task.run()
    }

    /** The engine is showing a source picker over the video, so Back belongs to it. */
    private var sourcePickerOpen = false

    /** The engine's picker is on its loading state, waiting for a resolve. */
    private var sourcesPending = false

    /** The engine's picker was opened (loading or populated) and has not yet been closed by the shell. */
    private var pickerMayBeOpen = false

    /** The engine is showing the Resume / Start Fresh modal, so Back and Play/Pause belong to it. */
    private var resumePromptOpen = false

    /** The engine asked for a trailer and still believes it is loading or playing. */
    private var trailerRequested = false
    private var resumed = false

    /** The series screen the engine last asked for, so it can be refreshed after playback. */
    private data class ShownSeries(
        val tmdbId: Long,
        val mediaId: String?,
        val season: Int?,
        val pendingRequest: EngineCommand? = null,
    )

    private var shownSeries: ShownSeries? = null

    /** A mark made elsewhere changed the list behind the player. Loading another list drops it. */
    private class StaleShown(val seriesGeneration: Int, val seasonGeneration: Int, val refresh: () -> Unit)

    private var staleShown: StaleShown? = null
    private var backPressSeen = false
    private var trailerKeyAt = Long.MIN_VALUE / 2
    /** A `set_trailer_muted` that may arrive while the trailer is still being looked up. */
    private var trailerMuteOverride: Boolean? = null
    private var lastTrailerMuted = true
    private var lastInputAt = Long.MIN_VALUE / 2

    private var trackNote: String? = null
    private var trackNoteUntil = 0L
    private var lastProgressAt = 0L
    private var wasPaused = false
    private var lastDeviceStateKey = ""
    private var lastDeviceStateAt = 0L
    private var engineOsdVisible = false
    private var lastPushedMediaKey = ""

    /** Picture › Fit / Fill per film or series for this app run (`true` = Fill). */
    private var videoFill = VideoFitMemory()
    private var lastPushedTracksJson = ""
    private var lastTrackCatalog: TrackCatalog.BuiltCatalog? = null
    private var externalSubGeneration = 0
    private var autoExternalSubsTried = false
    private var captionSettings = CaptionSettings()
    private var viewerPlaybackPrefs: ViewerPlaybackPrefs? = null
    private var bootStartMs = 0L
    private var firstStartLogged = false
    private var firstCachedHomeLogged = false
    private var firstLiveHomeLogged = false

    private val select by lazy {
        SelectPressTracker(
            schedule = { task, delay -> main.postDelayed(task, delay) },
            cancel = { main.removeCallbacks(it) },
            onSelect = { onInput(DpadAction.SELECT) },
            onLongSelect = { onInput(DpadAction.LONG_SELECT) },
        )
    }

    /** Progressive tap-skip + hold-scrub tracker for fallback canvas / legacy native libs. */
    private val fallbackSeek by lazy {
        ProgressiveSeekTracker(
            schedule = { task, delay -> main.postDelayed(task, delay) },
            cancel = { main.removeCallbacks(it) },
            baseStepSecs = { seekStepSecs.toInt() },
            positionAndDuration = {
                val snap = playback.snapshot()
                snap.positionSecs to snap.durationSecs
            },
            onPreview = { targetSecs, deltaLabel ->
                touchOsd()
                updateFallback {
                    it.copy(
                        osdVisible = true,
                        pendingSkipLabel = deltaLabel,
                        pendingSkipPositionSecs = targetSecs,
                    )
                }
            },
            onCommit = { targetSecs ->
                touchOsd()
                playback.seekTo(targetSecs, exact = false)
            },
            onCleared = {
                updateFallback {
                    it.copy(pendingSkipLabel = null, pendingSkipPositionSecs = null)
                }
            },
        )
    }

    private val ticker = object : Runnable {
        override fun run() {
            syncPlayback()
        }
    }

    private val hideNotice = Runnable { notice.visibility = View.GONE }

    // ---- Lifecycle ------------------------------------------------------------------------

    override fun onCreate(savedInstanceState: Bundle?) {
        bootStartMs = SystemClock.elapsedRealtime()
        Log.i(BOOT_TAG, "onCreate start")
        super.onCreate(savedInstanceState)

        // Load native engine early and overlap atlas inflation on a background thread with view/EGL setup.
        val loadError = VelvetNativeBridge.loadError
        Log.i(BOOT_TAG, "after loadLibrary +${SystemClock.elapsedRealtime() - bootStartMs}ms ok=${loadError == null}")
        if (loadError == null) VelvetNativeBridge.preloadAtlasAsync()

        // A recreate or restore hands back the original launch intent; its extras were
        // applied the first time, and re-applying them would undo anything provisioned since.
        if (savedInstanceState == null) applyIntentExtras(intent)
        seenProvisionSeq = provisionSeq()
        appliedAudioOverride = AudioOutput.fromWire(savedAudioOverride())?.wire
        cachedAudioRoute = probeAudioRouteIfAuto()
        profile = buildProfile()
        hasDolbyVisionDecoder = readDolbyVisionDecoder()
        emitAudioRouteResolved(profile.audioOutput, cachedAudioRoute)
        val choice = readBrainChoice()
        brainUrl = choice.url
        brainSource = choice.source
        brainName = choice.name
        brainId = choice.id
        captionSettings = loadCaptionSettings()
        wrestlingEnabled = loadWrestlingEnabled()

        brain = VelvetBrainClient(cacheDir, filesDir, profile, this)
        artwork = ArtworkLoader(brain.http) { key, art, priority ->
            engine?.uploadTexture(key, art, priority)?.forEach { artwork.forget(it) } ?: art.release()
        }
        val videoFrame = buildViews(captionSettings)
        val videoSurface = videoFrame.getChildAt(0) as SurfaceView
        val playbackPrefs = loadPlaybackSettings()
        matchFrameRate = playbackPrefs.matchFrameRate
        frameRateDelaySecs = playbackPrefs.frameRateDelaySecs
        val captionPrefs = captionSettings
        seekStepSecs = playbackPrefs.seekStep.secs.toDouble()
        skipSegmentsMode = playbackPrefs.skipSegments
        playback = VelvetPlaybackController(
            this, { brainUrl }, profile.audioOutput, videoSurface, videoFrame, subtitles, this,
            manualBrain = ::isManualBrain,
            manualResolver = { brainHostResolver(it) },
            supportsDolbyVision = allowDolbyVisionDecoder,
        ).also {
            it.audioDelayMs = playbackPrefs.audioDelayMs
            it.updateTrackPreferences(
                audioOutput = profile.audioOutput,
                volumeLeveling = playbackPrefs.volumeLeveling,
                audioLang = playbackPrefs.audioLang,
                subtitleDefaultMode = captionPrefs.defaultMode,
                subtitleLang = captionPrefs.language,
            )
            // Before any title starts, so a saved Off survives restarts.
            it.setForcedOverlayEnabled(captionPrefs.translateForeign)
        }
        navSounds = SoundPoolNavSoundPlayer(this)

        if (loadError == null) attachEngine(captionSettings) else attachFallback(loadError)
        setContentView(root)
        Log.i(BOOT_TAG, "after views +${SystemClock.elapsedRealtime() - bootStartMs}ms")
        Log.i(TAG, "Velvet ${profile.model} audio=${profile.audioOutput.wire} brain=$brainUrl (${brainSource.wire})")
    }

    override fun onNewIntent(intent: Intent) {
        super.onNewIntent(intent)
        setIntent(intent)
        applyIntentExtras(intent)
        syncSavedSettings()
    }

    override fun onStart() {
        super.onStart()
        if (!firstStartLogged) {
            firstStartLogged = true
            Log.i(BOOT_TAG, "onStart +${SystemClock.elapsedRealtime() - bootStartMs}ms")
        }
        preferences().registerOnSharedPreferenceChangeListener(provisionListener)
        // Provisioned while stopped. Before `started`, so a brain switch here doesn't connect
        // twice: connect() below picks up the new brain.
        catchUpWithProvisioning()
        if (!recreating) {
            // Listen first, so no display change slips in between the probe and the listener.
            startDisplayMonitoring()
            // Re-probe live before connect() so HDMI/eARC and HDR changes made while stopped are
            // reflected on the very first Brain registration, without recreating the activity.
            refreshProfileLive(probeAudio = probeAudioOnNextStart)
            probeAudioOnNextStart = false
            updateAudioHotplugRegistration()
        }
        started = true
        startNetworkMonitoring()
        rescanDelayMs = RESCAN_MIN_MS
        connect()
        main.post(ticker)
    }

    override fun onResume() {
        super.onResume()
        resumed = true
        artwork.clearTransientFailures()
        engineView?.onResume()
        hideSystemBars()
        // onStop frees the player, so a return earns the same warm start as boot.
        prewarmSuppressed = false
        if (postBootWarmDone) prewarmPlayerWhenIdle()
        deferredRevert?.let {
            deferredRevert = null
            it()
        }
    }

    override fun onPause() {
        cancelPrewarm()
        releasePins()
        resumed = false
        select.reset()
        fallbackSeek.reset()
        endTrailer() // an audible trailer must not carry on behind another window
        playback.pause()
        engineView?.onPause()
        super.onPause()
    }

    override fun onStop() {
        started = false
        stopNetworkMonitoring()
        clearRecoveryHold()
        restoreDisplayMode()
        enrollmentDialog?.dismiss()
        brainUrlDialog?.dismiss()
        preferences().unregisterOnSharedPreferenceChangeListener(provisionListener)
        probeAudioOnNextStart = true
        stopProfileMonitoring()
        stopBrainDiscovery() // never scan, or hold the multicast lock, from the background
        // The renderer may have opened the Cue before its overlay state reached the main thread.
        closeResumePromptOverlay(evenIfUntracked = true)
        cancelRollback()
        cancelForStop()
        // Release before stopping the client so the final progress report goes out.
        playback.release()
        syncPlayback()
        main.removeCallbacks(ticker)
        cancelActiveChapterProbe()
        brain.stop()
        resetHistoryInFlight()
        interruptPendingDiscovery()
        super.onStop()
    }

    /**
     * Gives memory back in tiers ([MemoryTrim]) so Android has less reason to kill Velvet on a
     * 2 GB box. `onStop` already frees the player, but the GPU textures outlive it
     * (`preserveEGLContextOnPause`) until a [MemoryTrim.RELEASE] arrives while stopped.
     */
    override fun onTrimMemory(level: Int) {
        super.onTrimMemory(level)
        val trim = MemoryTrim.of(level)
        if (trim == MemoryTrim.NONE) return
        val release = trim == MemoryTrim.RELEASE
        if (!started) trimHiddenArt(release)
        artwork.trimBufferPool()
        responses.clear()
        recentFocusPrefetchAtMs.clear()
        // An open title keeps its stream sockets for the next seek.
        brain.evictIdleConnections(
            PlaybackHttp.idleConnectionPoolIfInitialized()
                .takeIf { playback.mode == VelvetPlaybackController.Mode.IDLE },
        )
        if (release) {
            prewarmSuppressed = true
            cancelPrewarm()
            playback.releaseIdlePlayer()
        }
    }

    private fun trimHiddenArt(release: Boolean) {
        // While the textures survive, including a release still waiting on the surface, art for
        // the screen is kept: the engine would not ask for a dropped tile again for seconds.
        dropHiddenArt(keepScreenArt = true)
        if (!release) return
        engine?.releaseGpu {
            if (started) return@releaseGpu
            dropHiddenArt(keepScreenArt = false)
            artwork.trimBufferPool()
        }
    }

    private fun dropHiddenArt(keepScreenArt: Boolean) {
        artwork.trim(keepDemanded = keepScreenArt)
        engine?.dropStagedArt(keepPriority = keepScreenArt)?.forEach { artwork.forget(it) }
    }

    override fun onDestroy() {
        cancelPrewarm()
        stopNetworkMonitoring()
        cancelRollback()
        clearRecoveryHold()
        restoreDisplayMode()
        stopProfileMonitoring()
        stopBrainDiscovery()
        brainDiscovery?.shutdown()
        brainDiscovery = null
        main.removeCallbacksAndMessages(null)
        cancelFocusPrefetch()
        clearPreparedPlay()
        engineView?.destroyEngine()
        engine = null
        navSounds?.release()
        navSounds = null
        playback.shutdown()
        artwork.shutdown()
        brain.shutdown()
        chapterExecutor.shutdownNow()
        brainUrlExecutor.shutdownNow()
        super.onDestroy()
    }

    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            hideSystemBars()
        } else {
            select.reset()
            fallbackSeek.reset()
        }
    }

    // ---- Setup ----------------------------------------------------------------------------

    private fun preferences() = getSharedPreferences(PREFS, MODE_PRIVATE)

    private fun loadCaptionSettings(): CaptionSettings {
        val prefs = preferences()
        viewerPlaybackPrefs?.let { return it.captions(prefs.getBoolean(PREF_REDUCED_MOTION, false)) }
        return CaptionSettings(
            style = CaptionStyle.fromWire(prefs.getString(PREF_SUB_STYLE, null)) ?: CaptionStyle.MINIMAL,
            color = CaptionColor.fromWire(prefs.getString(PREF_SUB_COLOR, null)) ?: CaptionColor.WHITE,
            size = CaptionSize.fromWire(prefs.getString(PREF_SUB_SIZE, null)) ?: CaptionSize.DEFAULT,
            streamStyling = StreamStyling.fromWire(prefs.getString(PREF_SUB_STREAM_STYLING, null))
                ?: StreamStyling.VELVET,
            reducedMotion = prefs.getBoolean(PREF_REDUCED_MOTION, false),
            defaultMode = SubtitleDefaultMode.fromWire(prefs.getString(PREF_SUB_DEFAULT, null))
                ?: SubtitleDefaultMode.ON,
            language = SubtitleLanguagePref.fromWire(prefs.getString(PREF_SUB_LANG, null))
                ?: SubtitleLanguagePref.DEVICE_DEFAULT,
            opacity = CaptionOpacity.fromWire(prefs.getString(PREF_SUB_OPACITY, null))
                ?: CaptionOpacity.DEFAULT,
            position = CaptionPosition.fromWire(prefs.getString(PREF_SUB_POSITION, null))
                ?: CaptionPosition.DEFAULT,
            speakerSfxStyling = prefs.getBoolean(PREF_SUB_SPEAKER_SFX, true),
            translateForeign = prefs.getBoolean(PREF_SUB_TRANSLATE_FOREIGN, true),
        )
    }

    /** Persists [settings] and makes them the in-memory source of truth ([captionSettings]). */
    private fun saveCaptionSettings(settings: CaptionSettings) {
        if (captionSettings.language != settings.language) onPlaybackPolicyChanged()
        captionSettings = settings
        viewerPlaybackPrefs?.let {
            preferences().edit().putBoolean(PREF_REDUCED_MOTION, settings.reducedMotion).apply()
            it.change(settings)
            sendViewerPreferences(it)
            return
        }
        preferences().edit()
            .putString(PREF_SUB_STYLE, settings.style.wire)
            .putString(PREF_SUB_COLOR, settings.color.wire)
            .putString(PREF_SUB_SIZE, settings.size.wire)
            .putString(PREF_SUB_STREAM_STYLING, settings.streamStyling.wire)
            .putBoolean(PREF_REDUCED_MOTION, settings.reducedMotion)
            .putString(PREF_SUB_DEFAULT, settings.defaultMode.wire)
            .putString(PREF_SUB_LANG, settings.language.wire)
            .putString(PREF_SUB_OPACITY, settings.opacity.wire)
            .putString(PREF_SUB_POSITION, settings.position.wire)
            .putBoolean(PREF_SUB_SPEAKER_SFX, settings.speakerSfxStyling)
            .putBoolean(PREF_SUB_TRANSLATE_FOREIGN, settings.translateForeign)
            .apply()
    }

    private fun loadPlaybackSettings(): PlaybackSettings {
        val prefs = preferences()
        val storedAudioLang = prefs.getString(PREF_AUDIO_LANG, null)
        val audioLang = if (!prefs.getBoolean(PREF_AUDIO_LANG_DEFAULT_V2, false)) {
            val migrated = if (storedAudioLang == null || storedAudioLang == AudioLanguagePref.DEVICE_DEFAULT.wire) {
                AudioLanguagePref.ORIGINAL
            } else {
                AudioLanguagePref.fromWire(storedAudioLang) ?: AudioLanguagePref.ORIGINAL
            }
            prefs.edit()
                .putString(PREF_AUDIO_LANG, migrated.wire)
                .putBoolean(PREF_AUDIO_LANG_DEFAULT_V2, true)
                .apply()
            migrated
        } else {
            AudioLanguagePref.fromWire(storedAudioLang) ?: AudioLanguagePref.ORIGINAL
        }
        val adaptiveColor = if (!prefs.getBoolean(PREF_ADAPTIVE_COLOR_DEFAULT_V2, false)) {
            prefs.edit()
                .putBoolean(PREF_ADAPTIVE_COLOR, false)
                .putBoolean(PREF_ADAPTIVE_COLOR_DEFAULT_V2, true)
                .apply()
            false
        } else {
            prefs.getBoolean(PREF_ADAPTIVE_COLOR, false)
        }
        val device = PlaybackSettings(
            audioOutput = AudioOutputSetting.fromWire(prefs.getString(PREF_AUDIO_OUTPUT, null))
                ?: AudioOutputSetting.AUTO,
            volumeLeveling = prefs.getBoolean(PREF_VOLUME_LEVELING, false),
            audioLang = audioLang,
            seekStep = SeekStep.fromSecs(prefs.getInt(PREF_SEEK_STEP, SeekStep.DEFAULT.secs))
                ?: SeekStep.DEFAULT,
            instantTrailer = prefs.getBoolean(PREF_INSTANT_TRAILER, false),
            trailerSound = prefs.getBoolean(PREF_TRAILER_SOUND, true),
            autoPlayNext = prefs.getBoolean(PREF_AUTO_PLAY_NEXT, true),
            reducedMotion = prefs.getBoolean(PREF_REDUCED_MOTION, false),
            skipSegments = SkipSegmentsMode.fromWire(prefs.getString(PREF_SKIP_SEGMENTS, null)),
            frameRateDelaySecs = frameRateDelay(prefs.getInt(PREF_FRAME_RATE_DELAY, 0)),
            audioDelayMs = audioDelay(prefs.getInt(PREF_AUDIO_DELAY, 0)),
            ownedOnly = prefs.getBoolean(PREF_OWNED_ONLY, false),
            matchFrameRate = prefs.getBoolean(PREF_MATCH_FRAME_RATE, false),
            chaptersEnabled = prefs.getBoolean(PREF_CHAPTERS_ENABLED, false),
            defaultFelt = FeltDye.fromWire(prefs.getString(PREF_DEFAULT_FELT, null)),
            adaptiveColor = adaptiveColor,
            posterSize = PosterSize.fromWire(prefs.getString(PREF_POSTER_SIZE, null)),
            hideWatched = prefs.getBoolean(PREF_HIDE_WATCHED, false),
            blurUnwatchedEpisodes = prefs.getBoolean(PREF_BLUR_UNWATCHED_EPISODES, false),
        )
        return viewerPlaybackPrefs?.playback(device) ?: device
    }

    private fun savePlaybackSettings(settings: PlaybackSettings) {
        if (loadPlaybackSettings().audioLang != settings.audioLang) onPlaybackPolicyChanged()
        val editor = preferences().edit()
            .putBoolean(PREF_INSTANT_TRAILER, settings.instantTrailer)
            .putBoolean(PREF_TRAILER_SOUND, settings.trailerSound)
            .putBoolean(PREF_REDUCED_MOTION, settings.reducedMotion)
            .putInt(PREF_FRAME_RATE_DELAY, settings.frameRateDelaySecs)
            .putInt(PREF_AUDIO_DELAY, settings.audioDelayMs)
            .putBoolean(PREF_OWNED_ONLY, settings.ownedOnly)
            .putBoolean(PREF_MATCH_FRAME_RATE, settings.matchFrameRate)
            .putString(PREF_DEFAULT_FELT, settings.defaultFelt.wire)
            .putBoolean(PREF_ADAPTIVE_COLOR, settings.adaptiveColor)
            .putBoolean(PREF_ADAPTIVE_COLOR_DEFAULT_V2, true)
            .putString(PREF_POSTER_SIZE, settings.posterSize.wire)
            .putBoolean(PREF_HIDE_WATCHED, settings.hideWatched)
        brain.feedColumns = settings.posterSize.columns
        val personal = viewerPlaybackPrefs
        if (personal == null) {
            editor.putBoolean(PREF_VOLUME_LEVELING, settings.volumeLeveling)
                .putString(PREF_AUDIO_LANG, settings.audioLang.wire)
                .putBoolean(PREF_AUDIO_LANG_DEFAULT_V2, true)
                .putInt(PREF_SEEK_STEP, settings.seekStep.secs)
                .putBoolean(PREF_AUTO_PLAY_NEXT, settings.autoPlayNext)
                .putString(PREF_SKIP_SEGMENTS, settings.skipSegments.wire)
                .putBoolean(PREF_CHAPTERS_ENABLED, settings.chaptersEnabled)
                .putBoolean(PREF_BLUR_UNWATCHED_EPISODES, settings.blurUnwatchedEpisodes)
        } else {
            personal.change(settings)
            if (personal.hasReply && !personal.isServerSupported(ViewerPlaybackPrefs.BLUR_FIELD)) {
                ViewerPlaybackPrefs.blurFallbackPrefKey(brain.viewer)?.let { key ->
                    editor.putBoolean(key, settings.blurUnwatchedEpisodes)
                }
            }
            sendViewerPreferences(personal)
        }
        val audioOverride = settings.audioOutput.toOverrideWire()
        if (audioOverride == null) {
            editor.remove(PREF_AUDIO_OUTPUT)
        } else {
            editor.putString(PREF_AUDIO_OUTPUT, audioOverride)
        }
        editor.apply()
    }

    private fun syncViewerPlaybackPrefs() {
        val scope = brain.viewer ?: return
        if (scope.profileId != null) {
            val household = scope.viewerId == ViewerScope.HOUSEHOLD
            // onViewerLeaving clears the old viewer. A same-room reconnect may keep using
            // its settings while we reconcile any write whose acknowledgement was lost.
            val keep = viewerPlaybackPrefs != null || household
            var initialPlayback = if (keep) loadPlaybackSettings() else PlaybackSettings()
            if (viewerPlaybackPrefs == null) {
                val blurFallbackKey = ViewerPlaybackPrefs.blurFallbackPrefKey(scope)
                val fallbackBlur = if (blurFallbackKey != null && preferences().contains(blurFallbackKey)) {
                    preferences().getBoolean(blurFallbackKey, false)
                } else {
                    false
                }
                initialPlayback = initialPlayback.copy(blurUnwatchedEpisodes = fallbackBlur)
            }
            viewerPlaybackPrefs = ViewerPlaybackPrefs(
                initialPlayback,
                if (keep) loadCaptionSettings() else CaptionSettings(),
                scope.guest,
            )
            brain.getPlaybackPrefs { result -> result.onSuccess(::adoptViewerPreferences) }
        } else {
            viewerPlaybackPrefs = null
        }
        applyViewerPreferences()
    }

    private fun sendViewerPreferences(prefs: ViewerPlaybackPrefs) {
        val patch = prefs.nextPatch() ?: return
        brain.postPlaybackPrefs(patch) { result ->
            if (prefs !== viewerPlaybackPrefs) return@postPlaybackPrefs
            val before = prefs.effectiveLanguages
            val usedLocale = prefs.deviceAudioConfirmed
            val reply = result.getOrNull()
            prefs.finish(patch, reply)
            if (reply != null && prefs.hasReply && patch.has(ViewerPlaybackPrefs.BLUR_FIELD)) {
                ViewerPlaybackPrefs.blurFallbackPrefKey(brain.viewer)?.let { key ->
                    if (prefs.isServerSupported(ViewerPlaybackPrefs.BLUR_FIELD)) {
                        preferences().edit().remove(key).apply()
                    } else {
                        preferences().edit().putBoolean(key, patch.optBoolean(ViewerPlaybackPrefs.BLUR_FIELD)).apply()
                    }
                }
            }
            if (before != prefs.effectiveLanguages || usedLocale != prefs.deviceAudioConfirmed) onPlaybackPolicyChanged()
            applyViewerPreferences()
            sendViewerPreferences(prefs)
        }
    }

    private fun adoptViewerPreferences(reply: JSONObject) {
        val prefs = viewerPlaybackPrefs ?: return
        val before = prefs.effectiveLanguages.takeIf { prefs.hasReply }
        prefs.adopt(reply)
        if (prefs.isServerSupported(ViewerPlaybackPrefs.BLUR_FIELD)) {
            ViewerPlaybackPrefs.blurFallbackPrefKey(brain.viewer)?.let { key ->
                if (preferences().contains(key)) {
                    preferences().edit().remove(key).apply()
                }
            }
        }
        if (before != null && before != prefs.effectiveLanguages) onPlaybackPolicyChanged()
        applyViewerPreferences()
    }

    private fun applyViewerPreferences() {
        val pb = loadPlaybackSettings()
        val sub = loadCaptionSettings()
        captionSettings = sub
        seekStepSecs = pb.seekStep.secs.toDouble()
        skipSegmentsMode = pb.skipSegments
        subtitles.setSettings(sub)
        playback.updateTrackPreferences(
            volumeLeveling = pb.volumeLeveling,
            audioLang = pb.audioLang,
            subtitleDefaultMode = sub.defaultMode,
            subtitleLang = sub.language,
        )
        playback.setForcedOverlayEnabled(sub.translateForeign)
        syncSettingsToEngine()
    }

    private fun loadNavSound(): NavSound =
        NavSound.fromWire(preferences().getString(PREF_NAV_SOUND, null)) ?: NavSound.DEFAULT

    private fun saveNavSound(sound: NavSound) {
        preferences().edit().putString(PREF_NAV_SOUND, sound.wire).apply()
    }

    /** Local copy of the household's Lights out (`null` = Off). */
    private fun loadLightsOut(): Int? =
        HouseholdPrefsSync.decodeStored(preferences().getInt(PREF_LIGHTS_OUT, EngineCommand.DEFAULT_LIGHTS_OUT_MINS))

    private fun saveLightsOut(mins: Int?) {
        preferences().edit().putInt(PREF_LIGHTS_OUT, HouseholdPrefsSync.encodeStored(mins)).apply()
    }

    private fun loadLightsOutRev(): Long = preferences().getLong(PREF_LIGHTS_OUT_REV, 0L)

    private fun saveLightsOutRev(rev: Long) {
        preferences().edit().putLong(PREF_LIGHTS_OUT_REV, rev).apply()
    }

    /**
     * A Brain value for Lights out (broadcast or reply). Applied only when it is not older than
     * the last accepted one; the engine gets just the one key, so nothing else moves.
     */
    private fun adoptHouseholdLightsOut(mins: Int?, rev: Long, fromEvent: Boolean = false) {
        if (fromEvent) {
            if (preferences().getBoolean(PREF_LIGHTS_OUT_PENDING, false)) return
            val unmigrated = rev == 0L &&
                !preferences().getBoolean(PREF_LIGHTS_OUT_SYNCED, false) &&
                loadLightsOut() != EngineCommand.DEFAULT_LIGHTS_OUT_MINS
            if (unmigrated) return
        }
        if (!HouseholdPrefsSync.shouldAdopt(rev, loadLightsOutRev())) return
        saveLightsOutRev(rev)
        if (mins == loadLightsOut()) return
        saveLightsOut(mins)
        engine?.setSettingsJson(HouseholdPrefsSync.engineSettingsJson(mins))
    }

    /**
     * The TV changed Lights out: keep it locally, then share it with the household. Until the
     * Brain confirms, it stays pending, so a reconnect shares it instead of overwriting it.
     */
    private fun setLightsOutFromTv(mins: Int?) {
        saveLightsOut(mins)
        preferences().edit().putBoolean(PREF_LIGHTS_OUT_PENDING, true).apply()
        postLocalLightsOut(mins, onlyIfDefault = false)
    }

    private fun postLocalLightsOut(mins: Int?, onlyIfDefault: Boolean) {
        brain.postHouseholdPrefs(mins, onlyIfDefault = onlyIfDefault) { result ->
            result.onSuccess {
                // A newer TV choice since this post keeps its own pending flag.
                if (loadLightsOut() == mins) preferences().edit().remove(PREF_LIGHTS_OUT_PENDING).apply()
                adoptHouseholdLightsOut(it.lightsOutMins, it.rev)
            }
        }
    }

    /**
     * On (re)connect: adopt the household's Lights out, or, when the Brain has never been told
     * one and this TV has its own, share it without overwriting a choice that lands first.
     */
    private fun syncHouseholdPrefs() {
        brain.getHouseholdPrefs { result ->
            result.onSuccess { reply ->
                preferences().edit().putBoolean(PREF_LIGHTS_OUT_SYNCED, true).apply()
                val local = loadLightsOut()
                val pending = preferences().getBoolean(PREF_LIGHTS_OUT_PENDING, false)
                when (HouseholdPrefsSync.reconnectAction(reply, local, pending)) {
                    HouseholdPrefsSync.ReconnectAction.SHARE_PENDING -> postLocalLightsOut(local, onlyIfDefault = false)
                    HouseholdPrefsSync.ReconnectAction.MIGRATE -> postLocalLightsOut(local, onlyIfDefault = true)
                    HouseholdPrefsSync.ReconnectAction.ADOPT -> {
                        if (pending) preferences().edit().remove(PREF_LIGHTS_OUT_PENDING).apply()
                        adoptHouseholdLightsOut(reply.lightsOutMins, reply.rev)
                    }
                }
            }.onFailure { Log.d(TAG, "Household prefs unavailable: ${it.message}") }
        }
    }

    private fun loadTrayHintUses(): Int =
        preferences().getInt(PREF_TRAY_HINT_USES, 0).coerceIn(0, TRAY_HINT_RETIRE_USES)

    private fun saveTrayHintUses(uses: Int) {
        preferences().edit().putInt(PREF_TRAY_HINT_USES, uses.coerceIn(0, TRAY_HINT_RETIRE_USES)).apply()
    }

    private fun buildSettingsJson(): String {
        val pb = loadPlaybackSettings()
        val sub = captionSettings
        val nav = loadNavSound()
        val status = lastBrainStatus
        val codecs = buildList {
            if (profile.supportsHevc) add("HEVC")
            if (profile.supportsAv1) add("AV1")
            if (currentEffectiveDolbyVision) add("DV")
            if (profile.supportsHdr10) add("HDR10")
        }.joinToString(" · ").ifEmpty { "H.264" }
        val maxRes = when {
            profile.maxHeight >= 4320 -> "8K"
            profile.maxHeight >= 2160 -> "4K"
            else -> "${profile.maxHeight}p"
        }
        brain.feedColumns = pb.posterSize.columns
        return JSONObject()
            .put("audio_output", pb.audioOutput.wire)
            .put("resolved_audio_output", profile.audioOutput.wire)
            .put("volume_leveling", pb.volumeLeveling)
            .put("audio_lang", pb.audioLang.wire)
            .put("nav_sound", nav.wire)
            .put("seek_step_secs", pb.seekStep.secs)
            .put("instant_trailer", pb.instantTrailer)
            .put("trailer_sound", pb.trailerSound)
            .put("auto_play_next", pb.autoPlayNext)
            .put("skip_segments", pb.skipSegments.wire)
            .put("match_frame_rate", pb.matchFrameRate)
            .put("frame_rate_delay_secs", pb.frameRateDelaySecs)
            .put("audio_delay_ms", pb.audioDelayMs)
            .put("owned_only", pb.ownedOnly)
            .put("chapters_enabled", pb.chaptersEnabled)
            .put("default_felt", pb.defaultFelt.wire)
            .put("adaptive_color", pb.adaptiveColor)
            .put("poster_size", pb.posterSize.wire)
            .put("library_sort", currentLibrarySort.wire)
            .put("hide_watched", pb.hideWatched)
            .put("blur_unwatched_episodes", pb.blurUnwatchedEpisodes)
            .put("reduced_motion", pb.reducedMotion)
            .put("tray_hint_uses", loadTrayHintUses())
            .put("wrestling_enabled", wrestlingEnabled)
            .put("lights_out_mins", loadLightsOut() ?: JSONObject.NULL)
            .put("sub_default", sub.defaultMode.wire)
            .put("sub_lang", sub.language.wire)
            .put("sub_style", sub.style.wire)
            .put("sub_color", sub.color.wire)
            .put("sub_opacity", sub.opacity.wire)
            .put("sub_size", sub.size.wire)
            .put("sub_position", sub.position.wire)
            .put("sub_stream_styling", sub.streamStyling.wire)
            .put("sub_speaker_sfx", sub.speakerSfxStyling)
            .put("translate_foreign", sub.translateForeign)
            .put("brain_url", brainUrl)
            .put("brain_source", brainSourceDisplayWire(brainSource))
            .apply {
                if (status != null) {
                    put("brain_reachable", status.reachable)
                    put("brain_socket_open", status.socketOpen)
                    put("brain_error", status.error.orEmpty())
                }
            }
            .put("device_name", profile.name)
            .put("device_model", profile.model)
            .put("device_id", profile.deviceId)
            .put("max_resolution", maxRes)
            .put("max_bitrate_mbps", profile.maxBitrateMbps)
            .put("codecs", codecs)
            .put("app_version", BuildConfig.VERSION_NAME)
            .toString()
    }

    private fun syncSettingsToEngine(target: EngineLink? = engine) {
        val saved = captionSettings
        target?.setSubtitleSettings(saved.style.wire, saved.size.wire, saved.streamStyling.wire)
        target?.setNavSound(loadNavSound().wire)
        target?.setSettingsJson(buildSettingsJson())
        target?.setBrainUpdateJson(brainUpdateJson)
        target?.setServiceStatusJson(serviceStatusJson)
    }

    /** One check per verified (re)connect, coalesced, and well after the first home is on screen. */
    private fun scheduleBrainUpdateCheck() {
        main.removeCallbacks(brainUpdateCheck)
        main.postDelayed(brainUpdateCheck, BrainUpdateCheck.DELAY_MS)
    }

    /**
     * `--es brain_url` / `--es audio_output` on the launch intent, for debug builds only. The
     * activity is exported, so any app on the TV could send them; a release build ignores
     * every extra that would change a setting and is provisioned over ADB through
     * [ProvisioningReceiver] instead.
     */
    private fun applyIntentExtras(intent: Intent?) {
        intent ?: return
        val parsed = Provisioning.parse(intent)
        if (parsed is Provisioning.Parsed.Invalid && parsed.error == Provisioning.NOTHING_TO_PROVISION) return
        if (!launchExtrasAllowed()) {
            Log.w(TAG, "Ignoring launch extras in a release build; provision over ADB with ${ProvisioningReceiver.ACTION_PROVISION}")
            val keys = (parsed as? Provisioning.Parsed.Valid)?.request?.keys
            VelvetStateLog.emit("launch_extras_ignored", "extras" to keys?.let { JSONArray(it) })
            return
        }
        when (parsed) {
            is Provisioning.Parsed.Invalid -> Log.w(TAG, "Ignoring launch extras: ${parsed.message}")
            // The caller re-reads preferences straight after, so an in-memory apply is enough.
            is Provisioning.Parsed.Valid -> Provisioning.save(preferences(), parsed.request, durable = false)
        }
    }

    private fun provisionSeq(): Long = preferences().getLong(PREF_PROVISION_SEQ, 0L)

    /** Applies whatever [ProvisioningReceiver] saved since this activity last looked. */
    private fun catchUpWithProvisioning() {
        val seq = provisionSeq()
        if (seq == seenProvisionSeq) return
        seenProvisionSeq = seq
        syncSavedSettings()
    }

    /**
     * Re-reads the saved brain and audio output after launch extras or provisioning changed
     * them. A different audio output rebuilds the activity, since the player is set up for one.
     */
    private fun syncSavedSettings() {
        if (recreating) return
        val nextOverride = AudioOutput.fromWire(savedAudioOverride())?.wire
        if (nextOverride != appliedAudioOverride) {
            appliedAudioOverride = nextOverride
            cachedAudioRoute = if (DeviceProfiles.usesAutoAudioProbe(Build.MODEL.orEmpty(), nextOverride)) {
                probeAudioRouteIfAuto()
            } else {
                null
            }
            if (buildProfile().audioOutput != profile.audioOutput) {
                recreating = true
                recreate()
                return
            }
            // Same resolved output (e.g. stereo_pcm -> auto on stereo TV, or auto(earc) -> hdmi_earc):
            // reconcile hotplug listeners, state log, and Settings UI without recreating.
            if (started) updateAudioHotplugRegistration()
            emitAudioRouteResolved(profile.audioOutput, cachedAudioRoute)
            syncSettingsToEngine()
        }
        val choice = readBrainChoice()
        brainSource = choice.source
        brainName = choice.name
        brainId = choice.id
        // An explicit brain always wins over whatever discovery is doing.
        if (!brainSource.mayDiscover) stopBrainDiscovery()
        if (choice.url != brainUrl) {
            switchBrain(choice.url)
        } else if (started && preferences().getBoolean(PREF_BRAIN_REPIN, false)) {
            connect() // ADB re-provisioned the same address: retry it with the pin released
        } else if (brainFailed) {
            startBrainDiscovery() // `brain_url auto` on a brain that is not answering
        }
    }

    private data class BrainChoice(
        val url: String,
        val source: BrainSource,
        val name: String?,
        val id: String?,
    )

    private fun readBrainChoice(): BrainChoice {
        val prefs = preferences()
        val saved = prefs.getString(PREF_BRAIN_URL, null)
        return BrainChoice(
            url = saved ?: BrainUrls.normalize(defaultBrainUrl()).orEmpty(),
            source = BrainSource.of(saved, prefs.getString(PREF_BRAIN_SOURCE, null)),
            name = prefs.getString(PREF_BRAIN_NAME, null),
            id = prefs.getString(PREF_BRAIN_ID, null),
        )
    }

    private fun buildProfile(): VelvetDeviceProfile {
        val prefs = preferences()
        val deviceId = prefs.getString(PREF_DEVICE_ID, null) ?: run {
            val slug = Build.DEVICE.lowercase().filter { it.isLetterOrDigit() }.ifEmpty { "tv" }
            "$slug-${UUID.randomUUID().toString().take(8)}".also {
                prefs.edit().putString(PREF_DEVICE_ID, it).apply()
            }
        }
        return DeviceProfiles.resolve(
            Build.MODEL.orEmpty(), Build.DEVICE.orEmpty(), deviceId, ::probeCodecs,
            prefs.getString(PREF_AUDIO_OUTPUT, null),
            audioCapabilities = { cachedAudioRoute },
            displayModes = ::probeDisplayModes,
            displayHdr = ::probeDisplayHdr,
        )
    }

    private fun savedAudioOverride(): String? = preferences().getString(PREF_AUDIO_OUTPUT, null)

    private fun probeAudioRouteIfAuto(): AudioRouteCapabilities? {
        if (!DeviceProfiles.usesAutoAudioProbe(Build.MODEL.orEmpty(), savedAudioOverride())) {
            return null
        }
        val startedAt = SystemClock.elapsedRealtime()
        val probed = runCatching { audioRouteProbe(this) }.getOrNull()
        Log.i(BOOT_TAG, "audio route probe +${SystemClock.elapsedRealtime() - startedAt}ms")
        return probed
    }

    private fun emitAudioRouteResolved(resolved: AudioOutput, caps: AudioRouteCapabilities?) {
        val model = Build.MODEL.orEmpty()
        val override = AudioOutput.fromWire(savedAudioOverride())
        val source = when {
            override != null -> "override"
            model.equals("AFTDCT31", ignoreCase = true) -> "preset"
            caps != null -> "probed"
            else -> "default"
        }
        VelvetStateLog.emit(
            "audio_route_resolved",
            "resolved" to resolved.wire,
            "source" to source,
            "routed" to caps?.routedSinks?.let { sinks -> JSONArray(sinks.map { it.kind.name.lowercase() }) },
            "connected" to caps?.connectedSinks?.let { sinks -> JSONArray(sinks.map { it.kind.name.lowercase() }) },
            "surround_untrusted" to (caps?.surroundSettingUntrusted ?: false),
            "sdk" to Build.VERSION.SDK_INT,
        )
    }

    private fun updateAudioHotplugRegistration() {
        val shouldListen = DeviceProfiles.usesAutoAudioProbe(Build.MODEL.orEmpty(), savedAudioOverride())
        if (!shouldListen) {
            stopAudioHotplugMonitoring()
            return
        }
        if (audioHotplugHandle == null) {
            audioHotplugHandle = AudioRouteProbe.registerHotplugListener(this, main) {
                scheduleProfileRefresh()
            }
        }
    }

    private fun stopAudioHotplugMonitoring() {
        audioHotplugHandle?.unregister()
        audioHotplugHandle = null
    }

    /** Hears a TV or AVR waking, sleeping or being swapped, which can change every HDR flag. */
    private fun startDisplayMonitoring() {
        if (displayListener != null) return
        val listener = object : DisplayManager.DisplayListener {
            override fun onDisplayAdded(displayId: Int) = Unit
            override fun onDisplayRemoved(displayId: Int) = Unit
            override fun onDisplayChanged(displayId: Int) {
                if (displayId == Display.DEFAULT_DISPLAY) scheduleProfileRefresh()
            }
        }
        getSystemService(DisplayManager::class.java)?.registerDisplayListener(listener, main) ?: return
        displayListener = listener
    }

    /** Stops every hotplug listener and drops a refresh still waiting; [onStart] probes afresh. */
    private fun stopProfileMonitoring() {
        main.removeCallbacks(debouncedProfileRefresh)
        pendingProfileRefresh = false
        stopAudioHotplugMonitoring()
        displayListener?.let { getSystemService(DisplayManager::class.java)?.unregisterDisplayListener(it) }
        displayListener = null
    }

    private fun isProfileRefreshDeferred(): Boolean =
        playback.mode != VelvetPlaybackController.Mode.IDLE || playPending || pendingPreparedAttach != null

    private fun scheduleProfileRefresh() {
        if (!started || recreating || isDestroyed) return
        if (isProfileRefreshDeferred()) {
            // Remember dirty state even if playback stops before the debounce timer fires.
            pendingProfileRefresh = true
        }
        main.removeCallbacks(debouncedProfileRefresh)
        main.postDelayed(debouncedProfileRefresh, AUDIO_ROUTE_DEBOUNCE_MS)
    }

    private fun handleDebouncedProfileRefresh() {
        if (!started || recreating || isDestroyed) return
        if (isProfileRefreshDeferred()) {
            // Defer hotplug flips during active playback or an adopted Play request so HDMI mode
            // switches (e.g. matchFrameRate) never wipe manual audio tracks, trigger a mid-stream
            // ExoPlayer rebind, or strand an in-flight play resolution.
            pendingProfileRefresh = true
            return
        }
        pendingProfileRefresh = false
        refreshProfileLive(probeAudio = true)
    }

    /** Rebuilds the profile from the live display and, with [probeAudio], the live audio route. */
    private fun refreshProfileLive(probeAudio: Boolean) {
        if (recreating || isDestroyed) return
        if (probeAudio) cachedAudioRoute = probeAudioRouteIfAuto()
        if (applyProfile(buildProfile())) syncSettingsToEngine()
    }

    /**
     * Adopts [next] and re-registers with Brain when anything in it changed; returns whether it
     * did. The caller syncs Settings to the engine.
     */
    private fun applyProfile(next: VelvetDeviceProfile): Boolean {
        val previous = profile
        if (next == previous) return false
        profile = next
        brain.updateProfile(next)
        // Anything resolved ahead of time was ranked for the old profile.
        if (pendingPreparedAttach == null) clearPreparedPlay()
        playbackQueue?.forgetPreResolved()
        if (next.audioOutput != previous.audioOutput) {
            updateFallback {
                it.copy(deviceLine = "${next.name} · ${next.model} · ${next.audioOutput.label} · ${next.deviceId}")
            }
            playback.updateTrackPreferences(audioOutput = next.audioOutput)
            emitAudioRouteResolved(next.audioOutput, cachedAudioRoute)
        }
        return true
    }

    private fun profileDisplay(): Display? =
        getSystemService(DisplayManager::class.java)?.getDisplay(Display.DEFAULT_DISPLAY)

    private fun probeDisplayModes(): List<DisplayResolution> {
        val display = profileDisplay() ?: return emptyList()
        // A TV can expose a 4K mode even when its UI runs at 1080p.
        val supportedModes = display.supportedModes.orEmpty()
        val activeMode = try {
            display.mode
        } catch (_: IllegalStateException) {
            // Android can fail to look up the active mode ID. The advertised modes still help.
            null
        }
        return buildList {
            for (mode in supportedModes) add(DisplayResolution(mode.physicalWidth, mode.physicalHeight))
            if (activeMode != null) add(DisplayResolution(activeMode.physicalWidth, activeMode.physicalHeight))
        }
    }

    private fun syncDisplayCadence(snapshot: VelvetPlaybackController.Snapshot) {
        if (!started || !matchFrameRate || snapshot.mode != VelvetPlaybackController.Mode.MEDIA) {
            restoreDisplayMode()
            return
        }
        // Keep the current request during a fallback lookup or before a successor's format is
        // known, avoiding a round trip through the UI mode between sources with the same fps.
        // Wait until the first frame is visible so HDMI preferredDisplayModeId changes never
        // interrupt Fire OS 7 surface/decoder setup mid-prepare().
        if (!resumed || snapshot.session == null || !snapshot.videoVisible) return
        val fps = playback.mediaFrameRate
        if (fps <= 0f) {
            if (snapshot.videoVisible) restoreDisplayMode()
            return
        }
        if (fps == cadenceFrameRate) return

        val display = engineView?.display ?: profileDisplay() ?: return
        val active = try {
            display.mode
        } catch (_: IllegalStateException) {
            return
        }
        fun Display.Mode.cadenceMode() =
            DisplayFrameRateMatcher.Mode(modeId, physicalWidth, physicalHeight, refreshRate)
        val target = DisplayFrameRateMatcher.match(
            active.cadenceMode(), display.supportedModes.orEmpty().map { it.cadenceMode() }, fps,
        )
        if (target == null) {
            restoreDisplayMode()
        } else {
            val attrs = window.attributes
            if (target.id != active.modeId || originalDisplayModeId != null) {
                if (target.id != attrs.preferredDisplayModeId) {
                    if (originalDisplayModeId == null) originalDisplayModeId = attrs.preferredDisplayModeId
                    playback.onDisplayModeSwitchRequested(
                        if (target.id != active.modeId) frameRateDelaySecs else 0,
                    )
                    attrs.preferredDisplayModeId = target.id
                    window.attributes = attrs
                }
            }
        }
        cadenceFrameRate = fps
    }

    private fun restoreDisplayMode() {
        cadenceFrameRate = 0f
        val previous = originalDisplayModeId ?: return
        originalDisplayModeId = null
        val attrs = window.attributes
        if (attrs.preferredDisplayModeId == previous) return
        playback.onDisplayModeSwitchRequested()
        attrs.preferredDisplayModeId = previous
        window.attributes = attrs
    }

    /** HDR formats the attached display takes in any mode, or null when Android cannot say. */
    private fun probeDisplayHdr(): DisplayHdrSupport? {
        val display = profileDisplay() ?: return null
        // Null also covers forced SDR on Android 16, so raw mode types must not fill in for it.
        @Suppress("DEPRECATION")
        val enabled = try {
            display.hdrCapabilities?.supportedHdrTypes?.toSet()
        } catch (_: IllegalStateException) {
            // Android can consult the active mode when reading HDR capabilities.
            null
        } ?: return null
        val types = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            // hdrCapabilities covers only the active mode here, and a 4K HDR TV can run its UI in
            // 1080p SDR. Modes list raw types, so leave out what the user turned off: whatever the
            // active mode supports but hdrCapabilities dropped.
            runCatching {
                val userDisabled = display.mode.supportedHdrTypes.toSet() - enabled
                enabled + display.supportedModes.flatMap { it.supportedHdrTypes.asList() } - userDisabled
            }.getOrDefault(enabled)
        } else {
            enabled
        }
        return DisplayHdrSupport(
            hdr10 = Display.HdrCapabilities.HDR_TYPE_HDR10 in types,
            dolbyVision = Display.HdrCapabilities.HDR_TYPE_DOLBY_VISION in types,
        )
    }

    private fun probeCodecs(): CodecSupport {
        val hdr = probeDisplayHdr()
        // Cache decoder support only. Moving an HDMI box or stick between TVs can change both HDR flags.
        val decoders = probeDecoderSupport()
        return decoders.copy(
            hdr10 = hdr?.hdr10 == true,
            dolbyVision = decoders.dolbyVision && hdr?.dolbyVision == true,
        )
    }

    private fun readDolbyVisionDecoder(): Boolean = DeviceProfiles.hasDolbyVisionDecoder(
        Build.MODEL.orEmpty(), Build.DEVICE.orEmpty(),
    ) { probeDecoderSupport().dolbyVision }

    private fun probeDecoderSupport(): CodecSupport {
        val prefs = preferences()
        val fp = Build.FINGERPRINT.orEmpty()
        if (fp.isNotEmpty() && prefs.getString(PREF_CODEC_CACHE_FP, null) == fp) {
            val cachedMask = prefs.getInt(PREF_CODEC_CACHE_MASK, -1)
            if (cachedMask >= 0) {
                val decoded = DeviceProfiles.decodeCodecSupport(cachedMask)
                if (decoded.mpeg4 != null) return decoded
                // Legacy 5-bit mask predates MPEG-4 probing: keep the cached decoder flags,
                // probe MPEG-4 once, and rewrite the persisted mask so warm boots stay cache-only.
                val upgraded = decoded.copy(mpeg4 = DeviceProfiles.probeMpeg4Decoder())
                prefs.edit()
                    .putInt(PREF_CODEC_CACHE_MASK, DeviceProfiles.encodeCodecSupport(upgraded))
                    .apply()
                return upgraded
            }
        }
        val decoders = runCatching {
            MediaCodecList(MediaCodecList.REGULAR_CODECS).codecInfos.filterNot { it.isEncoder }
        }.getOrDefault(emptyList())
        val types = runCatching {
            decoders
                .flatMap { it.supportedTypes.asList() }
                .map { it.lowercase() }
                .toSet()
        }.getOrDefault(emptySet())
        // Hi10P hardware decoding requires explicit API 29+ `isHardwareAccelerated` confirmation;
        // on API < 29 or software wrappers default to false so Goose v2 vetoes unplayable Hi10P.
        val hi10pHw = Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q && runCatching {
            decoders.any { info ->
                if (!info.isHardwareAccelerated || info.isSoftwareOnly) {
                    false
                } else {
                    val avcType = info.supportedTypes.firstOrNull {
                        it.equals(MediaFormat.MIMETYPE_VIDEO_AVC, ignoreCase = true)
                    }
                    if (avcType == null) {
                        false
                    } else {
                        runCatching {
                            info.getCapabilitiesForType(avcType).profileLevels.any {
                                it.profile == MediaCodecInfo.CodecProfileLevel.AVCProfileHigh10
                            }
                        }.getOrDefault(false)
                    }
                }
            }
        }.getOrDefault(false)
        val probed = CodecSupport(
            hevc = MediaFormat.MIMETYPE_VIDEO_HEVC in types,
            av1 = "video/av01" in types,
            dolbyVision = "video/dolby-vision" in types,
            hdr10 = false,
            hi10pHw = hi10pHw,
            mpeg4 = "video/mp4v-es" in types,
        )
        if (fp.isNotEmpty()) {
            prefs.edit()
                .putString(PREF_CODEC_CACHE_FP, fp)
                .putInt(PREF_CODEC_CACHE_MASK, DeviceProfiles.encodeCodecSupport(probed))
                .apply()
        }
        return probed
    }

    private fun buildViews(initialCaptions: CaptionSettings): AspectRatioFrameLayout {
        root = FrameLayout(this)
        val videoFrame = AspectRatioFrameLayout(this)
        videoFrame.resizeMode = AspectRatioFrameLayout.RESIZE_MODE_FIT
        // Keep the video SurfaceView GONE while idle so SurfaceFlinger only composites one surface.
        val videoSurface = SurfaceView(this).apply { visibility = View.GONE }
        videoFrame.addView(videoSurface, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        root.addView(videoFrame, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT, Gravity.CENTER))

        subtitles = VelvetSubtitleView(this)
        subtitles.setSettings(initialCaptions)
        subtitles.setSafeRect(CaptionSafeRect.restingFor(initialCaptions.position), animate = false)
        root.addView(subtitles, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))

        notice = TextView(this)
        notice.setTextColor(Color.parseColor("#F2EFEA"))
        notice.setTextSize(TypedValue.COMPLEX_UNIT_PX, resources.displayMetrics.heightPixels / 1080f * 24)
        notice.background = GradientDrawable().apply {
            setColor(Color.parseColor("#F2131110"))
            setStroke(2, Color.parseColor("#38F2EFEA"))
            cornerRadius = 999f
        }
        val pad = (resources.displayMetrics.heightPixels / 1080f * 20f).toInt()
        notice.setPadding(pad * 2, pad, pad * 2, pad)
        notice.visibility = View.GONE
        root.addView(
            notice,
            FrameLayout.LayoutParams(WRAP_CONTENT, WRAP_CONTENT, Gravity.TOP or Gravity.CENTER_HORIZONTAL)
                .apply { topMargin = resources.displayMetrics.heightPixels / 20 },
        )
        return videoFrame
    }

    /** Surfaces sit right above the video; subtitles and notices stay on top of both. */
    private fun attachEngine(initialCaptions: CaptionSettings) {
        val view = VelvetEngineView(this, this)
        syncSettingsToEngine(view)
        engine = view
        engineView = view
        root.addView(view, 1, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
    }

    private fun attachFallback(reason: String) {
        val view = VelvetFallbackView(this, reason)
        fallback = view
        root.addView(view, 1, FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT))
        fallbackState = fallbackState.copy(
            deviceLine = "${profile.name} · ${profile.model} · ${profile.audioOutput.label} · ${profile.deviceId}",
        )
        updateFallback { it.copy(brainUrl = brainUrl) }
    }

    private fun updateFallback(change: (VelvetFallbackView.State) -> VelvetFallbackView.State) {
        val view = fallback ?: return
        fallbackState = change(fallbackState)
        view.state = fallbackState
    }

    private fun hideSystemBars() {
        @Suppress("DEPRECATION")
        window.decorView.systemUiVisibility = View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY or
            View.SYSTEM_UI_FLAG_FULLSCREEN or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION or
            View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION or
            View.SYSTEM_UI_FLAG_LAYOUT_STABLE
    }

    private fun resetHistoryInFlight() {
        historyGeneration++
        progressGate.clear()
        if (inFlightHistoryRemovals.isNotEmpty()) {
            val cancelled = inFlightHistoryRemovals.values.toList()
            inFlightHistoryRemovals.clear()
            for (mediaId in cancelled) {
                engine?.setHistoryActionJson(EnginePayloads.historyRemoveFailure(mediaId))
            }
        }
    }

    private fun interruptPendingDiscovery() {
        discoveryCheckGeneration++
        fullDiscoveryInFlight = false
        catalogDiscoveryGeneration++
        cancelAddonWarmRetry()
        if (animeDiscoveryPending) {
            animeDiscoveryPending = false
            animeDiscoveryInterrupted = true
        }
    }

    /**
     * True when [url] is the Brain address the TV's own dialog saved, so the player's HTTP
     * stack ([PlaybackHttp]) holds it to the manual address policy too. Read from prefs (safe
     * off the main thread) so player and chapter threads see the same answer [connect] used.
     */
    private fun isManualBrain(url: String): Boolean {
        val prefs = preferences()
        return prefs.getBoolean(PREF_BRAIN_MANUAL, false) &&
            prefs.getString(PREF_BRAIN_URL, null) == url &&
            BrainSource.of(url, prefs.getString(PREF_BRAIN_SOURCE, null)) == BrainSource.EXPLICIT
    }

    private fun connect() {
        releasePins()
        // brain.start() bumps the client epoch and drops prior callbacks (including postProgress
        // onFinally), so clear any gated history actions before reconnecting.
        resetHistoryInFlight()
        interruptPendingDiscovery()
        if (artworkBase != brainUrl) {
            artworkBase = brainUrl
            artwork.reset(brainUrl)
            // A different Brain: never carry the previous Brain's release notice across.
            main.removeCallbacks(brainUpdateCheck)
            clearServices()
            brainUpdateJson = ""
            engine?.setBrainUpdateJson(brainUpdateJson)
        }
        updateFallback { it.copy(brainUrl = brainUrl) }
        brainReachable = false
        brainFailed = false
        lookingNoticeShown = false
        val prefs = preferences()
        val manualGuard = if (brainSource == BrainSource.EXPLICIT && prefs.getBoolean(PREF_BRAIN_MANUAL, false)) {
            ManualBrainDns.forBrain(brainUrl, brainHostResolver)
        } else {
            null
        }
        // The key the address dialog verified, saved with the address: the only one this
        // session may pin if the TV trusts nothing yet.
        val manualPin = if (manualGuard != null) prefs.getString(PREF_BRAIN_MANUAL_PIN, null) else null
        brain.start(
            brainUrl,
            allowRepin = prefs.getBoolean(PREF_BRAIN_REPIN, false),
            manualGuard = manualGuard,
            manualPin = manualPin,
        )
        // Discovery waits for onBrainVerified(): the API is closed until the P-256 identity checks out.
        // A TV that was never pointed anywhere starts looking at once; the brain it is
        // trying may still answer first, and then the scan just stops.
        if (brainSource == BrainSource.DEFAULT) startBrainDiscovery()
    }

    private fun cancelAddonWarmRetry() {
        main.removeCallbacks(addonWarmRetry)
        addonWarmRetriesLeft = 0
    }

    /**
     * On a cold start the Brain answers without the shelves of addons it has not read yet and says
     * so. Ask again a few times; whatever ends this viewer's session ends the retries too.
     */
    private fun retryWhileAddonsWarm(warming: Boolean) {
        main.removeCallbacks(addonWarmRetry)
        if (!warming || !started || addonWarmRetriesLeft <= 0) return
        addonWarmRetriesLeft--
        main.postDelayed(addonWarmRetry, ADDON_WARM_RETRY_MS)
    }

    /**
     * Something was watched, so a smart playlist may have run empty or have something for the first
     * time. Nothing else of the catalog goes by that, and no answer changes nothing. One read does for
     * all that wait for the same progress.
     */
    private fun refreshLibraryShelves() {
        val owner = brain.viewer
        val generation = ++libraryShelvesRefreshGeneration
        progressGate.runAfterAllProgress {
            if (generation != libraryShelvesRefreshGeneration || owner !== brain.viewer || isDestroyed) return@runAfterAllProgress
            // A whole catalog on its way may have been put together before. This read takes its place,
            // so it has to bring all of it too, and like a retry it replaces the one on screen in one step.
            loadDiscovery(warmRetry = fullDiscoveryInFlight, afterWatching = !fullDiscoveryInFlight)
        }
    }

    /** The catalog on screen with the Library of [catalog], or null when that is not all that changed. */
    private fun withLibraryOf(catalog: JSONObject): String? {
        val before = baseDiscoveryRaw?.takeIf { discoveryLoaded && !animeDiscoveryPending && !animeDiscoveryInterrupted }
        val shown = lastDiscoveryJson
        if (before == null || shown == null) return null
        if (JSONObject(before).optJSONArray("categories")?.toString() != catalog.optJSONArray("categories")?.toString()) return null
        return JSONObject(shown).put("library", catalog.optJSONObject("library")).toString()
    }

    private fun loadDiscovery(warmRetry: Boolean = false, afterWatching: Boolean = false) {
        if (!warmRetry && !afterWatching) {
            main.removeCallbacks(addonWarmRetry)
            addonWarmRetriesLeft = ADDON_WARM_RETRIES
        }
        val checkGen = ++discoveryCheckGeneration
        fullDiscoveryInFlight = !afterWatching
        brain.fetchDiscovery { result ->
            if (checkGen != discoveryCheckGeneration) return@fetchDiscovery
            fullDiscoveryInFlight = false
            result.onSuccess { (raw, catalog) ->
                if (catalog.optJSONArray("categories") == null) return@onSuccess
                val library = catalog.optJSONObject("library")
                hybridLibrary = library?.optBoolean("enabled") == true && !library.optBoolean("library_only")
                syncEpisodeFilter(preferences().getBoolean(PREF_OWNED_ONLY, false))
                retryWhileAddonsWarm(catalog.optBoolean("addon_catalogs_warming"))
                // A reconnect re-checks the catalog (TMDb may have been added or removed, which
                // decides the Studios / Networks tabs) but leaves an unchanged one alone, so the
                // promoted tabs never flicker and any in-flight/retrying Anime discovery merge
                // keeps its generation intact.
                if (discoveryLoaded && raw == baseDiscoveryRaw) {
                    // Explicit reconnect (`connect()`) drops in-flight callbacks and scheduled
                    // retries; restart the anime merge only if `connect()` interrupted it.
                    if (animeDiscoveryInterrupted) {
                        animeDiscoveryInterrupted = false
                        fetchAndMergeAnimeDiscovery(catalogDiscoveryGeneration, catalog, allowRetry = true)
                    }
                    return@onSuccess
                }
                if (afterWatching) {
                    withLibraryOf(catalog)?.let {
                        baseDiscoveryRaw = raw
                        publishDiscovery(it, afterWatching = true)
                        return@onSuccess
                    }
                }
                val gen = ++catalogDiscoveryGeneration
                discoveryLoaded = true
                baseDiscoveryRaw = raw
                animeDiscoveryPending = false
                animeDiscoveryInterrupted = false
                // The viewer may be browsing the merged Anime tabs by now: a retry replaces them
                // in one step, never with the base catalog in between.
                val replaceAtOnce = (warmRetry || afterWatching) && lastDiscoveryJson != null
                if (!replaceAtOnce) publishDiscovery(raw)
                // Additive anime-native discovery catalog: merges This Season, real Genres,
                // Studios, and Films when the Brain exposes `/api/v1/anime/discovery`.
                fetchAndMergeAnimeDiscovery(
                    gen,
                    catalog,
                    allowRetry = true,
                    unmerged = raw.takeIf { replaceAtOnce },
                )
            }.onFailure {
                Log.w(TAG, "Discovery unavailable: ${it.message}")
                // It may have taken the place of a load or retry that was still under way.
                if (warmRetry || afterWatching) retryWhileAddonsWarm(true)
            }
        }
    }

    private fun fetchAndMergeAnimeDiscovery(
        gen: Int,
        catalog: JSONObject,
        allowRetry: Boolean,
        /** The base catalog when it is not published yet: what to show if there is nothing to merge. */
        unmerged: String? = null,
    ) {
        animeDiscoveryPending = true
        brain.fetchAnimeDiscovery { animeResult ->
            if (isDestroyed || gen != catalogDiscoveryGeneration) return@fetchAnimeDiscovery
            animeResult.onSuccess { animeCatalog ->
                if (animeCatalog.optBoolean("addon_catalogs_warming")) retryWhileAddonsWarm(true)
                val animeCats = animeCatalog.optJSONArray("categories")
                if (animeCats == null || animeCats.length() == 0) unmerged?.let(::publishDiscovery)
                if (animeCats == null) {
                    animeDiscoveryPending = false
                    return@onSuccess
                }
                if (animeCats.length() == 0) {
                    // On a cold DB, Brain returns empty while kicking off a background `airing`
                    // warm; schedule one bounded retry so This Season / Studios promote cleanly.
                    if (allowRetry) {
                        main.postDelayed(
                            {
                                if (!isDestroyed && gen == catalogDiscoveryGeneration) {
                                    fetchAndMergeAnimeDiscovery(gen, catalog, allowRetry = false)
                                }
                            },
                            4_000L,
                        )
                    } else {
                        animeDiscoveryPending = false
                    }
                    return@onSuccess
                }
                animeDiscoveryPending = false
                publishDiscovery(AnimeDiscovery.mergeDiscovery(catalog, animeCats).toString())
            }.onFailure {
                animeDiscoveryPending = false
                unmerged?.let(::publishDiscovery)
            }
        }
    }

    /** Hands the engine [catalogJson], plus the Wrestling categories only while the section is on. */
    private fun publishDiscovery(catalogJson: String, afterWatching: Boolean = false) {
        lastDiscoveryJson = catalogJson
        val merged = WrestlingSync.mergeDiscovery(catalogJson, if (wrestlingEnabled) wrestlingCategories else null)
        if (afterWatching) engine?.setDiscoveryAfterWatching(merged) else engine?.setDiscoveryJson(merged)
    }

    /** `GET /api/v1/wrestling/discovery`, only ever while the section is on. */
    private fun fetchWrestlingDiscovery() {
        if (!wrestlingEnabled) return
        val gen = ++wrestlingDiscoveryGeneration
        brain.fetchWrestlingDiscovery { result ->
            if (isDestroyed || gen != wrestlingDiscoveryGeneration || !wrestlingEnabled) return@fetchWrestlingDiscovery
            result.onSuccess { catalog ->
                wrestlingCategories = catalog.optJSONArray("categories")
                lastDiscoveryJson?.let { publishDiscovery(it) }
            }.onFailure { Log.d(TAG, "Wrestling discovery unavailable: ${it.message}") }
        }
    }

    private fun loadWrestlingEnabled(): Boolean = preferences().getBoolean(PREF_WRESTLING_ENABLED, false)

    /**
     * A Brain value for the Wrestling flag (reply or broadcast), applied unless older than the
     * last accepted one. Turning it off drops the categories at once; Home is refetched so the
     * Continue Wrestling rail follows.
     */
    private fun adoptWrestlingEnabled(enabled: Boolean, rev: Long) {
        if (!WrestlingSync.shouldAdopt(rev, wrestlingRev)) return
        wrestlingRev = rev
        val changed = enabled != wrestlingEnabled
        wrestlingEnabled = enabled
        preferences().edit().putBoolean(PREF_WRESTLING_ENABLED, enabled).apply()
        engine?.setSettingsJson(WrestlingSync.engineSettingsJson(enabled))
        if (!changed) {
            if (enabled && wrestlingCategories == null) fetchWrestlingDiscovery()
            return
        }
        wrestlingDiscoveryGeneration++
        wrestlingCategories = null
        lastDiscoveryJson?.let { publishDiscovery(it) }
        if (WrestlingSync.dropsSearchOnChange(wasEnabled = !enabled, enabled = enabled)) {
            // Stale Wrestling hits and promotion hops vanish at once, not on the next query.
            searchResults = null
            searchEntities = null
            publishHome()
        }
        if (enabled) fetchWrestlingDiscovery()
        brain.refreshHome()
    }

    /** Settings › System › Wrestling. The Brain owns the flag; on failure the TV shows the real one. */
    private fun setWrestlingEnabledFromTv(enabled: Boolean) {
        brain.postWrestlingSettings(enabled) { result ->
            if (isDestroyed) return@postWrestlingSettings
            result.onSuccess { adoptWrestlingEnabled(it.enabled, it.rev) }.onFailure {
                engine?.setSettingsJson(WrestlingSync.engineSettingsJson(wrestlingEnabled))
                showNotice("Couldn't change Wrestling")
            }
        }
    }

    private fun syncWrestlingSettings() {
        brain.getWrestlingSettings { result ->
            if (isDestroyed) return@getWrestlingSettings
            result.onSuccess { adoptWrestlingEnabled(it.enabled, it.rev) }
                .onFailure { Log.d(TAG, "Wrestling settings unavailable: ${it.message}") }
        }
    }

    override fun onViewerLeaving() {
        clearServices()
        select.reset()
        stopEverything()
        clearPlaybackQueueOverlay()
        resetSubtitleSync()
        externalSubGeneration++
        lastTrackCatalog = null
        lastPushedTracksJson = ""
        yielded.clear()
        originalTimingFiles.clear()
        videoFill = VideoFitMemory()
        forcedWatchedSession = null
        lastPushedMediaKey = ""
        lastDeviceStateKey = ""
        trackNote = null
        trackNoteUntil = 0L
        hideNotice.run()
        viewerPlaybackPrefs = null
        radarHomePending = false
        homeText = null
        homeLive = false
        home = null
        searchResults = null
        searchEntities = null
        pendingInitialArtPlan = null
        sources = null
        inFlightFeed = null
        remoteWatchStates.clear()
        clipIds.clear()
        mediaIndex.clear()
        browsedItems.clear()
        recentSelfRemovals.clear()
        workSpineByMediaId.clear()
        workDetailCache.clear()
        workSeasonEpisodesCache.clear()
        episodeProgress.clear()
        responses.clear()
        recentFocusPrefetchAtMs.clear()
        resetHistoryInFlight()
        shownSeries = null
        staleShown = null
        wallGeneration++
        seriesRefreshGeneration++
        detailNavGeneration++
        interruptPendingDiscovery()
        discoveryLoaded = false
        baseDiscoveryRaw = null
        animeDiscoveryInterrupted = false
        lastDiscoveryJson = null
        hybridLibrary = false
        brain.ownedOnly = false
        wrestlingDiscoveryGeneration++
        wrestlingCategories = null
        feedGeneration++
        feedAppendGeneration++
        libraryFacetsGeneration++
        collectionRequest.drop()
        extrasRequest.drop()
        seriesGeneration++
        seasonGeneration++
        artwork.reset(brainUrl)
        engine?.setDiscoveryJson(JSONObject().put("categories", JSONArray()).toString())
        engine?.setCachedHomeJson(JSONObject().put("brain_name", "").put("rails", JSONArray()).toString())
        updateFallback { it.copy(library = null, playback = null) }
        syncPlayback()
    }

    private fun switchBrain(next: String, notice: String? = "Brain: $next") {
        enrollmentDialog?.dismiss()
        brainUrlDialog?.dismiss()
        onViewerLeaving()
        brainUrl = next
        saveLightsOutRev(0L)
        preferences().edit().remove(PREF_LIGHTS_OUT_SYNCED).remove(PREF_WRESTLING_ENABLED).apply()
        wrestlingEnabled = false
        wrestlingRev = 0L
        engine?.setHistoryActionJson(ViewerProfiles.failure(reset = true), viewerChanged = true)
        engine?.setPairingJson("{}")
        lastBrainStatus = null
        applyViewerPreferences()
        updateFallback { it.copy(pairCode = null, remoteUrl = null, library = null, status = null) }
        brainReachable = false
        brainFailed = false
        onDolbyVisionPolicy(DolbyVisionPolicy.Override(null)) // an override belongs to the Brain that set it
        notice?.let { showNotice(it) }
        if (started) connect()
    }

    // ---- LAN brain discovery -------------------------------------------------------------

    private fun startBrainDiscovery() {
        if (!started || !brainSource.mayDiscover || brainReachable || rescanPending) return
        val finder = brainDiscovery ?: discoveryFactory(this, discoveryListener).also { brainDiscovery = it }
        if (finder.isScanning) return
        if (finder.start()) {
            VelvetStateLog.emit("discovery_started", "brain_url" to brainUrl, "source" to brainSource.wire)
        }
    }

    /** Stops scanning, forgets held brains and orphans probes. Safe to call at any time. */
    private fun stopBrainDiscovery() {
        main.removeCallbacks(rescan)
        rescanPending = false
        discoveryGeneration++
        heldBrain = null
        deferredBrain = null
        brainDiscovery?.stop()
    }

    private fun onLanBrain(found: DiscoveredBrain) {
        VelvetStateLog.emit(
            "brain_discovered",
            "name" to found.name, "id" to found.id, "url" to found.url, "host" to found.host,
            "port" to found.port, "auth_required" to found.authRequired, "version" to found.version,
        )
        if (found.authRequired) {
            // Zero-touch LAN adoption never switches to an auth-required brain: enrolling needs a
            // human to check the P-256 fingerprint and type the Brain host's TV code. Point the TV
            // at it explicitly (Settings, provisioning or a stable hostname) to enroll instead.
            VelvetStateLog.emit("brain_skipped_auth_required", "name" to found.name, "url" to found.url)
            return
        }
        if (found.url == brainUrl) return // the one already being tried; its retries will reach it
        val generation = discoveryGeneration
        // Only a brain that really answers, as the brain it advertised, may replace the configured one.
        brain.probeHealth(found.url) { reply ->
            if (generation != discoveryGeneration || !started) return@probeHealth
            val verified = reply?.let { HealthReplies.verify(found, it) }
            VelvetStateLog.emit(
                "brain_probe",
                "name" to found.name, "url" to found.url, "healthy" to (verified != null),
                "brain_id" to reply?.brainId,
                "reason" to when {
                    reply == null -> "unhealthy"
                    verified == null -> "brain_id_mismatch"
                    else -> null
                },
            )
            if (verified != null) onDiscoveredBrainVerified(verified)
        }
    }

    private fun onDiscoveredBrainVerified(found: DiscoveredBrain) {
        if (brainReachable) {
            stopBrainDiscovery() // the configured brain answered meanwhile
            return
        }
        val preferred = isPreferred(found)
        if (preferred && brainFailed) {
            adoptBrain(found)
        } else if (heldBrain?.let(::isPreferred) != true && (preferred || heldBrain == null)) {
            // Wait for the configured brain to fail, or the scan to end, before switching.
            heldBrain = found
        }
    }

    /** Rediscovering a saved brain, pin on stable brain ID when known, else advertised name. */
    private fun isPreferred(found: DiscoveredBrain): Boolean = when {
        brainId != null -> found.id == brainId
        brainName != null -> found.name == brainName
        else -> true
    }

    private fun onLanScanFinished(outcome: BrainDiscovery.ScanOutcome, brainsFound: Int) {
        VelvetStateLog.emit("discovery_finished", "outcome" to outcome.wire, "brains_found" to brainsFound)
        val held = heldBrain
        if (held != null && brainFailed && !brainReachable) {
            adoptBrain(held) // nothing better turned up
            return
        }
        if (!started || !brainSource.mayDiscover || brainReachable) return
        rescanPending = true
        main.postDelayed(rescan, rescanDelayMs)
        rescanDelayMs = (rescanDelayMs * 2).coerceAtMost(RESCAN_MAX_MS)
    }

    private fun adoptBrain(found: DiscoveredBrain) {
        // Switching brains stops playback. A feature streaming straight from its CDN can
        // outlive the brain going away, so it finishes first. The one safe exception is
        // the exact same Brain (matching brainId) returning on a new LAN IP while held.
        if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
            val held = activeRecoveryHold
            if (held != null && brainId != null && found.id == brainId) {
                stopBrainDiscovery()
                preferences().edit()
                    .putString(PREF_BRAIN_URL, found.url)
                    .putString(PREF_BRAIN_SOURCE, BrainSource.DISCOVERED.wire)
                    .putString(PREF_BRAIN_NAME, found.name)
                    .putString(PREF_BRAIN_ID, found.id)
                    .remove(PREF_BRAIN_MANUAL)
                    .remove(PREF_BRAIN_MANUAL_PIN)
                    .apply()
                brainSource = BrainSource.DISCOVERED
                brainName = found.name
                brainUrl = found.url
                VelvetStateLog.emit("brain_rebound_for_recovery", "name" to found.name, "url" to found.url)
                brain.rebindSameBrain(found.url)
                return
            }
            deferredBrain = found
            return
        }
        stopBrainDiscovery()
        val editor = preferences().edit()
            .putString(PREF_BRAIN_URL, found.url)
            .putString(PREF_BRAIN_SOURCE, BrainSource.DISCOVERED.wire)
            .putString(PREF_BRAIN_NAME, found.name)
            .remove(PREF_BRAIN_MANUAL)
            .remove(PREF_BRAIN_MANUAL_PIN)
        if (found.id != null) editor.putString(PREF_BRAIN_ID, found.id) else editor.remove(PREF_BRAIN_ID)
        editor.apply()
        brainSource = BrainSource.DISCOVERED
        brainName = found.name
        brainId = found.id
        announceOnConnect = found.name
        VelvetStateLog.emit(
            "brain_adopted", "name" to found.name, "url" to found.url, "auth_required" to found.authRequired,
        )
        switchBrain(found.url, notice = null)
    }

    private fun onBrainReachable() {
        if (brainReachable) return
        brainReachable = true
        brainFailed = false
        rescanDelayMs = RESCAN_MIN_MS
        stopBrainDiscovery()
        VelvetStateLog.emit("brain_connected", "url" to brainUrl, "name" to brainName, "source" to brainSource.wire)
        announceOnConnect?.let {
            announceOnConnect = null
            showNotice(connectedNotice(it))
        }
    }

    private fun connectedNotice(name: String) =
        if (name.contains("velvet", ignoreCase = true)) "Connected to $name" else "Connected to Velvet Brain “$name”"

    private fun onBrainUnreachable() {
        brainReachable = false
        cancelAddonWarmRetry() // onBrainVerified() loads discovery again
        brainFailed = true
        if (!started || !brainSource.mayDiscover) return
        heldBrain?.let { held ->
            if (isPreferred(held)) {
                adoptBrain(held)
                return
            }
        }
        if (!lookingNoticeShown && brainSource == BrainSource.DEFAULT) {
            lookingNoticeShown = true
            showNotice("Looking for a Velvet Brain on your network…")
        }
        startBrainDiscovery()
    }

    // ---- Remote input ---------------------------------------------------------------------

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val key = RemoteKey.fromKeyCode(event.keyCode) ?: return super.dispatchKeyEvent(event)
        val down = event.action == KeyEvent.ACTION_DOWN
        val firstDown = down && event.repeatCount == 0
        if (key == RemoteKey.NEXT || key == RemoteKey.PREVIOUS) {
            val route = MediaKeyRouting.route(
                inMediaPlayback = playback.mode == VelvetPlaybackController.Mode.MEDIA,
                enginePresent = engine != null,
                down = down,
                repeatCount = event.repeatCount,
            )
            return when (route) {
                MediaKeyRouting.Route.FORWARD -> {
                    onInput(if (key == RemoteKey.NEXT) DpadAction.MEDIA_NEXT else DpadAction.MEDIA_PREV)
                    true
                }
                MediaKeyRouting.Route.SWALLOW -> true
                MediaKeyRouting.Route.PASS_THROUGH -> super.dispatchKeyEvent(event)
            }
        }
        when (key) {
            RemoteKey.SELECT -> if (down) select.down(event.repeatCount) else select.up(event.isCanceled)
            // Arrows auto-repeat for fast scrolling; during playback, taps climb progressive skip steps while holds scrub steadily.
            RemoteKey.UP -> if (down) onInput(DpadAction.UP, repeat = event.repeatCount > 0)
            RemoteKey.DOWN -> if (down) onInput(DpadAction.DOWN, repeat = event.repeatCount > 0)
            RemoteKey.LEFT -> if (down) onInput(DpadAction.LEFT, repeat = event.repeatCount > 0) else fallbackSeek.clearHoldAnchor()
            RemoteKey.RIGHT -> if (down) onInput(DpadAction.RIGHT, repeat = event.repeatCount > 0) else fallbackSeek.clearHoldAnchor()
            // Act on release so the matching key-up cannot leak to whatever shows next.
            RemoteKey.BACK -> if (down) {
                if (firstDown) backPressSeen = true
            } else if (backPressSeen) {
                backPressSeen = false
                if (!event.isCanceled) onInput(DpadAction.BACK)
            }
            RemoteKey.MENU -> if (firstDown) onInput(DpadAction.LONG_SELECT)
            RemoteKey.TRAILER -> if (firstDown) onInput(DpadAction.TRAILER)
            RemoteKey.PLAY_PAUSE -> if (firstDown) {
                if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
                    touchOsd()
                    fallbackSeek.commit()
                    toggleOrReclaim()
                } else {
                    onInput(DpadAction.PLAY_PAUSE)
                }
            }
            RemoteKey.PLAY -> if (firstDown) {
                if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
                    touchOsd()
                    fallbackSeek.commit()
                    playOrReclaim()
                } else {
                    onInput(DpadAction.PLAY_PAUSE)
                }
            }
            RemoteKey.PAUSE -> if (firstDown) {
                touchOsd()
                fallbackSeek.commit()
                playback.pause()
            }
            RemoteKey.STOP -> if (firstDown) stopRequested()
            // Taps climb the progressive skip ladder; holding scrubs steadily (throttled by SCRUB_REPEAT_STRIDE).
            RemoteKey.FAST_FORWARD -> if (down) {
                if (event.repeatCount == 0 || event.repeatCount % SCRUB_REPEAT_STRIDE == 0) {
                    onSeekKey(1, repeat = event.repeatCount > 0)
                }
            } else {
                fallbackSeek.clearHoldAnchor()
            }
            RemoteKey.REWIND -> if (down) {
                if (event.repeatCount == 0 || event.repeatCount % SCRUB_REPEAT_STRIDE == 0) {
                    onSeekKey(-1, repeat = event.repeatCount > 0)
                }
            } else {
                fallbackSeek.clearHoldAnchor()
            }
            RemoteKey.NEXT, RemoteKey.PREVIOUS -> Unit // routed above
            RemoteKey.DIGIT_0, RemoteKey.DIGIT_1, RemoteKey.DIGIT_2, RemoteKey.DIGIT_3, RemoteKey.DIGIT_4,
            RemoteKey.DIGIT_5, RemoteKey.DIGIT_6, RemoteKey.DIGIT_7, RemoteKey.DIGIT_8, RemoteKey.DIGIT_9,
            // Digits only drive the engine's PIN keypad: never wake the OSD or resync playback.
            -> if (firstDown) key.toDigitAction()?.let { engine?.sendDpad(it) }
        }
        return true
    }

    /** One path for the physical remote and the phone remote. */
    private fun onInput(action: DpadAction, repeat: Boolean = false) {
        val fallbackOsdVisible = playback.mode == VelvetPlaybackController.Mode.MEDIA &&
            (playback.snapshot().paused || fallbackSeek.isActive || SystemClock.elapsedRealtime() - lastInputAt < OSD_MS)
        if (action != DpadAction.BACK) touchOsd()
        updateFallback { it.copy(lastInput = action.wire.replace('_', ' ')) }
        if (action == DpadAction.TRAILER) trailerKeyAt = SystemClock.elapsedRealtime()
        val view = engine

        if (action == DpadAction.HOME) {
            detailNavGeneration++
            stopEverything()
            shownSeries = null
            searchResults = null
            publishHome()
            view?.sendDpad(action)
            return
        }

        if (action == DpadAction.BACK && resumePromptOpen) {
            if (!playPending && view != null) {
                // Zig restores the Episode Tray when Back dismisses its unconfirmed Cue.
                clearPreparedPlay()
                resumePromptOpen = false
                view.sendDpad(action)
            } else {
                cancelPending()
            }
            return
        }

        // Back on a picker that is still loading closes it idempotently, wherever it was opened
        // from, and the late answer must not bring it back.
        if (action == DpadAction.BACK && sourcesPending) {
            closeEnginePicker()
            return
        }

        if (action == DpadAction.BACK && playPending) {
            cancelPending()
            showNotice("Cancelled")
            return
        }

        if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
            if (playback.isHoldingForRecovery) {
                when (action) {
                    DpadAction.BACK -> {
                        clearRecoveryHold(hideNoticeIfShowing = true)
                        stopEverything()
                    }
                    DpadAction.PLAY_PAUSE, DpadAction.SELECT -> toggleOrReclaim()
                    else -> Unit
                }
                return
            }
            if (playback.isHoldingMediaForFallback) {
                if (action == DpadAction.BACK) {
                    stopEverything()
                    showNotice("Cancelled")
                }
                return
            }
            when {
                action == DpadAction.PLAY_PAUSE && resumePromptOpen && view != null -> {
                    view.sendDpad(action)
                }
                action == DpadAction.PLAY_PAUSE -> {
                    fallbackSeek.commit()
                    toggleOrReclaim()
                }
                action == DpadAction.BACK && sourcePickerOpen -> {
                    sourcePickerOpen = false
                    pickerMayBeOpen = false
                    sourcesGeneration++
                    view?.sendDpad(action)
                }
                action == DpadAction.BACK && view != null -> {
                    lastInputAt = Long.MIN_VALUE / 2
                    clearTrackNote()
                    view.sendDpad(action)
                }
                action == DpadAction.BACK -> {
                    if (fallbackOsdVisible) {
                        fallbackSeek.commit()
                        lastInputAt = Long.MIN_VALUE / 2
                        clearTrackNote()
                        if (playback.snapshot().paused) playOrReclaim()
                        syncPlayback()
                    } else {
                        stopEverything()
                    }
                }
                view != null -> {
                    if (action != DpadAction.BACK) syncPlayback()
                    view.sendDpad(action, repeat)
                }
                else -> fallbackPlaybackInput(action, repeat)
            }
            return
        }

        if (view != null) {
            if (action == DpadAction.BACK) {
                pickerMayBeOpen = false
                detailNavGeneration++
            }
            view.sendDpad(action, repeat)
            return
        }
        when (action) {
            DpadAction.SELECT -> connect()
            DpadAction.BACK ->
                if (playback.mode == VelvetPlaybackController.Mode.TRAILER) playback.stopTrailer() else moveTaskToBack(true)
            else -> Unit
        }
    }

    private fun fallbackPlaybackInput(action: DpadAction, repeat: Boolean) {
        when (action) {
            DpadAction.SELECT -> {
                fallbackSeek.commit()
                toggleOrReclaim()
            }
            DpadAction.LEFT -> if (repeat) fallbackSeek.holdRepeat(-1) else fallbackSeek.tap(-1)
            DpadAction.RIGHT -> if (repeat) fallbackSeek.holdRepeat(1) else fallbackSeek.tap(1)
            DpadAction.UP -> cycleAudio()
            DpadAction.DOWN -> cycleSubtitle()
            else -> Unit
        }
    }

    private fun onSeekKey(direction: Int, repeat: Boolean) {
        if (playback.mode != VelvetPlaybackController.Mode.MEDIA) return
        touchOsd()
        val view = engine
        if (view != null && view.sendSeekInput(direction, repeat)) {
            syncPlayback()
            return
        }
        if (repeat) fallbackSeek.holdRepeat(direction) else fallbackSeek.tap(direction)
    }

    private fun touchOsd() {
        lastInputAt = SystemClock.elapsedRealtime()
        engineView?.ensureSurfaceVisible()
    }

    private fun stopRequested() {
        // Unlike leaving the old viewer, an explicit Stop cancels the incoming Play too.
        brain.pendingRoomPlay.cancel()
        stopEverything()
    }

    private fun stopEverything() {
        cancelRollback()
        clearRecoveryHold(hideNoticeIfShowing = true)
        activeCandidate = null
        recoveryReauthSessionKey = null
        playbackSessionId = ""
        fallbackSeek.reset()
        cancelForStop()
        playback.stop()
    }

    /** [cancelPending] for when whatever is playing is about to be stopped too. */
    private fun cancelForStop() {
        inFlightFeedCall?.cancel()
        inFlightFeedCall = null
        // The engine closes a picker over video itself when playback stops under it.
        if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
            forgetSources()
            sourcePickerOpen = false
            pickerMayBeOpen = false
        }
        cancelPending()
    }

    internal val hasPreparedPlay: Boolean
        get() = preparedPlay != null

    internal fun hasCachedResponse(key: String): Boolean = responses.get(key) != null

    private fun clearPreparedPlay() {
        prepareGeneration++
        preparePlayCall?.cancel()
        preparePlayCall = null
        preparedPlay = null
        prepareInFlightKey = null
        prepareInFlightWireMediaId = null
        pendingPreparedAttach = null
        retryPreparedResolve = null
    }

    private fun cancelFocusPrefetch() {
        focusPrefetchGeneration++
        focusPrefetchCall?.cancel()
        focusPrefetchCall = null
    }

    private fun closeResumePromptOverlay(evenIfUntracked: Boolean = false) {
        val wasOpen = resumePromptOpen
        resumePromptOpen = false
        if (wasOpen || evenIfUntracked) engine?.setResumePromptJson(EnginePayloads.CLOSE_RESUME_PROMPT)
    }

    private fun cancelPendingPlay() {
        releasePins()
        playGeneration++
        bingeCommit = null
        autoPlayFallbacks.clear()
        autoPlayRetriedProviders.clear()
        autoPlayContext = null
        autoPlayParts = emptyList()
        autoFallbackSession = null
        autoFallbackPosition.reset()
        autoPlayProtectedBookmarkSecs = 0.0
        autoPlayProtectedSkipOffsetSecs = 0.0
        autoPlayFallbackGen = -1
        pendingPreparedAttach = null
        retryPreparedResolve = null
        if (playPending) hideNotice.run()
        // A cancelled advance leaves the episode marked watched; only a failed one reports normally again.
        val forcedWatched = forcedWatchedSession
        finishPendingPlay()
        forcedWatchedSession = forcedWatched
        releaseHeldFallbackPlayback()
    }

    private fun finishPendingPlay() {
        pendingPlay = null
        finishedPart = null
        episodeAdvanceTarget = null
        replacingEpisodePlayback = false
        forcedWatchedSession = null
    }

    private fun cancelPending(closeEnginePicker: Boolean = true, preservePrepared: Boolean = false) {
        cancelPendingPlay()
        cancelFocusPrefetch()
        if (!preservePrepared) clearPreparedPlay()
        if (closeEnginePicker) {
            closeResumePromptOverlay()
            closeEnginePicker()
        } else {
            forgetSources()
            sourcePickerOpen = false
            pickerMayBeOpen = false
        }
        endTrailer()
        searchGeneration++
    }

    /** Drops any in-flight source lookup and idempotently closes the engine's picker if it may be open. */
    private fun closeEnginePicker() {
        val shouldClose = sourcesPending || sourcePickerOpen || pickerMayBeOpen
        forgetSources()
        sourcePickerOpen = false
        pickerMayBeOpen = false
        if (shouldClose) engine?.setStreamsJson(EnginePayloads.CLOSE_PICKER)
    }

    private fun forgetSources() {
        sourcesPending = false
        sourcesGeneration++
    }

    /**
     * Stops any trailer, playing or still being looked up, for a reason the engine does not
     * know about, and tells it. Not for `stop_trailer`: the engine has already moved on then,
     * possibly to its next trailer.
     */
    private fun endTrailer() {
        trailerGeneration++
        playback.stopTrailer()
        if (!trailerRequested) return
        trailerRequested = false
        engine?.notifyTrailerStopped()
    }

    // ---- Engine ---------------------------------------------------------------------------

    override fun onEngineCommand(json: String) {
        if (!started) return
        val command = EngineCommand.parse(json)
        if (command == null) {
            Log.w(TAG, "Unrecognised engine command")
            return
        }
        when (command) {
            is EngineCommand.PlayMedia -> playMedia(
                command.mediaId,
                command.season,
                command.episode,
                command.streamId,
                startFromBeginning = command.startFromBeginning,
                resumeConfirmed = command.resumeConfirmed,
                fromEngine = true,
                seasonIsSpine = command.seasonIsSpine,
                displaySeason = command.displaySeason,
                specialWorkId = command.specialWorkId,
            )
            is EngineCommand.PreparePlay -> preparePlay(
                command.mediaId,
                command.season,
                command.episode,
                seasonIsSpine = command.seasonIsSpine,
                displaySeason = command.displaySeason,
                specialWorkId = command.specialWorkId,
            )
            EngineCommand.CancelPreparePlay -> cancelPreparePlay()
            is EngineCommand.PrefetchFocus -> prefetchFocus(command)
            is EngineCommand.FetchStreams -> fetchStreams(command)
            is EngineCommand.PlayStream -> playStream(command)
            is EngineCommand.ForgetPrint -> forgetPrint(command.resolveId)
            is EngineCommand.PlayTrailer -> playTrailer(command)
            EngineCommand.StopTrailer -> {
                trailerRequested = false
                trailerGeneration++
                playback.stopTrailer()
            }
            is EngineCommand.SetTrailerMuted -> {
                trailerMuteOverride = command.muted
                lastTrailerMuted = command.muted
                playback.setTrailerMuted(command.muted)
            }
            is EngineCommand.LoadFeed -> loadFeed(command)
            is EngineCommand.FetchLibraryFacets -> fetchLibraryFacets(command.section)
            EngineCommand.RefreshLibraryShelves -> refreshLibraryShelves()
            is EngineCommand.LoadCollection -> loadClips(
                collectionRequest,
                fetch = { brain.fetchCollection(command.id, it) },
            ) { result ->
                result.onSuccess { indexClips(it.json.optJSONArray("items")) }
                    .onFailure { contentBlockedNotice(it)?.let(::showNotice) }
                engine?.setCollectionJson(
                    result.fold({ it.raw }) {
                        if (isRemoved(it)) EnginePayloads.COLLECTION_MISSING else EnginePayloads.REQUEST_FAILED
                    },
                    command.gen,
                )
            }
            is EngineCommand.LoadExtras -> loadClips(
                extrasRequest,
                fetch = { brain.fetchExtras(command, it) },
            ) { result ->
                result.onSuccess {
                    indexClips(it.json.optJSONArray("extras"))
                    engine?.setExtrasJson(it.raw, command.gen)
                }.onFailure {
                    // Otherwise a title without extras looks the same as one whose extras never came.
                    if (isRemoved(it)) engine?.setExtrasJson(EnginePayloads.NO_EXTRAS, command.gen)
                }
            }
            is EngineCommand.LoadSeries -> loadSeries(command)
            is EngineCommand.LoadSeason -> loadSeason(command)
            is EngineCommand.LoadSeriesByShowId -> loadSeriesByShowId(command)
            is EngineCommand.LoadSeasonByShowId -> loadSeasonByShowId(command)
            is EngineCommand.LoadWork -> loadWork(command)
            is EngineCommand.LoadWorkSeason -> loadWorkSeason(command)
            EngineCommand.PlaybackToggle -> toggleOrReclaim()
            EngineCommand.PlaybackPlay -> playOrReclaim()
            is EngineCommand.Seek -> {
                if (command.playbackId == null || command.playbackId == playbackSessionId) {
                    val snapBefore = if (!command.relative && (command.source == "skip_segment" || command.source == "skip_undo")) {
                        playback.snapshot()
                    } else {
                        null
                    }
                    val sess = snapBefore?.session
                    if (sess != null && sess.protectedBookmarkSecs > 0.0) {
                        if (command.source == "skip_segment") {
                            val jumped = (command.secs - snapBefore.positionSecs).coerceAtLeast(0.0)
                            sess.protectedSkipOffsetSecs += jumped
                        } else if (command.source == "skip_undo") {
                            val rewound = (snapBefore.positionSecs - command.secs).coerceAtLeast(0.0)
                            sess.protectedSkipOffsetSecs = (sess.protectedSkipOffsetSecs - rewound).coerceAtLeast(0.0)
                        }
                    }
                    if (command.relative) {
                        playback.seekBy(command.secs)
                    } else {
                        playback.seekTo(command.secs, closestSync = true)
                    }
                } else {
                    Log.d(TAG, "Ignoring stale seek for playback_id=${command.playbackId} (current $playbackSessionId)")
                }
            }
            EngineCommand.CycleAudio -> cycleAudio()
            EngineCommand.CycleSubtitle -> {
                releaseTimingSwitchHold()
                cycleSubtitle()
            }
            is EngineCommand.SelectSubtitle -> {
                releaseTimingSwitchHold()
                if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
                    playback.selectSubtitle(command.id)
                }
            }
            is EngineCommand.SelectAudio -> {
                if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
                    playback.selectAudio(command.id)
                }
            }
            EngineCommand.FetchExternalSubtitles -> {
                if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
                    fetchExternalSubtitles(autoActivate = false)
                }
            }
            is EngineCommand.SubtitleTiming -> setSubtitleTiming(command.original)
            is EngineCommand.Search -> search(command.query)
            EngineCommand.FetchPairing -> brain.fetchPairing {
                engine?.setPairingJson(EnginePayloads.REQUEST_FAILED)
            }
            is EngineCommand.LoadArt -> artwork.request(ArtRequest(command.key, ArtVariant.fromPath(command.key)))
            is EngineCommand.SetSubtitleSettings -> {
                val updated = command.toCaptionSettings()
                saveCaptionSettings(updated)
                subtitles.setSettings(updated)
                playback.updateTrackPreferences(
                    subtitleDefaultMode = updated.defaultMode,
                    subtitleLang = updated.language,
                )
                playback.setForcedOverlayEnabled(updated.translateForeign)
                syncSettingsToEngine()
            }
            is EngineCommand.SetPlaybackSettings -> {
                val existing = loadPlaybackSettings()
                applyPlaybackSettings(
                    PlaybackSettings(
                        audioOutput = command.audioOutput,
                        volumeLeveling = command.volumeLeveling,
                        audioLang = command.audioLang,
                        seekStep = command.seekStep,
                        instantTrailer = command.instantTrailer,
                        trailerSound = command.trailerSound ?: existing.trailerSound,
                        autoPlayNext = command.autoPlayNext,
                        reducedMotion = command.reducedMotion,
                        skipSegments = command.skipSegments,
                        frameRateDelaySecs = command.frameRateDelaySecs ?: existing.frameRateDelaySecs,
                        audioDelayMs = command.audioDelayMs ?: existing.audioDelayMs,
                        ownedOnly = command.ownedOnly ?: existing.ownedOnly,
                        matchFrameRate = command.matchFrameRate ?: matchFrameRate,
                        chaptersEnabled = command.chaptersEnabled ?: existing.chaptersEnabled,
                        defaultFelt = command.defaultFelt ?: existing.defaultFelt,
                        adaptiveColor = command.adaptiveColor ?: existing.adaptiveColor,
                        posterSize = command.posterSize ?: existing.posterSize,
                        hideWatched = command.hideWatched ?: existing.hideWatched,
                        blurUnwatchedEpisodes = command.blurUnwatchedEpisodes ?: existing.blurUnwatchedEpisodes,
                    ),
                )
            }
            is EngineCommand.LoadPlaybackSeason -> loadPlaybackSeason(command)
            is EngineCommand.PlayNextEpisode -> if (
                playbackSessionId.isEmpty() || (command.binge || command.playbackId != null) && command.playbackId != playbackSessionId
            ) {
                // A binge pressed on an item that is no longer the live one (a queued duplicate
                // after the successor started): acting on it would mark the successor watched
                // and restart it, so it is dropped outright. Ids are never logged.
                Log.d(TAG, "Ignoring a stale Play Next for a previous playback")
            } else {
                advanceToEpisode(
                    command.mediaId,
                    command.season,
                    command.episode,
                    command.markCurrentWatched,
                    startFromBeginning = command.startFromBeginning,
                    binge = command.binge,
                    displaySeason = command.displaySeason,
                    specialWorkId = command.specialWorkId,
                )
            }
            is EngineCommand.PlaybackOverlayState -> handlePlaybackOverlayState(command)
            is EngineCommand.SetNavSound -> {
                saveNavSound(command.sound)
                navSounds?.preload(command.sound)
                syncSettingsToEngine()
            }
            // The engine already shows the new order; only persist it for the next launch.
            is EngineCommand.SetLibrarySort -> preferences().edit().putString(PREF_LIBRARY_SORT, command.sort.wire).apply()
            EngineCommand.ReconnectBrain -> {
                showNotice("Reconnecting to Velvet Brain…")
                connect()
            }
            EngineCommand.EditBrainUrl -> openBrainUrlDialog()
            EngineCommand.FetchServiceStatus -> fetchServices()
            EngineCommand.RefreshHome -> {
                responses.clear()
                recentFocusPrefetchAtMs.clear()
                cancelFocusPrefetch()
                discoveryLoaded = false
                baseDiscoveryRaw = null
                animeDiscoveryPending = false
                animeDiscoveryInterrupted = false
                brain.refreshHome()
                loadDiscovery()
                showNotice("Refreshing library…")
            }
            EngineCommand.ClearCache -> clearLocalCache()
            EngineCommand.ResetSettings -> resetAllSettings()
            is EngineCommand.CaptionSafeRect -> {
                val wasOsdVisible = engineOsdVisible
                engineOsdVisible = command.rect.osdVisible
                subtitles.setSafeRect(command.rect)
                if (!engineOsdVisible && wasOsdVisible) {
                    lastInputAt = Long.MIN_VALUE / 2
                }
                if (engineOsdVisible && !wasOsdVisible && playback.mode == VelvetPlaybackController.Mode.MEDIA) {
                    syncPlayback()
                }
            }
            is EngineCommand.RemoveHistory -> removeHistory(command)
            is EngineCommand.RestoreHistory -> restoreHistory(command)
            is EngineCommand.MarkWatched -> markWatched(command)
            is EngineCommand.SetSaved -> setSaved(command)
            is EngineCommand.SelectProfile -> brain.selectProfile(command)
            is EngineCommand.SetRadar -> brain.setRadar(command)
            is EngineCommand.LoadConnections -> loadConnections(command.mediaId)
            is EngineCommand.OpenConnection -> openConnection(command)
            is EngineCommand.SetLightsOut -> setLightsOutFromTv(command.mins)
            is EngineCommand.SetWrestlingEnabled -> setWrestlingEnabledFromTv(command.enabled)
            is EngineCommand.SetVideoFit -> setVideoFitFromTv(command.fill)
            EngineCommand.StopPlayback -> stopRequested()
            EngineCommand.Exit -> moveTaskToBack(true)
        }
    }

    private fun syncEpisodeFilter(preference: Boolean) {
        val effective = preference && hybridLibrary
        if (brain.ownedOnly == effective) return
        brain.ownedOnly = effective
        cancelFocusPrefetch()
        recentFocusPrefetchAtMs.clear()
        seriesGeneration++
        seasonGeneration++
        seriesRefreshGeneration++
        responses.clear()
        val shown = shownSeries
        val id = shown?.mediaId
        val workId = id?.let { workDetailCache[it]?.optJSONObject("item")?.longOrNull("work_id") }
        workSpineByMediaId.clear()
        workDetailCache.clear()
        workSeasonEpisodesCache.clear()
        // Before the first response, a legacy anime id has no resolved spine. Replay
        // the original lookup with its TMDb/IMDb fallback and normal error handling.
        when (val request = shown?.pendingRequest) {
            is EngineCommand.LoadWork -> return loadWork(request)
            is EngineCommand.LoadSeries -> return loadSeries(request)
            is EngineCommand.LoadSeriesByShowId -> return loadSeriesByShowId(request)
            else -> Unit
        }
        // Keep the selected season even when the new filter changes the default season.
        when {
            shown == null -> return
            shown.tmdbId > 0 -> refreshShown(shown.tmdbId.toString(), shown)
            id == null -> return
            MediaIds.isNativeWork(id) || workId != null -> refreshShownWorkSeries(id, workId)
            else -> MediaIds.showWithoutTmdb(id)?.let { refreshShown(it, shown) }
        }
    }

    private fun applyPlaybackSettings(updated: PlaybackSettings) {
        val previousAudioSetting = loadPlaybackSettings().audioOutput
        savePlaybackSettings(updated)
        matchFrameRate = updated.matchFrameRate
        frameRateDelaySecs = updated.frameRateDelaySecs
        playback.audioDelayMs = updated.audioDelayMs
        syncEpisodeFilter(updated.ownedOnly)
        syncDisplayCadence(playback.snapshot())
        seekStepSecs = updated.seekStep.secs.toDouble()
        val skipModeChanged = skipSegmentsMode != updated.skipSegments
        skipSegmentsMode = updated.skipSegments
        appliedAudioOverride = updated.audioOutput.toOverrideWire()
        if (updated.audioOutput != AudioOutputSetting.AUTO) {
            cachedAudioRoute = null
        } else if (previousAudioSetting != AudioOutputSetting.AUTO || cachedAudioRoute == null) {
            cachedAudioRoute = probeAudioRouteIfAuto()
        }
        applyProfile(buildProfile())
        if (started) updateAudioHotplugRegistration()
        playback.updateTrackPreferences(
            audioOutput = profile.audioOutput,
            volumeLeveling = updated.volumeLeveling,
            audioLang = updated.audioLang,
        )
        captionSettings = loadCaptionSettings() // Reduced motion is shared with captions
        subtitles.setSettings(captionSettings)
        syncSettingsToEngine()
        if (skipModeChanged) sendDeviceStateIfActive()
    }

    private fun clearLocalCache() {
        responses.clear()
        recentFocusPrefetchAtMs.clear()
        cancelFocusPrefetch()
        browsedItems.clear()
        discoveryLoaded = false
        baseDiscoveryRaw = null
        animeDiscoveryPending = false
        animeDiscoveryInterrupted = false
        brain.clearCaches()
        runCatching { File(cacheDir, "velvet-shaders").deleteRecursively() }
        artwork.reset(brainUrl)
        brain.refreshHome()
        loadDiscovery()
        showNotice("Local cache cleared")
    }

    private fun resetAllSettings() {
        val defaultPlayback = PlaybackSettings()
        val defaultCaptions = CaptionSettings()
        saveNavSound(NavSound.DEFAULT)
        saveTrayHintUses(0)
        preferences().edit()
            .remove(PREF_LIGHTS_OUT)
            .remove(PREF_LIGHTS_OUT_PENDING)
            .remove(PREF_LIBRARY_SORT)
            .remove(PREF_CODEC_CACHE_FP)
            .remove(PREF_CODEC_CACHE_MASK)
            .apply()
        // Lights out is the household's: a TV reset takes the shared value back, not 11 PM.
        syncHouseholdPrefs()
        saveCaptionSettings(defaultCaptions)
        subtitles.setSettings(defaultCaptions)
        subtitles.setSafeRect(CaptionSafeRect.restingFor(defaultCaptions.position), animate = false)
        playback.updateTrackPreferences(
            subtitleDefaultMode = defaultCaptions.defaultMode,
            subtitleLang = defaultCaptions.language,
        )
        playback.setForcedOverlayEnabled(defaultCaptions.translateForeign)
        // The Brain address is not a preference: a reset keeps a manual address and its source.
        applyPlaybackSettings(defaultPlayback)
        // The codec cache is gone, so the player follows the fresh probe too.
        hasDolbyVisionDecoder = readDolbyVisionDecoder()
        playback.setSupportsDolbyVision(allowDolbyVisionDecoder)
        ViewerPlaybackPrefs.blurFallbackPrefKey(brain.viewer)?.let { key ->
            if (preferences().contains(key)) {
                preferences().edit().remove(key).apply()
            }
        }
        showNotice("Settings restored to defaults")
    }

    override fun onNavSound(sound: NavSound) {
        navSounds?.play(sound)
    }

    override fun onEngineRecreated() {
        artwork.reset(brainUrl)
        lastPushedMediaKey = ""
        syncSettingsToEngine()
        publishHome() // without moving a search rail to the front
        home?.let { artwork.prefetch(ArtworkPlan.forHome(it)) }
        searchResults?.let { requestSearchArt(it.second) }
    }

    override fun onCompressedArtSupportChanged(supported: Boolean) {
        artwork.compressedArt = supported
        if (!engineGlReady) {
            engineGlReady = true
            pendingInitialArtPlan?.let { plan ->
                pendingInitialArtPlan = null
                artwork.prefetch(plan)
            }
        }
    }

    override fun onCompressedUploadFailed(key: String, permanent: Boolean) {
        if (permanent) artwork.disableCompressedArtPermanently()
        artwork.forget(key)
        // Re-request immediately so the tile doesn't wait for the engine's 6s/90s retry window.
        artwork.request(ArtRequest(key, ArtVariant.fromPath(key)))
    }

    override fun onEngineFailed(reason: String) {
        val view = engineView ?: return
        engineView = null
        engine = null
        view.destroyEngine()
        root.removeView(view)
        attachFallback(reason)
    }

    // ---- Brain ----------------------------------------------------------------------------

    override fun onHome(json: String, home: JSONObject, cached: Boolean) {
        onHome(json, home, ArtworkPlan.forHome(home), cached)
    }

    override fun onHome(json: String, home: JSONObject, artPlan: List<ArtRequest>, cached: Boolean) {
        if (cached && !firstCachedHomeLogged) {
            firstCachedHomeLogged = true
            Log.i(BOOT_TAG, "first onHome cached=true +${SystemClock.elapsedRealtime() - bootStartMs}ms")
        } else if (!cached && !firstLiveHomeLogged) {
            firstLiveHomeLogged = true
            Log.i(BOOT_TAG, "first onHome cached=false +${SystemClock.elapsedRealtime() - bootStartMs}ms")
        }
        homeText = json
        homeLive = !cached
        this.home = home
        val rails = home.optJSONArray("rails")?.objects().orEmpty()
        val items = rails.flatMap { it.optJSONArray("items")?.objects().orEmpty() }
        if (!cached) episodeProgress.rememberArrivals(rails, home.str("generated_at"), progressGate)
        // Continue Watching comes first and carries progress; later duplicates must not erase it.
        mediaIndex.clear()
        for (item in items + searchResults?.second?.objects().orEmpty() + browsedItems.values) {
            val id = item.str("id") ?: continue
            val known = mediaIndex[id]
            if (known == null || (known.isNull("progress") && !item.isNull("progress"))) {
                mediaIndex[id] = item
            } else if (known.longOrNull("work_id")?.takeIf { it > 0L } == null &&
                item.longOrNull("work_id")?.takeIf { it > 0L } != null &&
                MediaIds.isNativeWork(id)
            ) {
                // A duplicate arrival can supply the part's identity without replacing Continue Watching.
                known.put("work_id", item.get("work_id"))
            }
        }
        // Retry discovery when the home catalog refreshes.
        if (!cached && !discoveryLoaded) loadDiscovery()
        publishHome()
        if (engine != null) {
            if (!cached) artwork.clearTransientFailures(artPlan.map { it.key })
            if (engineGlReady || engineView == null) {
                artwork.prefetch(artPlan)
            } else {
                pendingInitialArtPlan = artPlan
            }
        }
        if (!postBootWarmScheduled) {
            postBootWarmScheduled = true
            main.postDelayed({
                if (isDestroyed) return@postDelayed
                navSounds?.preload(loadNavSound())
                VelvetPlaybackController.warmCodecCacheAsync()
                postBootWarmDone = true
                prewarmPlayerWhenIdle()
            }, POST_BOOT_WARM_DELAY_MS)
        }
        updateFallback {
            val source = if (cached) " (cached)" else ""
            fun count(n: Int, noun: String) = "$n $noun${if (n == 1) "" else "s"}"
            it.copy(library = "${count(rails.size, "rail")} · ${count(items.size, "title")}$source")
        }
    }

    private fun prewarmPlayerWhenIdle() {
        if (prewarmSuppressed) return
        cancelPrewarm() // one pending at most
        Looper.myQueue().addIdleHandler(prewarmWhenIdle)
    }

    private fun cancelPrewarm() {
        Looper.myQueue().removeIdleHandler(prewarmWhenIdle)
    }

    private fun publishHome(newSearch: Boolean = false) {
        val search = searchResults
        val json = if (search != null) {
            val hops = searchEntities?.takeIf { it.first == search.first }?.second
            SearchRail.compose(homeText, search.first, search.second, lead = newSearch, entities = hops)
        } else {
            homeText
        }
        json?.let { if (homeLive) engine?.setHomeJson(it) else engine?.setCachedHomeJson(it) }
    }

    override fun onStatus(status: VelvetBrainClient.Status) {
        lastBrainStatus = status
        updateFallback { it.copy(status = status) }
        syncSettingsToEngine()
        when {
            status.reachable -> onBrainReachable()
            status.error != null -> onBrainUnreachable()
        }
    }

    override fun onBrainVerified() {
        if (preferences().getBoolean(PREF_BRAIN_REPIN, false)) {
            preferences().edit().remove(PREF_BRAIN_REPIN).apply()
        }
        syncViewerPlaybackPrefs()
        syncHouseholdPrefs()
        syncWrestlingSettings()
        loadDiscovery()
        scheduleBrainUpdateCheck()
        if (activeRecoveryHold != null) {
            attemptRecoveryResume()
        }
    }

    override fun onViewerBaseUrlUpdated() {
        val scope = brain.viewer ?: return
        playback.session?.viewer = scope
        activeRecoveryHold?.session?.viewer = scope
    }

    override fun onProfiles(json: String, viewerChanged: Boolean) {
        engine?.setHistoryActionJson(json, viewerChanged)
    }

    override fun onPlaybackPolicyChanged() {
        clearServices()
        playbackQueue?.forgetPreResolved()
        // An unrelated rename also broadcasts profiles_changed. A named source or explicit
        // picker choice already retired automatic fallbacks and pins when it started. Keep
        // its request (including an adopted Prepare Play) until a real switch or cancellation.
        if (pendingPlay == PendingPlay.MANUAL) {
            cancelPreparePlay()
            return
        }
        clearPreparedPlay()
        val pending = playPending
        cancelPendingPlay()
        if (pending) closeResumePromptOverlay()
    }

    override fun onContentPolicyChanged() {
        // Active viewer's maturity/source policy_rev changed: invalidate stale
        // cached responses while keeping playback, playback prefs, and active
        // request generations intact so savedRevision retries reach the engine.
        responses.clear()
        workDetailCache.clear()
        workSeasonEpisodesCache.clear()
        recentFocusPrefetchAtMs.clear()
        cancelFocusPrefetch()
        searchResults = null
        searchEntities = null
        discoveryLoaded = false
        baseDiscoveryRaw = null
        animeDiscoveryPending = false
        animeDiscoveryInterrupted = false
        lastDiscoveryJson = null
        wrestlingCategories = null
        seriesRefreshGeneration++
        loadDiscovery()
        fetchWrestlingDiscovery()
    }

    override fun onRadar(json: String) {
        engine?.setHistoryActionJson(json)
    }

    // ---- Manual Brain address (Settings › Remote & Brain › Brain address) ----------------

    /**
     * Native address dialog. Reachable offline, disconnected or on a cold start, so a wrong
     * address can always be corrected from the TV. Connect validates ([ManualBrainUrl]),
     * vets a hostname's addresses off the main thread, and checks `GET /health` names a
     * Velvet Brain before anything is saved; failures stay inline without closing the dialog.
     * Raw input is never logged.
     */
    private fun openBrainUrlDialog() {
        if (brainUrlDialog != null) return
        if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
            showNotice("Stop playback to change the Brain address")
            return
        }
        val prefs = preferences()
        val saved = prefs.getString(PREF_BRAIN_URL, null)
        val manual = BrainSource.of(saved, prefs.getString(PREF_BRAIN_SOURCE, null)) == BrainSource.EXPLICIT
        // Empty when nothing was set by hand: a typed bare host then gets http:// and :7420.
        val prefill = saved?.takeIf { manual && it.length <= ManualBrainUrl.MAX_CHARS }.orEmpty()
        val input = EditText(this).apply {
            hint = BRAIN_URL_HINT
            inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_VARIATION_URI or
                InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
            isSingleLine = true
            imeOptions = EditorInfo.IME_ACTION_DONE
            filters = arrayOf(InputFilter.LengthFilter(ManualBrainUrl.MAX_CHARS))
            setText(prefill)
            setSelection(text.length)
        }
        val dialog = AlertDialog.Builder(this)
            .setTitle("Brain address")
            .setMessage(
                if (manual) {
                    "This TV uses an address you set by hand. Enter a new one, or go back to finding your Brain automatically."
                } else {
                    "Enter your Velvet Brain’s address. Velvet checks it answers before switching."
                },
            )
            .setView(input)
            .setPositiveButton("Connect", null)
            .setNeutralButton("Use automatic discovery", null)
            .setNegativeButton("Cancel", null)
            .create()
        dialog.setOnDismissListener {
            if (brainUrlDialog === dialog) brainUrlDialog = null
            brainUrlEpoch++ // orphan any lookup or probe still in flight
            hideSystemBars()
        }
        dialog.setOnShowListener {
            val connect = dialog.getButton(AlertDialog.BUTTON_POSITIVE)
            val automatic = dialog.getButton(AlertDialog.BUTTON_NEUTRAL)
            connect.setOnClickListener { submitBrainUrl(dialog, input, connect, automatic) }
            automatic.setOnClickListener {
                if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
                    input.error = "Stop playback to change the Brain address"
                    return@setOnClickListener
                }
                dialog.dismiss()
                useAutomaticBrainDiscovery()
            }
            input.setOnEditorActionListener { _, actionId, _ ->
                if (actionId == EditorInfo.IME_ACTION_DONE && connect.isEnabled) {
                    connect.performClick()
                    true
                } else {
                    false
                }
            }
        }
        brainUrlDialog = dialog
        dialog.show()
    }

    /**
     * Connect: validates the text, then (off the main thread) has [VelvetBrainClient.checkManualCandidate]
     * resolve it through [ManualBrainDns], ask `/health`, and check the candidate's signed
     * identity against the Brain this TV already trusts. Only an accepted candidate is saved;
     * any refusal stays inline with the dialog open and the working address untouched. The
     * field and buttons are locked while it runs, so what is shown is what was submitted.
     */
    private fun submitBrainUrl(dialog: AlertDialog, input: EditText, connect: View, automatic: View) {
        val parsed = when (val result = ManualBrainUrl.parse(input.text?.toString())) {
            is ManualBrainUrl.Result.Invalid -> {
                input.error = result.reason.message
                return
            }
            is ManualBrainUrl.Result.Ok -> result
        }
        val epoch = ++brainUrlEpoch
        setBrainUrlDialogBusy(input, connect, automatic, busy = true)
        input.error = null
        val trustedBrainId = preferences().getString(PREF_BRAIN_ID, null)
        val client = brain
        val resolver = brainHostResolver
        brainUrlExecutor.execute {
            val verdict = client.checkManualCandidate(parsed.url, trustedBrainId, resolver)
            main.post {
                if (epoch != brainUrlEpoch || !dialog.isShowing) return@post
                val error = when {
                    verdict is VelvetBrainClient.ManualCandidate.Rejected -> verdict.message
                    playback.mode == VelvetPlaybackController.Mode.MEDIA -> "Stop playback to change the Brain address"
                    else -> null
                }
                if (error != null) {
                    VelvetStateLog.emit("brain_address_refused")
                    setBrainUrlDialogBusy(input, connect, automatic, busy = false)
                    input.error = error
                    return@post
                }
                val accepted = verdict as VelvetBrainClient.ManualCandidate.Accepted
                dialog.dismiss()
                adoptManualBrain(parsed.url, accepted.brainId, accepted.fingerprint)
            }
        }
    }

    private fun setBrainUrlDialogBusy(input: EditText, connect: View, automatic: View, busy: Boolean) {
        input.isEnabled = !busy
        connect.isEnabled = !busy
        automatic.isEnabled = !busy
    }

    /**
     * Saves a verified manual address. The saved name survives only when the same Brain
     * answered. The verified [fingerprint] and [healthBrainId] are saved in the same edit as
     * the address, so the session [connect] starts is held to exactly the Brain the dialog
     * checked: on a TV that trusts nothing yet, no other key can be pinned on (re)connect.
     * A pending ADB repin ([PREF_BRAIN_REPIN]) belongs to the provisioned address only, so it
     * is withdrawn here, in the prefs and in the running client: a Brain with a new identity
     * still goes through the fingerprint and enrollment checks.
     */
    private fun adoptManualBrain(url: String, healthBrainId: String, fingerprint: String) {
        val prefs = preferences()
        val sameBrain = prefs.getString(PREF_BRAIN_ID, null) == healthBrainId
        val editor = prefs.edit()
            .putString(PREF_BRAIN_URL, url)
            .putString(PREF_BRAIN_SOURCE, BrainSource.EXPLICIT.wire)
            .putBoolean(PREF_BRAIN_MANUAL, true)
            .putString(PREF_BRAIN_MANUAL_PIN, fingerprint)
            .putString(PREF_BRAIN_ID, healthBrainId)
            .remove(PREF_BRAIN_REPIN)
        if (!sameBrain) editor.remove(PREF_BRAIN_NAME)
        editor.apply()
        brain.revokeRepin()
        brainSource = BrainSource.EXPLICIT
        brainId = healthBrainId
        if (!sameBrain) brainName = null
        stopBrainDiscovery() // an explicit brain always wins over discovery
        VelvetStateLog.emit("brain_set_by_hand", "same_brain" to sameBrain)
        if (url == brainUrl) {
            syncSettingsToEngine() // "Set by hand" now, same address
            showNotice("Reconnecting to Velvet Brain…")
            if (started) connect()
        } else {
            switchBrain(url, notice = "Connecting to your Velvet Brain…")
        }
    }

    /**
     * Forgets a manual (or discovered) address and goes back to finding the Brain on the LAN.
     * Like Connect, it withdraws any pending ADB repin: a discovered Brain never inherits it.
     */
    private fun useAutomaticBrainDiscovery() {
        brainUrlEpoch++
        preferences().edit()
            .remove(PREF_BRAIN_URL)
            .remove(PREF_BRAIN_SOURCE)
            .remove(PREF_BRAIN_NAME)
            .remove(PREF_BRAIN_ID)
            .remove(PREF_BRAIN_MANUAL)
            .remove(PREF_BRAIN_MANUAL_PIN)
            .remove(PREF_BRAIN_REPIN)
            .apply()
        brain.revokeRepin()
        VelvetStateLog.emit("brain_set_automatic")
        val choice = readBrainChoice() // the build default, as BrainSource.DEFAULT
        brainSource = choice.source
        brainName = null
        brainId = null
        val looking = "Looking for a Velvet Brain on your network…"
        if (choice.url != brainUrl) {
            switchBrain(choice.url, notice = looking) // connect() starts discovery for DEFAULT
        } else {
            syncSettingsToEngine() // "Automatic" now, same address
            startBrainDiscovery()
            showNotice(looking)
        }
    }

    override fun onEnrollmentRequired(fingerprint: String) {
        if (!started || enrollmentDialog != null) return
        val input = EditText(this).apply {
            hint = "TV pairing code"
            inputType = InputType.TYPE_CLASS_NUMBER or InputType.TYPE_NUMBER_VARIATION_PASSWORD
            filters = arrayOf(InputFilter.LengthFilter(8))
        }
        val dialog = AlertDialog.Builder(this)
            .setTitle("Pair this TV")
            .setMessage("Match this fingerprint with the Brain startup log, then enter the code from tv-pairing-code on the Brain host.\n\n$fingerprint")
            .setView(input)
            .setPositiveButton("Pair", null)
            .setNegativeButton("Cancel", null)
            .create()
        dialog.setOnDismissListener {
            enrollmentDialog = null
        }
        dialog.setOnShowListener {
            val button = dialog.getButton(AlertDialog.BUTTON_POSITIVE)
            button.setOnClickListener {
                button.isEnabled = false
                brain.enroll(input.text.toString()) { result ->
                    if (!dialog.isShowing) return@enroll
                    result.onSuccess { dialog.dismiss() }.onFailure {
                        input.error = it.message ?: "TV pairing failed"
                        button.isEnabled = true
                    }
                }
            }
        }
        enrollmentDialog = dialog
        dialog.show()
    }

    override fun onPairing(info: JSONObject) {
        engine?.setPairingJson(info.toString())
        updateFallback {
            it.copy(
                pairCode = info.str("pair_code"),
                remoteUrl = info.str("remote_url"),
            )
        }
    }

    override fun onDolbyVisionPolicy(policy: DolbyVisionPolicy) {
        val next = when (policy) {
            is DolbyVisionPolicy.Override -> policy.value
            is DolbyVisionPolicy.Effective -> DeviceProfiles.dolbyVisionOverride(
                dolbyVisionOverride, profile.supportsDolbyVision, policy.supported,
            )
        }
        if (next == dolbyVisionOverride) return
        dolbyVisionOverride = next
        playback.setSupportsDolbyVision(allowDolbyVisionDecoder)
        if (pendingPreparedAttach == null) clearPreparedPlay()
        playbackQueue?.forgetPreResolved()
        syncSettingsToEngine()
    }

    override fun onRemoteConnected() {
        lastDeviceStateKey = ""
        syncPlayback()
    }

    override fun onRemoteCommand(command: RemoteCommand) {
        if (brain.pendingRoomPlay.hold(command)) return
        if (!command.acceptedFor(brain.viewer)) return
        when (command) {
            RemoteCommand.ProfilesChanged -> brain.onProfilesChanged()
            is RemoteCommand.DeviceAudience -> brain.onDeviceAudience(command)
            is RemoteCommand.Dpad -> onInput(command.action, command.repeat)
            // A native franchise id with a season past the first names a spine part (a plan's
            // "season 2" of the work); a part's own wire id always comes with season 1.
            is RemoteCommand.PlayMedia ->
                playMedia(
                    command.mediaId, command.season, command.episode, command.streamId,
                    seasonIsSpine = MediaIds.namesSpinePart(command.mediaId, command.season, command.displaySeason),
                    // The phone either picked an exact start (Resume / Start over) or quick-played
                    // from a card without asking; either way the TV must not raise its own Resume
                    // modal, which strands someone holding only the phone. Quick-play auto-resumes.
                    // Restart is encoded as an explicit zero. Protect an existing bookmark
                    // on early exit just as the local Start Fresh action does.
                    startFromBeginning = command.startSecs == 0.0,
                    resumeConfirmed = command.startSecs == null,
                    startAtOverride = command.startSecs,
                    displaySeason = command.displaySeason,
                )
            is RemoteCommand.SearchText -> search(command.query)
            is RemoteCommand.SkipSegment -> remoteSkipSegment(command)
            is RemoteCommand.HistoryRemoved -> handleExternalHistoryRemoved(command.mediaId)
            is RemoteCommand.SavedChanged -> handleExternalSavedChanged(command)
            is RemoteCommand.RadarChanged -> {
                if (brain.viewer?.canMonitor != true) return
                // Home includes Radar. During playback keep the detail state current and defer
                // the larger rail refresh until browsing resumes, coalescing later changes.
                radarHomePending = playPending || playback.mode == VelvetPlaybackController.Mode.MEDIA
                if (radarHomePending) brain.refreshRadar() else brain.refreshHome()
            }
            is RemoteCommand.PlayheadMoved -> onPlayheadMoved(command)
            is RemoteCommand.ProgressUpdated -> onProgressBroadcast(command.progress)
            is RemoteCommand.WatchedChanged -> onWatchedChanged(command)
            is RemoteCommand.HouseholdPrefs -> adoptHouseholdLightsOut(command.lightsOutMins, command.rev, fromEvent = true)
            is RemoteCommand.PlaybackPrefs -> adoptViewerPreferences(command.prefs)
            is RemoteCommand.WrestlingPrefs -> adoptWrestlingEnabled(command.enabled, command.rev)
            is RemoteCommand.BrainConnectivity -> {
                // Strict product rule: NEVER show browse banners or interrupt buffered/local playback.
                // Only wake a movie already held on State C (buffer exhausted) when WAN returns.
                if (command.wanOnline && activeRecoveryHold?.cause == OutageCause.BRAIN_NO_INTERNET) {
                    attemptRecoveryResume()
                }
            }
            is RemoteCommand.Control -> {
                touchOsd()
                when (command.action) {
                    PlaybackAction.PLAY -> playOrReclaim()
                    PlaybackAction.PAUSE -> playback.pause()
                    PlaybackAction.TOGGLE -> toggleOrReclaim()
                    PlaybackAction.SEEK -> command.seekSecs?.let {
                        fallbackSeek.reset()
                        playback.seekTo(it, exact = false)
                        syncPlayback(forcePosition = true)
                    }
                    PlaybackAction.STOP -> stopEverything()
                    PlaybackAction.AUDIO_TRACK_NEXT -> cycleAudio()
                    PlaybackAction.SUBTITLE_TRACK_NEXT -> cycleSubtitle()
                    PlaybackAction.NEXT_EPISODE -> {
                        val queue = playbackQueue
                        val next = queue?.nextEpisode(todayProvider())
                        if (queue != null && next != null) {
                            closeEnginePicker()
                            advanceToEpisode(
                                queue.seriesId,
                                next.season,
                                next.episode,
                                markCurrentWatched = true,
                                binge = true,
                                displaySeason = next.displaySeason,
                                specialWorkId = next.workId,
                            )
                        }
                    }
                }
            }
        }
    }

    /**
     * The playhead moved to another screen (a phone caught it, or another TV took it): pause
     * here. Left paused and quiet, the engine dims into House Lights on its own clock.
     */
    private fun onPlayheadMoved(moved: RemoteCommand.PlayheadMoved) {
        val snapshot = playback.snapshot()
        if (snapshot.mode != VelvetPlaybackController.Mode.MEDIA) return
        val previous = rollback.saved
        if (previous != null && rollback.reverting && snapshot.session == null) {
            // Between two sources there is no lease of ours to compare: any other screen that
            // takes this title has it.
            val (season, episode) = ProgressReports.wireUnit(previous.context)
            val ids = unitMediaIds(previous.context)
            if (Playheads.shouldYield(moved, profile.deviceId, ids, season, episode, null)) {
                yieldRevert(previous, moved.positionSecs, moved.ownerName)
            }
            return
        }
        val finished = finishedPart
        if (finished != null && snapshot.session == null) {
            // Likewise between two parts, whose lease the next play may already have replaced.
            val context = finished.session.context ?: return
            val (season, episode) = ProgressReports.wireUnit(context)
            val ids = unitMediaIds(context)
            if (Playheads.shouldYield(moved, profile.deviceId, ids, season, episode, null)) {
                yieldPlayback(finished.session, context, moved.positionSecs, moved.ownerName, finished.durationSecs)
                cancelPendingPlay()
                showNotice("Playing on ${moved.ownerName} now")
                syncPlayback()
            }
            return
        }
        val session = snapshot.session ?: return
        val context = session.context ?: return
        // The lease came back to this very playback (Undo): it is ours again under the same
        // id, so it stops being yielded and plays on, with no new resolve or lease.
        if (Playheads.returnsHere(moved, session.brainPlaybackId)) {
            if (yielded.isYielded(yieldKey(session))) yielded.clear()
            return
        }
        val (season, episode) = ProgressReports.wireUnit(context)
        val ids = unitMediaIds(context)
        if (!Playheads.shouldYield(moved, profile.deviceId, ids, season, episode, session.brainPlaybackId)) return
        cancelRollback()
        clearRecoveryHold()
        playback.abandonRecoveryHold()
        yieldPlayback(session, context, moved.positionSecs, moved.ownerName, snapshot.durationSecs)
        playback.pause()
        showNotice("Playing on ${moved.ownerName} now")
        syncPlayback()
    }

    /**
     * Whether [context] is a special of another work than the one its page is of. Only that work
     * goes by its number: the page's own S00E01 is another episode.
     */
    private fun isOtherWorksSpecial(context: PlayContext): Boolean {
        if (context.season != 0 || !context.isNativeWork || context.effectiveWireMediaId == context.mediaId) return false
        val pageWork = MediaIds.workIdOf(context.mediaId)
            ?: (workDetailCache[context.mediaId]?.optJSONObject("item") ?: mediaIndex[context.mediaId])?.longOrNull("work_id")
        return pageWork == null || pageWork != context.effectiveWireWorkId
    }

    /** Every id another screen can name [context]'s unit by. */
    private fun unitMediaIds(context: PlayContext): List<String> =
        if (isOtherWorksSpecial(context)) listOf(context.effectiveWireMediaId)
        else listOf(context.mediaId, context.effectiveWireMediaId)

    /** The key [yielded] tracks for [session]: its brain lease id, else the local session id. */
    private fun yieldKey(session: VelvetPlaybackController.Session): String? =
        session.brainPlaybackId?.takeIf { it.isNotBlank() }
            ?: playbackSessionId.takeIf { it.isNotEmpty() && playback.session === session }

    /**
     * This TV lost [session]'s unit to another screen. Marks it yielded first, so the pause that
     * follows writes no stale copy, then takes the other screen's position into the shelf.
     */
    private fun yieldPlayback(
        session: VelvetPlaybackController.Session,
        context: PlayContext,
        positionSecs: Double?,
        ownerName: String?,
        durationSecs: Double,
    ) {
        val key = yieldKey(session) ?: return
        val (season, episode) = ProgressReports.wireUnit(context)
        yielded.yieldTo(key, unitMediaIds(context), season, episode, positionSecs, ownerName)
        if (positionSecs != null) {
            ProgressReports.build(context, positionSecs, durationSecs, morePartsFollow = session.parts?.next != null)
                ?.let { echoProgressLocally(context, it) }
        }
    }

    /**
     * Another screen saved progress: refresh the shelf's copy. While this TV plays that title it
     * keeps its own, unless it yielded the title to that screen or sits paused on it.
     */
    private fun onProgressBroadcast(progress: JSONObject) {
        val mediaId = progress.str("media_id") ?: return
        val id = MediaIds.normalize(mediaId)
        // `local:` and `adapter:` films look the same as clips no list has named yet.
        val isClip = progress.intOrNull("season") == null && progress.intOrNull("episode") == null &&
            (id in clipIds || !id.startsWith("movie:"))
        if (isClip && remoteWatchStates.isOutdatedClip(id, progress)) return
        // A pending play may already have adopted the in-flight resolve.
        if (!playPending) cancelMatchingPreparedPlay(MediaIds.canonicalTitleKey(mediaId))
        if (remoteWatchStates.changedBy(mediaId, progress)) {
            engine?.setHistoryActionJson(EnginePayloads.watchChanged(mediaId))
        }
        // A show or work kept in the cache lists its extras with the place they were left at. A film
        // playing elsewhere is in none, and must not keep what is being read now out of the cache.
        if (isClip && (id in clipIds || responses.shows(id))) responses.invalidate(id)
        val snapshot = playback.snapshot()
        val session = snapshot.session.takeIf { snapshot.mode == VelvetPlaybackController.Mode.MEDIA }
        val playing = session?.context
        if (session != null && playing != null) {
            if (unitMediaIds(playing).any { id == MediaIds.normalize(it) }) {
                val (season, episode) = ProgressReports.wireUnit(playing)
                val sameUnit = progress.intOrNull("season") == season && progress.intOrNull("episode") == episode
                val accepted = if (yielded.isYielded(yieldKey(session))) yielded.accept(progress) else snapshot.paused && sameUnit
                if (accepted) {
                    echoProgressLocally(playing, progress)
                    if (isClip) remoteWatchStates.noteClip(id, progress)
                }
                return
            }
        }
        MediaIds.lookup(mediaIndex, mediaId)?.put("progress", progress)
        if (isClip) {
            remoteWatchStates.noteClip(id, progress)
            // The folder or extras on screen follow every report, whether or not a filter cares.
            if (id in clipIds) engine?.setHistoryActionJson(EnginePayloads.clipProgress(mediaId, progress))
        }
    }

    /**
     * Another screen marked or unmarked a title, episode, or season: invalidate cached detail
     * responses and refresh Home + any open matching series while idle.
     */
    private fun onWatchedChanged(event: RemoteCommand.WatchedChanged) {
        val tmdbId = if (MediaIds.isNativeWork(event.mediaId)) null else MediaRef.parse(event.mediaId).tmdbId
        val kind = event.kind ?: if (MediaIds.isNativeWork(event.mediaId)) "anime" else "series"
        responses.invalidate(ResponseCache.titleTag(kind, tmdbId, event.mediaId))
        remoteWatchStates.forget(event.mediaId)
        if (event.scope == "title" && event.watched != null && (event.kind == "movie" || event.mediaId.startsWith("movie:"))) {
            engine?.setHistoryActionJson(EnginePayloads.externalWatchedChanged(event.mediaId, event.watched))
        } else {
            engine?.setHistoryActionJson(EnginePayloads.watchChanged(event.mediaId))
        }
        if (event.scope == "season") {
            if (MediaIds.isNativeWork(event.mediaId)) {
                val workId = event.workId ?: MediaIds.lookup(mediaIndex, event.mediaId)?.longOrNull("work_id")
                episodeProgress.forgetWork(event.mediaId, workId)
            } else {
                episodeProgress.forget(tmdbId, event.mediaId)
            }
        }
        invalidateWatchedPrepare(event.mediaId)
        val snapshot = playback.snapshot()
        if (event.watched != null) {
            playbackQueue?.let { queue ->
                if (queue.applyWatchedChanged(
                        mediaId = event.mediaId,
                        scope = event.scope,
                        watched = event.watched,
                        season = event.season,
                        episode = event.episode,
                        workId = event.workId,
                        kind = event.kind,
                        todayIso = todayProvider(),
                    )
                ) {
                    pushPlaybackQueueJson(queue, snapshot.durationSecs)
                }
            }
        }
        val refresh = shownRefreshFor(event, kind, tmdbId)
        if (snapshot.mode == VelvetPlaybackController.Mode.MEDIA) {
            // What plays need not be in that list, so its end alone would not read it again.
            if (refresh != null) staleShown = StaleShown(seriesGeneration, seasonGeneration, refresh)
            return
        }
        brain.refreshHome()
        refresh?.invoke()
    }

    /** How to read the list on screen again, if the mark shows in it. */
    private fun shownRefreshFor(event: RemoteCommand.WatchedChanged, kind: String, tmdbId: Long?): (() -> Unit)? {
        val shown = shownSeries ?: return null
        val shownMediaId = shown.mediaId
        if (shownMediaId != null && MediaIds.isNativeWork(shownMediaId)) {
            val spineContains = event.workId != null &&
                workSpineByMediaId[shownMediaId]?.values?.contains(event.workId) == true
            if (MediaIds.normalize(shownMediaId) == MediaIds.normalize(event.mediaId) || spineContains) {
                if (listChangesWith(shown, event.season, event.episode, event.workId)) {
                    return { refreshShownWorkSeries(shownMediaId, event.workId) }
                }
            } else if (event.season == 0 && listsSpecial(shown, event)) {
                return { refreshShownWorkSeries(shownMediaId, null) }
            }
            return null
        }
        return shownSeriesRefresh(kind, tmdbId, event.mediaId)
    }

    /** Back from the player: reads the list again once the Brain has every place that was left. */
    private fun refreshStaleShown() {
        val stale = staleShown ?: return
        staleShown = null
        progressGate.runAfterAllProgress {
            if (stale.seriesGeneration == seriesGeneration && stale.seasonGeneration == seasonGeneration) stale.refresh()
        }
    }

    /** Play, unless this TV yielded what it shows: then start it again where the other screen is. */
    private fun playOrReclaim() {
        val hold = activeRecoveryHold
        if (hold != null) {
            hold.startedAtMs = SystemClock.elapsedRealtime()
            hold.autoResumeExpired = false
            main.removeCallbacks(recoveryCapRunnable)
            main.postDelayed(recoveryCapRunnable, OutageRecovery.MAX_AUTO_RESUME_MS)
            playback.setRecoveryPlayWhenReady(true)
            showNotice(OutageRecovery.holdNotice(hold.cause), persist = true)
            attemptRecoveryResume()
            return
        }
        if (!reclaimYielded()) playback.play()
    }

    private fun toggleOrReclaim() {
        val hold = activeRecoveryHold
        if (hold != null) {
            if (hold.autoResumeExpired || !playback.recoveryPlayWhenReady()) {
                playOrReclaim()
            } else {
                playback.setRecoveryPlayWhenReady(false)
                showNotice("Paused — press Play to resume when reconnected.", persist = true)
            }
            return
        }
        if (!(playback.snapshot().paused && reclaimYielded())) playback.toggle()
    }

    /**
     * A resume of a yielded playback never continues from the TV's stale place (and its old
     * lease id would be refused anyway). It plays the title again from the other screen's
     * position, which mints a fresh lease. The old playback stays yielded until the new one
     * starts, so a Back while it resolves still writes nothing stale.
     */
    private fun reclaimYielded(): Boolean {
        val snapshot = playback.snapshot()
        if (snapshot.mode != VelvetPlaybackController.Mode.MEDIA) return false
        val session = snapshot.session ?: return false
        if (!yielded.isYielded(yieldKey(session))) return false
        val context = session.context ?: return false
        val start = yielded.resumeAt()
        fallbackSeek.reset()
        playMedia(
            context.mediaId,
            context.season,
            context.episode,
            null,
            resumeConfirmed = true,
            seasonIsSpine = context.isNativeWork,
            displaySeason = context.displaySeason,
            specialWorkId = context.effectiveWireWorkId.takeIf { context.season == 0 },
            startAtOverride = start,
        )
        return true
    }

    private fun search(query: String) {
        val generation = ++searchGeneration
        if (query.isBlank()) {
            searchResults = null
            searchEntities = null
            publishHome()
            return
        }
        val q = query.trim()
        val owner = brain.viewer
        val saved = brain.savedRevision
        var restarted = false
        fun retryIfStale(): Boolean {
            if (owner !== brain.viewer || generation != searchGeneration) return true
            if (saved != brain.savedRevision) {
                if (!restarted) {
                    restarted = true
                    search(q)
                }
                return true
            }
            return false
        }
        // Local recall paints first (sub-50 ms); the brain's full search merges in behind it,
        // appending only new titles so the focused poster never moves.
        val paint = SearchPaint()
        brain.recall(q) { result ->
            if (retryIfStale()) return@recall
            result.onSuccess { body ->
                val works = body.optJSONArray("works") ?: JSONArray()
                val entities = body.optJSONArray("entities") ?: JSONArray()
                // An empty recall paints nothing; the provider's answer (or its failure) speaks.
                val rail = paint.onRecall(searchResults?.takeIf { it.first == q }?.second, works, entities)
                    ?: return@onSuccess
                searchEntities = q to entities
                for (item in works.objects()) item.str("id")?.let { mediaIndex.putIfAbsent(it, item) }
                searchResults = q to rail
                // Same query either way: the engine keeps focus, it just gets the richer rail.
                publishHome(newSearch = true)
                requestSearchArt(works)
            }
        }
        brain.search(q) { result ->
            if (retryIfStale()) return@search
            result.onSuccess { results ->
                for (item in results.objects()) item.str("id")?.let { mediaIndex.putIfAbsent(it, item) }
                searchResults = q to paint.onRemote(searchResults?.takeIf { it.first == q }?.second, results)
                publishHome(newSearch = true)
                requestSearchArt(results)
                if (engine == null) showNotice("${searchResults?.second?.length() ?: 0} results for “$q”")
            }.onFailure {
                if (paint.shouldNoticeFailure()) showNotice(contentBlockedNotice(it) ?: "Search failed: ${it.message}")
            }
        }
    }

    // ---- Connections (Detail strip and Connection Wall) -----------------------------------

    private fun loadConnections(mediaId: String) {
        val owner = brain.viewer
        fun read() {
            val saved = brain.savedRevision
            brain.fetchMediaConnections(mediaId) { result ->
                if (owner !== brain.viewer) return@fetchMediaConnections
                if (saved != brain.savedRevision) {
                    read()
                    return@fetchMediaConnections
                }
                result.onSuccess { list ->
                    engine?.setConnectionsJson(
                        JSONObject().put("media_id", mediaId).put("connections", list).toString(),
                    )
                }
            }
        }
        read()
    }

    /** Local graph first for an instant wall, then the enriched answer; the engine keeps focus. */
    private fun openConnection(command: EngineCommand.OpenConnection) {
        val generation = ++wallGeneration
        fun deliver(payload: VelvetBrainClient.ParsedPayload) {
            payload.json.optJSONArray("items")?.objects()?.forEach(::indexBrowsed)
            engine?.setConnectionWallJson(payload.raw)
            if (engine != null) artwork.prefetchNext(payload.artPlan, newScreen = true)
        }
        cachedFetch(
            key = null,
            fetch = { brain.fetchConnectionWall(command.kind, command.id, command.role, localOnly = true, done = it) },
            titles = { null },
            artPlanForHit = ArtworkPlan::forFeedPage,
            isCurrent = { generation == wallGeneration },
        ) { local ->
            if (generation != wallGeneration) return@cachedFetch
            val localRevision = brain.savedRevision
            local.onSuccess(::deliver)
            cachedFetch(
                key = null,
                fetch = { brain.fetchConnectionWall(command.kind, command.id, command.role, localOnly = false, done = it) },
                titles = { null },
                artPlanForHit = ArtworkPlan::forFeedPage,
                isCurrent = { generation == wallGeneration },
            ) { full ->
                if (generation != wallGeneration) return@cachedFetch
                full.onSuccess(::deliver).onFailure {
                    if (local.isFailure || localRevision != brain.savedRevision || contentBlockedNotice(it) != null) {
                        showNotice(contentBlockedNotice(it) ?: "Could not load ${command.name.ifEmpty { "this wall" }}: ${it.message}")
                    }
                }
            }
        }
    }

    private fun requestSearchArt(results: JSONArray) {
        if (engine == null) return
        results.objects().take(SEARCH_ART).forEach { item ->
            item.str("poster_path")?.let { artwork.request(ArtRequest(it, ArtVariant.POSTER)) }
        }
    }

    // ---- Feeds and series -----------------------------------------------------------------

    /**
     * Answers from [responses] at once when it can, and otherwise asks the brain. [titles]
     * says whose progress an answer shows, or null if it is not worth keeping. A null [key]
     * is never cached.
     */
    private fun cachedFetch(
        key: String?,
        fetch: ((Result<VelvetBrainClient.ParsedPayload>) -> Unit) -> Unit,
        titles: (VelvetBrainClient.ParsedPayload) -> Set<String>?,
        artPlanForHit: (JSONObject) -> List<ArtRequest>,
        isCurrent: () -> Boolean = { true },
        done: (Result<VelvetBrainClient.ParsedPayload>) -> Unit,
    ) {
        val hit = key?.let(responses::get)
        if (hit != null) {
            val json = JSONObject(hit)
            return done(Result.success(VelvetBrainClient.ParsedPayload(hit, json, artPlanForHit(json))))
        }
        val owner = brain.viewer
        fun read() {
            val asked = responses.revision
            val clipsAsked = remoteWatchStates.clipRevision
            val saved = brain.savedRevision
            fetch { result ->
                if (owner !== brain.viewer || !isCurrent()) return@fetch
                // A stale raw page would undo a Saved or policy change in Zig even if the cache
                // refused to keep it. Re-read once per change, including uncached pages.
                if (saved != brain.savedRevision) {
                    read()
                    return@fetch
                }
                val fresh = result.map { withClipReports(it, clipsAsked) }
                if (key != null) fresh.onSuccess { payload ->
                    titles(payload)?.let { responses.put(key, payload.raw, it, asked) }
                }
                done(fresh)
            }
        }
        read()
    }

    /** Only an answer with something in it: an empty one should be asked for again. */
    private fun showTitles(tmdbId: Long, body: JSONObject): Set<String>? =
        if (body.has("item") || (body.optJSONArray("episodes")?.length() ?: 0) > 0) {
            setOf(ResponseCache.showTag(tmdbId)) + extraTags(body)
        } else {
            null
        }

    private fun invalidateInFlightHistoryFeed() {
        val stale = inFlightFeed
        if (stale != null && stale.feed.startsWith("history_")) {
            inFlightFeed = null
            // Discard the pre-removal response and immediately re-fetch fresh page 1 so
            // the engine never stalls waiting out its 12s feed-loading timeout.
            loadFeed(stale.copy(page = 1, append = false))
        }
    }

    private fun loadFeed(command: EngineCommand.LoadFeed) {
        if (!command.append && command.feed.startsWith("saved_")) brain.refreshRadar()
        if (!command.append) {
            detailNavGeneration++
            inFlightFeedCall?.cancel()
            inFlightFeedCall = null
        }
        // A new feed also orphans the old one's next page. An append never orphans a first page.
        val appendGeneration = ++feedAppendGeneration
        val replaceGeneration = if (command.append) feedGeneration else ++feedGeneration
        inFlightFeed = command
        fun executeFetch() {
            if (replaceGeneration != feedGeneration) return
            if (command.append && appendGeneration != feedAppendGeneration) return
            cachedFetch(
                key = ResponseCache.feedCacheKey(command.feed, command.page, command.append),
                fetch = { cb ->
                    val call = brain.fetchFeed(command.feed, command.page, command.filter, cb)
                    if (!command.append) inFlightFeedCall = call
                },
                titles = { payload -> payload.titleTags },
                artPlanForHit = { ArtworkPlan.forFeedPage(it, loadPlaybackSettings().posterSize.columns) },
                isCurrent = {
                    replaceGeneration == feedGeneration &&
                        (!command.append || appendGeneration == feedAppendGeneration)
                },
            ) { result ->
                if (replaceGeneration != feedGeneration) return@cachedFetch
                if (command.append && appendGeneration != feedAppendGeneration) return@cachedFetch
                if (inFlightFeed?.feed == command.feed) inFlightFeed = null
                if (!command.append) inFlightFeedCall = null
                result.onSuccess { payload ->
                    payload.json.optJSONArray("items")?.objects()?.forEach(::indexBrowsed)
                    engine?.setFeedJson(payload.raw, command.append, command.gen)
                    if (engine != null) {
                        artwork.clearTransientFailures(payload.artPlan.map { it.key })
                        artwork.prefetchNext(payload.artPlan, newScreen = !command.append)
                    }
                }.onFailure {
                    engine?.setFeedJson(EnginePayloads.REQUEST_FAILED, command.append, command.gen)
                    showNotice(contentBlockedNotice(it) ?: "Could not load titles: ${it.message}")
                }
            }
        }
        // Serialize live History feed loads, and Library pages that go by watch state (a smart
        // playlist may without saying so), behind any in-flight POST /api/v1/progress so exiting
        // playback there always observes the newly committed progress row.
        if (command.feed.startsWith("history_") || command.feed.startsWith("library:shelf:") || command.filter.watch != null) {
            progressGate.runAfterAllProgress { executeFetch() }
        } else {
            executeFetch()
        }
    }

    /** Only the newest request answers the engine, and only while its viewer is still here. */
    private fun fetchLibraryFacets(section: String) {
        val generation = ++libraryFacetsGeneration
        val owner = brain.viewer
        libraryFacetsCall?.cancel()
        fun read() {
            if (generation != libraryFacetsGeneration || owner !== brain.viewer || isDestroyed) return
            val saved = brain.savedRevision
            libraryFacetsCall = brain.fetchLibraryFacets(section) { result ->
                if (generation != libraryFacetsGeneration || owner !== brain.viewer || isDestroyed) return@fetchLibraryFacets
                // Tightened since it was asked: the lists may name what this viewer may no longer see.
                if (saved != brain.savedRevision) {
                    read()
                    return@fetchLibraryFacets
                }
                engine?.setLibraryFacetsJson(result.getOrDefault(EnginePayloads.REQUEST_FAILED))
            }
        }
        // What a smart playlist holds, and with it what it can be narrowed by, may go by watch state.
        if (section.startsWith("shelf:")) progressGate.runAfterAllProgress(::read) else read()
    }

    /** The newest request of one kind. Only it may answer. */
    private class ClipRequest {
        var generation = 0
        var call: okhttp3.Call? = null

        fun drop() {
            generation++
            call?.cancel()
            call = null
        }
    }

    /**
     * Reads a folder's videos or a title's extras. What just stopped playing may be among them, so
     * this waits for the progress on its way to the Brain.
     */
    private fun loadClips(
        request: ClipRequest,
        fetch: ((Result<VelvetBrainClient.ParsedPayload>) -> Unit) -> okhttp3.Call?,
        done: (Result<VelvetBrainClient.ParsedPayload>) -> Unit,
    ) {
        request.drop()
        val generation = request.generation
        val owner = brain.viewer
        fun isCurrent() = generation == request.generation && owner === brain.viewer && !isDestroyed
        fun read() {
            if (!isCurrent()) return
            val asked = remoteWatchStates.clipRevision
            val saved = brain.savedRevision
            request.call = fetch { answer ->
                if (!isCurrent()) return@fetch
                // Tightened since it was asked: the list may name what this viewer may no longer see.
                if (saved != brain.savedRevision) {
                    read()
                    return@fetch
                }
                val result = answer.map { withClipReports(it, asked) }
                done(result)
                result.onSuccess { if (engine != null) artwork.prefetchNext(it.artPlan) }
            }
        }
        progressGate.runAfterAllProgress(::read)
    }

    /** [payload], asked for at [RemoteWatchStates.clipRevision] [asked], with what other screens reported on its clips since. */
    private fun withClipReports(payload: VelvetBrainClient.ParsedPayload, asked: Long): VelvetBrainClient.ParsedPayload =
        if (remoteWatchStates.freshenClips(payload.json, asked)) payload.copy(raw = payload.json.toString()) else payload

    /** The Brain's word that something is gone or not for this viewer, unlike an answer that never came. */
    private fun isRemoved(error: Throwable): Boolean =
        brain.isNotFound(error) || (error as? BrainHttpFailure)?.isContentBlocked == true

    /**
     * Each of [clips] (`CollectionEntry` or `ExtraItem`) plays under its own id, as a film. The
     * Brain leaves out the progress of one never started, so an absent one clears what was known.
     */
    private fun indexClips(clips: JSONArray?) {
        for (clip in clips?.objects().orEmpty()) {
            val id = clip.str("media_id") ?: clip.str("id") ?: continue
            clipIds += MediaIds.normalize(id)
            val item = mediaIndex[id] ?: JSONObject().put("id", id).put("kind", "movie")
                .putOpt("title", clip.str("title") ?: clip.str("filename"))
                .putOpt("runtime_mins", clip.intOrNull("duration_secs")?.takeIf { it > 0 }?.let { (it + 59) / 60 })
            // An answer that left before the report on its way knows less than the report does.
            if (!progressGate.hasInFlight(MediaIds.canonicalTitleKey(id, null))) {
                item.put("progress", clip.optJSONObject("progress"))
            }
            mediaIndex[id] = item
            browsedItems[id] = item
        }
    }

    /** Tags that drop a cached detail once one of its extras was watched. */
    private fun extraTags(body: JSONObject): List<String> =
        body.optJSONArray("extras")?.objects().orEmpty().mapNotNull { it.str("id")?.let(MediaIds::normalize) }

    private fun loadSeries(command: EngineCommand.LoadSeries) {
        if (shownSeries?.tmdbId != command.tmdbId) detailNavGeneration++
        val generation = ++seriesGeneration
        seasonGeneration++ // a season still loading belongs to the previous show
        shownSeries = ShownSeries(command.tmdbId, command.mediaId, null, command)
        cachedFetch(
            key = ResponseCache.seriesKey(command.tmdbId),
            fetch = { brain.fetchSeries(command.tmdbId, onResult = it) },
            titles = { payload -> showTitles(command.tmdbId, payload.json) },
            artPlanForHit = ArtworkPlan::forSeries,
            isCurrent = { generation == seriesGeneration },
        ) { result ->
            if (generation != seriesGeneration) return@cachedFetch
            result.onSuccess { payload ->
                indexSeries(command.tmdbId, command.mediaId, payload.json)
                shownSeries?.takeIf { it.tmdbId == command.tmdbId && it.season == null }?.let {
                    shownSeries = it.copy(season = payload.json.intOrNull("active_season"), pendingRequest = null)
                }
                engine?.setSeriesJson(payload.raw)
                if (engine != null) artwork.prefetchNext(payload.artPlan)
            }.onFailure {
                engine?.setSeriesJson(EnginePayloads.REQUEST_FAILED)
                showNotice(contentBlockedNotice(it) ?: "Could not load episodes: ${it.message}")
            }
        }
    }

    private fun loadSeason(command: EngineCommand.LoadSeason) {
        val generation = ++seasonGeneration
        shownSeries = ShownSeries(
            command.tmdbId,
            shownSeries?.takeIf { it.tmdbId == command.tmdbId }?.mediaId,
            command.season,
        )
        cachedFetch(
            key = ResponseCache.seasonKey(command.tmdbId, command.season),
            fetch = { brain.fetchSeason(command.tmdbId, command.season, it) },
            titles = { payload -> showTitles(command.tmdbId, payload.json) },
            artPlanForHit = ArtworkPlan::forSeason,
            isCurrent = { generation == seasonGeneration },
        ) { result ->
            if (generation != seasonGeneration) return@cachedFetch
            result.onSuccess { payload ->
                episodeProgress.rememberAll(command.tmdbId, payload.json.optJSONArray("episodes"))
                engine?.setSeriesJson(payload.raw)
                if (engine != null) artwork.prefetchNext(payload.artPlan)
            }.onFailure {
                engine?.setSeriesJson(EnginePayloads.REQUEST_FAILED)
                showNotice(contentBlockedNotice(it) ?: "Could not load season ${command.season}: ${it.message}")
            }
        }
    }

    /**
     * A show without a TMDb id: one an addon lists by IMDb id, or one only the Brain's own files
     * know, which stays under its `lshow_…` id. For the former, the engine carries on under the TMDb id the Brain
     * answers with, so everything after this load is [loadSeason] and the usual play path. Without
     * TMDb the answer keeps the IMDb id, and so does the screen.
     */
    private fun loadSeriesByShowId(command: EngineCommand.LoadSeriesByShowId) {
        if (shownSeries?.mediaId != command.mediaId) detailNavGeneration++
        val generation = ++seriesGeneration
        seasonGeneration++
        shownSeries = ShownSeries(0L, command.mediaId, null, command)
        fun tmdbIdOf(json: JSONObject) =
            json.optJSONObject("item")?.optJSONObject("ids")?.longOrNull("tmdb")?.takeIf { it > 0L }
        cachedFetch(
            key = "series:${command.showId}",
            fetch = { brain.fetchSeries(command.showId, onResult = it) },
            titles = { payload ->
                tmdbIdOf(payload.json)?.let { showTitles(it, payload.json) }
                    ?: (setOf(MediaIds.normalize(command.mediaId)) + extraTags(payload.json)).takeIf { payload.json.has("item") }
            },
            artPlanForHit = ArtworkPlan::forSeries,
            isCurrent = { generation == seriesGeneration },
        ) { result ->
            if (generation != seriesGeneration) return@cachedFetch
            result.onSuccess { payload ->
                val tmdbId = tmdbIdOf(payload.json)
                val item = payload.json.optJSONObject("item")
                if (tmdbId != null) {
                    indexSeries(tmdbId, command.mediaId, payload.json)
                } else {
                    item?.let(::indexBrowsed)
                    indexClips(payload.json.optJSONArray("extras"))
                    episodeProgress.rememberAll(null, payload.json.optJSONArray("episodes"), command.mediaId)
                }
                shownSeries = ShownSeries(
                    tmdbId ?: 0L,
                    item?.str("id") ?: command.mediaId,
                    payload.json.intOrNull("active_season"),
                )
                engine?.setSeriesJson(payload.raw)
                if (engine != null) artwork.prefetchNext(payload.artPlan)
            }.onFailure {
                engine?.setSeriesJson(EnginePayloads.REQUEST_FAILED)
                showNotice(
                    contentBlockedNotice(it)
                        ?: if (brain.isNotFound(it) && MediaIds.isLocalShowId(command.showId)) {
                            "This show’s folder isn’t available right now."
                        } else if (brain.isNotFound(it)) {
                            "No episode list for this show. A TMDb key in Setup can add it."
                        } else {
                            "Could not load episodes: ${it.message}"
                        },
                )
            }
        }
    }

    private fun loadSeasonByShowId(command: EngineCommand.LoadSeasonByShowId) {
        val generation = ++seasonGeneration
        shownSeries = shownSeries?.copy(season = command.season, pendingRequest = null)
        brain.fetchSeason(command.showId, command.season) { result ->
            if (generation != seasonGeneration) return@fetchSeason
            result.onSuccess { payload ->
                episodeProgress.rememberAll(null, payload.json.optJSONArray("episodes"), "series:${command.showId}")
                engine?.setSeriesJson(payload.raw)
                if (engine != null) artwork.prefetchNext(payload.artPlan)
            }.onFailure {
                engine?.setSeriesJson(EnginePayloads.REQUEST_FAILED)
                showNotice(contentBlockedNotice(it) ?: "Could not load season ${command.season}: ${it.message}")
            }
        }
    }

    private fun rememberWorkSpine(mediaId: String, adapted: JSONObject) {
        workDetailCache[mediaId] = adapted
        val activeSeason = adapted.intOrNull("active_season")
        val eps = adapted.optJSONArray("episodes")
        if (activeSeason != null && eps != null) {
            workSeasonEpisodesCache[mediaId to activeSeason] = eps
        }
        val map = HashMap<Int, Long>()
        for (s in adapted.optJSONArray("seasons")?.objects().orEmpty()) {
            val sNum = s.intOrNull("season_number") ?: continue
            // The Specials have no work of their own, only one to ask for them.
            val wid = (s.longOrNull("work_id") ?: s.longOrNull("listed_by"))?.takeIf { it > 0L } ?: continue
            map[sNum] = wid
        }
        if (map.isNotEmpty()) {
            workSpineByMediaId[mediaId] = map
        }
        indexClips(adapted.optJSONArray("extras"))
        adapted.optJSONObject("item")?.let { item ->
            indexBrowsed(item)
            // Only native ids alias the spine item; a legacy `anime:<tmdb>` card keeps its own
            // TMDb-backed entry (direct plays from it stay on TMDb numbering).
            if (item.str("id") != mediaId && MediaIds.isNativeWork(mediaId)) {
                indexBrowsed(JSONObject(item.toString()).put("id", mediaId))
            }
        }
    }

    /**
     * Whether a mark or a play of this unit shows in the list on screen. The Specials list only
     * changes with a special, and a part's only with its own episodes and the specials among them.
     */
    private fun listChangesWith(shown: ShownSeries, season: Int?, episode: Int?, workId: Long?): Boolean {
        if (shown.season == 0) return season == 0
        if (season != 0) return true
        val listed = workSeasonEpisodesCache[(shown.mediaId ?: return true) to (shown.season ?: return true)] ?: return true
        return listed.objects().any { it.isUnit(0, episode ?: it.optInt("episode", -1), workId) }
    }

    /** Whether the list on screen has the marked special. Its work need not be a part this viewer sees. */
    private fun listsSpecial(shown: ShownSeries, event: RemoteCommand.WatchedChanged): Boolean {
        val work = event.workId ?: MediaIds.workIdOf(event.mediaId) ?: return false
        return workSeasonEpisodesCache[(shown.mediaId ?: return false) to (shown.season ?: return false)]
            ?.objects().orEmpty().any {
                it.optInt("season", -1) == 0 && it.longOrNull("work_id") == work &&
                    (event.episode == null || it.optInt("episode", -1) == event.episode)
            }
    }

    private fun workPart(mediaId: String, season: Int): JSONObject? =
        workDetailCache[mediaId]
            ?.optJSONArray("seasons")
            ?.objects()
            ?.firstOrNull { it.optInt("season_number", -1) == season }

    /**
     * Unified PlayContext builder across cold play, detail play, Continue Watching, warm
     * pre-resolve, and resume prompt: binds native `al:` / `work:` multi-cour spine parts to
     * their real `work_id` / `media_id` / `kind` and restores per-episode progress.
     */
    private fun buildPlayContext(
        mediaId: String,
        item: JSONObject?,
        season: Int?,
        episode: Int?,
        seasonIsSpine: Boolean = false,
        displaySeason: Int? = null,
        specialWorkId: Long? = null,
    ): PlayContext {
        val raw = PlayContext.of(mediaId, item, season, episode)
        val base = if (raw.season == 0 && displaySeason != null && displaySeason >= 0) raw.copy(displaySeason = displaySeason) else raw
        if (!base.isNativeWork) return episodeProgress.apply(base)
        val detail = workDetailCache[mediaId]
        val bound = WorkDetailAdapter.bindSpinePart(base, detail, seasonIsSpineIndex = seasonIsSpine, specialWorkId = specialWorkId)
            .let { it.copy(unitTitle = listedUnit(it)?.str("title")) }
        val targetSeason = bound.season ?: 1
        val targetEpisode = bound.episode
        if (targetEpisode != null) {
            val epProgress = listedUnit(bound)?.optJSONObject("progress")
            if (epProgress != null) {
                val existing = bound.item?.optJSONObject("progress")?.takeIf {
                    it.intOrNull("episode") == targetEpisode &&
                        (it.intOrNull("season") == targetSeason || (targetSeason != 0 && !seasonIsSpine && it.intOrNull("season") == 1))
                }
                val existingAt = existing?.str("last_played")?.let { runCatching { java.time.Instant.parse(it) }.getOrNull() }
                val cachedAt = epProgress.str("last_played")?.let { runCatching { java.time.Instant.parse(it) }.getOrNull() }
                val shouldAdopt = existing == null ||
                    (cachedAt != null && (existingAt == null || cachedAt.isAfter(existingAt)))
                if (shouldAdopt) {
                    val updated = bound.item?.let { JSONObject(it.toString()) } ?: JSONObject()
                    updated.put(
                        "progress",
                        JSONObject(epProgress.toString())
                            .put("season", targetSeason)
                            .put("episode", targetEpisode)
                            .apply { if (targetSeason == 0) putOpt("work_id", bound.effectiveWireWorkId) },
                    )
                    return episodeProgress.apply(bound.copy(item = updated))
                }
            }
        }
        return episodeProgress.apply(bound)
    }

    /** The row of [context]'s episode in the list it was picked from, if that was read. */
    private fun listedUnit(context: PlayContext, season: Int? = context.season): JSONObject? {
        val number = season ?: 1
        val episode = context.episode ?: return null
        return workSeasonEpisodesCache[context.mediaId to (context.displaySeason ?: number)]
            ?.objects()
            ?.firstOrNull { it.isUnit(number, episode, context.effectiveWireWorkId) }
    }

    private fun workTitles(requestedId: String, body: JSONObject): Set<String>? {
        if (!body.has("item") && (body.optJSONArray("episodes")?.length() ?: 0) == 0) return null
        val tags = HashSet<String>(3)
        tags += MediaIds.normalize(requestedId)
        body.optJSONObject("item")?.let { item ->
            item.str("id")?.let { tags += MediaIds.normalize(it) }
            item.optJSONObject("ids")?.longOrNull("tmdb")?.takeIf { it > 0L }?.let {
                tags += ResponseCache.showTag(it)
            }
        }
        tags += extraTags(body)
        return tags
    }

    private fun prefetchFocus(command: EngineCommand.PrefetchFocus) {
        if (!resumed || playPending || playback.mode == VelvetPlaybackController.Mode.MEDIA) return
        cancelFocusPrefetch()
        val existingItem = MediaIds.lookup(mediaIndex, command.mediaId)
        if (existingItem != null && engine != null) {
            val heroArt = ArrayList<ArtRequest>(2)
            existingItem.str(ArtVariant.BACKDROP.field)?.let { heroArt += ArtRequest(it, ArtVariant.BACKDROP) }
            existingItem.str(ArtVariant.CLEARLOGO.field)?.let { heroArt += ArtRequest(it, ArtVariant.CLEARLOGO) }
            if (heroArt.isNotEmpty()) artwork.prefetchNext(heroArt)
        }
        val normalizedId = MediaIds.normalize(command.mediaId)
        val now = SystemClock.elapsedRealtime()
        val lastAt = recentFocusPrefetchAtMs[normalizedId]
        if (lastAt != null && now - lastAt < FOCUS_PREFETCH_COOLDOWN_MS) return
        if (recentFocusPrefetchAtMs.size >= FOCUS_PREFETCH_COOLDOWN_MAX_ENTRIES) {
            recentFocusPrefetchAtMs.entries.removeAll { now - it.value >= FOCUS_PREFETCH_COOLDOWN_MS }
            if (recentFocusPrefetchAtMs.size >= FOCUS_PREFETCH_COOLDOWN_MAX_ENTRIES) {
                recentFocusPrefetchAtMs.clear()
            }
        }
        recentFocusPrefetchAtMs[normalizedId] = now
        val generation = focusPrefetchGeneration

        when {
            MediaIds.isNativeWork(command.mediaId) -> {
                val key = ResponseCache.workKey(command.mediaId)
                if (responses.get(key) != null) return
                val asked = responses.revision
                val clipsAsked = remoteWatchStates.clipRevision
                focusPrefetchCall = brain.fetchWorkDetail(command.mediaId, null, prefetch = true) { result ->
                    if (generation != focusPrefetchGeneration) return@fetchWorkDetail
                    focusPrefetchCall = null
                    result.map { withClipReports(it, clipsAsked) }.onSuccess { payload ->
                        workTitles(command.mediaId, payload.json)?.let { responses.put(key, payload.raw, it, asked) }
                        rememberWorkSpine(command.mediaId, payload.json)
                        val nativeId = payload.json.optJSONObject("item")?.str("id")
                            ?.takeIf { it != command.mediaId && MediaIds.isNativeWork(it) }
                        if (nativeId != null) rememberWorkSpine(nativeId, payload.json)
                        if (engine != null) artwork.prefetchNext(payload.artPlan)
                    }
                }
            }
            (command.kind == "series" || command.kind == "anime") && command.tmdbId != null && command.tmdbId > 0L -> {
                val tmdbId = command.tmdbId
                val key = ResponseCache.seriesKey(tmdbId)
                if (responses.get(key) != null) return
                val asked = responses.revision
                val clipsAsked = remoteWatchStates.clipRevision
                focusPrefetchCall = brain.fetchSeries(tmdbId, prefetch = true) { result ->
                    if (generation != focusPrefetchGeneration) return@fetchSeries
                    focusPrefetchCall = null
                    result.map { withClipReports(it, clipsAsked) }.onSuccess { payload ->
                        showTitles(tmdbId, payload.json)?.let { responses.put(key, payload.raw, it, asked) }
                        indexSeries(tmdbId, command.mediaId, payload.json)
                        if (engine != null) artwork.prefetchNext(payload.artPlan)
                    }
                }
            }
            command.kind == "movie" && existingItem == null -> {
                focusPrefetchCall = brain.fetchMedia(command.mediaId, prefetch = true) { result ->
                    if (generation != focusPrefetchGeneration) return@fetchMedia
                    focusPrefetchCall = null
                    result.onSuccess { body ->
                        val item = when {
                            body.has("id") -> body
                            else -> body.optJSONObject("item") ?: body.optJSONObject("media")
                        }
                        if (item != null) {
                            mediaIndex[command.mediaId] = item
                            if (engine != null) {
                                val heroArt = ArrayList<ArtRequest>(2)
                                item.str(ArtVariant.BACKDROP.field)?.let { heroArt += ArtRequest(it, ArtVariant.BACKDROP) }
                                item.str(ArtVariant.CLEARLOGO.field)?.let { heroArt += ArtRequest(it, ArtVariant.CLEARLOGO) }
                                if (heroArt.isNotEmpty()) artwork.prefetchNext(heroArt)
                            }
                        }
                    }
                }
            }
        }
    }

    private fun loadWork(command: EngineCommand.LoadWork) {
        if (shownSeries?.mediaId != command.mediaId) detailNavGeneration++
        val generation = ++seriesGeneration
        seasonGeneration++
        shownSeries = ShownSeries(0L, command.mediaId, null, command)
        cachedFetch(
            key = ResponseCache.workKey(command.mediaId),
            fetch = { brain.fetchWorkDetail(command.mediaId, command.workId, onResult = it) },
            titles = { payload -> workTitles(command.mediaId, payload.json) },
            artPlanForHit = ArtworkPlan::forSeries,
            isCurrent = { generation == seriesGeneration },
        ) { result ->
            if (generation != seriesGeneration) return@cachedFetch
            result.onSuccess { payload ->
                rememberWorkSpine(command.mediaId, payload.json)
                // A legacy `anime:<tmdb>` open continues under the spine's native id (the engine
                // switches to it), so season loads, plays and refreshes all resolve the same cache.
                val nativeId = payload.json.optJSONObject("item")?.str("id")
                    ?.takeIf { it != command.mediaId && MediaIds.isNativeWork(it) }
                if (nativeId != null) rememberWorkSpine(nativeId, payload.json)
                val shownId = nativeId ?: command.mediaId
                shownSeries?.takeIf { it.mediaId == command.mediaId && it.season == null }?.let {
                    shownSeries = it.copy(mediaId = shownId, season = payload.json.intOrNull("active_season"), pendingRequest = null)
                }
                engine?.setSeriesJson(payload.raw)
                if (engine != null) artwork.prefetchNext(payload.artPlan)
            }.onFailure {
                val fallback = command.fallbackTmdbId
                if (fallback != null && brain.isNotFound(it)) {
                    // No AniList match for this TMDb show: quietly open the legacy series view.
                    loadSeries(EngineCommand.LoadSeries(fallback, command.mediaId))
                    return@cachedFetch
                }
                if (command.fallbackImdbId != null && brain.isNotFound(it)) {
                    loadSeriesByShowId(EngineCommand.LoadSeriesByShowId(command.fallbackImdbId, command.mediaId))
                    return@cachedFetch
                }
                engine?.setSeriesJson(EnginePayloads.REQUEST_FAILED)
                // Viewer copy stays plain (no HTTP codes or paths); the cause goes to the log.
                Log.w(TAG, "work detail ${command.mediaId} failed", it)
                showNotice(contentBlockedNotice(it) ?: "Couldn’t load this anime right now")
            }
        }
    }

    private fun loadWorkSeason(command: EngineCommand.LoadWorkSeason) {
        val generation = ++seasonGeneration
        shownSeries = ShownSeries(0L, command.mediaId, command.season)
        val seasonWorkId = workSpineByMediaId[command.mediaId]?.get(command.season)
        if (seasonWorkId == null || seasonWorkId <= 0L) {
            engine?.setSeriesJson(EnginePayloads.REQUEST_FAILED)
            return
        }
        val part = workPart(command.mediaId, command.season)
        cachedFetch(
            key = null,
            fetch = { brain.fetchWorkSeason(seasonWorkId, command.season, command.mediaId, part?.str("name"), part?.str("entity_kind"), it) },
            titles = { null },
            artPlanForHit = ArtworkPlan::forSeason,
            isCurrent = { generation == seasonGeneration },
        ) { result ->
            if (generation != seasonGeneration) return@cachedFetch
            result.onSuccess { payload ->
                payload.json.optJSONArray("episodes")?.let { eps ->
                    workSeasonEpisodesCache[command.mediaId to command.season] = eps
                }
                engine?.setSeriesJson(payload.raw)
                if (engine != null) artwork.prefetchNext(payload.artPlan)
            }.onFailure {
                engine?.setSeriesJson(EnginePayloads.REQUEST_FAILED)
                Log.w(TAG, "work part ${command.season} of ${command.mediaId} failed", it)
                showNotice(contentBlockedNotice(it) ?: "Couldn’t load this part right now")
            }
        }
    }

    private fun indexSeries(tmdbId: Long, requestedId: String?, series: JSONObject) {
        series.optJSONObject("item")?.let { item ->
            indexBrowsed(item)
            MediaIds.seriesAlias(requestedId, item)?.let(::indexBrowsed)
        }
        indexClips(series.optJSONArray("extras"))
        episodeProgress.rememberAll(tmdbId, series.optJSONArray("episodes"))
    }

    /**
     * Brings watched marks and progress bars up to date on the series screen after one of its
     * episodes stops or its watch history changes. A failure here leaves the screen as it is,
     * and anything the viewer loads in the meantime wins.
     */
    private fun refreshShownSeries(played: PlayContext) {
        val shown = shownSeries
        if (played.isNativeWork && shown != null && shown.tmdbId == 0L && shown.mediaId == played.mediaId) {
            if (!listChangesWith(shown, played.season, played.episode, played.effectiveWireWorkId)) return
            refreshShownWorkSeries(played.mediaId, played.effectiveWireWorkId)
            return
        }
        val showId = MediaIds.showWithoutTmdb(played.mediaId)
        if (showId != null && shown != null && shown.tmdbId == 0L && shown.mediaId == played.mediaId) {
            refreshShown(showId, shown)
            return
        }
        refreshShownSeriesIfMatching(played.kind, EpisodeProgress.tmdbIdOf(played))
    }

    /** Re-fetches the Franchise Spine on screen (and the part the viewer is on) from the Brain. */
    private fun refreshShownWorkSeries(mediaId: String, fallbackWorkId: Long?) {
        val shown = shownSeries ?: return
        if (shown.tmdbId != 0L || shown.mediaId != mediaId) return
        val refresh = ++seriesRefreshGeneration
        val series = seriesGeneration
        val season = seasonGeneration
        fun isCurrent() = refresh == seriesRefreshGeneration && series == seriesGeneration &&
            season == seasonGeneration && shownSeries?.mediaId == shown.mediaId
        val rootWorkId = workDetailCache[mediaId]?.optJSONObject("item")?.longOrNull("work_id")
            ?: fallbackWorkId
        val asked = remoteWatchStates.clipRevision
        brain.fetchWorkDetail(mediaId, rootWorkId) { result ->
            if (!isCurrent()) return@fetchWorkDetail
            val payload = withClipReports(result.getOrNull() ?: return@fetchWorkDetail, asked)
            rememberWorkSpine(mediaId, payload.json)
            val onScreen = shownSeries?.season
            if (onScreen == null || onScreen == payload.json.intOrNull("active_season")) {
                engine?.setSeriesJson(payload.raw)
                return@fetchWorkDetail
            }
            val partWorkId = workSpineByMediaId[mediaId]?.get(onScreen) ?: return@fetchWorkDetail
            val part = workPart(mediaId, onScreen)
            brain.fetchWorkSeason(partWorkId, onScreen, mediaId, part?.str("name"), part?.str("entity_kind")) { seasonRes ->
                if (!isCurrent()) return@fetchWorkSeason
                seasonRes.getOrNull()?.let { sp ->
                    sp.json.optJSONArray("episodes")?.let { eps ->
                        workSeasonEpisodesCache[mediaId to onScreen] = eps
                    }
                    engine?.setSeriesJson(sp.raw)
                }
            }
        }
    }

    private fun refreshShownSeriesIfMatching(kind: String, tmdbId: Long?, mediaId: String? = null) {
        shownSeriesRefresh(kind, tmdbId, mediaId)?.invoke()
    }

    /** How to read the show on screen again, if it is this one. */
    private fun shownSeriesRefresh(kind: String, tmdbId: Long?, mediaId: String?): (() -> Unit)? {
        val shown = shownSeries ?: return null
        if (tmdbId == null && mediaId != null && shown.mediaId == mediaId) {
            return MediaIds.showWithoutTmdb(mediaId)?.let { { refreshShown(it, shown) } }
        }
        if (kind == "movie" || tmdbId == null || tmdbId != shown.tmdbId) return null
        return { refreshShown(tmdbId.toString(), shown) }
    }

    /** [showId] is how the Brain is asked for [shown]: its TMDb id, or else its IMDb id. */
    private fun refreshShown(showId: String, shown: ShownSeries) {
        val refresh = ++seriesRefreshGeneration
        val series = seriesGeneration
        val season = seasonGeneration
        fun isCurrent() = refresh == seriesRefreshGeneration && series == seriesGeneration &&
            season == seasonGeneration && shownSeries?.tmdbId == shown.tmdbId
        val tmdbId = shown.tmdbId.takeIf { it > 0L }

        val asked = remoteWatchStates.clipRevision
        brain.fetchSeries(showId) { result ->
            if (!isCurrent()) return@fetchSeries
            val payload = withClipReports(result.getOrNull() ?: return@fetchSeries, asked)
            val detail = payload.json
            if (tmdbId != null) {
                indexSeries(tmdbId, shown.mediaId, detail)
            } else {
                indexClips(detail.optJSONArray("extras"))
                episodeProgress.rememberAll(null, detail.optJSONArray("episodes"), shown.mediaId)
            }
            val onScreen = shownSeries?.season
            if (onScreen == null || onScreen == detail.intOrNull("active_season")) {
                engine?.setSeriesJson(payload.raw)
                return@fetchSeries
            }
            // The brain's idea of the active season must not move the viewer off theirs.
            brain.fetchSeason(showId, onScreen) { seasonResult ->
                if (!isCurrent()) return@fetchSeason
                val response = seasonResult.getOrNull()?.json ?: return@fetchSeason
                episodeProgress.rememberAll(tmdbId, response.optJSONArray("episodes"), shown.mediaId)
                // Another screen may have moved an extra while the season was on its way.
                remoteWatchStates.freshenClips(detail, asked)
                engine?.setSeriesJson(EnginePayloads.detailShowingSeason(detail, onScreen, response))
            }
        }
    }

    // ---- Watch history --------------------------------------------------------------------

    internal fun clearLocalProgress(mediaId: String): LocalHistoryCleaner.ResolvedTarget =
        LocalHistoryCleaner.clearLocalProgress(
            mediaId = mediaId,
            mediaIndex = mediaIndex,
            browsedItems = browsedItems,
            searchResults = searchResults?.second,
            episodeProgress = episodeProgress,
            responses = responses,
        )

    private fun restoreLocalProgress(
        mediaId: String,
        latestProgress: JSONObject?,
    ): LocalHistoryCleaner.ResolvedTarget =
        LocalHistoryCleaner.restoreLocalProgress(
            mediaId = mediaId,
            latestProgress = latestProgress,
            mediaIndex = mediaIndex,
            browsedItems = browsedItems,
            searchResults = searchResults?.second,
            episodeProgress = episodeProgress,
            responses = responses,
        )

    private fun resolveTitleName(mediaId: String): String {
        val searchItems = searchResults?.second?.objects().orEmpty()
        val target = LocalHistoryCleaner.resolveTarget(mediaId, mediaIndex, browsedItems, searchItems)
        val item = target.aliases.firstNotNullOfOrNull { mediaIndex[it] ?: browsedItems[it] }
            ?: searchItems.firstOrNull { it.str("id")?.let { id -> id in target.aliases } == true }
        return item?.str("title") ?: mediaId
    }

    private fun matchesPreparedPlay(canonicalKey: String): Boolean {
        fun matches(id: String?) = id != null && MediaIds.canonicalTitleKey(id) == canonicalKey
        // A franchise detail page and the cour sent to the Brain can name different works.
        return matches(preparedPlay?.key?.mediaId) || matches(preparedPlay?.context?.effectiveWireMediaId) ||
            matches(prepareInFlightKey?.mediaId) || matches(prepareInFlightWireMediaId)
    }

    private fun cancelMatchingPreparedPlay(canonicalKey: String) {
        if (!matchesPreparedPlay(canonicalKey)) return
        if (pendingPreparedAttach != null && playPending) cancelPendingPlay()
        clearPreparedPlay()
    }

    private fun invalidateWatchedPrepare(mediaId: String, wireMediaId: String = mediaId) {
        if (matchesPreparedPlay(MediaIds.canonicalTitleKey(mediaId)) ||
            (wireMediaId != mediaId && matchesPreparedPlay(MediaIds.canonicalTitleKey(wireMediaId)))
        ) {
            // A watched update can stale resume data even when Play targets another episode.
            discardPrepareAndRetryPlay()
        }
    }

    private fun discardPrepareAndRetryPlay() {
        val retry = retryPreparedResolve
        clearPreparedPlay()
        retry?.invoke()
    }

    private fun handleExternalHistoryRemoved(mediaId: String) {
        remoteWatchStates.forget(mediaId)
        val searchItems = searchResults?.second?.objects().orEmpty()
        val resolved = LocalHistoryCleaner.resolveTarget(mediaId, mediaIndex, browsedItems, searchItems)
        val now = SystemClock.elapsedRealtime()
        val selfAt = recentSelfRemovals[resolved.canonicalKey]
        if (resolved.canonicalKey in inFlightHistoryRemovals || (selfAt != null && now - selfAt < 15_000L)) {
            return
        }
        val target = clearLocalProgress(mediaId)
        invalidateInFlightHistoryFeed()
        cancelMatchingPreparedPlay(resolved.canonicalKey)
        // Zig owns The Cue's open state and target ID on the GL thread, so forwarding
        // external_remove closes The Cue atomically only when its target matches (no unscoped close race).
        engine?.setHistoryActionJson(EnginePayloads.historyExternalRemove(mediaId))
        val tmdbAlias = target.tmdbId?.let { id ->
            if (target.kind == "movie") "movie:$id" else "series:$id"
        }
        val alreadyTmdbPrefixed = mediaId.startsWith("movie:") ||
            mediaId.startsWith("series:") ||
            mediaId.startsWith("anime:") ||
            mediaId.startsWith("tv:")
        if (tmdbAlias != null && !alreadyTmdbPrefixed && tmdbAlias != mediaId) {
            engine?.setHistoryActionJson(EnginePayloads.historyExternalRemove(tmdbAlias))
        }
        brain.refreshHome()
        refreshShownSeriesIfMatching(target.kind, target.tmdbId)
    }

    private fun removeHistory(command: EngineCommand.RemoveHistory) {
        val generation = historyGeneration
        val navGeneration = detailNavGeneration
        val searchItems = searchResults?.second?.objects().orEmpty()
        val target = LocalHistoryCleaner.resolveTarget(command.mediaId, mediaIndex, browsedItems, searchItems)
        if (target.canonicalKey in inFlightHistoryRemovals) return
        val titleAtStart = resolveTitleName(command.mediaId)
        inFlightHistoryRemovals[target.canonicalKey] = command.mediaId
        recentSelfRemovals[target.canonicalKey] = SystemClock.elapsedRealtime()
        progressGate.runAfterProgress(target.canonicalKey) {
            if (generation != historyGeneration) {
                inFlightHistoryRemovals.remove(target.canonicalKey)
                return@runAfterProgress
            }
            brain.removeHistory(command.mediaId) { result ->
                inFlightHistoryRemovals.remove(target.canonicalKey)
                if (generation != historyGeneration) return@removeHistory
                result.onSuccess { response ->
                    recentSelfRemovals[target.canonicalKey] = SystemClock.elapsedRealtime()
                    invalidateInFlightHistoryFeed()
                    cancelMatchingPreparedPlay(target.canonicalKey)
                    val cleared = clearLocalProgress(command.mediaId)
                    val responseMediaId = response.str("media_id")
                    if (responseMediaId != null && responseMediaId != command.mediaId) {
                        clearLocalProgress(responseMediaId)
                    }
                    val removalId = response.str("removal_id").orEmpty()
                    val removedRows = response.intOrNull("removed_rows") ?: 0
                    engine?.setHistoryActionJson(
                        EnginePayloads.historyRemoveSuccess(command.mediaId, removalId, removedRows),
                    )
                    brain.refreshHome()
                    refreshShownSeriesIfMatching(cleared.kind, cleared.tmdbId)
                }.onFailure { err ->
                    recentSelfRemovals.remove(target.canonicalKey)
                    Log.w(TAG, "Remove history failed for ${command.mediaId}: ${err.message}")
                    engine?.setHistoryActionJson(EnginePayloads.historyRemoveFailure(command.mediaId))
                    if (engine == null || detailNavGeneration != navGeneration) {
                        val title = resolveTitleName(command.mediaId).ifEmpty { titleAtStart }
                        showNotice("Couldn’t remove “$title” from history")
                    }
                }
            }
        }
    }

    // ---- Mark Watched / Unwatched ----------------------------------------------------------

    /**
     * The engine already flipped the badges; this tells the Brain (`POST /api/v1/watched`) and
     * then re-syncs Home and the series on screen from it. A refused or unreachable post rolls
     * the engine's optimistic mark back and says so calmly.
     */
    private fun markWatched(command: EngineCommand.MarkWatched) {
        showNotice(command.notice)
        // Each Franchise Spine part is its own work with its own media_id, kind, and season-1
        // wire numbering (film parts mark as scope="title"). Reuse the same binding playback uses.
        val wireCommand = if (command.scope != "title" && MediaIds.isNativeWork(command.mediaId)) {
            val bound = buildPlayContext(
                command.mediaId,
                MediaIds.lookup(mediaIndex, command.mediaId),
                command.season,
                command.episode,
                seasonIsSpine = true,
                displaySeason = command.displaySeason,
                specialWorkId = command.workId.takeIf { command.season == 0 },
            )
            val partWorkId = bound.effectiveWireWorkId
                ?: (command.displaySeason ?: command.season)?.let { workSpineByMediaId[command.mediaId]?.get(it) }
                ?: command.workId
            val wireKind = bound.effectiveWireKind
            val isFilm = wireKind == "movie"
            command.copy(
                mediaId = bound.effectiveWireMediaId,
                kind = wireKind,
                title = bound.effectiveWireTitle.ifEmpty { command.title },
                scope = if (isFilm) "title" else command.scope,
                season = ProgressReports.wireUnit(bound).first,
                episode = if (isFilm || command.scope != "episode") null else command.episode,
                workId = partWorkId,
            )
        } else {
            command
        }
        val generation = historyGeneration
        brain.postMarkWatched(wireCommand, wireCommand.workId) { result ->
            if (generation != historyGeneration) return@postMarkWatched
            result.onSuccess {
                applyLocalMark(command, wireCommand)
                invalidateWatchedPrepare(command.mediaId, wireCommand.mediaId)
                engine?.setHistoryActionJson(EnginePayloads.markWatchedResult(command, ok = true))
            }.onFailure { err ->
                Log.w(TAG, "Mark watched (${command.scope}) failed for ${command.mediaId}: ${err.message}")
                engine?.setHistoryActionJson(EnginePayloads.markWatchedResult(command, ok = false))
                showNotice("Couldn’t save that to your Velvet Brain — nothing changed")
            }
            // Either way, Watched pills, season counts and Home come back from the Brain itself.
            brain.refreshHome()
            if (command.kind != "movie") {
                if (MediaIds.isNativeWork(command.mediaId)) {
                    refreshShownWorkSeries(command.mediaId, command.workId)
                } else {
                    refreshShownSeriesIfMatching(command.kind, MediaRef.parse(command.mediaId).tmdbId, command.mediaId)
                }
            }
        }
    }

    private fun setSaved(command: EngineCommand.SetSaved) {
        showNotice(command.notice)
        val generation = historyGeneration
        brain.postSetSaved(command) { result ->
            if (generation != historyGeneration) return@postSetSaved
            result.onSuccess {
                updateSaved(command.mediaId, command.saved)
                engine?.setHistoryActionJson(EnginePayloads.setSavedResult(command, ok = true))
                brain.refreshRadar()
            }.onFailure { err ->
                Log.w(TAG, "Set saved (${command.saved}) failed for ${command.mediaId}: ${err.message}")
                engine?.setHistoryActionJson(EnginePayloads.setSavedResult(command, ok = false))
                showNotice("Couldn’t reach your Velvet Brain — nothing changed")
            }
        }
    }

    private fun handleExternalSavedChanged(command: RemoteCommand.SavedChanged) {
        updateSaved(command.mediaId, command.saved)
        engine?.setHistoryActionJson(EnginePayloads.externalSavedChanged(command.mediaId, command.saved))
        brain.refreshRadar()
    }

    override fun onRadarSaved(mediaId: String) = updateSaved(mediaId, true)

    private fun updateSaved(mediaId: String, saved: Boolean) {
        seriesRefreshGeneration++
        cancelFocusPrefetch()
        val search = searchResults?.second?.objects().orEmpty()
        val target = LocalHistoryCleaner.resolveTarget(mediaId, mediaIndex, browsedItems, search)
        responses.invalidate(target.titleTag)
        fun patch(item: JSONObject, key: String? = null) {
            if (LocalHistoryCleaner.matchesSavedItem(key, item, target)) item.put("saved", saved)
        }
        mediaIndex.forEach { (key, item) -> patch(item, key) }
        browsedItems.forEach { (key, item) -> patch(item, key) }
        search.forEach { patch(it) }
        workDetailCache.forEach { (key, detail) -> detail.optJSONObject("item")?.let { patch(it, key) } }
        home?.let { catalog ->
            catalog.optJSONArray("rails")?.objects()?.forEach { rail ->
                rail.optJSONArray("items")?.objects()?.forEach { patch(it) }
            }
            homeText = catalog.toString()
        }
        brain.onSavedChanged(homeText)
    }

    /** Local indexes follow a confirmed mark so a later Play / Resume never sees stale progress. */
    private fun applyLocalMark(command: EngineCommand.MarkWatched, wire: EngineCommand.MarkWatched) {
        val echo = JSONObject()
            .put("percent", if (command.watched) 100.0 else 0.0)
            .put("position_secs", 0.0)
            .put("watched", command.watched)
            .put("last_played", java.time.Instant.now().toString())
        val tmdbId = if (MediaIds.isNativeWork(command.mediaId)) null else MediaRef.parse(command.mediaId).tmdbId
        when (command.scope) {
            "title" -> if (command.watched) restoreLocalProgress(command.mediaId, echo) else clearLocalProgress(command.mediaId)
            "episode" -> {
                echo.put("season", command.season).put("episode", command.episode)
                episodeProgress.remember(tmdbId, command.season, command.episode, echo, command.mediaId)
                if (MediaIds.isNativeWork(command.mediaId) && command.season != null) {
                    if (wire.episode != null) {
                        val report = JSONObject(echo.toString()).put("season", wire.season)
                        episodeProgress.rememberWork(wire.mediaId, wire.workId, wire.episode, report)
                    }
                    workSeasonEpisodesCache[command.mediaId to (command.displaySeason ?: command.season)]
                        ?.objects()
                        ?.firstOrNull { it.isUnit(command.season, command.episode ?: -1, wire.workId) }
                        ?.let { if (command.watched) it.put("progress", echo) else it.remove("progress") }
                }
            }
            // The Brain just rewrote the whole season; its next answer is the truth.
            else -> if (MediaIds.isNativeWork(wire.mediaId)) episodeProgress.forgetWork(wire.mediaId, wire.workId)
                else episodeProgress.forget(tmdbId, command.mediaId)
        }
        responses.invalidate(ResponseCache.titleTag(command.kind, tmdbId, command.mediaId))
    }

    private fun restoreHistory(command: EngineCommand.RestoreHistory) {
        val generation = historyGeneration
        brain.restoreHistory(command.removalId) { result ->
            if (generation != historyGeneration) return@restoreHistory
            result.onSuccess { response ->
                val latestProgress = response.optJSONObject("latest_progress")
                val restored = restoreLocalProgress(command.mediaId, latestProgress)
                val responseMediaId = response.str("media_id")
                if (responseMediaId != null && responseMediaId != command.mediaId) {
                    restoreLocalProgress(responseMediaId, latestProgress)
                }
                val removalId = response.str("removal_id") ?: command.removalId
                val restoredRows = response.intOrNull("restored_rows") ?: 0
                engine?.setHistoryActionJson(
                    EnginePayloads.historyRestoreSuccess(
                        mediaId = command.mediaId,
                        removalId = removalId,
                        restoredRows = restoredRows,
                        latestProgress = latestProgress,
                    ),
                )
                brain.refreshHome()
                refreshShownSeriesIfMatching(restored.kind, restored.tmdbId)
            }.onFailure { err ->
                Log.w(TAG, "Restore history failed for ${command.mediaId}: ${err.message}")
                engine?.setHistoryActionJson(
                    EnginePayloads.historyRestoreFailure(command.mediaId, command.removalId),
                )
            }
        }
    }

    /** Newer than what is indexed, but a response without progress must not erase it. */
    private fun indexBrowsed(item: JSONObject) {
        val id = item.str("id") ?: return
        val known = mediaIndex[id]?.optJSONObject("progress")
        if (known != null && item.isNull("progress")) item.put("progress", known)
        mediaIndex[id] = item
        browsedItems[id] = item
    }

    // ---- Resolve and play -----------------------------------------------------------------

    private fun contentBlockedNotice(error: Throwable): String? =
        (error as? BrainHttpFailure)?.let {
            when {
                it.isContentBlocked -> it.contentBlockedMessage()
                it.isBrainNoInternet -> "Velvet Brain has no internet. Check your router."
                else -> null
            }
        }

    private fun withMedia(
        mediaId: String,
        isCurrent: () -> Boolean,
        prefetch: Boolean = false,
        onCall: ((Call?) -> Unit)? = null,
        onBlocked: ((BrainHttpFailure) -> Unit)? = null,
        then: (JSONObject?) -> Unit,
    ) {
        if (!isCurrent()) return
        MediaIds.lookup(mediaIndex, mediaId)?.let { return then(it) }
        val call = brain.fetchMedia(mediaId, prefetch = prefetch) { result ->
            if (!isCurrent()) return@fetchMedia
            val blocked = (result.exceptionOrNull() as? BrainHttpFailure)?.takeIf { it.isContentBlocked }
            if (blocked != null && onBlocked != null) {
                onBlocked(blocked)
                return@fetchMedia
            }
            val body = result.getOrNull()
            // Tolerate a detail response that wraps the MediaItem.
            val item = when {
                body == null -> null
                body.has("id") -> body
                else -> body.optJSONObject("item") ?: body.optJSONObject("media")
            }
            item?.let { mediaIndex[mediaId] = it }
            then(item)
        }
        onCall?.invoke(call)
    }

    private fun resolve(
        mediaId: String,
        season: Int?,
        episode: Int?,
        requestId: Int?,
        unsolicited: Boolean,
        overVideo: Boolean,
        isCurrent: () -> Boolean,
        done: (Long, PlayContext, VelvetBrainClient.ResolvedStreams) -> Unit,
        failed: (Throwable) -> Unit,
        seasonIsSpine: Boolean = false,
        displaySeason: Int? = null,
        specialWorkId: Long? = null,
        prefetch: Boolean = false,
        onCall: ((Call?) -> Unit)? = null,
        onContext: ((PlayContext) -> Unit)? = null,
    ) {
        withMedia(mediaId, isCurrent, prefetch = prefetch, onCall = onCall, onBlocked = failed) { item ->
            val context = buildPlayContext(mediaId, item, season, episode, seasonIsSpine = seasonIsSpine, displaySeason = displaySeason, specialWorkId = specialWorkId)
            onContext?.invoke(context)
            resolveContext(
                context,
                requestId,
                unsolicited,
                overVideo,
                isCurrent,
                done,
                failed,
                prefetch = prefetch,
                onCall = onCall,
            )
        }
    }

    private fun PlayContext.tvResolveRequest(): JSONObject {
        // Stored profiles and per-work overrides are authoritative on the Brain. Sending local
        // settings (including a locale-derived subtitle language) would silently override them.
        val locale = java.util.Locale.getDefault().language
        if (brain.viewer?.hasStoredProfile == true) {
            // Only a confirmed Device default explicitly delegates the language to this TV.
            val audio = locale.takeIf { viewerPlaybackPrefs?.deviceAudioConfirmed == true }
            return resolveRequest(profile.deviceId, preferredAudioLang = audio)
        }
        val audio = loadPlaybackSettings().audioLang.takeUnless { it == AudioLanguagePref.ORIGINAL }
            ?.preferredLanguages(locale, originalLanguage)?.firstOrNull()
        val subtitle = captionSettings.language.preferredLanguages(locale).firstOrNull()
        return resolveRequest(profile.deviceId, audio, subtitle)
    }

    private fun resolveContext(
        context: PlayContext,
        requestId: Int?,
        unsolicited: Boolean,
        overVideo: Boolean,
        isCurrent: () -> Boolean,
        done: (Long, PlayContext, VelvetBrainClient.ResolvedStreams) -> Unit,
        failed: (Throwable) -> Unit,
        prefetch: Boolean = false,
        onCall: ((Call?) -> Unit)? = null,
    ) {
        val resolveId = ++nextResolveId
        val resumeSecs = if (!unsolicited && !overVideo) context.resumeSecs().takeIf { it > 0.0 } else null
        val progress = if (resumeSecs != null) context.item?.optJSONObject("progress") else null
        val durationSecs = if (resumeSecs != null) {
            progress?.doubleOrNull("duration_secs")?.takeIf { it > 0.0 }
                ?: context.item?.intOrNull("runtime_mins")?.takeIf { it > 0 }?.let { it * 60.0 }
        } else {
            null
        }
        val percent = if (resumeSecs != null) progress?.doubleOrNull("percent") else null
        val engineMeta = StreamPayloads.EngineMeta(
            mediaId = context.mediaId,
            title = if (unsolicited || overVideo || context.hasKnownTitle) context.pickerTitle else null,
            season = context.season,
            episode = context.episode,
            requestId = requestId,
            resolveId = resolveId,
            unsolicited = unsolicited,
            resumeSecs = resumeSecs,
            durationSecs = durationSecs,
            percent = percent,
        )
        val call = brain.resolveStreams(
            context.tvResolveRequest(),
            engineMeta,
            prefetch = prefetch,
        ) { result ->
            if (!isCurrent()) return@resolveStreams
            result
                .onSuccess { resolved ->
                    val enriched = context.withResolveResponse(resolved.json)
                    done(resolveId, enriched, resolved)
                }
                .onFailure { failed(it) }
        }
        onCall?.invoke(call)
    }

    private fun prepareKey(mediaId: String, season: Int?, episode: Int?, specialWorkId: Long? = null): PrepareKey =
        PrepareKey(MediaIds.normalize(mediaId), season, episode, specialWorkId)

    private fun preparePlay(mediaId: String, season: Int?, episode: Int?, seasonIsSpine: Boolean = false, displaySeason: Int? = null, specialWorkId: Long? = null) {
        if (!resumed || playPending) return
        val key = prepareKey(mediaId, season, episode, specialWorkId)
        val existing = preparedPlay
        val now = SystemClock.elapsedRealtime()
        if (existing != null && existing.key == key && now - existing.createdAtMs < PREPARE_PLAY_TTL_MS) return
        if (prepareInFlightKey == key) return
        clearPreparedPlay()
        val gen = prepareGeneration
        prepareInFlightKey = key
        resolve(
            mediaId,
            season,
            episode,
            requestId = null,
            unsolicited = true,
            overVideo = playback.mode == VelvetPlaybackController.Mode.MEDIA,
            isCurrent = { gen == prepareGeneration },
            done = { resolveId, ctx, resolved ->
                preparePlayCall = null
                prepareInFlightKey = null
                prepareInFlightWireMediaId = null
                val attach = pendingPreparedAttach
                val retry = retryPreparedResolve
                pendingPreparedAttach = null
                retryPreparedResolve = null
                if (ServiceNotices.incomplete(resolved.json)) {
                    retry?.invoke()
                } else if (attach != null) {
                    attach(resolveId, ctx, resolved)
                } else {
                    preparedPlay = PreparedPlay(key, resolveId, ctx, resolved, SystemClock.elapsedRealtime())
                    resolved.json.optJSONObject("auto_play")?.takeIf(StreamPayloads::isAutoPlayEligible)?.let { top ->
                        playback.prefetchCapsuleAsync(top.str("info_hash"), top.intOrNull("file_idx"), brain.viewer)
                    }
                    Unit
                }
            },
            failed = { discardPrepareAndRetryPlay() },
            seasonIsSpine = seasonIsSpine,
            displaySeason = displaySeason,
            specialWorkId = specialWorkId,
            prefetch = true,
            onCall = { call -> if (gen == prepareGeneration) preparePlayCall = call },
            onContext = { prepareInFlightWireMediaId = it.effectiveWireMediaId },
        )
    }

    private fun cancelPreparePlay() {
        // Once confirmation adopts the resolve, only cancellation of the play can orphan it.
        if (pendingPreparedAttach == null) clearPreparedPlay()
    }

    private fun playMedia(
        mediaId: String,
        season: Int?,
        episode: Int?,
        streamId: String?,
        startFromBeginning: Boolean = false,
        resumeConfirmed: Boolean = false,
        fromEngine: Boolean = false,
        markPreviousEpisodeWatched: Boolean? = null,
        seasonIsSpine: Boolean = false,
        bingeOrigin: Boolean = false,
        displaySeason: Int? = null,
        /** The work a special of an anime franchise belongs to, when its list says so. */
        specialWorkId: Long? = null,
        /** A phone or takeover supplies a position without opening the TV resume prompt. */
        startAtOverride: Double? = null,
    ) {
        if (!resumed) {
            cancelPending()
            return
        }
        val key = prepareKey(mediaId, season, episode, specialWorkId)
        val canPrompt = !startFromBeginning && !resumeConfirmed && engine != null && startAtOverride == null
        val now = SystemClock.elapsedRealtime()
        playClickAtMs = now
        brainPlayReplyAtMs = 0L
        fun matchesEpisode(context: PlayContext): Boolean {
            val item = MediaIds.lookup(mediaIndex, mediaId) ?: context.item
            val effective = buildPlayContext(mediaId, item, season, episode, seasonIsSpine = seasonIsSpine, displaySeason = displaySeason, specialWorkId = specialWorkId)
            return prepareKey(context.mediaId, context.season, context.episode) ==
                prepareKey(mediaId, effective.season, effective.episode) &&
                context.effectiveWireMediaId == effective.effectiveWireMediaId &&
                context.effectiveWireWorkId == effective.effectiveWireWorkId
        }

        val preparedMatch = preparedPlay?.takeIf {
            it.key.canShareResolveWith(key) && matchesEpisode(it.context) &&
                now - it.createdAtMs < PREPARE_PLAY_TTL_MS
        }
        val inFlightKeyMatch = prepareInFlightKey?.canShareResolveWith(key) == true
        val knownItem = MediaIds.lookup(mediaIndex, mediaId) ?: preparedMatch?.context?.item
        val knownContext = knownItem?.let { buildPlayContext(mediaId, it, season, episode, seasonIsSpine = seasonIsSpine, displaySeason = displaySeason, specialWorkId = specialWorkId) }
        val needsResumePrompt = canPrompt && (knownContext == null || knownContext.resumeSecs() > 0.0)
        val readyPrepared = if (!needsResumePrompt) preparedMatch else null
        val inFlightMatches = !needsResumePrompt && inFlightKeyMatch
        val preservePrepared = readyPrepared != null || inFlightMatches ||
            (needsResumePrompt && (preparedMatch != null || inFlightKeyMatch))
        // Transfer only a completed stage. A delayed reply can never upgrade a pending play.
        val staged = if (bingeOrigin && streamId == null && isQueueSuccessor(mediaId, season, episode, specialWorkId)) {
            stagedPin.also { stagedPin = null }
        } else null
        cancelRollback()
        cancelPending(closeEnginePicker = !fromEngine, preservePrepared = preservePrepared)
        val generation = playGeneration
        val isCurrent = { generation == playGeneration }
        pendingPlay = if (streamId == null) PendingPlay.AUTOMATIC else PendingPlay.MANUAL
        if (markPreviousEpisodeWatched != null) {
            episodeAdvanceTarget = key
            replacingEpisodePlayback = playback.mode == VelvetPlaybackController.Mode.MEDIA
            // The commit (Play Next / countdown expiry) is the only moment a successor may be
            // resolved and adopted into the live player; capture what it was scoped to. A tray or
            // resume pick, or a binge for anything but the queue's own next episode, starts fresh.
            val outgoing = playback.session
            if (bingeOrigin && replacingEpisodePlayback && outgoing != null &&
                !playback.isHoldingMediaForFallback && isQueueSuccessor(mediaId, season, episode, specialWorkId)
            ) {
                bingeCommit = BingeCommit(generation, outgoing, playbackSessionId) { matchesEpisode(it) }
            }
            if (markPreviousEpisodeWatched) markPlayingEpisodeWatched(mediaId)
        }

        fun finishResolved(resolveId: Long, ctx: PlayContext, resolved: VelvetBrainClient.ResolvedStreams) {
            if (!isCurrent()) return
            if (!resumed) {
                cancelPending()
                return
            }
            val freshCtx = episodeProgress.apply(ctx).copy(displaySeason = displaySeason ?: ctx.displaySeason)
            val initialStart = startAtOverride ?: if (startFromBeginning) 0.0 else null
            launchFromResolved(resolveId, freshCtx, resolved, generation, initialStart, streamId, startFromBeginning)
        }

        fun failResolved(error: Throwable) {
            if (!isCurrent()) return
            finishPendingPlay()
            closeResumePromptOverlay()
            showNotice(contentBlockedNotice(error) ?: "Could not resolve streams: ${error.message ?: "unknown error"}")
        }

        val pre = if (markPreviousEpisodeWatched != null && season != null && episode != null) {
            playbackQueue?.getPreResolved(mediaId, season, episode, specialWorkId)
                ?.takeIf { it.resolved.json.optJSONObject("auto_play") != null }
        } else null
        if (staged != null) {
            if (pre != null && bingeCommit?.targets?.invoke(pre.context) == true &&
                staged.scope == playbackQueue?.let { pinScope(it, todayProvider()) } && staged.remainingMs() > 0
            ) {
                confirmingPin = staged
            } else staged.release(brain::releasePlaybackLease)
        }
        if (pre != null) {
            clearPreparedPlay()
            finishResolved(pre.resolveId, pre.context, pre.resolved)
            return
        }

        if (readyPrepared == null && !needsResumePrompt && !resumePromptOpen) {
            showNotice("Finding the best stream…", persist = true)
        }

        fun resolveNormally() {
            withMedia(mediaId, isCurrent, onBlocked = ::failResolved) { item ->
                if (!resumed) {
                    cancelPending()
                    return@withMedia
                }
                val context = buildPlayContext(mediaId, item, season, episode, seasonIsSpine = seasonIsSpine, displaySeason = displaySeason, specialWorkId = specialWorkId)
                if (canPrompt && context.resumeSecs() > 0.0) {
                    val promptJson = EnginePayloads.resumePrompt(context, streamId)
                    if (engine?.setResumePromptJson(promptJson) == true) {
                        finishPendingPlay()
                        resumePromptOpen = true
                        main.removeCallbacks(hideNotice)
                        hideNotice.run()
                        // The prompt names the work of a special, so the play it confirms does too.
                        preparePlay(
                            mediaId, season, episode, seasonIsSpine = seasonIsSpine, displaySeason = displaySeason,
                            specialWorkId = specialWorkId ?: context.effectiveWireWorkId.takeIf { context.season == 0 },
                        )
                        return@withMedia
                    }
                }
                if (canPrompt && !resumePromptOpen) showNotice("Finding the best stream…", persist = true)
                resolveContext(
                    context,
                    requestId = null,
                    unsolicited = true,
                    overVideo = playback.mode == VelvetPlaybackController.Mode.MEDIA,
                    isCurrent = isCurrent,
                    done = ::finishResolved,
                    failed = ::failResolved,
                )
            }
        }

        if (readyPrepared != null) {
            clearPreparedPlay()
            finishResolved(readyPrepared.resolveId, readyPrepared.context, readyPrepared.resolved)
        } else if (inFlightMatches) {
            pendingPreparedAttach = { resolveId, context, resolved ->
                if (matchesEpisode(context)) finishResolved(resolveId, context, resolved) else resolveNormally()
            }
            retryPreparedResolve = ::resolveNormally
        } else {
            resolveNormally()
        }
    }

    private fun launchFromResolved(
        resolveId: Long,
        context: PlayContext,
        resolved: VelvetBrainClient.ResolvedStreams,
        generation: Int,
        requestedStart: Double?,
        streamId: String? = null,
        startFromBeginning: Boolean = false,
    ) {
        val response = resolved.json
        val engineJson = ServiceNotices.pickerJson(resolved.engineJson, streamId)
        val saved = partBookmark(context, response)
        // Phone Resume and takeover send the episode position, which can name a different file.
        val resumePosition = saved?.bookmarkSecs ?: if (response.optBoolean("resume_from_start")) {
            context.bookmarkSecs().takeIf { it > 0.0 }
        } else null
        val initialStart = requestedStart?.takeUnless {
            it > 0.0 && resumePosition != null && abs(it - resumePosition) <= 1.0
        }
        val protectedBookmarkSecs = if (startFromBeginning) protectedStart(context, response, saved) else 0.0
        val primary = if (streamId == null) {
            response.optJSONObject("auto_play")?.takeIf(StreamPayloads::isAutoPlayEligible)
        } else null
        val copies = EpisodeParts.all(response)
        fun partOf(candidate: JSONObject?) = copies.firstNotNullOfOrNull { it.at(candidate?.str("id")) }
        // The saved position can be in another file than the one automatic playback starts at: a
        // later part, or one of another copy. No backup can stand in for that one.
        val resumedFile = if (primary != null && initialStart == null) {
            saved?.candidateId
                ?.let { id -> copies.firstNotNullOfOrNull { it.at(id) } }
                ?.candidate?.takeIf(StreamPayloads::isAutoPlayEligible)
        } else null
        val chosen = if (streamId != null) StreamPayloads.findCandidate(response, null, streamId) else resumedFile ?: primary
        val chosenPart = partOf(chosen)
        val startSecs = initialStart ?: savedStart(context, chosenPart, response, saved)
        autoPlayFallbacks.clear()
        autoPlayRetriedProviders.clear()
        autoPlayContext = null
        autoPlayParts = emptyList()
        autoFallbackSession = null
        autoFallbackPosition.reset(startSecs)
        autoPlayProtectedBookmarkSecs = 0.0
        autoPlayProtectedSkipOffsetSecs = 0.0
        autoPlayFallbackGen = -1
        if (streamId == null && resumedFile == null) {
            for (cand in StreamPayloads.selectAutoPlayFallbacks(primary, response, MAX_AUTO_FALLBACKS)) {
                autoPlayFallbacks.addLast(cand)
            }
            autoPlayContext = context
            autoPlayParts = copies
            autoPlayProtectedBookmarkSecs = protectedBookmarkSecs
            autoPlayProtectedSkipOffsetSecs = 0.0
            autoPlayFallbackGen = generation
        }
        // Only a picker awaiting the initial choice owns the requested start.
        sources = ResolvedSourceSet(resolveId, context, response, if (chosen == null) initialStart else null)
        if (chosen != null) {
            playCandidate(
                chosen,
                context,
                generation,
                startSecs,
                pin = confirmingPin,
                pickerJson = engineJson,
                protectedBookmarkSecs = protectedBookmarkSecs,
                suppressAutoSkip = startSecs > 0.0,
                parts = chosenPart,
            )
        } else {
            finishPendingPlay()
            closeResumePromptOverlay()
            if (engineJson.isNotEmpty()) {
                pickerMayBeOpen = true
                sourcePickerOpen = playback.mode == VelvetPlaybackController.Mode.MEDIA
                engine?.setStreamsJson(engineJson)
                showNotice("Choose a source")
            } else {
                sources = null
                showNotice((if (streamId == null) ServiceNotices.resolve(response) else null) ?: "No streams found for ${context.title}")
            }
        }
    }

    private fun fetchStreams(command: EngineCommand.FetchStreams) {
        // An explicit source lookup supersedes any in-flight play_media so it cannot hijack the picker.
        cancelPendingPlay()
        clearPreparedPlay()
        val generation = ++sourcesGeneration
        sourcesPending = true
        pickerMayBeOpen = true
        val overVideo = playback.mode == VelvetPlaybackController.Mode.MEDIA
        if (overVideo) sourcePickerOpen = true
        // Over video, "Sources" defaults to what is playing, unless the tray targeted a specific episode.
        val playing = if (overVideo) playback.session?.context else null
        val targetingDifferentEpisode = playing != null &&
            MediaIds.normalize(command.mediaId) == MediaIds.normalize(playing.mediaId) &&
            command.season != null &&
            command.episode != null &&
            (command.season != playing.season || command.episode != playing.episode ||
                (command.specialWorkId != null && command.specialWorkId != playing.effectiveWireWorkId))

        // Either way the engine's picker stays up, so Back is still its to handle.
        fun answered(json: String) {
            sourcesPending = false
            pickerMayBeOpen = true
            sourcePickerOpen = playback.mode == VelvetPlaybackController.Mode.MEDIA
            engine?.setStreamsJson(json)
        }

        val isCurrent = { generation == sourcesGeneration }
        val done = { resolveId: Long, context: PlayContext, resolved: VelvetBrainClient.ResolvedStreams ->
            if (resolved.engineJson.isEmpty()) {
                sources = null
                answered(
                    EnginePayloads.noStreams(
                        mediaId = context.mediaId,
                        title = if (overVideo || context.hasKnownTitle) context.pickerTitle else null,
                        season = context.season,
                        episode = context.episode,
                        requestId = command.requestId,
                    ),
                )
            } else {
                sources = ResolvedSourceSet(resolveId, context, resolved.json)
                answered(resolved.engineJson)
            }
        }
        val failed = { error: Throwable ->
            sources = null
            val targetMediaId = if (targetingDifferentEpisode) command.mediaId else playing?.mediaId ?: command.mediaId
            val targetTitle = if (targetingDifferentEpisode) null else playing?.pickerTitle
            val targetSeason = if (targetingDifferentEpisode) command.season else playing?.season ?: command.season
            val targetEpisode = if (targetingDifferentEpisode) command.episode else playing?.episode ?: command.episode
            answered(
                EnginePayloads.noStreams(
                    mediaId = targetMediaId,
                    title = targetTitle,
                    season = targetSeason,
                    episode = targetEpisode,
                    requestId = command.requestId,
                ),
            )
            showNotice(contentBlockedNotice(error) ?: "Could not load sources: ${error.message ?: "unknown error"}")
        }

        if (playing != null && !targetingDifferentEpisode) {
            resolveContext(
                episodeProgress.apply(playing),
                requestId = command.requestId,
                unsolicited = false,
                overVideo = true,
                isCurrent = isCurrent,
                done = done,
                failed = failed,
            )
        } else {
            resolve(
                command.mediaId, command.season, command.episode,
                requestId = command.requestId,
                unsolicited = false,
                overVideo = false,
                isCurrent = isCurrent,
                done = done,
                failed = failed,
                seasonIsSpine = command.seasonIsSpine,
                displaySeason = command.displaySeason,
                specialWorkId = command.specialWorkId,
            )
        }
    }

    /** Refresh this episode's picker after a conflict, including a Brain restart.
     * A new list must never start a replacement on its own. */
    private fun refreshRejectedPrint(context: PlayContext, startSecs: Double) {
        clearPreparedPlay()
        playbackQueue?.forgetPreResolved()
        sources = null
        val generation = ++sourcesGeneration
        val play = playGeneration
        sourcesPending = true
        fun unavailable() {
            showNotice("Could not refresh this episode. Open Sources again.")
        }
        resolveContext(
            context,
            requestId = null,
            // Give the explicit picker its normal inventory budget. The reply
            // is unsolicited only from the engine's point of view.
            unsolicited = false,
            overVideo = playback.mode == VelvetPlaybackController.Mode.MEDIA,
            isCurrent = {
                // A voice overlay can pause without stopping. Settle only our
                // own request, even when its reply cannot open a picker.
                val current = generation == sourcesGeneration
                if (current) sourcesPending = false
                current && resumed && play == playGeneration
            },
            done = { resolveId, target, resolved ->
                if (resolved.engineJson.isEmpty()) {
                    unavailable()
                } else {
                    sources = ResolvedSourceSet(resolveId, target, resolved.json, startSecs)
                    pickerMayBeOpen = true
                    sourcePickerOpen = playback.mode == VelvetPlaybackController.Mode.MEDIA
                    engine?.setStreamsJson(JSONObject(resolved.engineJson).apply {
                        remove("auto_play")
                        remove("degraded_providers")
                        remove("resolve_status")
                        put("unsolicited", true)
                    }.toString())
                }
            },
            failed = { error ->
                contentBlockedNotice(error)?.let(::showNotice) ?: unavailable()
            },
        )
    }

    private fun forgetPrint(resolveId: Long) {
        val set = sources?.takeIf { it.resolveId == resolveId } ?: return
        val pin = SeasonPlayback.remembered(set.response) ?: return
        closeEnginePicker()
        sources = null
        brain.forgetPrint(pin) { result ->
            if (result.isSuccess) {
                clearPreparedPlay()
                discardStage()
                playbackQueue?.forgetPreResolved()
                showNotice("Print forgotten")
            } else {
                showNotice("Couldn’t forget this print. Open Sources again.")
            }
        }
    }

    private fun playStream(command: EngineCommand.PlayStream) {
        if (!resumed) {
            cancelPending()
            return
        }
        val resolved = sources
        if (command.resolveId != null && (resolved == null || resolved.resolveId != command.resolveId)) {
            showNotice("That source is no longer available")
            return
        }
        playClickAtMs = SystemClock.elapsedRealtime()
        brainPlayReplyAtMs = 0L
        val candidate = StreamPayloads.findCandidate(resolved?.response, command.url, command.streamId)
        if (command.resolveId != null && candidate == null) {
            showNotice("That source is no longer available")
            return
        }
        val context = resolved?.context?.takeIf { candidate != null }?.let(episodeProgress::apply)
            ?: playback.session?.context
        val initialStart = resolved?.initialStartSecs?.takeIf { candidate != null }
        if (initialStart != null) sources = resolved.copy(initialStartSecs = null)
        // A newer pick replaces the last one for good: the source before both is not kept.
        val interrupted = rollback.saved?.takeIf {
            rollback.reverting && playback.session == null && context != null && it.context.isSameUnit(context)
        }
        cancelRollback()
        cancelPending(closeEnginePicker = false)
        val generation = playGeneration

        // Switching sources mid-title keeps the viewer's place unless the viewer explicitly asked
        // to start from the beginning (via the Resume / Start Fresh prompt or fallback picker).
        val activeSession = playback.session
        val current = activeSession?.context
        val switching = initialStart == null && context != null && current != null && current.isSameUnit(context)
        val startFresh = command.startFromBeginning || initialStart == 0.0
        val parts = EpisodeParts.of(resolved?.response, candidate)
        // A place in one part of a split episode means nothing in another.
        fun samePart(from: VelvetPlaybackController.Session?) =
            if ((from?.parts?.number ?: 1) > 1 || (parts?.number ?: 1) > 1) from?.parts?.candidateId == parts?.candidateId
            else true
        val saved = context?.let { partBookmark(it, resolved?.response) }
        val startAt = when {
            startFresh -> 0.0
            initialStart != null -> initialStart
            switching -> if (samePart(activeSession)) playback.snapshot().positionSecs else 0.0
            interrupted != null -> if (samePart(interrupted.session)) interrupted.startSecs else 0.0
            context != null -> savedStart(context, parts, resolved?.response, saved)
            else -> 0.0
        }
        val replaced = if (switching) activeSession else interrupted?.session
        val protectedBookmarkSecs =
            if (startFresh) protectedStart(context, resolved?.response, saved) else replaced?.protectedBookmarkSecs ?: 0.0
        val protectedSkipOffsetSecs = if (startFresh) 0.0 else replaced?.protectedSkipOffsetSecs ?: 0.0

        val launch = candidate ?: command.url.takeIf {
            brain.viewer?.profileId != null && BrainUrls.isHttp(it)
        }?.let { JSONObject().put("direct_url", it) }
        if (launch != null && context != null) {
            pendingPlay = PendingPlay.MANUAL
            playCandidate(
                launch,
                context,
                generation,
                startAt,
                badge = command.badge,
                protectedBookmarkSecs = protectedBookmarkSecs,
                protectedSkipOffsetSecs = protectedSkipOffsetSecs,
                switchFrom = playingUnit(context),
                parts = parts,
            )
        } else if (BrainUrls.isHttp(command.url)) {
            val session = VelvetPlaybackController.Session(
                command.url,
                command.title,
                command.badge,
                context,
                protectedBookmarkSecs = protectedBookmarkSecs,
            ).apply { this.protectedSkipOffsetSecs = protectedSkipOffsetSecs }
            val pick = JSONObject().put("direct_url", command.url)
            if (!startPlayback(session, startAt, pick = pick)) showNotice(BLOCKED_SOURCE)
        } else {
            showNotice("That source is no longer available")
        }
    }

    private fun partBookmarkKey(context: PlayContext): String =
        "${brain.viewer?.profileId}|${context.unitKey}"

    private fun partBookmark(context: PlayContext, response: JSONObject?): PartBookmark? {
        if (brain.viewer?.guest == true) return null
        val remote = PartBookmark.from(response)
        val key = MediaIds.canonicalTitleKey(context.effectiveWireMediaId, EpisodeProgress.tmdbIdOf(context))
        if (progressGate.hasInFlight(key) || (response?.optBoolean("resume_from_start") != true && remote == null)) {
            partBookmarks[partBookmarkKey(context)]?.takeIf { abs(it.bookmarkSecs - context.bookmarkSecs()) < 1.0 }
                ?.let { return it }
        }
        return remote
    }

    private fun protectedStart(context: PlayContext?, response: JSONObject?, saved: PartBookmark?): Double =
        if (saved != null || response?.optBoolean("resume_from_start") == true) BOOKMARK_PROTECT_SECS
        else context?.resumeSecs() ?: 0.0

    // A validated file seek also works before the ordinary 30-second resume threshold.
    private fun savedStart(context: PlayContext, parts: EpisodeParts?, response: JSONObject?, saved: PartBookmark?): Double =
        when {
            saved != null -> if (saved.candidateId == parts?.candidateId) saved.startSecs else 0.0
            response?.optBoolean("resume_from_start") == true || response?.optJSONObject("resume_part") != null -> 0.0
            parts != null && parts.number > 1 -> 0.0
            else -> context.resumeSecs()
        }

    /** The play of [context]'s own unit on screen, unless another screen has the title by now. */
    private fun playingUnit(context: PlayContext): VelvetPlaybackController.Session? = playback.session?.takeIf {
        it.context?.isSameUnit(context) == true && !yielded.isYielded(yieldKey(it))
    }

    /**
     * [switchFrom]: the play of this same unit that a source picked on the TV, or the next part
     * of a split episode, is to replace. The Brain swaps their leases only while that play still
     * holds the unit.
     */
    private fun playCandidate(
        candidate: JSONObject,
        context: PlayContext,
        generation: Int,
        startAtSecs: Double,
        title: String = "",
        badge: String = "",
        protectedBookmarkSecs: Double = 0.0,
        protectedSkipOffsetSecs: Double = 0.0,
        suppressAutoSkip: Boolean = startAtSecs > 0.0,
        pin: CreditsPin? = null,
        pickerJson: String = "",
        switchFrom: VelvetPlaybackController.Session? = null,
        parts: EpisodeParts? = null,
    ) {
        val fence = switchFrom?.brainPlaybackId?.takeIf { it.isNotBlank() }
        val replacing = playingUnit(context)
        val manual = pendingPlay == PendingPlay.MANUAL
        fun drop(response: JSONObject?, lease: PlaybackLease?) = dropPlay(response, lease, replacing)
        fun start(
            url: String,
            playResponse: JSONObject? = null,
            lease: PlaybackLease? = null,
            headers: okhttp3.Headers? = null,
        ) {
            if (!resumed) {
                drop(playResponse, lease)
                cancelPending()
                return
            }
            val session = VelvetPlaybackController.Session(
                url,
                title.ifEmpty { context.title },
                // Ours adds optical compatibility, which the engine's badge leaves out.
                listOfNotNull(
                    parts?.label,
                    StreamPayloads.badge(candidate, profile.audioOutput).ifEmpty { badge }.takeIf { it.isNotEmpty() },
                ).joinToString(" · "),
                context,
                releaseFilename = StreamPayloads.releaseFilename(candidate, playResponse),
                protectedBookmarkSecs = protectedBookmarkSecs,
                brainPlaybackId = playResponse?.str("playback_id"),
                infoHash = candidate.str("info_hash"),
                fileIdx = candidate.intOrNull("file_idx"),
                print = PlaybackInfoPayloads.cleanPrint(candidate.str("print")),
                printVerified = PlaybackInfoPayloads.printVerified(candidate.longOrNull("why")),
                lease = lease,
                streamRoute = StreamPayloads.streamRoute(playResponse),
                parts = parts,
            ).apply {
                this.protectedSkipOffsetSecs = protectedSkipOffsetSecs
                mkvResume = StreamPayloads.mkvResume(playResponse)
                supplierHeaders = headers
            }
            if (startPlayback(session, startAtSecs, suppressAutoSkip = suppressAutoSkip, pick = candidate.takeIf { manual })) {
                activeCandidate = candidate
                activeManualChoice = manual
                return
            }
            // Its reservation is already released. The play it was to replace is still up.
            drop(playResponse, null)
            if (!tryNextAutoFallback(generation)) {
                finishPendingPlay()
                closeResumePromptOverlay()
                releaseHeldFallbackPlayback()
                showNotice(BLOCKED_SOURCE)
            }
        }

        val direct = candidate.str("direct_url")?.takeIf { BrainUrls.isHttp(it) }
        // A profile-aware Brain registers direct sources too. The returned playback id fences
        // progress against future viewer switches and the lease keeps the stream alive.
        if (direct != null && brain.viewer?.profileId == null) {
            brainPlayReplyAtMs = SystemClock.elapsedRealtime()
            start(direct)
            return
        }
        if (!resumePromptOpen) showNotice("Preparing the stream…", persist = true)
        val candInfoHash = candidate.str("info_hash")
        val candFileIdx = candidate.intOrNull("file_idx")
        // Pre-show SurfaceView and kick off background disk-capsule read in parallel with Brain RTT.
        playback.preShowVideoSurface()
        playback.prefetchCapsuleAsync(candInfoHash, candFileIdx, brain.viewer)
        val ignitionHints = playback.peekPlayHints(candInfoHash, candFileIdx, startAtSecs, brain.viewer)
        val confirming = pin?.takeIf {
            it.remainingMs() > 0 && it.scope.file == PinFileKey.automatic(candidate) &&
                it.scope.target == PinTarget.from(context)
        }
        brain.playStream(
            StreamPayloads.playRequest(
                candidate = candidate,
                context = context,
                deviceId = profile.deviceId,
                startSecs = startAtSecs,
                skipHeadBytes = ignitionHints.skipHeadBytes,
                resumeByteOffset = ignitionHints.resumeByteOffset,
                manualChoice = manual,
                // Exact, so a slow reply can never retire a newer play. The Brain may still hold
                // an earlier switch from this same play that was dropped or lost: this later one
                // replaces it.
                expectedPlaybackId = fence,
                strictExpected = true,
                switchSeq = fence?.let { ++switchSeq },
            ).apply {
                if (confirming != null) {
                    if (!SeasonPlayback.bound(candidate)) remove("season_choice")
                    put("confirm_pre_resolved", confirming.confirmation())
                }
            },
        ) { result ->
            val cancelled = pin != null && confirmingPin !== pin
            pin?.release(brain::releasePlaybackLease)
            if (confirmingPin === pin) confirmingPin = null
            val playResponse = result.getOrNull()
            val lease = PlaybackLease.fromResponse(playResponse)
            if (cancelled || generation != playGeneration || !resumed) {
                drop(playResponse, lease)
                if (generation == playGeneration) cancelPending()
                return@playStream
            }
            val url = playResponse?.let { StreamPayloads.playableUrl(it) }
            val bound = SeasonPlayback.bound(candidate)
            val acknowledged = (confirming != null || bound) && playResponse?.has("pin_hit") == true
            val headers = if (acknowledged && url != null) CreditsPin.headers(playResponse, url) else null
            val invalidBinding = when {
                confirming != null -> (bound && !acknowledged) || (acknowledged &&
                    (headers == null || !confirming.acknowledged(playResponse) ||
                        playbackQueue?.let { pinScope(it, todayProvider()) } != confirming.scope))
                bound -> headers == null || playResponse == null || !SeasonPlayback.acknowledged(candidate, playResponse, context)
                else -> false
            }
            // Even an unbound learning offer can become stale after an account
            // change. No other source from that list may spend a playback grab.
            val failure = result.exceptionOrNull() as? BrainHttpFailure
            if (failure?.profileConflict == "profile_changed") {
                // A room change invalidates the entire resolve list, including direct fallbacks.
                cancelPendingPlay()
                closeResumePromptOverlay()
                return@playStream
            }
            if (failure?.isSuperseded == true && switchFrom != null) {
                // Another screen took the title before this TV heard about it.
                cancelPendingPlay()
                closeResumePromptOverlay()
                if (playback.session === switchFrom) {
                    yieldPlayback(switchFrom, context, null, failure.ownerName, playback.snapshot().durationSecs)
                    playback.pause()
                    syncPlayback()
                }
                showNotice("Playing on ${failure.ownerName ?: "another screen"} now")
                return@playStream
            }
            val conflict = failure?.code == "PIN_CONFLICT"
            if (conflict || ((confirming != null || bound) && (url == null || invalidBinding))) {
                // An ambiguous commit must not re-roll another file or acquire another playhead.
                drop(playResponse, lease)
                cancelPendingPlay()
                forcedWatchedSession = null
                closeResumePromptOverlay()
                if (conflict) {
                    showNotice("This choice has changed. Choose a source again.")
                    refreshRejectedPrint(context, startAtSecs)
                } else {
                    if (pickerJson.isNotEmpty()) {
                        pickerMayBeOpen = true
                        sourcePickerOpen = playback.mode == VelvetPlaybackController.Mode.MEDIA
                        engine?.setStreamsJson(JSONObject(pickerJson).apply { remove("auto_play") }.toString())
                    }
                    showNotice("Could not confirm the pinned episode. Choose a source.")
                }
                return@playStream
            }
            if (url != null) {
                brainPlayReplyAtMs = SystemClock.elapsedRealtime()
                if (acknowledged) autoPlayFallbacks.clear()
                start(url, playResponse, lease, headers)
            } else {
                drop(playResponse, lease)
                val error = result.exceptionOrNull()
                val brainError = error as? BrainHttpFailure
                if (brainError == null && error is java.io.IOException) {
                    finishPendingPlay()
                    closeResumePromptOverlay()
                    releaseHeldFallbackPlayback()
                    showNotice(
                        if (!tvLanConnected) "This TV is off your network." else "Can’t reach your Velvet Brain.",
                    )
                    return@playStream
                }
                applyAutoFallbackPolicy(generation, brainError, candidate)
                if (!tryNextAutoFallback(generation)) {
                    finishPendingPlay()
                    closeResumePromptOverlay()
                    releaseHeldFallbackPlayback()
                    showNotice(
                        brainError?.takeUnless { it.code == "TORBOX_MONTHLY_LIMIT" }?.provider?.let { ServiceNotices.names[it] }?.let { name ->
                            name + " · " + brainError.serverMessage.orEmpty()
                        } ?: AutoFallbackPolicy.failureNotice(
                            brainError?.code,
                            brainError?.serverMessage,
                            brainError?.hint,
                            error?.message,
                        ),
                    )
                    if (brainError?.code == "TORBOX_MONTHLY_LIMIT") {
                        brain.sendEvent(JSONObject()
                            .put("type", "playback_failed")
                            .put("device_id", profile.deviceId)
                            .put("code", brainError.code))
                    }
                }
            }
        }
    }

    /** Narrows the automatic play's queue by what the brain said about the failed [candidate]. */
    private fun applyAutoFallbackPolicy(generation: Int, failure: BrainHttpFailure?, candidate: JSONObject) {
        val code = failure?.code
        if (generation != playGeneration || generation != autoPlayFallbackGen) return
        val kept = AutoFallbackPolicy.prune(code, candidate, autoPlayFallbacks.toList(), autoPlayRetriedProviders, failure?.skipProvider == true, failure?.provider)
        if (kept.size == autoPlayFallbacks.size) return
        Log.i(TAG, "Fallback queue narrowed after ${code ?: "error"}: ${autoPlayFallbacks.size} -> ${kept.size}")
        autoPlayFallbacks.clear()
        autoPlayFallbacks.addAll(kept)
    }

    private fun tryNextAutoFallback(generation: Int): Boolean {
        if (generation != playGeneration || generation != autoPlayFallbackGen) return false
        val context = autoPlayContext ?: return false
        val next = autoPlayFallbacks.removeFirstOrNull() ?: return false
        val startSecs = autoFallbackPosition.startSecs
        Log.i(TAG, "Auto-falling back to next ranked stream ${next.str("id")} for ${context.title}")
        pendingPlay = PendingPlay.AUTOMATIC
        if (!resumePromptOpen) showNotice("Trying next source…", persist = true)
        playCandidate(
            next,
            context,
            generation,
            startSecs,
            protectedBookmarkSecs = autoPlayProtectedBookmarkSecs,
            protectedSkipOffsetSecs = autoPlayProtectedSkipOffsetSecs,
            suppressAutoSkip = startSecs > 0.0,
            parts = autoPlayParts.firstNotNullOfOrNull { it.at(next.str("id")) },
        )
        return true
    }

    /** [pick]: the candidate, when the viewer chose it by hand. [paused]: start behind another window. */
    private fun startPlayback(
        session: VelvetPlaybackController.Session,
        startAtSecs: Double,
        suppressAutoSkip: Boolean = startAtSecs > 0.0,
        pick: JSONObject? = null,
        paused: Boolean = false,
    ): Boolean {
        // Read while the source on screen still is: starting this one tears it down.
        val previous = pick?.let { workingSource(session, it) }
        clearRecoveryHold()
        recoveryReauthSessionKey = null
        session.viewer = brain.viewer
        val wasPlaying = playback.mode == VelvetPlaybackController.Mode.MEDIA
        if ((!resumed && !paused) || !startOrAdopt(session, startAtSecs)) {
            session.lease?.release(brain::releasePlaybackLease)
            return false
        }
        if (paused) playback.pause()
        if (previous != null) armRollback(previous, session)
        autoFallbackSession = session.takeIf { playGeneration == autoPlayFallbackGen }
        finishPendingPlay()
        detailNavGeneration++
        playbackOverlayTrayOpen = false
        playbackOverlayUpNext = false
        playbackOverlayPostEpisode = false
        lastCreditsWindowEntered = false
        lastPushedQueueDurationSecs = 0.0
        lastPushedQueueBuffering = false
        // The brain's lease id when it minted one, so now_playing names the exact source a phone can catch.
        playbackSessionId = session.brainPlaybackId?.takeIf { it.isNotBlank() } ?: UUID.randomUUID().toString()
        if (!yielded.isYielded(playbackSessionId)) yielded.clear()
        playbackStartElapsedMs = SystemClock.elapsedRealtime()
        playbackOutcomeReported = false
        playbackFirstFrameTtffMs = null
        lastSegmentPhase = -1
        lastSegmentVersion = -1
        playbackOverlaySkipVisible = false
        playbackOverlaySkipUndoKind = null
        playbackOverlaySkipUndoSeq = 0
        playbackOverlaySkipConsumedMask = 0
        lastSkipOffer = null
        engine?.setPlaybackOverlayNeedsArt(false)
        artwork.setPaused(true)
        sourcePickerOpen = false
        pickerMayBeOpen = false
        val hadCueOpen = resumePromptOpen
        resumePromptOpen = false
        if (hadCueOpen && wasPlaying) {
            engine?.setResumePromptJson(EnginePayloads.CLOSE_RESUME_PROMPT)
        }
        fallbackSeek.reset()
        externalSubGeneration++
        autoExternalSubsTried = false
        lastPushedTracksJson = ""
        lastTrackCatalog = null
        resetSubtitleSync()
        playback.setOriginalSubtitleTiming(subtitleFileKey(session) in originalTimingFiles, reattach = false)
        // Item boundary: the engine forgets the previous item's chapters and Print first.
        resetPlaybackInfo()
        pushPlaybackInfo()
        // The engine ends its own trailer state when it sees a feature playing.
        trailerGeneration++
        trailerRequested = false
        hideNotice.run()
        touchOsd()
        lastProgressAt = SystemClock.elapsedRealtime()
        wasPaused = false
        val ctx = session.context
        if (ctx != null && ctx.season != null && ctx.episode != null) {
            // A resume or mid-stream retry suppresses auto-skip for the resumed segment.
            setupEpisodicPlaybackQueue(
                ctx, session.url, suppressAutoSkip = suppressAutoSkip, morePartsFollow = session.parts?.next != null,
            )
            // Chapters promoted from a prefetch skip the probe, so they reach the engine here.
            playbackQueue?.takeIf { it.chaptersSettled }?.let { setPlaybackInfoChapters(it.streamChaptersSnapshot()) }
            loadEpisodeSegments(session.url, playbackQueue, playbackQueueGeneration)
        } else {
            playbackQueue = null
            playbackQueueGeneration++
            engine?.setPlaybackQueueJson(PlaybackSeriesQueue.INACTIVE_JSON)
            if (MkvChapterReader.isProbeEligibleUrl(session.url)) {
                val movieInfoGen = playbackInfoGeneration
                scheduleChapterProbeAfterFirstFrame {
                    if (movieInfoGen == playbackInfoGeneration) probeMovieChapters(session.url)
                }
            }
        }
        lastPushedMediaKey = ""
        playback.setVideoFill(videoFill.isFill(session.context?.mediaId))
        pushVideoGeometry()
        pushPlaybackTracks(playback.currentTrackCatalog())
        syncPlayback()
        return true
    }

    /** Projectionist Rail › Picture: apply now and remember it for this film / series. */
    private fun setVideoFitFromTv(fill: Boolean) {
        if (playback.mode != VelvetPlaybackController.Mode.MEDIA) return
        videoFill.remember(playback.session?.context?.mediaId, fill)
        playback.setVideoFill(fill)
        pushVideoGeometry()
    }

    /** The playing feature's aspect and the Fit / Fill actually applied, for the Picture tab. */
    private fun pushVideoGeometry() {
        val media = playback.mode == VelvetPlaybackController.Mode.MEDIA
        engine?.setVideoGeometryJson(
            VideoFitMemory.geometryJson(
                aspect = if (media) playback.videoAspect else 0f,
                fill = media && playback.isVideoFilled,
            ),
        )
    }

    override fun onVideoAspect(aspect: Float) {
        main.post { pushVideoGeometry() }
    }

    override fun onFirstFrameRendered(
        prepareToReadyMs: Long,
        prepareToFirstFrameMs: Long,
        stageSummary: String,
    ) {
        val session = playback.session
        main.post {
            if (isDestroyed || session !== playback.session) return@post
            recoveryReauthSessionKey = null
            flushDeferredChapterProbe()
            val nowMs = SystemClock.elapsedRealtime()
            val clickMs = playClickAtMs
            val brainMs = if (clickMs > 0L && brainPlayReplyAtMs >= clickMs) {
                (brainPlayReplyAtMs - clickMs).coerceAtLeast(0L)
            } else {
                -1L
            }
            val totalMs = if (clickMs > 0L && nowMs >= clickMs) {
                (nowMs - clickMs).coerceAtLeast(0L)
            } else {
                prepareToFirstFrameMs
            }
            Log.i(
                PERF_TAG,
                "play_start total=${totalMs}ms brain=${brainMs}ms prepare_to_ready=${prepareToReadyMs}ms prepare_to_frame=${prepareToFirstFrameMs}ms $stageSummary",
            )
            playClickAtMs = 0L
            brainPlayReplyAtMs = 0L
        }
    }

    /**
     * Starts [session] in the player: adopted into the live ExoPlayer when a Play Next /
     * countdown commit is still valid for it (seamless binge), else a fresh start. Either way
     * [startPlayback] then runs the same item-boundary bookkeeping.
     */
    private fun startOrAdopt(session: VelvetPlaybackController.Session, startAtSecs: Double): Boolean {
        val commit = bingeCommit
        val blocker = SeamlessBinge.commitBlocker(
            commitPresent = commit != null,
            generationMatches = commit?.generation == playGeneration,
            outgoingStillCurrent = commit != null && playback.session === commit.outgoing,
            playbackIdMatches = commit != null && commit.playbackId == playbackSessionId,
            targetMatches = commit != null && session.context?.let(commit.targets) == true,
        ) ?: playback.adoptionBlocker()
        val adopted = blocker == null && playback.adoptNext(session, startAtSecs)
        if (commit != null && !adopted) {
            Log.i(TAG, "Next episode starts fresh (${blocker?.name ?: "ADOPTION_REFUSED"})")
        }
        val started = adopted || playback.playMedia(session, startAtSecs)
        // A refused URL keeps the commit for the next ranked candidate of the same play.
        if (started) bingeCommit = null
        return started
    }

    /**
     * Shared MKV chapter probe on the single chapter thread. [stillWanted] is re-checked off the
     * main thread before and during the requests; [done] runs on the main thread.
     */
    private fun runChapterProbe(
        url: String,
        stillWanted: () -> Boolean,
        done: (List<MkvChapterReader.Chapter>) -> Unit,
    ) {
        cancelActiveChapterProbe()
        chapterExecutor.execute {
            if (isDestroyed || !stillWanted()) return@execute
            var myCall: okhttp3.Call? = null
            val chapters = try {
                runCatching {
                    MkvChapterReader.fetchChapters(url, chapterHttp) { call ->
                        myCall = call
                        if (isDestroyed || !stillWanted()) {
                            call.cancel()
                        } else {
                            activeChapterCall = call
                        }
                    }
                }.getOrDefault(emptyList())
            } finally {
                if (myCall != null && activeChapterCall === myCall) activeChapterCall = null
            }
            main.post { done(chapters) }
        }
    }

    /** Movies (and any non-episodic feature) probe their chapters for playback info only. */
    private fun probeMovieChapters(url: String) {
        if (PlaybackUrlGuard.sanitize(url, brainUrl) == null) return
        val generation = playbackInfoGeneration
        runChapterProbe(url, stillWanted = { generation == playbackInfoGeneration }) { chapters ->
            if (isDestroyed || generation != playbackInfoGeneration) return@runChapterProbe
            setPlaybackInfoChapters(chapters)
        }
    }

    private fun setPlaybackInfoChapters(raw: List<MkvChapterReader.Chapter>) {
        playbackInfoChapters = PlaybackInfoPayloads.chapters(raw)
        pushPlaybackInfo()
    }

    /** `{"chapters":[],"print":null,...}` at every start, stop and item change. */
    private fun resetPlaybackInfo() {
        playbackInfoGeneration++
        playbackInfoChapters = emptyList()
        playbackInfoActive = false
        engine?.setPlaybackInfoJson(PlaybackInfoPayloads.RESET_JSON)
    }

    /** The playing item's chapters and Print, once either is known. */
    private fun pushPlaybackInfo() {
        val session = playback.session?.takeIf { playback.mode == VelvetPlaybackController.Mode.MEDIA } ?: return
        if (playbackInfoChapters.isEmpty() && session.print == null) return
        playbackInfoActive = true
        engine?.setPlaybackInfoJson(
            PlaybackInfoPayloads.build(playbackInfoChapters, session.print, session.printVerified),
        )
    }

    /**
     * Starts both segment sources for the current episode in parallel: the MKV chapter probe
     * and the Brain's segment lookup. Each always settles (even on failure), and a timeout
     * settles whatever is still outstanding so the engine never waits on a slow source.
     */
    private fun loadEpisodeSegments(url: String, queue: PlaybackSeriesQueue?, generation: Int) {
        if (queue == null) return
        if (!queue.chaptersSettled) {
            if (PlaybackUrlGuard.sanitize(url, brainUrl) == null || !MkvChapterReader.isProbeEligibleUrl(url)) {
                queue.markChaptersSettled()
                pushPlaybackQueueJson(queue)
            } else {
                scheduleChapterProbeAfterFirstFrame {
                    if (generation == playbackQueueGeneration && playbackQueue === queue) {
                        probeStreamChapters(url, queue, generation)
                    }
                }
            }
        }
        fetchExternalSegments(queue, generation)
        if (queue.segmentsSettled) return
        main.postDelayed({
            if (isDestroyed || generation != playbackQueueGeneration || playbackQueue !== queue) return@postDelayed
            if (queue.forceSegmentsSettled()) {
                Log.d(TAG, "Segment sources timed out; settling (chapters=${queue.chaptersSettled}, external=${queue.externalSettled})")
                pushPlaybackQueueJson(queue)
            }
        }, SEGMENTS_SETTLE_TIMEOUT_MS)
    }

    private fun probeStreamChapters(url: String, queue: PlaybackSeriesQueue?, generation: Int) {
        if (queue == null || queue.chaptersSettled) return
        cancelActiveChapterProbe()
        if (PlaybackUrlGuard.sanitize(url, brainUrl) == null) {
            queue.markChaptersSettled()
            pushPlaybackQueueJson(queue)
            return
        }
        val infoGeneration = playbackInfoGeneration
        runChapterProbe(url, stillWanted = { generation == playbackQueueGeneration }) { chapters ->
            if (isDestroyed || generation != playbackQueueGeneration || playbackQueue !== queue) return@runChapterProbe
            if (infoGeneration == playbackInfoGeneration) setPlaybackInfoChapters(chapters)
            if (chapters.isEmpty()) queue.markChaptersSettled() else queue.setStreamChapters(chapters)
            val dur = playback.snapshot().durationSecs
            if (chapters.isNotEmpty() && dur >= 120.0) {
                val start = MkvChapterReader.findCreditsStartSecs(chapters, dur)
                if (start != null) {
                    Log.i(TAG, "MKV credits chapter at ${start.toInt()}s / ${dur.toInt()}s (window=${(dur - start).toInt()}s)")
                }
                queue.resolvedSegments(dur).forEach {
                    Log.i(TAG, "Skip segment ${it.kind.wire} ${it.startSecs.toInt()}-${it.endSecs.toInt()}s exact=${it.exact}")
                }
            }
            // Submit MKV chapters (even when empty) + actual duration to Brain as soon as
            // duration is known so AniSkip, the ±15s duration guard, and stinger guard run.
            maybeSubmitEpisodeTimeline(queue, dur, generation)
            pushPlaybackQueueJson(queue, dur)
            sendDeviceStateIfActive()
        }
    }

    private fun maybeSubmitEpisodeTimeline(
        queue: PlaybackSeriesQueue,
        durationSecs: Double,
        generation: Int,
    ) {
        if (durationSecs < 120.0 || !queue.chaptersSettled || queue.timelineRefinedSent) return
        val season = queue.currentSeason
        val episode = queue.currentEpisode
        val workId = queue.workId
        // Work timeline URLs only name the unit number and would collide with a regular episode.
        if (season <= 0 || episode <= 0 || ((workId == null || workId <= 0L) && queue.tmdbId <= 0L)) return
        queue.timelineRefinedSent = true
        val chapters = queue.streamChaptersSnapshot()
        val body = TimelinePayloads.buildBody(chapters, durationSecs)
        val actualDurationMs = (durationSecs * 1000.0).roundToLong().coerceAtLeast(1L)
        brain.postEpisodeTimeline(queue.tmdbId, season, episode, workId, actualDurationMs, body) { segments ->
            if (segments == null) return@postEpisodeTimeline
            if (isDestroyed || generation != playbackQueueGeneration || playbackQueue !== queue) return@postEpisodeTimeline
            val sameTarget = if (workId != null && workId > 0L) {
                queue.workId == workId && queue.currentEpisode == episode
            } else {
                queue.currentSeason == season && queue.currentEpisode == episode
            }
            if (!sameTarget) return@postEpisodeTimeline
            queue.setExternalSegments(segments, rank = 3)
            pushPlaybackQueueJson(queue, playback.snapshot().durationSecs)
            sendDeviceStateIfActive()
        }
    }

    private fun fetchExternalSegments(queue: PlaybackSeriesQueue, generation: Int) {
        if (queue.externalSettled) return
        val season = queue.currentSeason
        val episode = queue.currentEpisode
        val workId = queue.workId
        val dur = playback.snapshot().durationSecs
        val actualDurationMs = if (dur >= 120.0) (dur * 1000.0).roundToLong() else null
        val rank = if (actualDurationMs != null) 2 else 1
        if (workId != null && workId > 0L && season > 0 && episode > 0) {
            brain.fetchWorkUnitTimeline(workId, episode, actualDurationMs = actualDurationMs) { segments ->
                if (isDestroyed || generation != playbackQueueGeneration || playbackQueue !== queue) return@fetchWorkUnitTimeline
                if (queue.workId != workId || queue.currentEpisode != episode) return@fetchWorkUnitTimeline
                queue.setExternalSegments(segments, rank = rank)
                pushPlaybackQueueJson(queue)
                sendDeviceStateIfActive()
            }
            return
        }
        if (queue.tmdbId <= 0L || season <= 0 || episode <= 0) {
            queue.markExternalSettled()
            pushPlaybackQueueJson(queue)
            return
        }
        brain.fetchEpisodeSegments(queue.tmdbId, season, episode, actualDurationMs = actualDurationMs) { segments ->
            if (isDestroyed || generation != playbackQueueGeneration || playbackQueue !== queue) return@fetchEpisodeSegments
            if (queue.currentSeason != season || queue.currentEpisode != episode) return@fetchEpisodeSegments
            queue.setExternalSegments(segments, rank = rank)
            pushPlaybackQueueJson(queue)
            sendDeviceStateIfActive()
        }
    }

    /**
     * Prefetches the Brain's side-effect-free external segment markers for the next episode.
     * Deliberately avoids speculative HTTP Range reads against `auto_play.direct_url` so debrid
     * resolve links are never touched until the viewer actually starts the next episode.
     */
    private fun prefetchNextSegments(
        queue: PlaybackSeriesQueue,
        season: Int,
        episode: Int,
        @Suppress("UNUSED_PARAMETER") resolved: VelvetBrainClient.ResolvedStreams,
        generation: Int,
    ) {
        if (season <= 0 || queue.hasSegmentPrefetch(season, episode)) return
        queue.beginSegmentPrefetch(season, episode, null)
        fun current() = !isDestroyed && generation == playbackQueueGeneration && playbackQueue === queue
        val seasonWorkId = queue.workIdForSeason(season) ?: queue.workId
        if (queue.tmdbId <= 0L && seasonWorkId != null && seasonWorkId > 0L && episode > 0) {
            brain.fetchWorkUnitTimeline(seasonWorkId, episode) { segments ->
                if (current()) queue.storePrefetchedExternal(season, episode, segments)
            }
        } else if (queue.tmdbId > 0L && season > 0 && episode > 0) {
            brain.fetchEpisodeSegments(queue.tmdbId, season, episode) { segments ->
                if (current()) queue.storePrefetchedExternal(season, episode, segments)
            }
        }
    }

    /** What the phone remote may accept right now: an undo, the active segment's skip, or nothing. */
    private fun currentSkipOffer(snapshot: VelvetPlaybackController.Snapshot): SkipOffer? {
        if (snapshot.mode != VelvetPlaybackController.Mode.MEDIA ||
            playback.isHoldingMediaForFallback ||
            playbackSessionId.isEmpty()
        ) {
            lastSkipOffer = null
            return null
        }
        val queue = playbackQueue ?: run {
            lastSkipOffer = null
            return null
        }
        val undoKind = playbackOverlaySkipUndoKind
        val undoSeq = playbackOverlaySkipUndoSeq
        if (undoKind != null && undoSeq > 0) {
            val offerId = "undo:$undoKind:$undoSeq"
            val cached = lastSkipOffer
            if (cached != null && cached.playbackId == playbackSessionId && cached.offerId == offerId) {
                return cached
            }
            val undoLabel = when (undoKind) {
                MkvChapterReader.SegmentKind.RECAP.wire -> "Watch recap"
                MkvChapterReader.SegmentKind.CREDITS.wire -> "Watch credits"
                MkvChapterReader.SegmentKind.PREVIEW.wire -> "Watch preview"
                else -> if (queue.isAnime) "Watch opening" else "Watch intro"
            }
            return SkipOffer(
                playbackSessionId,
                offerId,
                undoKind,
                undoLabel,
                isUndo = true,
            ).also { lastSkipOffer = it }
        }
        if (skipSegmentsMode == SkipSegmentsMode.OFF) {
            lastSkipOffer = null
            return null
        }
        val seg = queue.activeSegment(snapshot.positionSecs, snapshot.durationSecs) ?: run {
            lastSkipOffer = null
            return null
        }
        if ((playbackOverlaySkipConsumedMask and (1 shl seg.kind.ordinal)) != 0) {
            lastSkipOffer = null
            return null
        }
        if (queue.inCreditsWindow(snapshot.positionSecs, snapshot.durationSecs, todayProvider())) {
            lastSkipOffer = null
            return null
        }
        val startMs = (maxOf(0.0, seg.startSecs) * 1000.0).roundToLong()
        val endMs = (maxOf(0.0, seg.endSecs) * 1000.0).roundToLong()
        val offerId = "seg:${seg.kind.wire}:$startMs:$endMs"
        val cached = lastSkipOffer
        if (cached != null && cached.playbackId == playbackSessionId && cached.offerId == offerId) {
            return cached
        }
        val skipLabel = when (seg.kind) {
            MkvChapterReader.SegmentKind.RECAP -> "Skip recap"
            MkvChapterReader.SegmentKind.INTRO -> if (queue.isAnime) "Skip opening" else "Skip intro"
            MkvChapterReader.SegmentKind.CREDITS -> "Skip credits"
            MkvChapterReader.SegmentKind.PREVIEW -> "Skip preview"
        }
        return SkipOffer(
            playbackSessionId,
            offerId,
            seg.kind.wire,
            skipLabel,
            isUndo = false,
        ).also { lastSkipOffer = it }
    }

    /** A phone-remote tap on the TV's skip offer; ignored unless it names the current offer. */
    private fun remoteSkipSegment(command: RemoteCommand.SkipSegment) {
        val snapshot = playback.snapshot()
        val offer = currentSkipOffer(snapshot) ?: return
        if (command.playbackId != offer.playbackId || command.offerId != offer.offerId) {
            Log.d(TAG, "Ignoring stale skip_segment ${command.offerId} (current ${offer.offerId})")
            return
        }
        val session = snapshot.session
        val seekFallback = {
            val snap = playback.snapshot()
            val liveOffer = currentSkipOffer(snap)
            if (!offer.isUndo && snap.session === session &&
                playbackSessionId == command.playbackId &&
                liveOffer?.offerId == command.offerId
            ) {
                val seg = playbackQueue?.activeSegment(snap.positionSecs, snap.durationSecs)
                if (seg != null) {
                    fallbackSeek.reset()
                    playback.seekTo(minOf(seg.endSecs + 0.25, snap.durationSecs - 1.0), closestSync = true)
                    syncPlayback(forcePosition = true)
                }
            }
        }
        val handled = engine?.remoteSkipSegment(
            command.playbackId,
            command.offerId,
            onUnsupported = seekFallback,
        ) ?: false
        if (!handled) seekFallback()
    }

    private fun setupEpisodicPlaybackQueue(
        context: PlayContext,
        streamUrl: String? = null,
        suppressAutoSkip: Boolean = false,
        morePartsFollow: Boolean = false,
    ) {
        val tmdbId = EpisodeProgress.tmdbIdOf(context) ?: 0L
        val existing = playbackQueue
        val queue = if (existing != null && MediaIds.normalize(existing.seriesId) == MediaIds.normalize(context.mediaId)) {
            existing.advanceTo(context, streamUrl)
        } else {
            PlaybackSeriesQueue(context, tmdbId, SystemClock::elapsedRealtime)
        }
        queue.suppressAutoSkip = suppressAutoSkip
        queue.morePartsFollow = morePartsFollow
        playbackQueue = queue
        val gen = ++playbackQueueGeneration

        if (tmdbId > 0L) {
            responses.get(ResponseCache.seriesKey(tmdbId))?.let { raw ->
                runCatching { queue.mergeSeries(JSONObject(raw)) }
            }
            responses.get(ResponseCache.seasonKey(tmdbId, queue.containerSeason))?.let { raw ->
                runCatching { queue.mergeSeason(queue.containerSeason, JSONObject(raw)) }
            }
        } else if (queue.seriesId.startsWith("al:") || queue.seriesId.startsWith("work:")) {
            workDetailCache[queue.seriesId]?.let { cached ->
                runCatching { queue.mergeSeries(cached) }
            }
        }
        pushPlaybackQueueJson(queue)

        if (tmdbId <= 0L) {
            MediaIds.showWithoutTmdb(queue.seriesId)?.let { fillQueueByShowId(queue, it, gen) }
            if (queue.seriesId.startsWith("al:") || queue.seriesId.startsWith("work:")) {
                fun maybePreloadNextWorkSeason() {
                    val preloadSeason = queue.nextSeasonToPreload(todayProvider()) ?: return
                    val wid = queue.workIdForSeason(preloadSeason) ?: return
                    fetchQueueWorkSeason(queue, wid, preloadSeason, gen, selectLoadedSeason = false, requestArt = false)
                }
                fun afterWorkReady() {
                    if (gen != playbackQueueGeneration || playbackQueue !== queue) return
                    if (queue.episodesFor(queue.containerSeason).isEmpty()) {
                        val wid = queue.listingWorkFor(queue.containerSeason)
                            ?: queue.workId?.takeIf { queue.containerSeason != 0 } ?: return
                        fetchQueueWorkSeason(queue, wid, queue.containerSeason, gen, selectLoadedSeason = true, requestArt = false) {
                            maybePreloadNextWorkSeason()
                        }
                    } else {
                        maybePreloadNextWorkSeason()
                    }
                }
                if (workDetailCache[queue.seriesId] == null) {
                    val asked = remoteWatchStates.clipRevision
                    brain.fetchWorkDetail(queue.seriesId, queue.workId) { result ->
                        if (gen != playbackQueueGeneration || playbackQueue !== queue) return@fetchWorkDetail
                        result.map { withClipReports(it, asked) }.onSuccess { payload ->
                            rememberWorkSpine(queue.seriesId, payload.json)
                            queue.mergeSeries(payload.json)
                            pushPlaybackQueueJson(queue)
                            sendDeviceStateIfActive()
                            afterWorkReady()
                        }
                    }
                } else {
                    afterWorkReady()
                }
            }
            return
        }

        val needSeries = responses.get(ResponseCache.seriesKey(tmdbId)) == null
        fun maybePreloadNextSeason() {
            val preloadSeason = queue.nextSeasonToPreload(todayProvider()) ?: return
            fetchQueueSeason(queue, tmdbId, preloadSeason, gen, selectLoadedSeason = false, requestArt = false)
        }
        fun afterSeriesReady() {
            if (gen != playbackQueueGeneration || playbackQueue !== queue) return
            if (queue.episodesFor(queue.containerSeason).isEmpty()) {
                fetchQueueSeason(queue, tmdbId, queue.containerSeason, gen, selectLoadedSeason = true, requestArt = false) {
                    maybePreloadNextSeason()
                }
            } else {
                maybePreloadNextSeason()
            }
        }

        if (needSeries) {
            cachedFetch(
                key = ResponseCache.seriesKey(tmdbId),
                fetch = { brain.fetchSeries(tmdbId, onResult = it) },
                titles = { payload -> showTitles(tmdbId, payload.json) },
                artPlanForHit = ArtworkPlan::forSeries,
            ) { result ->
                if (gen != playbackQueueGeneration || playbackQueue !== queue) return@cachedFetch
                result.onSuccess { payload ->
                    indexSeries(tmdbId, queue.seriesId, payload.json)
                    queue.mergeSeries(payload.json)
                    pushPlaybackQueueJson(queue)
                    sendDeviceStateIfActive()
                    afterSeriesReady()
                }
            }
        } else {
            afterSeriesReady()
        }
    }

    /** Episodes for a show that has no TMDb id: its season list, then the season that is playing. */
    private fun fillQueueByShowId(queue: PlaybackSeriesQueue, showId: String, generation: Int) {
        brain.fetchSeries(showId) { result ->
            val detail = result.getOrNull()?.json
            if (generation != playbackQueueGeneration || playbackQueue !== queue || detail == null) {
                return@fetchSeries
            }
            episodeProgress.rememberAll(null, detail.optJSONArray("episodes"), "series:$showId")
            queue.mergeSeries(detail)
            pushPlaybackQueueJson(queue)
            sendDeviceStateIfActive()
            val season = queue.containerSeason
            if (queue.episodesFor(season).isEmpty()) {
                fetchQueueSeasonByShowId(queue, showId, season, generation)
            } else {
                queue.nextSeasonToPreload(todayProvider())?.let { fetchQueueSeasonByShowId(queue, showId, it, generation, false) }
            }
        }
    }

    private fun fetchQueueSeasonByShowId(queue: PlaybackSeriesQueue, showId: String, season: Int, generation: Int, select: Boolean = true) {
        brain.fetchSeason(showId, season) { result ->
            val episodes = result.getOrNull()?.json
            if (generation != playbackQueueGeneration || playbackQueue !== queue || episodes == null) {
                return@fetchSeason
            }
            episodeProgress.rememberAll(null, episodes.optJSONArray("episodes"), "series:$showId")
            queue.mergeSeason(season, episodes, selectLoadedSeason = select)
            if (select && season == queue.containerSeason) {
                queue.nextSeasonToPreload(todayProvider())?.let { fetchQueueSeasonByShowId(queue, showId, it, generation, false) }
            }
            pushPlaybackQueueJson(queue)
            sendDeviceStateIfActive()
        }
    }

    private fun fetchQueueSeason(
        queue: PlaybackSeriesQueue,
        tmdbId: Long,
        season: Int,
        generation: Int,
        selectLoadedSeason: Boolean,
        requestArt: Boolean,
        onDone: (() -> Unit)? = null,
    ) {
        cachedFetch(
            key = ResponseCache.seasonKey(tmdbId, season),
            fetch = { brain.fetchSeason(tmdbId, season, it) },
            titles = { payload -> showTitles(tmdbId, payload.json) },
            artPlanForHit = ArtworkPlan::forSeason,
        ) { result ->
            if (generation != playbackQueueGeneration || playbackQueue !== queue) return@cachedFetch
            result.onSuccess { payload ->
                episodeProgress.rememberAll(tmdbId, payload.json.optJSONArray("episodes"))
                queue.mergeSeason(season, payload.json, selectLoadedSeason = selectLoadedSeason)
                pushPlaybackQueueJson(queue)
                if (requestArt) requestQueueOverlayArt(queue)
                sendDeviceStateIfActive()
                onDone?.invoke()
            }
        }
    }

    private fun fetchQueueWorkSeason(
        queue: PlaybackSeriesQueue,
        workId: Long,
        season: Int,
        generation: Int,
        selectLoadedSeason: Boolean,
        requestArt: Boolean,
        onDone: (() -> Unit)? = null,
    ) {
        val part = queue.workPartFor(season) ?: workPart(queue.seriesId, season)
        cachedFetch(
            key = null,
            fetch = { brain.fetchWorkSeason(workId, season, queue.seriesId, part?.str("name"), part?.str("entity_kind"), it) },
            titles = { null },
            artPlanForHit = ArtworkPlan::forSeason,
            isCurrent = { generation == playbackQueueGeneration && playbackQueue === queue },
        ) { result ->
            if (generation != playbackQueueGeneration || playbackQueue !== queue) return@cachedFetch
            result.onSuccess { payload ->
                payload.json.optJSONArray("episodes")?.let { eps ->
                    workSeasonEpisodesCache[queue.seriesId to season] = eps
                }
                queue.mergeSeason(season, payload.json, selectLoadedSeason = selectLoadedSeason)
                pushPlaybackQueueJson(queue)
                if (requestArt) requestQueueOverlayArt(queue)
                sendDeviceStateIfActive()
                onDone?.invoke()
            }
        }
    }

    private fun loadPlaybackSeason(command: EngineCommand.LoadPlaybackSeason) {
        val queue = playbackQueue ?: return
        if (MediaIds.normalize(queue.seriesId) != MediaIds.normalize(command.mediaId)) return
        val tmdbId = queue.tmdbId.takeIf { it > 0 } ?: MediaRef.parse(command.mediaId).tmdbId
        if (queue.requestSeason(command.season)) {
            pushPlaybackQueueJson(queue)
            requestQueueOverlayArt(queue)
            sendDeviceStateIfActive()
            return
        }
        val showId = MediaIds.showWithoutTmdb(command.mediaId)
        if (tmdbId == null && showId != null) {
            fetchQueueSeasonByShowId(queue, showId, command.season, playbackQueueGeneration)
            return
        }
        if (tmdbId == null) {
            val workId = queue.listingWorkFor(command.season)
                ?: workSpineByMediaId[command.mediaId]?.get(command.season)
                ?: return
            fetchQueueWorkSeason(queue, workId, command.season, playbackQueueGeneration, selectLoadedSeason = true, requestArt = true)
            return
        }
        fetchQueueSeason(queue, tmdbId, command.season, playbackQueueGeneration, selectLoadedSeason = true, requestArt = true)
    }

    private fun handlePlaybackOverlayState(command: EngineCommand.PlaybackOverlayState) {
        // The skip chip is not an overlay: it never needs art, and showing or dismissing it
        // must not wake or hide the OSD. It only changes what the phone remote is offered.
        // Drop skip fields from a replaced playback stream so a stale Undo can never linger.
        val skipMatchesSession = command.playbackId == null || command.playbackId == playbackSessionId
        val skipChanged = skipMatchesSession && (
            command.skipVisible != playbackOverlaySkipVisible ||
                command.skipUndoKind != playbackOverlaySkipUndoKind ||
                command.skipUndoSeq != playbackOverlaySkipUndoSeq ||
                command.skipConsumedMask != playbackOverlaySkipConsumedMask
            )
        if (skipMatchesSession) {
            playbackOverlaySkipVisible = command.skipVisible
            playbackOverlaySkipUndoKind = command.skipUndoKind
            playbackOverlaySkipUndoSeq = command.skipUndoSeq
            playbackOverlaySkipConsumedMask = command.skipConsumedMask
        }
        val openedTray = !playbackOverlayTrayOpen && command.trayOpen
        val closedOverlay = (playbackOverlayTrayOpen && !command.trayOpen) ||
            (playbackOverlayUpNext && !command.upNextVisible)
        playbackOverlayTrayOpen = command.trayOpen
        playbackOverlayUpNext = command.upNextVisible
        playbackOverlayPostEpisode = command.postEpisodeActive
        val cueClosedByEngine = resumePromptOpen && !command.resumePromptOpen
        resumePromptOpen = command.resumePromptOpen
        // The Cue stood in for the pending-play notice; once it times out the wait needs one again.
        if (cueClosedByEngine && playPending) showNotice("Finding the best stream…", persist = true)
        if (openedTray && playback.mode == VelvetPlaybackController.Mode.MEDIA) {
            val uses = loadTrayHintUses()
            if (uses < TRAY_HINT_RETIRE_USES) {
                saveTrayHintUses(uses + 1)
                syncSettingsToEngine()
            }
        }
        val needsArt = playbackOverlayTrayOpen || playbackOverlayUpNext || playbackOverlayPostEpisode
        if (closedOverlay && !needsArt && !engineOsdVisible) {
            lastInputAt = Long.MIN_VALUE / 2
        }
        if (!needsArt && playback.mode != VelvetPlaybackController.Mode.MEDIA && !replacingEpisodePlayback && !playPending) {
            playbackQueue = null
            playbackQueueGeneration++
            engine?.setPlaybackOverlayNeedsArt(false)
            artwork.setPaused(false)
            engine?.setPlaybackQueueJson(PlaybackSeriesQueue.INACTIVE_JSON)
            sendDeviceStateIfActive()
            return
        }
        engine?.setPlaybackOverlayNeedsArt(needsArt)
        artwork.setPaused(playback.mode == VelvetPlaybackController.Mode.MEDIA && !needsArt)
        if (needsArt) {
            playbackQueue?.let { requestQueueOverlayArt(it) }
        }
        if (skipChanged) sendDeviceStateIfActive()
    }

    /**
     * Whether [mediaId] S[season]E[episode] is the playing queue's own known next episode.
     * Seamless adoption is only for that successor (Sol P1): a missing queue or an unknown
     * next episode never counts as a match, so those start fresh.
     */
    private fun isQueueSuccessor(mediaId: String, season: Int?, episode: Int?, specialWorkId: Long?): Boolean {
        if (season == null || episode == null) return false
        val queue = playbackQueue ?: return false
        val next = queue.nextEpisode(todayProvider()) ?: return false
        return MediaIds.normalize(queue.seriesId) == MediaIds.normalize(mediaId) &&
            next.season == season && next.episode == episode &&
            (specialWorkId == null || next.workId == null || next.workId == specialWorkId)
    }

    private fun advanceToEpisode(
        mediaId: String,
        season: Int,
        episode: Int,
        markCurrentWatched: Boolean,
        startFromBeginning: Boolean = true,
        binge: Boolean = false,
        displaySeason: Int? = null,
        specialWorkId: Long? = null,
    ) {
        // The slate can re-emit the countdown's advance; a pick of another episode supersedes it.
        if (episodeAdvanceTarget == prepareKey(mediaId, season, episode, specialWorkId)) return
        fallbackSeek.reset()
        playMedia(
            mediaId,
            season,
            episode,
            null,
            startFromBeginning = startFromBeginning,
            resumeConfirmed = !startFromBeginning,
            fromEngine = true,
            markPreviousEpisodeWatched = markCurrentWatched,
            seasonIsSpine = true,
            bingeOrigin = binge,
            displaySeason = displaySeason ?: playbackQueue?.nextEpisode(todayProvider())
                ?.takeIf { binge && it.season == season && it.episode == episode && it.workId == specialWorkId }?.displaySeason,
            specialWorkId = specialWorkId,
        )
    }

    private fun markPlayingEpisodeWatched(mediaId: String) {
        val active = playback.session ?: return
        if (active.viewer?.guest == true) return
        val context = active.context ?: return
        if (MediaIds.normalize(context.mediaId) != MediaIds.normalize(mediaId)) return

        val snap = playback.snapshot()
        // Mark the requested episode now. Its final report will include
        // any additional viewing while the successor is opening.
        playback.watchedForOutcome(SystemClock.elapsedRealtime(), active)
        forcedWatchedSession = active
        reportProgress(
            active,
            snap.positionSecs,
            snap.durationSecs,
            ended = false,
            refreshAfter = true,
            forceWatched = true,
        )
        val season = context.season
        val episode = context.episode
        if (season != null && episode != null) playbackQueue?.markEpisodeWatchedLocal(season, episode)
    }

    private fun pushPlaybackQueueJson(
        queue: PlaybackSeriesQueue,
        durationSecs: Double = playback.snapshot().durationSecs,
        buffering: Boolean = !queue.ended && playback.isBuffering,
        syncPositionFirst: Boolean = true,
    ) {
        if (durationSecs >= 120.0) {
            lastPushedQueueDurationSecs = durationSecs
        }
        // A stalled player is still trying to play. Report buffering separately so Zig
        // pauses an active credits countdown in place without hiding Up Next or resetting
        // progress, and without turning on Zig's paused OSD or dropping the episode tray's queue.
        lastPushedQueueBuffering = buffering
        if (syncPositionFirst) {
            val snap = playback.snapshot()
            if (snap.mode == VelvetPlaybackController.Mode.MEDIA && snap.session != null) {
                val now = SystemClock.elapsedRealtime()
                val badge = if (now < trackNoteUntil) trackNote ?: snap.badge else snap.badge
                engine?.setPlaybackState(
                    VelvetEngineView.PlaybackState(
                        true, snap.paused, snap.positionSecs.toFloat(),
                        snap.durationSecs.toFloat(), snap.title, engineBadge(snap, badge),
                    ),
                )
            }
        }
        engine?.setPlaybackQueueJson(
            queue.toEngineJson(
                durationSecs,
                todayProvider(),
                playbackId = playbackSessionId,
                buffering = buffering,
            ),
        )
    }

    private fun requestQueueOverlayArt(queue: PlaybackSeriesQueue) {
        if (engine == null) return
        for (path in queue.visibleArtPaths(todayProvider())) {
            artwork.request(ArtRequest(path, ArtVariant.fromPath(path)))
        }
    }

    private fun pinScope(queue: PlaybackSeriesQueue, today: String): PinScope? {
        if (queue.ended || queue.suppressUpNext || playbackSessionId.isEmpty() || playback.isHoldingMediaForFallback) return null
        val next = queue.nextEpisode(today) ?: return null
        val pre = queue.getPreResolved(queue.seriesId, next.season, next.episode, next.workId) ?: return null
        val target = PinTarget.from(pre.context) ?: return null
        if (target != PinTarget.from(queue.contextFor(next))) return null
        val primary = pre.resolved.json.optJSONObject("auto_play") ?: return null
        val expected = if (SeasonPlayback.bound(primary)) SeasonPlayback.remembered(pre.resolved.json) ?: return null else null
        return PinScope(playbackSessionId, playbackQueueGeneration, pre.resolveId, target,
            PinFileKey.automatic(primary) ?: return null, expected)
    }

    private fun updatePinStage(queue: PlaybackSeriesQueue, snapshot: VelvetPlaybackController.Snapshot, today: String) {
        val scope = if (resumed && !playPending && !sourcePickerOpen && snapshot.session === playback.session &&
            queue.inCreditsWindow(snapshot.positionSecs, snapshot.durationSecs, today)
        ) pinScope(queue, today) else null
        if (scope == pinAttempt) return
        discardStage()
        if (scope == null) return
        pinAttempt = scope
        val started = SystemClock.elapsedRealtime()
        brain.stagePin(scope.target) { result ->
            val response = result.getOrNull() ?: return@stagePin
            // Reference identity distinguishes leaving and re-entering the very same window.
            val pin = if (pinAttempt === scope && playbackQueue === queue && pinScope(queue, todayProvider()) == scope)
                CreditsPin.read(scope, response, started) else null
            if (pin == null) {
                PlaybackLease.fromResponse(response)?.release(brain::releasePlaybackLease)
                return@stagePin
            }
            stagedPin = pin
            main.postDelayed({
                if (stagedPin === pin) {
                    pin.release(brain::releasePlaybackLease)
                    stagedPin = null
                }
            }, pin.remainingMs())
        }
    }

    private fun maybePreResolveNext(
        queue: PlaybackSeriesQueue,
        snapshot: VelvetPlaybackController.Snapshot,
        todayIso: String,
    ) {
        updatePinStage(queue, snapshot, todayIso)
        if (playPending || sourcesPending || sourcePickerOpen) return
        val nxt = queue.shouldPreResolve(snapshot.positionSecs, snapshot.durationSecs, todayIso) ?: return
        val gen = playbackQueueGeneration
        val printGen = queue.printGeneration
        queue.markPreResolveInFlight(nxt.season, nxt.episode, nxt.workId)
        val requestedAtMs = SystemClock.elapsedRealtime()
        val ctx = episodeProgress.apply(queue.contextFor(nxt))
        val resolveId = ++nextResolveId
        val engineMeta = StreamPayloads.EngineMeta(
            mediaId = ctx.mediaId,
            title = ctx.pickerTitle,
            season = ctx.season,
            episode = ctx.episode,
            requestId = null,
            resolveId = resolveId,
            unsolicited = true,
        )
        brain.resolveStreams(ctx.tvResolveRequest(), engineMeta) { result ->
            if (gen != playbackQueueGeneration || playbackQueue !== queue || printGen != queue.printGeneration) return@resolveStreams
            result.onSuccess { resolved ->
                val enriched = ctx.withResolveResponse(resolved.json)
                queue.storePreResolved(nxt.season, nxt.episode, enriched, resolved, resolveId, requestedAtMs)
                pushPlaybackQueueJson(queue, playback.snapshot().durationSecs.takeIf { it > 0.0 } ?: snapshot.durationSecs)
                prefetchNextSegments(queue, nxt.season, nxt.episode, resolved, gen)
            }.onFailure {
                queue.clearPreResolveInFlight(nxt.season, nxt.episode, nxt.workId)
            }
        }
    }

    private fun sendDeviceStateIfActive() {
        val snap = playback.snapshot()
        val now = SystemClock.elapsedRealtime()
        val media = snap.mode == VelvetPlaybackController.Mode.MEDIA
        val badge = if (media && now < trackNoteUntil) trackNote ?: snap.badge else snap.badge
        sendDeviceState(snap, badge, now)
    }

    private fun playTrailer(command: EngineCommand.PlayTrailer) {
        if (playback.mode == VelvetPlaybackController.Mode.MEDIA) return
        if (playPending || !resumed) {
            engine?.notifyTrailerStopped() // refused, so the engine must not wait for it
            return
        }
        val generation = ++trailerGeneration
        trailerRequested = true
        trailerMuteOverride = null
        // Dwell previews are silent; a deliberate press of the Trailer key gets sound.
        val muted = command.muted ?: (SystemClock.elapsedRealtime() - trailerKeyAt > TRAILER_KEY_WINDOW_MS)
        lastTrailerMuted = muted

        fun start(result: Result<JSONObject>) {
            if (generation != trailerGeneration) return
            val trailer = result.getOrNull()
            val url = trailer?.str("stream_url")?.let { BrainUrls.resolve(brainUrl, it) }
            val hls = trailer?.str("mime_type")?.contains("mpegurl", ignoreCase = true) == true
            val playing = url != null && playback.playTrailer(
                url, trailer.str("title") ?: "Trailer",
                if (hls) MimeTypes.APPLICATION_M3U8 else null,
                trailerMuteOverride ?: muted, command.rect,
            )
            if (!playing) {
                endTrailer()
                val explicitKey = SystemClock.elapsedRealtime() - trailerKeyAt <= TRAILER_KEY_WINDOW_MS
                if (explicitKey || (!muted && command.rect == null)) showNotice("No trailer available")
            }
        }

        val direct = command.url?.let { BrainUrls.resolve(brainUrl, it) }
        val mediaId = command.mediaId
        when {
            direct != null && "/api/v1/trailer/" in direct -> brain.fetchTrailerAt(direct, ::start)
            direct != null -> if (!playback.playTrailer(direct, "Trailer", null, muted, command.rect)) endTrailer()
            mediaId != null -> withMedia(mediaId, { generation == trailerGeneration }) { item ->
                val ref = MediaRef.parse(mediaId)
                val tmdb = item?.optJSONObject("ids")?.doubleOrNull("tmdb")?.toLong() ?: ref.tmdbId
                brain.fetchTrailer(MediaRef(item?.str("kind") ?: ref.kind, tmdb), ::start)
            }
            else -> endTrailer()
        }
    }

    private fun cycleAudio() {
        if (playback.mode != VelvetPlaybackController.Mode.MEDIA) return
        val note = playback.cycleAudio() ?: "No other audio tracks"
        if (engine == null) showTrackNote(note) else showNotice(note)
    }

    private fun cycleSubtitle() {
        if (playback.mode != VelvetPlaybackController.Mode.MEDIA) return
        val note = playback.cycleSubtitle() ?: return
        if (engine == null) showTrackNote(note) else showNotice(note)
    }

    private fun pushPlaybackTracks(catalog: TrackCatalog.BuiltCatalog) {
        // While a timing switch re-prepares the item, keep the last good tracks on the rail so
        // the timing row under the focused track does not blink out and back.
        val heldId = timingSwitchHoldId
        if (heldId != null) {
            val landed = catalog.subtitleTracks.any { it.id == heldId && it.selected }
            if (!landed && SystemClock.elapsedRealtime() < timingSwitchHoldUntil) return
            releaseTimingSwitchHold()
        }
        lastTrackCatalog = catalog
        val json = decorateSubtitleTiming(catalog).toJson()
        if (json == lastPushedTracksJson) return
        lastPushedTracksJson = json
        engine?.setPlaybackTracksJson(json)
    }

    private var onlineAudio: Int? = null
    private var syncTarget = ""
    private var embeddedLease: String? = null
    private var timedPath: String? = null
    private var loadedVariant: String? = null
    private var pendingVariant: String? = null

    private fun resetTimingTarget() {
        cancelSubtitleSyncPoll()
        playback.clearTimedCaptions()
        syncTarget = ""
        embeddedLease = null
        timedPath = null
        loadedVariant = null
        pendingVariant = null
    }

    private fun decorateSubtitleTiming(catalog: TrackCatalog.BuiltCatalog): TrackCatalog.BuiltCatalog {
        val active = catalog.subtitleTracks.firstOrNull { it.selected && !catalog.textDisabled }
        val audio = playback.selectedAudioOrdinal()
        val pid = playback.session?.brainPlaybackId
        val ext = active?.let { playback.externalTrack(it.id) }
        val target = "$playbackSessionId|$audio|${active?.id}|${ext?.syncId}|${captionSettings.translateForeign}"
        if (syncTarget != target) {
            resetTimingTarget()
            syncTarget = target
            if (ext != null && pid != null && audio != onlineAudio && audio != null) {
                // A lease describes one soundtrack. Keep playing the already attached
                // original while looking up the same subtitle for the new audio.
                fetchExternalSubtitles(autoActivate = false, refreshTiming = true)
                return catalog
            }
            if (ext != null) {
                timedPath = android.net.Uri.parse(ext.url.removePrefix(brainUrl)).encodedPath?.takeIf { it.startsWith("/api/v1/subtitles/file/") }
            } else if (pid != null && active != null && !active.external && !active.forced &&
                !active.isBitmap && !active.commentary && active.format != "ASS") {
                val number = playback.subtitleNumber(active.id)
                brain.subtitleInventory(pid, audio) { result ->
                    if (isDestroyed || syncTarget != target) return@subtitleInventory
                    val rows = result.getOrNull()?.optJSONArray("subtitles")?.objects().orEmpty()
                    val row = SubtitleSync.embeddedRow(rows, number, active.lang) ?: return@subtitleInventory
                    timedPath = row.str("vtt_url")?.takeIf { it.startsWith("/api/v1/streams/") } ?: return@subtitleInventory
                    embeddedLease = row.str("sync_id")
                    lastTrackCatalog?.let(::pushPlaybackTracks)
                }
            }
        }
        if (ext != null && pid != null && audio != null && audio != onlineAudio) return catalog
        val syncId = ext?.syncId ?: embeddedLease
        val original = playback.originalSubtitleTiming
        val status = syncId?.let { subtitleSyncStatus[it] }
        val variant = status?.variant
        val path = timedPath
        if (!original && variant != null && pendingVariant != variant && path != null) {
            pendingVariant = variant
            playback.useTimedCaptions({ from, done ->
                brain.timedCaptions(path, variant, from, ext != null && captionSettings.translateForeign) { result ->
                    done(result)
                    if (syncTarget == target && SubtitleSync.refusesTiming(result.exceptionOrNull())) askTimingAgain(syncId)
                }
            }) { ready ->
                if (syncTarget == target) {
                    loadedVariant = if (ready) variant else null
                    lastTrackCatalog?.let(::pushPlaybackTracks)
                }
            }
        }
        val wantPoll = syncId != null && !original &&
            (status == null || status.state == SubtitleSync.State.PENDING) &&
            syncId !in subtitleSyncPolled
        if (wantPoll) {
            if (syncPollId != syncId) startSubtitleSyncPoll(syncId!!)
        } else {
            if (syncPollId != null) cancelSubtitleSyncPoll()
            // Nothing left to learn, but the Brain may still be reading the soundtrack that was on
            // before. Only an undecided lease could make it start on this one, which the original
            // timing has no use for.
            val decided = status != null && status.state != SubtitleSync.State.PENDING
            if (syncId != null && syncId != subtitleSyncAsked && (decided || !original)) {
                subtitleSyncAsked = syncId
                brain.fetchSubtitleSync(syncId) {}
            }
        }
        val shown = status?.takeIf { variant == null || loadedVariant == variant || original }
        return SubtitleSync.decorate(catalog, active?.id, syncId != null, shown, original)
    }

    /** The timing this lease was last known to have is gone, so what was decided is forgotten too. */
    private fun askTimingAgain(syncId: String) {
        playback.clearTimedCaptions()
        pendingVariant = null
        loadedVariant = null
        subtitleSyncStatus -= syncId
        val refusals = (subtitleSyncRefusals[syncId] ?: 0) + 1
        subtitleSyncRefusals[syncId] = refusals
        if (refusals <= SubtitleSync.MAX_REFUSALS) subtitleSyncPolled -= syncId
        lastTrackCatalog?.let(::pushPlaybackTracks)
    }

    private fun startSubtitleSyncPoll(syncId: String) {
        cancelSubtitleSyncPoll()
        syncPollId = syncId
        syncPollTries = 0
        main.postDelayed(syncPollTask, SubtitleSync.POLL_INTERVAL_MS)
    }

    private fun cancelSubtitleSyncPoll() {
        main.removeCallbacks(syncPollTask)
        syncPollId = null
        syncPollTries = 0
        syncPollInFlight = false
        syncPollExpedite = false
        syncPollGeneration++
    }

    /** Item boundary: statuses and leases belong to the outgoing play. */
    private fun resetSubtitleSync() {
        resetTimingTarget()
        releaseTimingSwitchHold()
        subtitleSyncStatus.clear()
        subtitleSyncPolled.clear()
        subtitleSyncRefusals.clear()
        subtitleSyncAsked = null
    }

    private fun releaseTimingSwitchHold() {
        timingSwitchHoldId = null
        main.removeCallbacks(timingSwitchHoldTimeout)
    }

    private fun finishSubtitleSyncPoll(syncId: String) {
        subtitleSyncPolled += syncId
        main.removeCallbacks(syncPollTask)
        syncPollId = null
        syncPollInFlight = false
        syncPollExpedite = false
    }

    /** One `GET /api/v1/subtitles/sync` try: at most [SubtitleSync.MAX_POLLS], stopping on any non-pending answer. */
    private fun runSubtitleSyncPoll() {
        val syncId = syncPollId ?: return
        if (syncPollInFlight || playback.mode != VelvetPlaybackController.Mode.MEDIA) return
        if (syncPollTries >= SubtitleSync.MAX_POLLS) {
            finishSubtitleSyncPoll(syncId)
            return
        }
        syncPollTries++
        syncPollInFlight = true
        val generation = syncPollGeneration
        subtitleSyncAsked = syncId
        brain.fetchSubtitleSync(syncId) { result ->
            if (isDestroyed || generation != syncPollGeneration || syncPollId != syncId) return@fetchSubtitleSync
            syncPollInFlight = false
            val status = result.getOrNull()?.let(SubtitleSync::parseStatus)
            val unknownLease = result.exceptionOrNull()?.let(brain::isNotFound) == true
            if (status != null) subtitleSyncStatus[syncId] = status
            val decided = status != null && status.state != SubtitleSync.State.PENDING
            if (decided || unknownLease || syncPollTries >= SubtitleSync.MAX_POLLS) {
                finishSubtitleSyncPoll(syncId)
            } else {
                val delay = if (syncPollExpedite) 0L else SubtitleSync.pollDelayMs(syncPollTries)
                syncPollExpedite = false
                main.postDelayed(syncPollTask, delay)
            }
            val winner = result.getOrNull()?.str("auto_subtitle")
            if (decided && !winner.isNullOrBlank() && playback.preferRankedSubtitle("ext:$winner")) return@fetchSubtitleSync
            if (decided) lastTrackCatalog?.let(::pushPlaybackTracks)
        }
    }

    /** The synced sidecar just loaded, so its timing decision is frozen: ask now rather than wait out the interval. */
    override fun onExternalSubtitleLoaded(catalogId: String) {
        val session = playback.session
        main.post {
            if (session == null || session !== playback.session) return@post
            val loadedSyncId = playback.externalTrack(catalogId)?.syncId
            val activeSyncId = lastTrackCatalog?.subtitleTracks
                ?.firstOrNull { it.selected }
                ?.let { playback.externalTrack(it.id)?.syncId ?: embeddedLease }
            if (SubtitleSync.reasksAfterLoad(
                    loadedSyncId = loadedSyncId,
                    activeSyncId = activeSyncId,
                    pollingSyncId = syncPollId,
                    pollFinished = loadedSyncId != null && loadedSyncId in subtitleSyncPolled,
                    status = loadedSyncId?.let { subtitleSyncStatus[it] },
                    original = playback.originalSubtitleTiming,
                    refusals = loadedSyncId?.let { subtitleSyncRefusals[it] } ?: 0,
                )
            ) {
                // The poll ran out before this slow sidecar arrived: one fresh cycle, asked now.
                val syncId = loadedSyncId!!
                subtitleSyncPolled -= syncId
                startSubtitleSyncPoll(syncId)
                main.removeCallbacks(syncPollTask)
                main.post(syncPollTask)
                return@post
            }
            val syncId = syncPollId ?: return@post
            if (loadedSyncId != syncId) return@post
            if (syncPollInFlight) {
                syncPollExpedite = true
            } else {
                main.removeCallbacks(syncPollTask)
                main.post(syncPollTask)
            }
        }
    }

    /** `subtitle_timing` from the rail: re-attach the active online subtitle with or without its lease. */
    private fun setSubtitleTiming(original: Boolean) {
        val session = playback.session ?: return
        if (playback.mode != VelvetPlaybackController.Mode.MEDIA || playback.isHoldingMediaForFallback) return
        val key = subtitleFileKey(session)
        if (original) originalTimingFiles += key else originalTimingFiles -= key
        if (original) {
            cancelSubtitleSyncPoll()
        } else {
            // An explicit return to the synced copy may poll its lease again.
            subtitleSyncPolled.clear()
            subtitleSyncRefusals.clear()
        }
        val activeId = lastTrackCatalog?.subtitleTracks?.firstOrNull { it.selected }?.id
        val lease = activeId?.let { playback.externalTrack(it)?.syncId } ?: embeddedLease
        val async = embeddedLease != null || subtitleSyncStatus[lease]?.variant != null ||
            (session.brainPlaybackId != null && subtitleSyncStatus[lease] == null)
        pendingVariant = null
        loadedVariant = null
        val reattached = playback.setOriginalSubtitleTiming(original, reattach = !async)
        lastTrackCatalog?.let(::pushPlaybackTracks)
        if (reattached && activeId != null) {
            timingSwitchHoldId = activeId
            timingSwitchHoldUntil = SystemClock.elapsedRealtime() + TIMING_SWITCH_HOLD_MS
            main.removeCallbacks(timingSwitchHoldTimeout)
            main.postDelayed(timingSwitchHoldTimeout, TIMING_SWITCH_HOLD_MS)
        }
    }

    private fun subtitleFileKey(session: VelvetPlaybackController.Session): String =
        SubtitleSync.fileKey(session.infoHash, session.fileIdx, session.releaseFilename, session.url)

    private fun fetchExternalSubtitles(autoActivate: Boolean, refreshTiming: Boolean = false) {
        val sess = playback.session ?: return
        val context = sess.context ?: run {
            playback.updateExternalSubtitles(emptyList(), "unavailable", "No catalog metadata for online search")
            return
        }
        val gen = ++externalSubGeneration
        if (!refreshTiming) playback.updateExternalSubtitles(emptyList(), "loading", "Searching online subtitles…")

        val localeLang = java.util.Locale.getDefault().language
        val langs = context.subtitleLanguages(captionSettings.language, localeLang)
            .mapNotNull { TrackCatalog.baseLanguage(it) }
            .ifEmpty { listOf("en") }
            .distinct()
        val req = context.subtitleSearchRequest(langs, sess.releaseFilename, sess.infoHash, sess.fileIdx)

        sess.brainPlaybackId?.let { req.put("playback_id", it) }
        val requestedAudio = playback.selectedAudioOrdinal()
        requestedAudio?.let { req.put("audio_index", it) }
        brain.searchSubtitles(req) { result ->
            if (gen != externalSubGeneration || playback.mode != VelvetPlaybackController.Mode.MEDIA) return@searchSubtitles
            result.onSuccess { json ->
                val list = json.optJSONArray("subtitles")?.objects().orEmpty().mapNotNull { o ->
                    val rawUrl = o.str("url") ?: return@mapNotNull null
                    val fullUrl = BrainUrls.resolve(brainUrl, rawUrl) ?: return@mapNotNull null
                    TrackCatalog.ExternalTrack(
                        id = o.str("id") ?: return@mapNotNull null,
                        provider = o.str("provider") ?: "OpenSubtitles",
                        language = o.str("language") ?: "en",
                        languageName = o.str("language_name") ?: "English",
                        label = o.str("label") ?: "OpenSubtitles",
                        format = o.str("format") ?: "srt",
                        mimeType = o.str("mime_type") ?: "application/x-subrip",
                        url = fullUrl,
                        hearingImpaired = o.optBoolean("hearing_impaired", false),
                        forced = o.optBoolean("forced", false),
                        syncId = o.str("sync_id")?.takeIf(SubtitleSync::isValidSyncId),
                        hashMatch = o.optBoolean("hash_match", false),
                    )
                }
                onlineAudio = requestedAudio
                if (refreshTiming) {
                    playback.refreshTimingLeases(list)
                } else if (list.isEmpty()) {
                    playback.updateExternalSubtitles(emptyList(), "empty", "No matching online subtitles found")
                } else {
                    val msg = "Found ${list.size} online ${if (list.size == 1) "track" else "tracks"}"
                    playback.updateExternalSubtitles(list, "loaded", msg, autoActivate = autoActivate)
                }
            }.onFailure { err ->
                if (refreshTiming) return@onFailure
                Log.w(TAG, "Online subtitle search failed: ${err.message}")
                playback.updateExternalSubtitles(emptyList(), "error", "Couldn’t reach subtitle service")
            }
        }
    }

    override fun onTracksUpdated(catalog: TrackCatalog.BuiltCatalog) {
        val sessionAtPost = playback.session
        main.post {
            if (isDestroyed ||
                playback.mode != VelvetPlaybackController.Mode.MEDIA ||
                playback.isHoldingMediaForFallback ||
                playback.session !== sessionAtPost
            ) {
                return@post
            }
            pushPlaybackTracks(catalog)
            if (!catalog.hasPreferredSub &&
                !autoExternalSubsTried &&
                catalog.externalStatus == "idle" &&
                playback.session?.context != null
            ) {
                autoExternalSubsTried = true
                fetchExternalSubtitles(autoActivate = captionSettings.defaultMode == SubtitleDefaultMode.ON)
            }
        }
    }

    /** Shown as a notice and, briefly, in place of the OSD badge. */
    private fun showTrackNote(message: String) {
        trackNote = message
        trackNoteUntil = SystemClock.elapsedRealtime() + NOTICE_MS
        touchOsd()
        showNotice(message)
        syncPlayback()
    }

    private fun clearTrackNote() {
        val active = SystemClock.elapsedRealtime() < trackNoteUntil
        trackNote = null
        trackNoteUntil = 0L
        if (!active) return
        main.removeCallbacks(hideNotice)
        hideNotice.run()
        syncPlayback()
    }

    private fun showNotice(message: String, persist: Boolean = false) {
        main.removeCallbacks(hideNotice)
        notice.text = message
        notice.visibility = View.VISIBLE
        if (!persist) main.postDelayed(hideNotice, NOTICE_MS)
    }

    // ---- Playback state -------------------------------------------------------------------

    override fun onPlaybackChanged() {
        // Posted: the player calls this from inside its own methods.
        main.post { syncPlayback() }
    }

    /** Unscoped sessions are only valid for an older Brain, never for a named profile. */
    private fun owns(session: VelvetPlaybackController.Session): Boolean =
        session.viewer?.let { it === brain.viewer } ?: (brain.viewer?.profileId == null)

    override fun onMediaClosing(
        session: VelvetPlaybackController.Session,
        positionSecs: Double,
        durationSecs: Double,
        ended: Boolean,
        firstFrameRendered: Boolean,
        continuing: Boolean,
    ) {
        if (session === rollbackSession && (ended || !rollback.reverting)) cancelRollback()
        if (!owns(session)) return
        val nextPart = session.parts?.next?.takeIf { ended && firstFrameRendered }
        clearRecoveryHold()
        activeCandidate = null
        recoveryReauthSessionKey = null
        discardStage()
        session.lease?.release(brain::releasePlaybackLease)
        // The engine drops its geometry when playback stops; keep the sticky copy in step.
        engine?.setVideoGeometryJson(VideoFitMemory.geometryJson(aspect = 0f, fill = false))
        forgetSources()
        sourcePickerOpen = false
        pickerMayBeOpen = false
        fallbackSeek.reset()
        externalSubGeneration++
        autoExternalSubsTried = false
        lastPushedTracksJson = ""
        lastTrackCatalog = null
        resetSubtitleSync()
        resetPlaybackInfo()
        val wasForcedWatched = session === forcedWatchedSession
        forcedWatchedSession = null
        // An audio-only misprobe can reach EOF without ever showing the episode.
        // The end of an earlier part is not the end of the episode.
        val completed = if (nextPart == null) ended && (firstFrameRendered || wasForcedWatched) else wasForcedWatched && !continuing
        val advance = if (continuing && nextPart != null) prepareNextPart(FinishedPart(session, durationSecs), nextPart) else null
        if (session.viewer?.guest == true || firstFrameRendered || wasForcedWatched) {
            reportProgress(
                session, positionSecs, durationSecs, ended = completed, refreshAfter = true,
                forceWatched = completed || wasForcedWatched, playbackStopped = true, partEnded = nextPart != null,
                afterReport = advance ?: {},
            )
        }
        val queue = playbackQueue
        if (advance != null) return
        if (completed && queue != null) {
            queue.ended = true
            if (session.viewer?.guest != true) queue.markEpisodeWatchedLocal(queue.currentSeason, queue.currentEpisode)
            playbackOverlayPostEpisode = true
            engine?.setPlaybackOverlayNeedsArt(true)
            artwork.setPaused(false)
            pushPlaybackQueueJson(queue, durationSecs)
            requestQueueOverlayArt(queue)
        } else if (!completed && !replacingEpisodePlayback) {
            clearPlaybackQueueOverlay()
        }
    }

    override fun continuesAfterEnd(session: VelvetPlaybackController.Session): Boolean =
        session.parts?.next != null && session.context != null && resumed && !playPending && owns(session) &&
            !yielded.isYielded(yieldKey(session))

    /** Keep Stop and handoff live, but let the final report land before replacing its lease. */
    private fun prepareNextPart(finished: FinishedPart, next: EpisodeParts): (() -> Unit)? {
        val context = finished.session.context ?: return null
        // The finished part's backups cannot stand in for this one.
        cancelPendingPlay()
        closeEnginePicker()
        val generation = playGeneration
        pendingPlay = if (activeManualChoice) PendingPlay.MANUAL else PendingPlay.AUTOMATIC
        finishedPart = finished
        return {
            main.post {
                if (isDestroyed || generation != playGeneration) return@post
                if (resumed && owns(finished.session)) {
                    playCandidate(next.candidate, context, generation, 0.0, switchFrom = finished.session, parts = next)
                } else {
                    cancelPending()
                }
            }
        }
    }

    private fun clearPlaybackQueueOverlay() {
        cancelActiveChapterProbe()
        playbackQueue = null
        playbackQueueGeneration++
        playbackOverlayTrayOpen = false
        playbackOverlayUpNext = false
        playbackOverlayPostEpisode = false
        playbackOverlaySkipVisible = false
        playbackOverlaySkipUndoKind = null
        playbackOverlaySkipUndoSeq = 0
        playbackOverlaySkipConsumedMask = 0
        lastSkipOffer = null
        engine?.setPlaybackOverlayNeedsArt(false)
        engine?.setPlaybackQueueJson(PlaybackSeriesQueue.INACTIVE_JSON)
    }

    private fun releaseHeldFallbackPlayback() {
        // A revert holds the player too, and ends only on its own terms (see [cancelRollback]).
        if (!playback.isHoldingMediaForFallback || rollback.reverting) return
        playback.stop()
        if (!replacingEpisodePlayback) clearPlaybackQueueOverlay()
    }

    // ---- Going back when a manual source switch fails -------------------------------------

    /** What [next] is about to replace, if it plays this same unit and is worth coming back to. */
    private fun workingSource(next: VelvetPlaybackController.Session, pick: JSONObject): PreviousSource? {
        val playing = playback.session ?: return null
        val context = playing.context ?: return null
        val candidate = activeCandidate?.let { SourceRollback.savedCandidate(it) } ?: return null
        if (activeRecoveryHold != null || yielded.isYielded(yieldKey(playing)) || !owns(playing)) return null
        // Coming back takes the unit from the new source, so the Brain must have given it an id.
        val replayable = playsWithoutBrain(candidate) || !next.brainPlaybackId.isNullOrBlank()
        val snapshot = playback.snapshot()
        val armable = SourceRollback.canArm(
            rendered = snapshot.videoVisible,
            replayable = replayable,
            sameUnit = next.context?.isSameUnit(context) == true,
            sameSource = SourceRollback.sameSource(candidate, pick),
        )
        if (!armable) return null
        return PreviousSource(playing, context, candidate, activeManualChoice, snapshot.positionSecs, snapshot.durationSecs)
    }

    /** A direct link under a Brain too old to register it: opened as is, with no lease to fence. */
    private fun playsWithoutBrain(candidate: JSONObject): Boolean =
        brain.viewer?.profileId == null && candidate.str("direct_url")?.let(BrainUrls::isHttp) == true

    private fun armRollback(previous: PreviousSource, session: VelvetPlaybackController.Session) {
        rollbackSession = session
        unstartedPlaybackId = null
        val local = previous.session.streamRoute == "local" || StreamPayloads.isLocalOrAdapterCandidate(previous.candidate)
        rollback.arm(previous, local, SystemClock.elapsedRealtime())
        main.removeCallbacks(rollbackTicker)
        main.postDelayed(rollbackTicker, SourceRollback.TICK_MS)
    }

    /** Nothing is owed to the previous source any more. The caller settles the player. */
    private fun cancelRollback() {
        rollback.cancel()
        rollbackSession = null
        unstartedPlaybackId = null
        deferredRevert = null
        main.removeCallbacks(rollbackTicker)
    }

    private fun tickRollback() {
        if (!rollback.active) return
        val snapshot = playback.snapshot()
        val session = rollbackSession
        val watching = session != null && snapshot.session === session && activeRecoveryHold == null
        val effect = rollback.tick(
            nowMs = SystemClock.elapsedRealtime(),
            positionMs = (snapshot.positionSecs * 1000).toLong(),
            frame = watching && snapshot.videoVisible,
            playing = watching && resumed && playback.isMeantToPlay,
        )
        when (effect) {
            SourceRollback.Effect.RESTORED -> showNotice(SourceRollback.notice(rollback.reason))
            SourceRollback.Effect.CHECK_OUTAGE -> if (session != null) diagnoseStall(session, snapshot)
            SourceRollback.Effect.FAILED -> revertFailed()
            else -> Unit
        }
        if (rollback.active) main.postDelayed(rollbackTicker, SourceRollback.TICK_MS) else cancelRollback()
    }

    /** Nothing has moved for a while. It may be the network rather than the source. */
    private fun diagnoseStall(session: VelvetPlaybackController.Session, snapshot: VelvetPlaybackController.Snapshot) {
        val held = playback.holdStalledMedia() && onMediaNetworkError(
            VelvetPlaybackController.PlaybackFailureInfo(
                session = session,
                errorCode = PlaybackException.ERROR_CODE_IO_NETWORK_CONNECTION_TIMEOUT,
                errorCodeName = "ERROR_CODE_IO_NETWORK_CONNECTION_TIMEOUT",
                describedError = "No playback for ${SourceRollback.STALL_MS / 1000} seconds",
                httpStatus = null,
                velvetFault = null,
                isBrainOrigin = false,
                positionSecs = snapshot.positionSecs,
                durationSecs = snapshot.durationSecs,
                videoVisible = snapshot.videoVisible,
            ),
        )
        if (!held) stopEverything()
    }

    /**
     * Ends a hold whose source is gone for good: the usual fallback, or back to the previous one.
     * [unplayable]: a recovery the Brain answered, but whose reply cannot be played.
     */
    private fun failHeldSource(hold: RecoveryHoldState, unplayable: JSONObject? = null) {
        if (rollback.armed) {
            // Going back swaps leases by exact id, so it names this newest one: nothing is given
            // back first.
            unstartedPlaybackId = unplayable?.str("playback_id")?.takeIf { it.isNotBlank() }
            PlaybackLease.fromResponse(unplayable)?.release(brain::releasePlaybackLease)
        } else {
            dropPlay(unplayable, PlaybackLease.fromResponse(unplayable), hold.session)
        }
        clearRecoveryHold()
        playback.releaseRecoveryHoldForFallback(hold.session, hold.errorCodeName, hold.errorCode, hold.describedError)
    }

    /** Without internet, only a source from this house is worth going back to. */
    private fun revertOnOutage(hold: RecoveryHoldState, cause: OutageCause): Boolean {
        // Paused, the hold stays as it is; Play comes back through here.
        if (!resumed || !playback.recoveryPlayWhenReady()) return false
        if (rollback.outage(cause == OutageCause.BRAIN_NO_INTERNET) != SourceRollback.Effect.REVERT) return false
        clearRecoveryHold()
        leaveFailedItem()
        // Nothing is reported against the new source: the outage is not its fault.
        playback.holdMediaForFallback()
        revertToPrevious(hold.session)
        return true
    }

    /**
     * One attempt, under the failed source's exact lease (the last one the Brain minted for it):
     * any newer play wins over it. The failed reservation goes first, for providers that allow
     * one stream at a time.
     */
    private fun revertToPrevious(failed: VelvetPlaybackController.Session?) {
        val previous = rollback.saved ?: return
        val token = rollback.token
        rollbackSession = null
        showNotice("Preparing the stream…", persist = true)
        var next: (() -> Unit)? = {
            if (token == rollback.token) {
                if (resumed) replay(previous, failed, token) else deferredRevert = { replay(previous, failed, token) }
            }
        }
        fun released() {
            next?.also { next = null }?.invoke()
        }
        var waiting = false
        failed?.lease?.release { body ->
            waiting = true
            brain.releasePlaybackLease(body, ::released)
        }
        if (waiting) main.postDelayed(::released, REVERT_RELEASE_WAIT_MS) else released()
    }

    private fun replay(previous: PreviousSource, failed: VelvetPlaybackController.Session?, token: Int) {
        val candidate = previous.candidate
        fun start(url: String, response: JSONObject?, lease: PlaybackLease?) {
            val session = previous.session.copy(
                url = url,
                releaseFilename = StreamPayloads.releaseFilename(candidate, response) ?: previous.session.releaseFilename,
                brainPlaybackId = response?.str("playback_id"),
                lease = lease,
                streamRoute = StreamPayloads.streamRoute(response),
            ).apply {
                mkvResume = StreamPayloads.mkvResume(response)
                protectedSkipOffsetSecs = previous.session.protectedSkipOffsetSecs
                supplierHeaders = response?.let { CreditsPin.headers(it, url) }
                    ?: previous.session.supplierHeaders?.takeIf { url == previous.session.url }
            }
            if (!startPlayback(session, previous.startSecs, suppressAutoSkip = true, paused = !resumed)) return revertFailed()
            activeCandidate = candidate
            activeManualChoice = previous.manualChoice
            rollbackSession = session
            rollback.restarting()
        }
        if (playsWithoutBrain(candidate)) return start(candidate.getString("direct_url"), null, null)
        playback.preShowVideoSurface()
        brain.playStream(
            StreamPayloads.playRequest(
                candidate = candidate,
                context = previous.context,
                deviceId = profile.deviceId,
                startSecs = previous.startSecs,
                manualChoice = previous.manualChoice,
                expectedPlaybackId = unstartedPlaybackId ?: failed?.brainPlaybackId,
                strictExpected = true,
                switchSeq = ++switchSeq,
            ),
        ) { result ->
            val response = result.getOrNull()
            val lease = PlaybackLease.fromResponse(response)
            if (token != rollback.token) {
                lease?.release(brain::releasePlaybackLease)
                return@playStream
            }
            val url = response?.let(StreamPayloads::playableUrl)
            val error = result.exceptionOrNull() as? BrainHttpFailure
            when {
                url != null -> start(url, response, lease)
                error?.isSuperseded == true -> yieldRevert(previous, null, error.ownerName)
                else -> {
                    lease?.release(brain::releasePlaybackLease)
                    revertFailed()
                }
            }
        }
    }

    private fun revertFailed() {
        cancelRollback()
        finishPendingPlay()
        // Held empty between the two sources, or never showing the one restored.
        if (playback.mode == VelvetPlaybackController.Mode.MEDIA) {
            playback.stop()
            clearPlaybackQueueOverlay()
        }
        showNotice(SourceRollback.FAILED_NOTICE)
    }

    /** Another screen took the title between the two sources: leave it there, off this screen. */
    private fun yieldRevert(previous: PreviousSource, positionSecs: Double?, ownerName: String?) {
        cancelRollback()
        yieldPlayback(previous.session, previous.context, positionSecs, ownerName, previous.durationSecs)
        releaseHeldFallbackPlayback()
        showNotice("Playing on ${ownerName ?: "another screen"} now")
        syncPlayback()
    }

    /**
     * Drops a play the TV will not start. If [replaced], the one it was to replace, is still on
     * screen, that one gets the unit back. Once anything newer plays, the lease is no longer this
     * reply's to give.
     */
    private fun dropPlay(response: JSONObject?, lease: PlaybackLease?, replaced: VelvetPlaybackController.Session?) {
        val abandoned = response?.str("playback_id")
            ?.takeIf { it.isNotBlank() && replaced != null && playback.session === replaced }
        if (abandoned == null) {
            lease?.release(brain::releasePlaybackLease)
            return
        }
        val body = JSONObject()
        lease?.release { sent -> body.put("lease_id", sent.getString("lease_id")) }
        body.put("abandoned_playback_id", abandoned).put("device_id", profile.deviceId)
        brain.releasePlaybackLease(body)
    }

    private fun observeAutoFallbackPosition(snap: VelvetPlaybackController.Snapshot) {
        if (playGeneration == autoPlayFallbackGen &&
            snap.mode == VelvetPlaybackController.Mode.MEDIA &&
            snap.session != null && snap.session === autoFallbackSession
        ) {
            autoFallbackPosition.observe(snap.positionSecs, snap.durationSecs, snap.videoVisible)
        }
    }

    override fun canFallbackFromMediaError(): Boolean {
        if (playPending) return false
        if (!rollback.armed &&
            (playGeneration != autoPlayFallbackGen || autoPlayContext == null || autoPlayFallbacks.isEmpty())
        ) {
            return false
        }
        leaveFailedItem()
        val snap = playback.snapshot()
        observeAutoFallbackPosition(snap)
        val sess = snap.session
        if (sess != null && sess === autoFallbackSession) {
            autoPlayProtectedSkipOffsetSecs = sess.protectedSkipOffsetSecs
            val lastGoodSecs = autoFallbackPosition.lastKnownGoodSecs
            if (snap.videoVisible && snap.durationSecs > 0.0 && lastGoodSecs >= 5.0) {
                reportProgress(sess, lastGoodSecs, snap.durationSecs, ended = false, refreshAfter = false)
            }
        }
        return true
    }

    /** Orphans per-item work for a source that failed while playback stays on screen. */
    private fun leaveFailedItem() {
        externalSubGeneration++
        // The player stays in MEDIA while the next source resolves: end the polls here.
        resetSubtitleSync()
        cancelActiveChapterProbe()
        playbackQueueGeneration++
        playbackOverlaySkipVisible = false
        playbackOverlaySkipUndoKind = null
        playbackOverlaySkipUndoSeq = 0
        playbackOverlaySkipConsumedMask = 0
        lastSkipOffer = null
    }

    override fun onTrailerFinished() = endTrailer()

    private fun reportPlaybackOutcome(
        session: VelvetPlaybackController.Session?,
        result: String,
        ttffMs: Long? = null,
        dropsPerMin: Double? = null,
        errorCode: String? = null,
        watchedSecs: Double? = null,
        durationSecs: Double? = null,
    ) {
        if (playbackOutcomeReported || session == null || !owns(session) || session.viewer?.guest == true) return
        val playbackId = session.brainPlaybackId
        val infoHash = session.infoHash
        if (playbackId.isNullOrBlank() && infoHash.isNullOrBlank()) return
        playbackOutcomeReported = true
        val ctx = session.context
        val body = JSONObject()
            .put("result", result)
            .put("device_id", profile.deviceId)
        session.viewer?.profileId?.let { body.put("viewer_id", it) }
        if (!playbackId.isNullOrBlank()) body.put("playback_id", playbackId)
        session.lease?.let { body.put("lease_id", it.id) }
        if (!infoHash.isNullOrBlank()) body.put("info_hash", infoHash)
        if (session.fileIdx != null) body.put("file_idx", session.fileIdx)
        if (ctx != null) {
            body.put("media_id", ctx.mediaId)
            if (ctx.season != null) body.put("season", ctx.season)
            if (ctx.episode != null) body.put("episode", ctx.episode)
        }
        if (ttffMs != null && ttffMs >= 0L) body.put("ttff_ms", ttffMs)
        if (result == "ok" && dropsPerMin != null && dropsPerMin.isFinite() && dropsPerMin >= 0.0) {
            body.put("drops_per_min", dropsPerMin)
        }
        if (!errorCode.isNullOrBlank()) body.put("error_code", errorCode)
        if (watchedSecs != null && watchedSecs.isFinite() && watchedSecs >= 0.0) body.put("watched_secs", watchedSecs)
        if (durationSecs != null && durationSecs.isFinite() && durationSecs > 0.0) body.put("duration_secs", durationSecs)
        brain.postPlaybackOutcome(body)
    }

    // ---- Outage recovery (States A / B / C / D) -------------------------------------------

    private fun startNetworkMonitoring() {
        tvLanConnected = readTvLanConnected()
        if (networkCallback != null) return
        val cm = runCatching { getSystemService(ConnectivityManager::class.java) }.getOrNull() ?: return
        val request = NetworkRequest.Builder()
            .addTransportType(NetworkCapabilities.TRANSPORT_WIFI)
            .addTransportType(NetworkCapabilities.TRANSPORT_ETHERNET)
            .build()
        val cb = object : ConnectivityManager.NetworkCallback() {
            override fun onAvailable(network: Network) {
                main.post { onTvLanChanged(true) }
            }

            override fun onLost(network: Network) {
                main.post { onTvLanChanged(readTvLanConnected()) }
            }
        }
        runCatching {
            cm.registerNetworkCallback(request, cb)
            networkCallback = cb
        }
    }

    private fun stopNetworkMonitoring() {
        val cb = networkCallback ?: return
        networkCallback = null
        runCatching {
            getSystemService(ConnectivityManager::class.java)?.unregisterNetworkCallback(cb)
        }
    }

    private fun readTvLanConnected(): Boolean = runCatching {
        val cm = getSystemService(ConnectivityManager::class.java) ?: return true
        val active = cm.activeNetwork ?: return false
        val caps = cm.getNetworkCapabilities(active) ?: return true
        caps.hasTransport(NetworkCapabilities.TRANSPORT_WIFI) ||
            caps.hasTransport(NetworkCapabilities.TRANSPORT_ETHERNET) ||
            caps.hasTransport(NetworkCapabilities.TRANSPORT_CELLULAR) ||
            caps.hasTransport(NetworkCapabilities.TRANSPORT_VPN)
    }.getOrDefault(true)

    private fun onTvLanChanged(connected: Boolean) {
        val wasConnected = tvLanConnected
        tvLanConnected = connected
        if (!wasConnected && connected) {
            brain.reconnectNow()
            if (activeRecoveryHold?.cause == OutageCause.TV_OFFLINE) {
                attemptRecoveryResume()
            }
        }
    }

    private fun clearRecoveryHold(hideNoticeIfShowing: Boolean = false) {
        val hadHold = activeRecoveryHold != null
        recoveryHoldGen++
        activeRecoveryHold = null
        main.removeCallbacks(recoveryRetryRunnable)
        main.removeCallbacks(recoveryCapRunnable)
        brain.setRecoveryHoldActive(false)
        if (hideNoticeIfShowing && hadHold) hideNotice.run()
    }

    override fun onMediaNetworkError(info: VelvetPlaybackController.PlaybackFailureInfo): Boolean {
        if (!owns(info.session) || playPending) return false
        val reauthKey = info.session.brainPlaybackId?.takeIf { it.isNotBlank() } ?: info.session.url
        val canReauthBrainUrl = OutageRecovery.shouldReauthorizeBrainUrl(
            httpStatus = info.httpStatus,
            isBrainOrigin = info.isBrainOrigin,
            hasCandidate = activeCandidate != null && info.session.context != null,
            // On trial, or just restored, one failure is enough.
            alreadyRetried = rollback.active || recoveryReauthSessionKey == reauthKey,
        )
        // An immediate HTTP error (e.g. 404/403) before any video frame ever rendered is a
        // dead/missing source unless Brain explicitly tagged it `brain_no_internet` (State C)
        // or Brain restarted between ticket minting and first frame (1-shot re-mint).
        if (!info.videoVisible && info.httpStatus != null &&
            info.velvetFault != "brain_no_internet" && !canReauthBrainUrl
        ) {
            return false
        }
        if (!playback.holdMediaForRecovery()) return false
        rollback.suspend()
        val gen = ++recoveryHoldGen
        val lanUp = tvLanConnected || info.httpStatus != null
        val tentative = when {
            !lanUp -> OutageCause.TV_OFFLINE
            info.velvetFault == "brain_no_internet" && info.session.streamRoute != "local" -> OutageCause.BRAIN_NO_INTERNET
            else -> OutageCause.BRAIN_UNREACHABLE
        }
        val hold = RecoveryHoldState(
            generation = gen,
            session = info.session,
            candidate = activeCandidate,
            startedAtMs = SystemClock.elapsedRealtime(),
            cause = tentative,
            errorCode = info.errorCode,
            errorCodeName = info.errorCodeName,
            describedError = info.describedError,
            httpStatus = info.httpStatus,
            isBrainOrigin = info.isBrainOrigin,
            initialBrainUrl = brainUrl,
        )
        activeRecoveryHold = hold
        brain.setRecoveryHoldActive(true)
        main.removeCallbacks(recoveryCapRunnable)
        main.postDelayed(recoveryCapRunnable, OutageRecovery.MAX_AUTO_RESUME_MS)

        if (!lanUp) {
            showNotice(OutageRecovery.holdNotice(OutageCause.TV_OFFLINE), persist = true)
            scheduleRecoveryRetry(RECOVERY_RETRY_LAN_MS)
            return true
        }
        brain.probeHealth(brainUrl, checkWan = true) { reply ->
            if (gen != recoveryHoldGen || activeRecoveryHold !== hold) return@probeHealth
            val cause = OutageRecovery.classify(
                tvLanConnected = tvLanConnected || info.httpStatus != null,
                healthReply = reply,
                velvetFault = info.velvetFault,
                streamRoute = info.session.streamRoute,
            )
            if (revertOnOutage(hold, cause)) return@probeHealth
            if (cause == OutageCause.SOURCE_FAILED) {
                if (!resumed || !playback.recoveryPlayWhenReady()) {
                    // The hold stays up, paused. Play retries a source, unless there is a better
                    // one to go back to.
                    hold.sourceFailed = rollback.active
                    showNotice("Paused — press Play to resume.", persist = true)
                    return@probeHealth
                }
                if (canReauthBrainUrl) {
                    recoveryReauthSessionKey = reauthKey
                    hold.cause = OutageCause.BRAIN_UNREACHABLE
                    showNotice("Reconnecting to Velvet Brain…", persist = true)
                    attemptRecoveryResume()
                    return@probeHealth
                }
                failHeldSource(hold)
                return@probeHealth
            }
            hold.cause = cause
            showNotice(OutageRecovery.holdNotice(cause), persist = true)
            if (cause == OutageCause.BRAIN_UNREACHABLE) {
                if (!brain.isVerified) brain.reconnectNow()
                if (brainSource.mayDiscover) startBrainDiscovery()
                scheduleRecoveryRetry(RECOVERY_RETRY_LAN_MS)
            } else {
                scheduleRecoveryRetry(RECOVERY_RETRY_WAN_MS)
            }
        }
        return true
    }

    private fun scheduleRecoveryRetry(delayMs: Long) {
        main.removeCallbacks(recoveryRetryRunnable)
        if (activeRecoveryHold != null) main.postDelayed(recoveryRetryRunnable, delayMs)
    }

    private fun onRecoveryAutoResumeExpired() {
        val hold = activeRecoveryHold ?: return
        hold.autoResumeExpired = true
        main.removeCallbacks(recoveryRetryRunnable)
        playback.setRecoveryPlayWhenReady(false)
        val posSecs = playback.snapshot().positionSecs
        showNotice(OutageRecovery.holdNotice(hold.cause, expiredAtSecs = posSecs), persist = true)
    }

    private fun runRecoveryTick() {
        val hold = activeRecoveryHold ?: return
        if (hold.autoResumeExpired || hold.resuming) return
        if (SystemClock.elapsedRealtime() - hold.startedAtMs >= OutageRecovery.MAX_AUTO_RESUME_MS) {
            onRecoveryAutoResumeExpired()
            return
        }
        attemptRecoveryResume()
    }

    private fun attemptRecoveryResume() {
        val hold = activeRecoveryHold ?: return
        if (hold.resuming || hold.autoResumeExpired || !resumed || !playback.recoveryPlayWhenReady()) return
        // A pick on its way decides what plays next. If it fails, the hold is still here.
        if (playPending) return scheduleRecoveryRetry(RECOVERY_RETRY_LAN_MS)
        if (hold.sourceFailed) return failHeldSource(hold)
        if (!tvLanConnected) {
            hold.cause = OutageCause.TV_OFFLINE
            showNotice(OutageRecovery.holdNotice(OutageCause.TV_OFFLINE), persist = true)
            scheduleRecoveryRetry(RECOVERY_RETRY_LAN_MS)
            return
        }
        val gen = hold.generation
        brain.probeHealth(brainUrl, checkWan = true) { reply ->
            if (gen != recoveryHoldGen || activeRecoveryHold !== hold || hold.resuming ||
                hold.autoResumeExpired || !resumed || !playback.recoveryPlayWhenReady()
            ) {
                return@probeHealth
            }
            if (playPending) {
                scheduleRecoveryRetry(RECOVERY_RETRY_LAN_MS)
                return@probeHealth
            }
            if (reply == null) {
                hold.cause = OutageCause.BRAIN_UNREACHABLE
                showNotice(OutageRecovery.holdNotice(OutageCause.BRAIN_UNREACHABLE), persist = true)
                brain.reconnectNow()
                if (brainSource.mayDiscover) startBrainDiscovery()
                scheduleRecoveryRetry(RECOVERY_RETRY_LAN_MS)
                return@probeHealth
            }
            val onlineRoute = hold.session.streamRoute == "brain_online" || hold.session.streamRoute == "direct_online"
            if (reply.wan == "offline" && onlineRoute) {
                if (revertOnOutage(hold, OutageCause.BRAIN_NO_INTERNET)) return@probeHealth
                hold.cause = OutageCause.BRAIN_NO_INTERNET
                showNotice(OutageRecovery.holdNotice(OutageCause.BRAIN_NO_INTERNET), persist = true)
                scheduleRecoveryRetry(RECOVERY_RETRY_WAN_MS)
                return@probeHealth
            }
            if (!brain.isVerified) {
                brain.reconnectNow()
                scheduleRecoveryRetry(RECOVERY_RETRY_LAN_MS)
                return@probeHealth
            }
            val brainUrlChanged = brainUrl != hold.initialBrainUrl
            val cand = hold.candidate
            val ctx = hold.session.context
            val hasCandidate = cand != null && ctx != null
            val needsFresh = OutageRecovery.needsFreshPlay(
                hasCandidate = hasCandidate,
                httpStatus = hold.httpStatus,
                isBrainOrigin = hold.isBrainOrigin,
                brainUrlChanged = brainUrlChanged,
            )
            if (!needsFresh || cand == null || ctx == null) {
                clearRecoveryHold(hideNoticeIfShowing = true)
                if (playback.resumeHeldMedia()) rollback.resume(SystemClock.elapsedRealtime())
                return@probeHealth
            }
            hold.resuming = true
            val startSecs = playback.snapshot().positionSecs
            brain.playStream(
                StreamPayloads.playRequest(
                    candidate = cand,
                    context = ctx,
                    deviceId = profile.deviceId,
                    startSecs = startSecs,
                    expectedPlaybackId = hold.session.brainPlaybackId,
                    switchSeq = ++switchSeq,
                ),
            ) { result ->
                val playResponse = result.getOrNull()
                val newLease = PlaybackLease.fromResponse(playResponse)
                if (gen != recoveryHoldGen || activeRecoveryHold !== hold) {
                    dropPlay(playResponse, newLease, hold.session)
                    return@playStream
                }
                hold.resuming = false
                if (!resumed || playPending || hold.autoResumeExpired || !playback.recoveryPlayWhenReady() ||
                    !owns(hold.session)
                ) {
                    dropPlay(playResponse, newLease, hold.session)
                    if (playPending) scheduleRecoveryRetry(RECOVERY_RETRY_LAN_MS)
                    return@playStream
                }
                val newUrl = playResponse?.let(StreamPayloads::playableUrl)
                if (newUrl != null) {
                    val headers = CreditsPin.headers(playResponse, newUrl)
                        ?: hold.session.supplierHeaders?.takeIf { newUrl == hold.session.url }
                    val newSession = hold.session.copy(
                        url = newUrl,
                        releaseFilename = StreamPayloads.releaseFilename(cand, playResponse) ?: hold.session.releaseFilename,
                        brainPlaybackId = playResponse.str("playback_id") ?: hold.session.brainPlaybackId,
                        lease = newLease ?: hold.session.lease,
                        streamRoute = StreamPayloads.streamRoute(playResponse),
                    ).apply {
                        viewer = brain.viewer
                        mkvResume = StreamPayloads.mkvResume(playResponse)
                        protectedSkipOffsetSecs = hold.session.protectedSkipOffsetSecs
                        supplierHeaders = headers
                    }
                    if (playback.replaceHeldMedia(newSession, startSecs, playWhenReady = true)) {
                        val oldReauthKey = hold.session.brainPlaybackId?.takeIf { it.isNotBlank() } ?: hold.session.url
                        val newReauthKey = newSession.brainPlaybackId?.takeIf { it.isNotBlank() } ?: newSession.url
                        recoveryReauthSessionKey = OutageRecovery.carryReauthKey(
                            recoveryReauthSessionKey, oldReauthKey, newReauthKey,
                        )
                        if (autoFallbackSession === hold.session) autoFallbackSession = newSession
                        val oldLease = hold.session.lease
                        if (oldLease != null && newLease != null && oldLease.id != newLease.id) {
                            oldLease.release(brain::releasePlaybackLease)
                        }
                        clearRecoveryHold(hideNoticeIfShowing = true)
                        if (rollbackSession === hold.session) {
                            rollbackSession = newSession
                            rollback.resume(SystemClock.elapsedRealtime())
                        }
                        playbackSessionId = newSession.brainPlaybackId?.takeIf { it.isNotBlank() } ?: playbackSessionId
                    } else {
                        failHeldSource(hold, playResponse)
                    }
                    return@playStream
                }
                if (playResponse != null) return@playStream failHeldSource(hold, playResponse)
                val err = result.exceptionOrNull()
                val brainErr = err as? BrainHttpFailure
                when {
                    brainErr?.isSuperseded == true -> {
                        cancelRollback()
                        clearRecoveryHold()
                        yieldPlayback(hold.session, ctx, null, brainErr.ownerName, playback.snapshot().durationSecs)
                        playback.stop()
                        showNotice("Playing on ${brainErr.ownerName ?: "another screen"} now")
                    }
                    brainErr?.isBrainNoInternet == true -> {
                        if (revertOnOutage(hold, OutageCause.BRAIN_NO_INTERNET)) return@playStream
                        hold.cause = OutageCause.BRAIN_NO_INTERNET
                        showNotice(OutageRecovery.holdNotice(OutageCause.BRAIN_NO_INTERNET), persist = true)
                        scheduleRecoveryRetry(RECOVERY_RETRY_WAN_MS)
                    }
                    brainErr == null -> {
                        hold.cause = OutageCause.BRAIN_UNREACHABLE
                        showNotice(OutageRecovery.holdNotice(OutageCause.BRAIN_UNREACHABLE), persist = true)
                        scheduleRecoveryRetry(RECOVERY_RETRY_LAN_MS)
                    }
                    else -> failHeldSource(hold)
                }
            }
        }
    }

    override fun onPlaybackError(mode: VelvetPlaybackController.Mode, message: String) {
        onPlaybackError(mode, message, playback.session, 0)
    }

    override fun onPlaybackError(
        mode: VelvetPlaybackController.Mode,
        message: String,
        failedSession: VelvetPlaybackController.Session?,
        errorCode: Int,
    ) {
        if (failedSession != null && !owns(failedSession)) return
        if (mode == VelvetPlaybackController.Mode.TRAILER) {
            endTrailer()
            if (!lastTrailerMuted) showNotice("Trailer unavailable")
        }
        // A revert waits for the failed source's release, so it sends that one itself.
        if (mode == VelvetPlaybackController.Mode.MEDIA && !rollback.armed) {
            (failedSession ?: playback.session)?.lease?.release(brain::releasePlaybackLease)
        }
        if (mode == VelvetPlaybackController.Mode.MEDIA && !playPending) {
            // Classify strictly by Media3 PlaybackException error code ranges:
            // 2000..2999 = IO/network, 4000..5999 = decoder/audio-sink. Avoid misattributing
            // 1xxx generic or 3xxx parsing errors to hardware decoder incompatibility.
            val outcomeResult = when (errorCode) {
                in 2000..2999 -> "network_error"
                in 4000..5999 -> "decoder_error"
                else -> null
            }
            if (outcomeResult != null) {
                reportPlaybackOutcome(
                    session = failedSession ?: playback.session,
                    result = outcomeResult,
                    errorCode = message,
                )
            }
            // 1xxx and 2xxx are about reaching the file; from 3xxx on it arrived and can't be played.
            val reason = if (errorCode < 3000) SourceRollback.Reason.START else SourceRollback.Reason.DECODE
            when (rollback.fail(reason)) {
                SourceRollback.Effect.REVERT -> return revertToPrevious(failedSession ?: playback.session)
                SourceRollback.Effect.FAILED -> return revertFailed()
                else -> Unit
            }
            if (tryNextAutoFallback(playGeneration)) return
            finishPendingPlay()
            closeResumePromptOverlay()
            releaseHeldFallbackPlayback()
            showNotice("Playback failed ($message). Hold OK for other sources.")
        }
    }

    private fun reportProgress(
        session: VelvetPlaybackController.Session,
        positionSecs: Double,
        durationSecs: Double,
        ended: Boolean = false,
        refreshAfter: Boolean = false,
        forceWatched: Boolean = session === forcedWatchedSession,
        playbackStopped: Boolean = false,
        partEnded: Boolean = false,
        afterReport: () -> Unit = {},
    ) {
        if (!owns(session)) return afterReport()
        val guest = session.viewer?.guest == true
        if (guest && session.lease == null && session.brainPlaybackId.isNullOrBlank()) return afterReport()
        val context = session.context ?: return afterReport()
        // Another screen owns this title now: the TV's position is stale, so nothing is written.
        if (yielded.isYielded(yieldKey(session))) return afterReport()
        val protectUntil = minOf(
            session.protectedBookmarkSecs,
            BOOKMARK_PROTECT_SECS + session.protectedSkipOffsetSecs,
        )
        if (!guest && protectUntil > 0.0 && !ended && !forceWatched && positionSecs < protectUntil) {
            Log.d(
                TAG,
                "Preserving prior bookmark (${session.protectedBookmarkSecs.toInt()}s) for ${context.mediaId} at ${positionSecs.toInt()}s (< ${protectUntil.toInt()}s)",
            )
            return afterReport()
        }
        val report = ProgressReports.build(context, positionSecs, durationSecs, ended, forceWatched = forceWatched, guest = guest,
            morePartsFollow = session.parts?.next != null)
            ?: return afterReport()
        if (!guest) rememberPart(session, context, report, partEnded)
        if (!guest) {
            remoteWatchStates.forget(context.effectiveWireMediaId)
            echoProgressLocally(context, report, localWrite = true)
        }
        if (playbackStopped) report.put("playback_stopped", true)
        session.viewer?.profileId?.let { report.put("viewer_id", it) }
        session.lease?.let { report.put("lease_id", it.id) }
        val fenced = ProgressReports.fence(report, session.brainPlaybackId, ProgressReports.nextEventSeq(), profile.deviceId)
        if (guest) {
            // Renew or release the transient reservation. Never echo a Guest bookmark locally.
            brain.postProgress(fenced, onFinally = afterReport)
            return
        }
        // Only the outgoing report carries this play's measured time, even when it is zero.
        fenced.put("watched_secs", session.watch.watchedSecs)
        val tmdbId = EpisodeProgress.tmdbIdOf(context)
        // Now, and again once the brain has it: an answer fetched in between may predate it.
        val title = ResponseCache.titleTag(context.effectiveWireKind, tmdbId, context.effectiveWireMediaId)
        val canonicalKey = MediaIds.canonicalTitleKey(context.effectiveWireMediaId, tmdbId)
        progressGate.onProgressStarted(canonicalKey, report)
        brain.postProgress(
            fenced,
            onFinally = {
                progressGate.onProgressFinished(canonicalKey, report)
                afterReport()
            },
        ) { ack ->
            responses.invalidate(title)
            if (ack.superseded) {
                onProgressSuperseded(session, context, ack)
                return@postProgress
            }
            // A stale report (late or replayed) changed nothing; the lease is still ours.
            if (ack.stale) return@postProgress
            if (refreshAfter && !progressGate.hasPendingRemoval(canonicalKey)) {
                brain.refreshHome()
                refreshShownSeries(context)
            }
        }
    }

    private fun rememberPart(
        session: VelvetPlaybackController.Session,
        context: PlayContext,
        report: JSONObject,
        finished: Boolean,
    ) {
        val key = partBookmarkKey(context)
        val parts = session.parts?.takeUnless { report.getBoolean("watched") }
        if (parts == null) {
            partBookmarks.remove(key)
            return
        }
        // An earlier file already played. Keep Continue Watching above its 1% cutoff
        // even when the new file's clock has only advanced a few seconds.
        if (parts.number > 1) report.put("percent", maxOf(2.0, report.getDouble("percent")))
        val at = report.getDouble("position_secs")
        val next = parts.next.takeIf { finished }
        val saved = PartBookmark(at, (next ?: parts).candidateId, if (next != null) 0.0 else at)
        partBookmarks[key] = saved
        report.put("part_bookmark", saved.report())
    }

    /**
     * The brain refused a report: another screen holds this title's lease (the TV missed its
     * `playhead_moved`, say). If the TV is still on that playback it yields and pauses.
     */
    private fun onProgressSuperseded(session: VelvetPlaybackController.Session, context: PlayContext, ack: ProgressAck) {
        val snapshot = playback.snapshot()
        if (snapshot.mode != VelvetPlaybackController.Mode.MEDIA || snapshot.session != session) return
        if (yielded.isYielded(yieldKey(session))) return
        cancelRollback()
        yieldPlayback(session, context, null, ack.ownerName, snapshot.durationSecs)
        playback.pause()
        showNotice("Playing on ${ack.ownerName ?: "another screen"} now")
        syncPlayback()
    }

    /**
     * Keeps this TV's own copies of [report] (the shelf, the work's episode list, per-episode
     * progress), so replaying right away resumes from it even before the home refresh lands.
     */
    private fun echoProgressLocally(context: PlayContext, report: JSONObject, localWrite: Boolean = false) {
        // Keep the on-screen spine season on local UI echoes while sending wire season = 1 to Brain.
        val spineSeason = if (context.isNativeWork && context.season != 0) {
            if (context.wireWorkId != null || context.wireMediaId != null) {
                context.season
            } else {
                playbackQueue?.takeIf {
                    MediaIds.normalize(it.seriesId) == MediaIds.normalize(context.mediaId) && it.seasonsCount() > 0
                }?.currentSeason
            }
        } else {
            context.season
        }
        val localEcho = if (context.isNativeWork && spineSeason != null && spineSeason != report.intOrNull("season")) {
            JSONObject(report.toString()).put("season", spineSeason)
        } else {
            report
        }
        // The page's own special has the same number, and would resume at this one's place.
        if (!isOtherWorksSpecial(context)) mediaIndex[context.mediaId]?.put("progress", localEcho)
        if (context.effectiveWireMediaId != context.mediaId) {
            mediaIndex[context.effectiveWireMediaId]?.put("progress", report)
        }
        val watchedTargetId = EnginePayloads.movieWatchedEchoTarget(context)
        if (watchedTargetId != null) {
            val watched = report.optBoolean("watched", false)
            val prevWatched = (mediaIndex[watchedTargetId] ?: browsedItems[watchedTargetId])?.let {
                if (it.opt("watched") is Boolean) it.getBoolean("watched") else null
            }
            mediaIndex[watchedTargetId]?.put("watched", watched)
            browsedItems[watchedTargetId]?.put("watched", watched)
            if (prevWatched != watched && (watched || prevWatched == true)) {
                engine?.setHistoryActionJson(
                    EnginePayloads.externalWatchedChanged(
                        watchedTargetId,
                        watched,
                        latestProgress = report,
                    ),
                )
            }
        }
        if (context.isNativeWork && spineSeason != null && context.episode != null) {
            listedUnit(context, spineSeason)?.put("progress", localEcho)
        }
        val tmdbId = EpisodeProgress.tmdbIdOf(context)
        episodeProgress.remember(context, report, localWrite)
        responses.invalidate(ResponseCache.titleTag(context.effectiveWireKind, tmdbId, context.effectiveWireMediaId))
    }

    private fun syncPlayback(forcePosition: Boolean = false) {
        if (isDestroyed) return
        val snapshot = playback.snapshot()
        observeAutoFallbackPosition(snapshot)
        syncDisplayCadence(snapshot)
        val now = SystemClock.elapsedRealtime()
        val media = snapshot.mode == VelvetPlaybackController.Mode.MEDIA
        if (radarHomePending && !media && !playPending && resumed) {
            radarHomePending = false
            brain.refreshHome()
        }
        if (!media && !playPending && resumed) refreshStaleShown()
        if (media && snapshot.videoVisible) {
            if (playbackFirstFrameTtffMs == null && playbackStartElapsedMs > 0L) {
                playbackFirstFrameTtffMs = (now - playbackStartElapsedMs).coerceAtLeast(0L)
            }
            val watchedSecs = playback.watchedForOutcome(now, snapshot.session)
            if (!playbackOutcomeReported && watchedSecs != null &&
                PlaybackOutcomePolicy.isSustainedOkPlay(watchedSecs, snapshot.durationSecs)
            ) {
                reportPlaybackOutcome(
                    snapshot.session,
                    result = "ok",
                    ttffMs = playbackFirstFrameTtffMs,
                    dropsPerMin = playback.steadyDropsPerMin(snapshot.session),
                    watchedSecs = watchedSecs,
                    durationSecs = snapshot.durationSecs.takeIf { it > 0.0 },
                )
            }
        }
        val overlayNeedsArt = playbackOverlayTrayOpen || playbackOverlayUpNext || playbackOverlayPostEpisode
        artwork.setPaused(media && !overlayNeedsArt)
        val badge = if (media && engine == null && now < trackNoteUntil) trackNote ?: snapshot.badge else snapshot.badge
        val osdBadge = engineBadge(snapshot, badge)
        // Stop paths that close no session (a held fallback, an error) still clear the engine's info.
        if (playbackInfoActive && (!media || snapshot.session == null)) resetPlaybackInfo()
        val osdVisible = media && (
            engineOsdVisible ||
                snapshot.paused ||
                sourcePickerOpen ||
                resumePromptOpen ||
                now - lastInputAt < OSD_MS ||
                now < trackNoteUntil
            )
        val mediaMetaKey = "${snapshot.mode}|${snapshot.paused}|${snapshot.title}|$osdBadge|${snapshot.durationSecs.toInt()}|${snapshot.videoVisible}"

        var creditsJustEntered = false
        var segmentPhaseChanged = false
        var shouldPushQueue = false
        var queueBuffering = false
        val queue = playbackQueue
        if (media && queue != null && snapshot.session != null) {
            queueBuffering = !queue.ended && playback.isBuffering
            val seekableChanged = snapshot.seekable != queue.seekable
            if (seekableChanged) queue.seekable = snapshot.seekable
            if (seekableChanged ||
                queueBuffering != lastPushedQueueBuffering ||
                (snapshot.durationSecs >= 120.0 && abs(snapshot.durationSecs - lastPushedQueueDurationSecs) > 2.0)
            ) {
                maybeSubmitEpisodeTimeline(queue, snapshot.durationSecs, playbackQueueGeneration)
                shouldPushQueue = true
            }
            // Crossing into or out of a segment (or replacing its markers) must reach the engine even with OSD hidden.
            val segmentPhase = queue.segmentPhase(snapshot.positionSecs, snapshot.durationSecs)
            val segVersion = queue.segVersion
            if (segmentPhase != lastSegmentPhase || segVersion != lastSegmentVersion) {
                lastSegmentPhase = segmentPhase
                lastSegmentVersion = segVersion
                segmentPhaseChanged = true
            }
            val today = todayProvider()
            val inCredits = queue.inCreditsWindow(
                snapshot.positionSecs,
                snapshot.durationSecs,
                today,
                exitHysteresisSecs = if (lastCreditsWindowEntered) 2.0 else 0.0,
            )
            if (inCredits && !lastCreditsWindowEntered) {
                lastCreditsWindowEntered = true
                creditsJustEntered = true
                requestQueueOverlayArt(queue)
            } else if (!inCredits && lastCreditsWindowEntered) {
                lastCreditsWindowEntered = false
                creditsJustEntered = true
            }
            maybePreResolveNext(queue, snapshot, today)
        }

        // Avoid waking the dirty-mode GL overlay and crossing JNI during idle browse heartbeats or
        // while fullscreen video plays with its OSD hidden; push immediately for trailer position
        // ticks and whenever metadata, credits boundary, or OSD visibility changes.
        // Push playback state BEFORE queue JSON so Zig always evaluates buffering/credits changes
        // against the live playhead rather than a stale hidden-OSD position.
        val trailer = snapshot.mode == VelvetPlaybackController.Mode.TRAILER
        if (forcePosition || trailer || osdVisible || creditsJustEntered || segmentPhaseChanged || shouldPushQueue ||
            mediaMetaKey != lastPushedMediaKey
        ) {
            lastPushedMediaKey = mediaMetaKey
            engine?.setPlaybackState(
                when (snapshot.mode) {
                    VelvetPlaybackController.Mode.MEDIA -> VelvetEngineView.PlaybackState(
                        true, snapshot.paused, snapshot.positionSecs.toFloat(),
                        snapshot.durationSecs.toFloat(), snapshot.title, osdBadge,
                    )
                    // Not "playing": the UI stays in browse. The badge appears with the first
                    // frame, which is when the engine can safely turn its hero transparent.
                    VelvetPlaybackController.Mode.TRAILER -> VelvetEngineView.PlaybackState(
                        false, false, snapshot.positionSecs.toFloat(), snapshot.durationSecs.toFloat(),
                        snapshot.title, if (snapshot.videoVisible) "TRAILER" else "",
                    )
                    VelvetPlaybackController.Mode.IDLE -> VelvetEngineView.PlaybackState(false, false, 0f, 0f, "", "")
                },
            )
        }
        if (shouldPushQueue && queue != null) {
            pushPlaybackQueueJson(queue, snapshot.durationSecs, buffering = queueBuffering, syncPositionFirst = false)
        }
        if (!media) {
            engineOsdVisible = false
            subtitles.setSafeRect(CaptionSafeRect.restingFor(subtitles.currentSettings.position), animate = false)
        } else if (engine == null) {
            val fallbackOsd = snapshot.paused || now - lastInputAt < OSD_MS
            subtitles.setSafeRect(
                if (fallbackOsd) CaptionSafeRect.OSD_OPEN else CaptionSafeRect.restingFor(subtitles.currentSettings.position),
            )
        }
        if (fallback != null) {
            updateFallback {
                val trailerOnScreen = snapshot.mode == VelvetPlaybackController.Mode.TRAILER && snapshot.videoVisible
                val shown = if (snapshot.mode == VelvetPlaybackController.Mode.TRAILER && !trailerOnScreen) {
                    null // keep the status canvas up until there is a picture
                } else {
                    snapshot.copy(badge = badge)
                }
                it.copy(playback = shown, osdVisible = media && (snapshot.paused || now - lastInputAt < OSD_MS))
            }
        }

        // A brain chosen while a feature played is taken once it stops, if still needed.
        if (!media) {
            deferredBrain?.let {
                deferredBrain = null
                if (started && brainFailed && !brainReachable) adoptBrain(it)
            }
        }
        if (snapshot.mode == VelvetPlaybackController.Mode.IDLE &&
            !playPending &&
            pendingPreparedAttach == null &&
            pendingProfileRefresh &&
            started &&
            !recreating
        ) {
            pendingProfileRefresh = false
            // Debounce rather than probing immediately on the same tick as restoreDisplayMode()
            // so a 24p -> 60p HDMI resync settles first.
            scheduleProfileRefresh()
        }

        if (media && !snapshot.paused) {
            window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        } else {
            window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
        }

        if (media) {
            val session = snapshot.session
            val justPaused = snapshot.paused && !wasPaused
            val guestLease = session?.viewer?.guest == true && session.lease != null
            val periodic = (!snapshot.paused || guestLease) && now - lastProgressAt >= PROGRESS_INTERVAL_MS
            if (session != null && (snapshot.videoVisible || guestLease) && (justPaused || periodic)) {
                lastProgressAt = now
                reportProgress(session, snapshot.positionSecs, snapshot.durationSecs)
            }
            wasPaused = snapshot.paused
        }
        sendDeviceState(snapshot, badge, now)
        scheduleTicker(snapshot.mode, osdVisible)
    }

    /** The engine's playback-state badge: the Print while paused (contract §5), else [badge]. */
    private fun engineBadge(snapshot: VelvetPlaybackController.Snapshot, badge: String): String =
        PlaybackInfoPayloads.osdBadge(
            print = snapshot.session?.print,
            media = snapshot.mode == VelvetPlaybackController.Mode.MEDIA,
            paused = snapshot.paused,
            routeBadge = snapshot.badge,
            shown = badge,
        )

    private fun scheduleTicker(mode: VelvetPlaybackController.Mode, osdVisible: Boolean) {
        main.removeCallbacks(ticker)
        if (!started || isDestroyed) return
        val delayMs = when (mode) {
            VelvetPlaybackController.Mode.IDLE -> IDLE_TICK_MS
            VelvetPlaybackController.Mode.TRAILER -> TRAILER_TICK_MS
            VelvetPlaybackController.Mode.MEDIA ->
                if (osdVisible || fallback != null) TICK_MS else MEDIA_HIDDEN_OSD_TICK_MS
        }
        main.postDelayed(ticker, delayMs)
    }

    private fun sendDeviceState(snapshot: VelvetPlaybackController.Snapshot, badge: String, now: Long) {
        val media = snapshot.mode == VelvetPlaybackController.Mode.MEDIA
        val screen = when {
            media -> "player"
            snapshot.mode == VelvetPlaybackController.Mode.TRAILER -> "trailer"
            searchResults != null -> "search"
            else -> "browse"
        }
        // While a feature plays, and afterwards for as long as its failure is the latest news.
        val telemetry = playback.currentTelemetry().takeIf { media || it.lastError != null }
        val nextEpLabel = if (media) playbackQueue?.nextEpisodeLabel(todayProvider()) else null
        val trackCat = if (media) lastTrackCatalog else null
        val audioTrack = trackCat?.audioLabel?.takeIf { it != "…" && it != "None" }
        val subtitleTrack = trackCat?.subtitleLabel?.takeIf { it != "…" }
        val skipOffer = if (media) currentSkipOffer(snapshot) else null
        val activePlaybackId = if (media) playbackSessionId.takeIf { it.isNotEmpty() } else null
        // Changes go out at once; otherwise a 1 s position tick or an idle heartbeat. The
        // telemetry key buckets dropped frames, so a rising counter rides the tick instead.
        val key = DeviceStates.changeKey(
            screen, snapshot.paused, snapshot.title, badge, snapshot.durationSecs, telemetry,
            nextEpisode = nextEpLabel, audioTrack = audioTrack, subtitleTrack = subtitleTrack,
            skipOffer = skipOffer, playbackId = activePlaybackId,
        )
        val interval = if (media && !snapshot.paused) 1_000L else 10_000L
        if (key == lastDeviceStateKey && now - lastDeviceStateAt < interval) return
        lastDeviceStateKey = key
        lastDeviceStateAt = now

        val context = snapshot.session?.context
        val unit = context?.let { ProgressReports.wireUnit(it) }
        val nowPlaying = if (media) {
            DeviceStates.nowPlaying(
                DeviceStates.nowPlayingMediaId(context), snapshot.title, context?.subtitle,
                snapshot.positionSecs, snapshot.durationSecs, snapshot.paused, badge,
                nextEpisode = nextEpLabel, audioTrack = audioTrack, subtitleTrack = subtitleTrack,
                skipOffer = skipOffer, playbackId = activePlaybackId,
                season = unit?.first, episode = unit?.second,
                displaySeason = context?.displaySeason ?: playbackQueue?.takeIf {
                    it.seriesId == context?.mediaId && it.currentSeason == unit?.first && it.currentEpisode == unit.second
                }?.containerSeason,
            )
        } else {
            null
        }
        // Sample only after the normal send gate. Loading and buffer fluctuations
        // must never turn the render ticker into a stream of WebSocket messages.
        val buffer = if (activePlaybackId != null) playback.currentBuffer() else null
        brain.sendEvent(DeviceStates.build(profile.deviceId, profile.name, screen, nowPlaying, telemetry, buffer))
    }

    companion object {
        /** Launch extras, honoured by debug builds only; see [ProvisioningReceiver]. */
        const val EXTRA_BRAIN_URL = ProvisioningReceiver.EXTRA_BRAIN_URL
        const val EXTRA_AUDIO_OUTPUT = ProvisioningReceiver.EXTRA_AUDIO_OUTPUT

        /** `--es brain_url auto` (debug builds): forget the saved brain and discover one. */
        const val BRAIN_URL_AUTO = ProvisioningReceiver.VALUE_AUTO

        internal const val PREFS = "velvet"
        internal const val PREF_BRAIN_URL = "brain_url"
        internal const val PREF_BRAIN_SOURCE = "brain_source"
        internal const val PREF_BRAIN_NAME = "brain_name"
        internal const val PREF_BRAIN_ID = "brain_id"
        internal const val PREF_AUDIO_OUTPUT = "audio_output"
        private const val PREF_VOLUME_LEVELING = "volume_leveling"

        /** Set by an ADB-provisioned `brain_url`: the next verified Brain may replace the identity pin. */
        internal const val PREF_BRAIN_REPIN = "brain_repin"

        /**
         * Set only when the TV's own address dialog saved the Brain URL: connections to it then
         * enforce [ManualBrainUrl]'s address policy at connect time ([ManualBrainDns]). ADB
         * provisioning and debug extras clear it, since they may point at `adb reverse` loopback.
         */
        internal const val PREF_BRAIN_MANUAL = "brain_manual_entry"

        /**
         * The P-256 fingerprint the address dialog verified for [PREF_BRAIN_MANUAL]'s address,
         * saved in the same edit. Until a Brain is pinned, only this key may become the pin.
         */
        internal const val PREF_BRAIN_MANUAL_PIN = "brain_manual_fingerprint"

        /** Bumped by every [ProvisioningReceiver] commit, so a running activity knows to re-read. */
        internal const val PREF_PROVISION_SEQ = "provision_seq"

        /**
         * Whether launch extras may change settings: debug builds only. Tests switch it off
         * to run the activity the way a release build does.
         */
        internal var launchExtrasAllowed: () -> Boolean = { BuildConfig.DEBUG }

        /** Builds the LAN browser. Tests swap in a fake platform; production uses NsdManager. */
        internal var discoveryFactory: (Context, BrainDiscovery.Listener) -> BrainDiscovery =
            { context, listener -> BrainDiscovery.forAndroid(context, listener) }

        /** The unconfigured brain URL. Tests point it somewhere that is certainly closed. */
        internal var defaultBrainUrl: () -> String = { BuildConfig.DEFAULT_BRAIN_URL }

        /** Resolves a typed Brain hostname, at connect time via [ManualBrainDns]. Tests swap in a fake. */
        internal var brainHostResolver: (String) -> List<InetAddress> = ManualBrainDns.SYSTEM_RESOLVER

        /** Probes live HDMI eARC / lossless audio capabilities. Tests swap in a fake. */
        internal var audioRouteProbe: (Context) -> AudioRouteCapabilities? = AudioRouteProbe::probe

        /** Debounce window for audio device / HDMI plug callbacks to absorb boot bursts and HDMI mode resyncs. */
        internal const val AUDIO_ROUTE_DEBOUNCE_MS = 1500L

        /** The address field's hint: a bare LAN address, which gets `http://` and `:7420`. */
        internal const val BRAIN_URL_HINT = "192.168.1.10:7420"

        /** `brain_source` for the engine's display state: `explicit`, `discovered` or `default`. */
        internal fun brainSourceDisplayWire(source: BrainSource): String = when (source) {
            BrainSource.EXPLICIT -> "explicit"
            BrainSource.DISCOVERED -> "discovered"
            BrainSource.DEFAULT -> "default"
        }

        private const val TAG = "VelvetMain"
        private const val BOOT_TAG = "VelvetBoot"
        private const val PERF_TAG = "VelvetPerf"
        private const val POST_BOOT_WARM_DELAY_MS = 400L
        private const val DEFERRED_CHAPTER_PROBE_FALLBACK_MS = 1_800L
        private const val PREF_AUDIO_LANG = "audio_lang"
        internal const val PREF_AUDIO_LANG_DEFAULT_V2 = "audio_lang_default_v2"
        private const val PREF_SEEK_STEP = "seek_step_secs"
        private const val PREF_INSTANT_TRAILER = "instant_trailer"
        private const val PREF_TRAILER_SOUND = "trailer_sound"
        private const val PREF_AUTO_PLAY_NEXT = "auto_play_next"
        private const val PREF_DEVICE_ID = "device_id"
        private const val PREF_CODEC_CACHE_FP = "codec_cache_fingerprint"
        private const val PREF_CODEC_CACHE_MASK = "codec_cache_mask"
        private const val PREF_SUB_DEFAULT = "sub_default"
        private const val PREF_SUB_LANG = "sub_lang"
        private const val PREF_SUB_STYLE = "sub_style"
        private const val PREF_SUB_COLOR = "sub_color"
        private const val PREF_SUB_OPACITY = "sub_opacity"
        private const val PREF_SUB_SIZE = "sub_size"
        private const val PREF_SUB_POSITION = "sub_position"
        private const val PREF_SUB_STREAM_STYLING = "sub_stream_styling"
        private const val PREF_SUB_SPEAKER_SFX = "sub_speaker_sfx"
        internal const val PREF_SUB_TRANSLATE_FOREIGN = "sub_translate_foreign"
        private const val PREF_REDUCED_MOTION = "reduced_motion"
        private const val PREF_SKIP_SEGMENTS = "skip_segments"
        private const val PREF_FRAME_RATE_DELAY = "frame_rate_delay_secs"
        private const val PREF_AUDIO_DELAY = "audio_delay_ms"
        private const val PREF_OWNED_ONLY = "owned_only"
        private const val PREF_MATCH_FRAME_RATE = "match_frame_rate"
        private const val PREF_CHAPTERS_ENABLED = "chapters_enabled"
        private const val PREF_DEFAULT_FELT = "default_felt"
        private const val PREF_ADAPTIVE_COLOR = "adaptive_color"
        private const val PREF_POSTER_SIZE = "poster_size"
        private const val PREF_LIBRARY_SORT = "library_sort"
        private const val PREF_HIDE_WATCHED = "hide_watched"
        private const val PREF_BLUR_UNWATCHED_EPISODES = "blur_unwatched_episodes"
        internal const val PREF_ADAPTIVE_COLOR_DEFAULT_V2 = "adaptive_color_default_v2"
        private const val PREF_NAV_SOUND = "nav_sound"
        private const val PREF_LIGHTS_OUT = "lights_out_mins"
        private const val PREF_LIGHTS_OUT_REV = "lights_out_rev"
        private const val PREF_LIGHTS_OUT_PENDING = "lights_out_pending"
        private const val PREF_LIGHTS_OUT_SYNCED = "lights_out_synced"
        private const val PREF_TRAY_HINT_USES = "tray_hint_uses"
        private const val PREF_WRESTLING_ENABLED = "wrestling_enabled"
        private const val TRAY_HINT_RETIRE_USES = 2

        private const val TICK_MS = 250L
        private const val MEDIA_HIDDEN_OSD_TICK_MS = 1_000L
        private const val SEGMENTS_SETTLE_TIMEOUT_MS = 2_500L

        /** Longest the rail keeps its last tracks while a subtitle timing switch re-prepares. */
        private const val TIMING_SWITCH_HOLD_MS = 3_000L
        private const val TRAILER_TICK_MS = 1_000L
        private const val IDLE_TICK_MS = 10_000L
        private const val OSD_MS = 4_000L
        private const val NOTICE_MS = 3_000L
        private const val PROGRESS_INTERVAL_MS = 15_000L
        private const val TRAILER_KEY_WINDOW_MS = 4_000L
        private const val SCRUB_REPEAT_STRIDE = 5
        private const val SEARCH_ART = 18
        private const val MAX_AUTO_FALLBACKS = 4
        private const val MAX_BROWSED_ITEMS = 600
        private const val RESCAN_MIN_MS = 15_000L
        private const val RESCAN_MAX_MS = 120_000L
        private const val PREPARE_PLAY_TTL_MS = 90_000L

        /** How often discovery is read again while an addon's catalogs are still loading. */
        private const val ADDON_WARM_RETRIES = 3
        private const val ADDON_WARM_RETRY_MS = 2_500L
        private const val FOCUS_PREFETCH_COOLDOWN_MS = 30_000L
        private const val FOCUS_PREFETCH_COOLDOWN_MAX_ENTRIES = 64
        private const val BOOKMARK_PROTECT_SECS = 120.0
        private const val RECOVERY_RETRY_LAN_MS = 2_000L
        private const val RECOVERY_RETRY_WAN_MS = 5_000L

        /** How long going back waits for the Brain to confirm the failed source's release. */
        private const val REVERT_RELEASE_WAIT_MS = 2_000L
        private const val BLOCKED_SOURCE = "That source points to a blocked address"
    }
}
