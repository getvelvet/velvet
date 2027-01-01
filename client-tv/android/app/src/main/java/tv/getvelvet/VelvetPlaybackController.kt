@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.annotation.SuppressLint
import android.app.ActivityManager
import android.content.Context
import android.media.MediaCodecList
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.os.Trace
import android.util.Log
import android.view.Gravity
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup.LayoutParams.MATCH_PARENT
import android.widget.FrameLayout
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.Player
import androidx.media3.common.Timeline
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.common.Tracks
import androidx.media3.common.VideoSize
import androidx.media3.common.audio.AudioBecomingNoisyManager
import androidx.media3.common.text.Cue
import androidx.media3.common.util.Clock
import androidx.media3.common.util.Util
import androidx.media3.datasource.HttpDataSource
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.DecoderReuseEvaluation
import androidx.media3.exoplayer.ExoPlaybackException
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.Renderer
import androidx.media3.exoplayer.SeekParameters
import androidx.media3.exoplayer.analytics.AnalyticsListener
import androidx.media3.exoplayer.audio.AudioRendererEventListener
import androidx.media3.exoplayer.audio.AudioSink
import androidx.media3.exoplayer.audio.AudioTrackAudioOutputProvider
import androidx.media3.exoplayer.audio.DefaultAudioSink
import androidx.media3.exoplayer.drm.DrmSessionManagerProvider
import androidx.media3.exoplayer.mediacodec.MediaCodecSelector
import androidx.media3.exoplayer.mediacodec.MediaCodecUtil
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.exoplayer.source.LoadEventInfo
import androidx.media3.exoplayer.source.MediaLoadData
import androidx.media3.exoplayer.source.MediaSource
import androidx.media3.exoplayer.source.ProgressiveMediaSource
import androidx.media3.exoplayer.source.SampleStream
import androidx.media3.exoplayer.text.TextOutput
import androidx.media3.exoplayer.text.TextRenderer
import androidx.media3.exoplayer.trackselection.DefaultTrackSelector
import androidx.media3.exoplayer.upstream.DefaultLoadErrorHandlingPolicy
import androidx.media3.exoplayer.upstream.LoadErrorHandlingPolicy
import androidx.media3.exoplayer.video.VideoFrameMetadataListener
import androidx.media3.exoplayer.video.VideoRendererEventListener
import androidx.media3.extractor.Extractor
import androidx.media3.extractor.ExtractorsFactory
import androidx.media3.ui.AspectRatioFrameLayout
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import java.io.IOException
import java.util.Locale

/**
 * Owns the single Media3 player behind the full-bleed video `SurfaceView`. The decoder
 * renders straight into that surface (no GL copy), which is what keeps 4K HDR and Dolby
 * Vision intact; the engine UI lives on a separate translucent surface above it.
 *
 * Trailers and features share the player. A trailer never touches browse state.
 */
class VelvetPlaybackController(
    private val context: Context,
    /** The configured brain, whose exact origin is the one local destination the player may open. */
    private val brainUrl: () -> String,
    /** Written on the main thread; the playback thread reads it in [IgnitionLoadControl]. */
    @Volatile private var audioOutput: AudioOutput,
    private val videoSurface: SurfaceView,
    private val videoFrame: AspectRatioFrameLayout,
    private val subtitles: VelvetSubtitleView,
    private val listener: Listener,
    /** True when a brain URL was typed by hand on the TV; see [PlaybackHttp.callFactory]. */
    private val manualBrain: (String) -> Boolean = { false },
    private val manualResolver: (String) -> List<java.net.InetAddress> = ManualBrainDns.SYSTEM_RESOLVER,
    supportsDolbyVision: Boolean = true,
) {
    enum class Mode { IDLE, TRAILER, MEDIA }

    data class Session(
        val url: String,
        val title: String,
        val badge: String,
        /** Null for streams with no catalog identity; progress is not reported for those. */
        val context: PlayContext?,
        /** Release filename for the active stream candidate (used for OpenSubtitles matching). */
        val releaseFilename: String? = null,
        /**
         * Prior saved bookmark (seconds) when the viewer chose "From Beginning" on an in-progress title.
         * Progress updates below `min(protectedBookmarkSecs, 120s)` are suppressed so an accidental
         * fresh start followed by Back does not wipe the saved resume point.
         */
        val protectedBookmarkSecs: Double = 0.0,
        /** Brain `/api/v1/streams/play` correlation id for `POST /api/v1/playback/outcome`. */
        val brainPlaybackId: String? = null,
        /** Candidate info-hash for Goose v2 outcome reporting when `brainPlaybackId` is absent. */
        val infoHash: String? = null,
        /** Candidate file index inside a multi-file pack, when known. */
        val fileIdx: Int? = null,
        /** The Print tokens for this candidate (`StreamCandidate.print`), already engine-safe; null when unknown. */
        val print: String? = null,
        /** `why & 1`: the Print was read from the file, not inferred from the release name. */
        val printVerified: Boolean = false,
        val lease: PlaybackLease? = null,
        /** Route classification from Brain (`local`, `brain_online`, `direct_online`, or `unknown`). */
        val streamRoute: String = "unknown",
        /** Set when this file is one part of a split episode. */
        val parts: EpisodeParts? = null,
    ) {
        /**
         * Cumulative seconds jumped forward via Skip Intro / Skip Recap in this session.
         * Added to the 2-minute Start Fresh bookmark-protection window (capped at
         * [protectedBookmarkSecs]) so auto-skipping a long intro does not immediately
         * overwrite a saved bookmark before the viewer has watched 2 minutes of content.
         */
        @Volatile var protectedSkipOffsetSecs: Double = 0.0

        // Outside the data-class constructor so credentials never enter diagnostics.
        internal var supplierHeaders: okhttp3.Headers? = null

        // A new play or recovery URL needs its own hint. Session.copy must not inherit it.
        internal var mkvResume: StreamPayloads.MkvResume? = null

        /** Captured before handing this item to Media3, including seamless Play Next. */
        internal var viewer: ViewerScope? = null

        /** Belongs to this play, including its closing report after the player detaches. */
        internal val watch = OutcomeWatch()

        /** Steady-state dropped-frame rate tracker for `ok` playback outcomes. */
        internal val dropRate = SteadyDropRateTracker()
    }

    data class Snapshot(
        val mode: Mode,
        val paused: Boolean,
        val positionSecs: Double,
        val durationSecs: Double,
        val title: String,
        val badge: String,
        val session: Session?,
        /** True once the first video frame of the current item is on screen. */
        val videoVisible: Boolean,
        /** False for live or otherwise unseekable items, so no Skip Intro is offered. */
        val seekable: Boolean = true,
    )

    /** URL-free facts about a Media3 2xxx network failure for outage recovery classification. */
    data class PlaybackFailureInfo(
        val session: Session,
        val errorCode: Int,
        val errorCodeName: String,
        val describedError: String,
        val httpStatus: Int?,
        val velvetFault: String?,
        val isBrainOrigin: Boolean,
        val positionSecs: Double,
        val durationSecs: Double,
        val videoVisible: Boolean,
    )

    interface Listener {
        fun onPlaybackChanged()

        /** Live audio/subtitle track inventory or active track changed. */
        fun onTracksUpdated(catalog: TrackCatalog.BuiltCatalog) = Unit

        /** A feature is going away (stop, replace, end): last chance to save its position. */
        fun onMediaClosing(
            session: Session,
            positionSecs: Double,
            durationSecs: Double,
            ended: Boolean,
            firstFrameRendered: Boolean = true,
            /** What [continuesAfterEnd] said about this end, asked while [session] still played. */
            continuing: Boolean = false,
        )

        /**
         * True when [session], which just played to its end, is followed by another part of the
         * same episode. After [onMediaClosing] the controller then holds [Mode.MEDIA] as for a
         * fallback, until the host starts that part or calls [stop].
         */
        fun continuesAfterEnd(session: Session): Boolean = false

        /**
         * Called before telemetry, lease release, fallback, or close when a feature hits a
         * Media3 2xxx I/O error. Return true when the host enters [holdMediaForRecovery].
         */
        fun onMediaNetworkError(info: PlaybackFailureInfo): Boolean = false

        fun onPlaybackError(mode: Mode, message: String)

        fun onPlaybackError(
            mode: Mode,
            message: String,
            @Suppress("UNUSED_PARAMETER") failedSession: Session?,
            @Suppress("UNUSED_PARAMETER") errorCode: Int,
        ) = onPlaybackError(mode, message)

        /**
         * True when a feature error can immediately retry another candidate without leaving
         * playback. When true, the controller stops ExoPlayer and holds [Mode.MEDIA] (skipping
         * [onMediaClosing] and an `IDLE` UI flash) until the host starts the fallback or calls
         * [stop].
         */
        fun canFallbackFromMediaError(): Boolean = false

        /** A trailer played to its end. Errors arrive through [onPlaybackError]. */
        fun onTrailerFinished()

        /** An online sidecar (catalog id `ext:<id>`) finished loading for the current feature. */
        fun onExternalSubtitleLoaded(catalogId: String) = Unit

        /** The feature's displayed aspect (pixel aspect applied) is known or changed. */
        fun onVideoAspect(aspect: Float) = Unit

        /** The current feature rendered its first video frame (once per item). */
        fun onFirstFrameRendered(prepareToReadyMs: Long, prepareToFirstFrameMs: Long) = Unit

        /** Overload carrying per-stage startup breakdown telemetry for `VelvetPerf`. */
        fun onFirstFrameRendered(
            prepareToReadyMs: Long,
            prepareToFirstFrameMs: Long,
            @Suppress("UNUSED_PARAMETER") stageSummary: String,
        ) = onFirstFrameRendered(prepareToReadyMs, prepareToFirstFrameMs)
    }

    var mode = Mode.IDLE
        private set
    @Volatile var session: Session? = null
        private set

    /** True while [Mode.MEDIA] is held across an automatic fallback lookup after a player error. */
    var isHoldingMediaForFallback: Boolean = false
        private set

    private data class ConnectionHold(
        val positionMs: Long,
        val durationMs: Long,
        val playWhenReady: Boolean,
    )

    private var connectionHold: ConnectionHold? = null

    /** True while a feature is paused in place on its last frame waiting for network/Brain recovery. */
    val isHoldingForRecovery: Boolean
        get() = connectionHold != null

    private var player: ExoPlayer? = null
    private var noisyManager: AudioBecomingNoisyManager? = null
    private var ignoreNoisyUntilMs = 0L
    private var switchResume: Runnable? = null

    @Volatile
    var audioDelayMs = 0
    private var frameRateProbe: VideoFrameMetadataListener? = null
    private var trailerTitle = ""
    private var fallbackTitle = ""
    private var fallbackBadge = ""
    private var videoVisible = false

    /** [SystemClock.elapsedRealtime] when the current item began (see [onFirstFrame]). */
    private var itemStartedAtMs = 0L
    var mediaFrameRate = 0f
        private set
    private var volumeLeveling: Boolean = false
    private var bypassVolumeLevelingForCurrentItem = false
    private val levelingProcessor = VolumeLevelingAudioProcessor()
    private var audioSinkWrapper: PcmPreferringAudioSink? = null
    private var audioLang: AudioLanguagePref = AudioLanguagePref.ORIGINAL
    private var subtitleDefaultMode: SubtitleDefaultMode = SubtitleDefaultMode.ON
    private var subtitleLang: SubtitleLanguagePref = SubtitleLanguagePref.DEVICE_DEFAULT
    private data class AudioTrackSignature(
        val baseFormatId: String?,
        val language: String?,
        val sampleMimeType: String?,
        val channelCount: Int,
        val label: String?,
        val ordinal: Int,
    )

    private var manualAudioOverride = false
    private var manualAudioSignature: AudioTrackSignature? = null
    private var reapplyManualAudioAfterMerge = false
    private var hasMergedSubtitles = false
    private var manualSubtitleOverride = false
    private var tracksLoaded = false
    private var currentMediaUrl: String? = null
    private var currentMediaMimeType: String? = null
    private var externalSubtitles: List<TrackCatalog.ExternalTrack> = emptyList()
    private var externalStatus: String = "idle"
    private var externalMessage: String = ""
    private var externalLoadErrorMessage: String = ""
    private var pendingSelectSubtitleId: String? = null
    private var activeExternalSubtitleId: String? = null

    /** The Brain's pick among online subtitles, and the soundtrack ordinal it was made for. */
    private var rankedSubtitle: Pair<String, Int?>? = null
    private val failedExternalSubtitleIds = HashSet<String>()
    private val brainMergedExternalIds = java.util.concurrent.ConcurrentHashMap.newKeySet<String>()
    private var companionSelector: CompanionTrackSelector? = null
    private var forcedOverlayEnabled: Boolean = true
    private val overlayMerger = ForcedOverlayMerger()
    private val mainHandler = Handler(Looper.getMainLooper())
    private var lastPublishedPrimaryStream: SampleStream? = null
    private var stalePrimaryStreamGate: SampleStream? = null
    private var lastCompanionStreamActive: Boolean = false

    /**
     * [forcedOverlayEnabled] when the sidecars were last attached: a Brain file's URL carries
     * `?companion=auto` only if it was on. Null before any attach.
     */
    private var sidecarsAttachedWithOverlay: Boolean? = null

    /** Latest cue snapshot painted (main thread), so a toggle can repaint while paused. */
    private var lastDualSnapshot: DualCueSnapshot? = null
    private var cueBridge: DualTextCueBridge? = null

    /**
     * True when the viewer chose the subtitle's published timing over the Cue-Clock copy for
     * this item: sidecars attach without `?sync=`. Reset per item; the host restores its
     * per-file memory right after a start.
     */
    var originalSubtitleTiming: Boolean = false
        private set

    /**
     * Media3 `mediaId` of the item the current session owns. Registered BEFORE every Media3 call
     * that changes the item (Sol B4), so callbacks Media3 delivers during those calls are only
     * attributed to the session when they concern its own item. Null when nothing is loaded.
     */
    private var expectedMediaId: String? = null
    private var itemSerial = 0L

    /** Successors moved into the live player by [adoptNext] (diagnostics and tests). */
    var adoptedItems = 0
        private set

    /** Codecs, size, drops and the last failure of the feature, for `device_state`. */
    private val telemetry = PlaybackTelemetryTracker(audioOutput.wire)
    private var bufferTracker = PlaybackBufferTracker()

    /** The current feature has reached READY once, so it counts as playing cleanly. */
    private var mediaReady = false
    private var mediaReadyAtMs = 0L
    private var firstFrameNotifiedForItem = false
    private var firstLoadStartAtMs = 0L
    private var tracksReadyAtMs = 0L
    private var videoCodecInitAtMs = 0L
    private var audioCodecInitAtMs = 0L
    private var trackOverrideWrites = 0
    @Volatile private var allowDolbyVision = supportsDolbyVision

    /**
     * [allowDolbyVision] as of the current item's prepare. The renderer, codec selector and
     * extractors read this on the playback and loader threads, so a policy change never reaches
     * an item already playing.
     */
    @Volatile private var itemPreparedAllowDolbyVision = supportsDolbyVision
    private var videoUnsupportedReportedForItem = false

    /** Where a boxed trailer sits; null while the video is fullscreen. */
    private var stageBox: PixelBox? = null

    /** Picture › Fill for the feature (zoom to cover). Trailers and boxed stages always Fit. */
    private var videoFill = false

    /** The feature's last displayed aspect, 0 until known. */
    var videoAspect = 0f
        private set
    private var lastVideoWidth = 0
    private var lastVideoHeight = 0

    // Every request the player sends (the stream, HLS playlists and segments, each redirect
    // hop) goes through PlaybackHttp, which checks the destination and every address its name
    // resolves to. Only the brain's exact origin may be local. Lazy so onCreate() never triggers
    // OkHttp/Conscrypt or PackageManager IPC on the cold-boot critical path.
    private val streamingHttp: MkvIgnitionController.HttpSources by lazy {
        // PlaybackHttp installs its redirect loop before this interceptor. Restore the original
        // request on the response so even a same-origin redirect starts without supplier headers.
        val base = PlaybackHttp.sharedBaseClient.newBuilder().addInterceptor { chain ->
            val original = chain.request()
            val item = session
            val headers = item?.supplierHeaders
            if (headers == null || original.url.toString() != item.url) {
                chain.proceed(original)
            } else {
                val request = original.newBuilder()
                for (name in headers.names()) {
                    request.removeHeader(name)
                    for (value in headers.values(name)) request.addHeader(name, value)
                }
                chain.proceed(request.build()).newBuilder().request(original).build()
            }
        }.build()
        MkvIgnitionController.HttpSources(
            PlaybackHttp.callFactory(brainUrl, base, manualBrain = manualBrain, manualResolver = manualResolver),
            Util.getUserAgent(context, "Velvet"),
        )
    }
    private val mkvIgnitionDelegate = lazy { MkvIgnitionController(context.cacheDir) }
    private val mkvIgnition: MkvIgnitionController by mkvIgnitionDelegate
    internal fun isMkvIgnitionInitialized(): Boolean = mkvIgnitionDelegate.isInitialized()
    private var ignitionLoadControl: IgnitionLoadControl? = null

    /** Reveals the video SurfaceView ahead of `/streams/play` so SurfaceFlinger finishes creation during Brain RTT. */
    fun preShowVideoSurface() {
        if (videoSurface.visibility != View.VISIBLE) {
            videoSurface.visibility = View.VISIBLE
        }
    }

    /** Starts loading a disk MKV capsule off the main thread in parallel with `/api/v1/streams/play`. */
    internal fun prefetchCapsuleAsync(infoHash: String?, fileIdx: Int?, viewer: ViewerScope?) {
        mkvIgnition.prefetchCapsuleAsync(MkvIgnitionController.buildCapsuleKey(infoHash, fileIdx, viewer))
    }

    /** Peeks cached capsule hints (`skip_head_bytes`, `resume_byte_offset`) for `/api/v1/streams/play`. */
    internal fun peekPlayHints(
        infoHash: String?,
        fileIdx: Int?,
        startPositionSecs: Double,
        viewer: ViewerScope?,
    ): MkvIgnitionController.PlayIgnitionHints =
        mkvIgnition.peekPlayHints(MkvIgnitionController.buildCapsuleKey(infoHash, fileIdx, viewer), startPositionSecs)

    private val playerListener = object : Player.Listener {
        override fun onEvents(player: Player, events: Player.Events) {
            // Media3 batches related changes (including a seek and BUFFERING).
            // Observe their final state, independent of individual callback order.
            observePlayback(player)
        }

        override fun onPlaybackStateChanged(playbackState: Int) {
            if (isHoldingMediaForFallback) return
            if (mode == Mode.MEDIA && mediaReady) {
                val p = player
                val posSec = ((p?.currentPosition ?: 0L) / 1000L).coerceAtLeast(0L)
                val bufSec = ((p?.bufferedPosition ?: 0L) / 1000L).coerceAtLeast(0L)
                if (playbackState == Player.STATE_BUFFERING) {
                    Log.w(TAG, "Media buffering at ${posSec}s (buffered=${bufSec}s playWhenReady=${p?.playWhenReady})")
                } else if (playbackState == Player.STATE_READY) {
                    Log.i(TAG, "Media ready at ${posSec}s (buffered=${bufSec}s)")
                }
            }
            if (playbackState == Player.STATE_READY) {
                markMediaReadyIfCurrent()
                if (speechWindows != null) rescheduleSpeechTick()
            }
            if (playbackState == Player.STATE_ENDED) {
                when (mode) {
                    Mode.MEDIA -> endMedia()
                    Mode.TRAILER -> {
                        close(ended = false)
                        listener.onTrailerFinished()
                    }
                    Mode.IDLE -> Unit
                }
            }
            listener.onPlaybackChanged()
        }

        override fun onIsPlayingChanged(isPlaying: Boolean) {
            if (!isPlaying) {
                session?.watch?.interrupt()
                player?.let(::observePlayback)
            }
            if (speechWindows != null) rescheduleSpeechTick()
        }

        override fun onPlaybackParametersChanged(playbackParameters: PlaybackParameters) {
            if (speechWindows != null) rescheduleSpeechTick()
        }

        override fun onPlayWhenReadyChanged(playWhenReady: Boolean, reason: Int) {
            if (playWhenReady) cancelSwitchResume()
            if (!playWhenReady && switchResume == null) ignoreNoisyUntilMs = 0L
            if (mode == Mode.MEDIA) {
                val posSec = ((player?.currentPosition ?: 0L) / 1000L).coerceAtLeast(0L)
                Log.i(TAG, "Media playWhenReady=$playWhenReady reason=$reason ready=$mediaReady at ${posSec}s")
            }
            if (isHoldingMediaForFallback) return
            listener.onPlaybackChanged()
        }

        override fun onPlaybackSuppressionReasonChanged(playbackSuppressionReason: Int) {
            if (isHoldingMediaForFallback) return
            if (mode == Mode.MEDIA) {
                val posSec = ((player?.currentPosition ?: 0L) / 1000L).coerceAtLeast(0L)
                Log.w(TAG, "Media suppression reason=$playbackSuppressionReason at ${posSec}s")
            }
            listener.onPlaybackChanged()
        }

        override fun onVideoSizeChanged(videoSize: VideoSize) {
            if (isHoldingMediaForFallback || videoSize.width == 0 || videoSize.height == 0) return
            val ratio = videoSize.width * videoSize.pixelWidthHeightRatio / videoSize.height
            videoFrame.setAspectRatio(ratio)
            subtitles.setVideoAspectRatio(ratio)
            if (mode == Mode.MEDIA) {
                telemetry.onVideoSize(videoSize.width, videoSize.height)
                if (videoVisible && lastVideoWidth > 0 && lastVideoHeight > 0 &&
                    (videoSize.width != lastVideoWidth || videoSize.height != lastVideoHeight)
                ) {
                    notifyDropDiscontinuity()
                }
                lastVideoWidth = videoSize.width
                lastVideoHeight = videoSize.height
                if (ratio.isFinite() && kotlin.math.abs(ratio - videoAspect) > 0.001f) {
                    videoAspect = ratio
                    listener.onVideoAspect(ratio)
                }
            }
        }

        override fun onMediaItemTransition(mediaItem: MediaItem?, reason: Int) {
            session?.watch?.interrupt()
            val id = mediaItem?.mediaId ?: return
            if (isHoldingMediaForFallback || id != expectedMediaId) return
            if (player?.playbackState == Player.STATE_READY) markMediaReadyIfCurrent()
        }

        override fun onTracksChanged(tracks: Tracks) {
            if (mode != Mode.MEDIA || isHoldingMediaForFallback || !isExpectedItem()) return
            tracksLoaded = tracks.groups.isNotEmpty()
            if (tracksLoaded && tracksReadyAtMs == 0L) {
                tracksReadyAtMs = SystemClock.elapsedRealtime()
            }
            val p = player
            if (p != null) {
                // Batch default audio + subtitle selection into at most one trackSelectionParameters
                // write so initial prepare never triggers back-to-back TrackSelector re-selections.
                val paramsBuilder = p.trackSelectionParameters.buildUpon()
                var paramsDirty = false
                if (tracksLoaded) {
                    if (!manualAudioOverride) {
                        paramsDirty = applyDefaultAudioSelection(tracks, paramsBuilder) || paramsDirty
                    } else if (reapplyManualAudioAfterMerge) {
                        paramsDirty = reapplyManualAudioSelection(tracks, paramsBuilder) || paramsDirty
                    }
                }
                val pendingId = pendingSelectSubtitleId
                if (pendingId != null) {
                    if (applyTrackSelectionById(tracks, pendingId, paramsBuilder)) {
                        pendingSelectSubtitleId = null
                        paramsDirty = true
                    }
                } else if (!manualSubtitleOverride && tracksLoaded) {
                    val changed = applyRankedSubtitle(tracks, paramsBuilder)
                        ?: applyDefaultSubtitleSelection(tracks, paramsBuilder)
                    paramsDirty = changed || paramsDirty
                }
                if (paramsDirty) {
                    trackOverrideWrites++
                    p.trackSelectionParameters = paramsBuilder.build()
                }
            }
            val catalog = buildTrackCatalog(tracks)
            catalog.subtitleTracks.firstOrNull { it.selected }?.let { active ->
                subtitles.setTrackIsSsa(active.format == "ASS")
                subtitles.setTrackIsForced(active.forced)
            }
            logTracksLoaded(tracks, catalog)
            if (tracksLoaded && !videoUnsupportedReportedForItem &&
                hasOnlyUnsupportedVideoTracks(
                    tracks,
                    isAvi = isAvi(currentMediaMimeType, session?.releaseFilename, currentMediaUrl),
                )
            ) {
                videoUnsupportedReportedForItem = true
                handleUnsupportedVideoTrack()
                return
            }
            listener.onTracksUpdated(catalog)
            listener.onPlaybackChanged()
        }

        override fun onPositionDiscontinuity(
            oldPosition: Player.PositionInfo,
            newPosition: Player.PositionInfo,
            reason: Int,
        ) {
            // A seek or period boundary needn't produce a new input format.
            if (frameRateProbe != null) startFrameRateProbe()
            val isSeek = reason == Player.DISCONTINUITY_REASON_SEEK ||
                reason == Player.DISCONTINUITY_REASON_SEEK_ADJUSTMENT
            if (mode == Mode.MEDIA && isExpectedItem() && videoVisible && isSeek) {
                val nowMs = SystemClock.elapsedRealtime()
                bufferTracker.seek(nowMs)
                val counters = player?.videoDecoderCounters
                session?.dropRate?.onSeek(nowMs, snapshotDroppedCount(counters), counters)
            }
            if (isSeek || reason == Player.DISCONTINUITY_REASON_AUTO_TRANSITION) {
                overlayMerger.reset()
                speechWindows?.onSeek()
                speechRepaint = true
            }
            if (speechWindows != null) rescheduleSpeechTick()
            session?.watch?.interrupt()
        }

        override fun onPlayerError(error: PlaybackException) {
            // Never pass the exception itself: its cause chain carries the stream URL and capability.
            val described = PlaybackErrors.describe(error.errorCodeName, error.message, error.cause?.message)
            Log.w(TAG, PlaybackErrors.logLine(error.errorCodeName, error.message, error.cause?.message))
            if (retryWithoutVolumeLeveling(error)) return
            val failedMode = mode
            val failedSession = session
            if (failedMode == Mode.MEDIA && failedSession != null && !isHoldingMediaForFallback &&
                error.errorCode in 2000..2999
            ) {
                val httpErr = findHttpStatusException(error)
                val velvetFault = httpErr?.headerFields?.entries
                    ?.firstOrNull { it.key.equals("X-Velvet-Fault", ignoreCase = true) }
                    ?.value?.firstOrNull()
                val reqOrigin = httpErr?.dataSpec?.uri?.toString()?.toHttpUrlOrNull()?.let(HttpOrigin::of)
                    ?: failedSession.url.toHttpUrlOrNull()?.let(HttpOrigin::of)
                val currentBrain = HttpOrigin.parse(brainUrl())
                val isBrainOrigin = reqOrigin != null && currentBrain != null && reqOrigin == currentBrain
                val snap = snapshot()
                val info = PlaybackFailureInfo(
                    session = failedSession,
                    errorCode = error.errorCode,
                    errorCodeName = error.errorCodeName,
                    describedError = described,
                    httpStatus = httpErr?.responseCode,
                    velvetFault = velvetFault,
                    isBrainOrigin = isBrainOrigin,
                    positionSecs = snap.positionSecs,
                    durationSecs = snap.durationSecs,
                    videoVisible = snap.videoVisible,
                )
                if (listener.onMediaNetworkError(info)) return
            }
            // A trailer failing says nothing about the feature, so only features are kept.
            if (failedMode == Mode.MEDIA) {
                telemetry.onError(described)
                logMediaState("playback_error", "error_code" to error.errorCodeName)
                if (listener.canFallbackFromMediaError()) {
                    holdMediaForFallback()
                    listener.onPlaybackError(failedMode, error.errorCodeName, failedSession, error.errorCode)
                    return
                }
            }
            close(ended = false)
            listener.onPlaybackError(failedMode, error.errorCodeName, failedSession, error.errorCode)
        }
    }

    /** Decoder-side facts the player listener does not carry. Features only. */
    private val analyticsListener = object : AnalyticsListener {
        override fun onLoadStarted(
            eventTime: AnalyticsListener.EventTime,
            loadEventInfo: LoadEventInfo,
            mediaLoadData: MediaLoadData,
        ) {
            if (mode != Mode.MEDIA || isHoldingMediaForFallback) return
            if (firstLoadStartAtMs == 0L &&
                (mediaLoadData.dataType == C.DATA_TYPE_MEDIA || mediaLoadData.trackType == C.TRACK_TYPE_UNKNOWN)
            ) {
                firstLoadStartAtMs = SystemClock.elapsedRealtime()
            }
        }

        override fun onVideoDecoderInitialized(
            eventTime: AnalyticsListener.EventTime,
            decoderName: String,
            initializedTimestampMs: Long,
            initializationDurationMs: Long,
        ) {
            if (mode == Mode.MEDIA && !isHoldingMediaForFallback) {
                if (videoCodecInitAtMs == 0L) {
                    videoCodecInitAtMs = SystemClock.elapsedRealtime()
                }
                Log.i(TAG, "Video decoder initialized: $decoderName allowDolbyVision=$itemPreparedAllowDolbyVision")
            }
        }

        override fun onAudioDecoderInitialized(
            eventTime: AnalyticsListener.EventTime,
            decoderName: String,
            initializedTimestampMs: Long,
            initializationDurationMs: Long,
        ) {
            if (mode == Mode.MEDIA && !isHoldingMediaForFallback && audioCodecInitAtMs == 0L) {
                audioCodecInitAtMs = SystemClock.elapsedRealtime()
            }
        }

        override fun onRenderedFirstFrame(eventTime: AnalyticsListener.EventTime, output: Any, renderTimeMs: Long) {
            onFirstFrame(frameMediaId(eventTime), renderTimeMs)
        }

        override fun onVideoInputFormatChanged(
            eventTime: AnalyticsListener.EventTime,
            format: Format,
            decoderReuseEvaluation: DecoderReuseEvaluation?,
        ) {
            if (mode != Mode.MEDIA || isHoldingMediaForFallback) return
            if (eventTime.mediaPeriodId != eventTime.currentMediaPeriodId) return
            if (frameMediaId(eventTime) != expectedMediaId) return
            telemetry.onVideoFormat(format.sampleMimeType, format.width, format.height)
            if (videoVisible) notifyDropDiscontinuity()
            val fps = format.frameRate.takeIf { it.isFinite() && it > 0f } ?: 0f
            if (fps == 0f) startFrameRateProbe() else stopFrameRateProbe()
            publishFrameRate(fps)
        }

        override fun onAudioInputFormatChanged(
            eventTime: AnalyticsListener.EventTime,
            format: Format,
            decoderReuseEvaluation: DecoderReuseEvaluation?,
        ) {
            if (mode == Mode.MEDIA) {
                telemetry.onAudioFormat(format.sampleMimeType)
                if (videoVisible && !isHoldingMediaForFallback) notifyDropDiscontinuity()
            }
        }

        override fun onDroppedVideoFrames(eventTime: AnalyticsListener.EventTime, droppedFrames: Int, elapsedMs: Long) {
            if (mode == Mode.MEDIA) {
                telemetry.onDroppedFrames(droppedFrames)
                if (!isHoldingMediaForFallback && isExpectedItem()) {
                    session?.dropRate?.onDroppedFrames(SystemClock.elapsedRealtime(), droppedFrames, elapsedMs)
                }
            }
        }

        override fun onLoadError(
            eventTime: AnalyticsListener.EventTime,
            loadEventInfo: LoadEventInfo,
            mediaLoadData: MediaLoadData,
            error: IOException,
            wasCanceled: Boolean,
        ) {
            if (mode != Mode.MEDIA || isHoldingMediaForFallback) return
            if (mediaLoadData.dataType == C.DATA_TYPE_MEDIA) {
                // Never log error.message or loadEventInfo.uri (may contain debrid/LAN capability tokens).
                val code = (error as? HttpDataSource.InvalidResponseCodeException)?.responseCode
                val causeName = error.cause?.javaClass?.simpleName
                val posSec = ((player?.currentPosition ?: 0L) / 1000L).coerceAtLeast(0L)
                Log.w(
                    TAG,
                    "Media load error at ${posSec}s: ${error.javaClass.simpleName}" +
                        (if (causeName != null) "($causeName)" else "") +
                        (if (code != null) " http=$code" else "") +
                        " canceled=$wasCanceled",
                )
            }
            // Only surface terminal sidecar failures (wasCanceled == true once ProgressiveMediaPeriod
            // stops retrying and disables the text track); transient retries can still succeed.
            if (!wasCanceled) return
            if (mediaLoadData.trackType != C.TRACK_TYPE_TEXT &&
                mediaLoadData.trackType != C.TRACK_TYPE_UNKNOWN
            ) {
                return
            }
            val failedExtId = resolveFailedExternalSubtitleId(loadEventInfo, mediaLoadData) ?: return
            // Ignore stale load failures after the viewer turned subtitles off or picked another track.
            val currentTargetId = pendingSelectSubtitleId ?: activeExternalSubtitleId
            if (failedExtId != currentTargetId) return
            // Never the message: a leased sidecar URL (`?sync=`) is a capability.
            Log.w(TAG, "External subtitle $failedExtId failed to load (${error.javaClass.simpleName})")
            failedExternalSubtitleIds += failedExtId
            externalLoadErrorMessage = "Online subtitle failed to load"
            listener.onTracksUpdated(currentTrackCatalog())
            listener.onPlaybackChanged()
        }

        override fun onLoadCompleted(
            eventTime: AnalyticsListener.EventTime,
            loadEventInfo: LoadEventInfo,
            mediaLoadData: MediaLoadData,
        ) {
            if (mode != Mode.MEDIA || isHoldingMediaForFallback) return
            if (mediaLoadData.trackType != C.TRACK_TYPE_TEXT &&
                mediaLoadData.trackType != C.TRACK_TYPE_UNKNOWN
            ) {
                return
            }
            val loadedExtId = resolveFailedExternalSubtitleId(loadEventInfo, mediaLoadData) ?: return
            val clearedFailure = failedExternalSubtitleIds.remove(loadedExtId)
            val clearedBanner = loadedExtId == (pendingSelectSubtitleId ?: activeExternalSubtitleId) &&
                externalLoadErrorMessage.isNotEmpty()
            if (clearedBanner) externalLoadErrorMessage = ""
            if (clearedFailure || clearedBanner) {
                listener.onTracksUpdated(currentTrackCatalog())
                listener.onPlaybackChanged()
            }
            listener.onExternalSubtitleLoaded(loadedExtId)
        }
    }

    init {
        // RESIZE_MODE_FIT shrinks the frame toward its top-left; re-centre it in the box.
        videoFrame.addOnLayoutChangeListener { view, left, top, right, bottom, _, _, _, _ ->
            val box = stageBox ?: return@addOnLayoutChangeListener
            view.translationX = (box.width - (right - left)) / 2f
            view.translationY = (box.height - (bottom - top)) / 2f
        }
    }

    /** False, with nothing changed, when [PlaybackUrlGuard] refuses the URL. */
    fun playMedia(next: Session, startPositionSecs: Double): Boolean {
        val url = allowedUrl(next.url) ?: return false
        connectionHold = null
        stage(null)
        closeCurrentMedia()
        session = next
        mode = Mode.MEDIA
        videoAspect = 0f
        applyResizeMode()
        isHoldingMediaForFallback = false
        fallbackTitle = ""
        fallbackBadge = ""
        mediaReady = false
        telemetry.startItem()
        val inferredMime = MkvIgnitionController.inferContainerMimeType(url, next.releaseFilename)
        val requestedStartMs = (startPositionSecs * 1000).toLong().coerceAtLeast(0L)
        val effectiveStartMs = mkvIgnition.armSession(
            url = url,
            capsuleKey = MkvIgnitionController.buildCapsuleKey(next.infoHash, next.fileIdx, next.viewer),
            isMkv = inferredMime == MimeTypes.VIDEO_MATROSKA,
            startPositionMs = requestedStartMs,
            enableFastStart = true,
            brainResume = next.mkvResume,
        )
        prepare(url, mimeType = inferredMime, effectiveStartMs, muted = false)
        listener.onPlaybackChanged()
        return true
    }

    /**
     * Holds the active feature in place on its last decoded frame during a network/Brain outage
     * without closing the session, hiding the surface, or losing tracks/position.
     */
    fun holdMediaForRecovery(): Boolean {
        if (mode != Mode.MEDIA || session == null || isHoldingMediaForFallback) return false
        val p = player
        val existing = connectionHold
        val posMs = existing?.positionMs ?: (p?.currentPosition ?: 0L).coerceAtLeast(0L)
        val durMs = existing?.durationMs ?: p?.duration?.takeIf { it != C.TIME_UNSET && it > 0L } ?: 0L
        val wantPlay = existing?.playWhenReady ?: (switchResume != null || p?.playWhenReady != false)
        cancelSwitchResume()
        connectionHold = ConnectionHold(posMs, durMs, wantPlay)
        if (speechWindows != null) rescheduleSpeechTick()
        session?.watch?.interrupt()
        notifyDropDiscontinuity()
        listener.onPlaybackChanged()
        return true
    }

    /**
     * [holdMediaForRecovery] for a source that stopped advancing without an error: its loader is
     * stopped too, so a late burst of data cannot play behind the hold.
     */
    fun holdStalledMedia(): Boolean {
        if (!holdMediaForRecovery()) return false
        player?.stop()
        return true
    }

    /** The feature should be advancing: not paused, held, or silenced by another app's audio. */
    val isMeantToPlay: Boolean
        get() = mode == Mode.MEDIA && session != null && !isHoldingForRecovery && player?.let {
            it.playWhenReady && it.playbackSuppressionReason == Player.PLAYBACK_SUPPRESSION_REASON_NONE
        } == true

    /** Updates whether a held feature should auto-play or stay paused once connectivity returns. */
    fun setRecoveryPlayWhenReady(playWhenReady: Boolean) {
        val hold = connectionHold ?: return
        if (hold.playWhenReady == playWhenReady) return
        connectionHold = hold.copy(playWhenReady = playWhenReady)
        listener.onPlaybackChanged()
    }

    fun recoveryPlayWhenReady(): Boolean = connectionHold?.playWhenReady == true

    /** Drops recovery-hold state without closing playback (e.g. when yielding on handoff). */
    fun abandonRecoveryHold() {
        if (connectionHold == null) return
        connectionHold = null
        listener.onPlaybackChanged()
    }

    /** Re-prepares the held ExoPlayer item at its frozen position when the same URL is still valid. */
    fun resumeHeldMedia(): Boolean {
        val hold = connectionHold ?: return false
        val p = player ?: return false
        if (mode != Mode.MEDIA || session == null) {
            connectionHold = null
            return false
        }
        connectionHold = null
        notifyDropDiscontinuity()
        if (hold.positionMs > 0L) {
            p.setSeekParameters(SeekParameters.PREVIOUS_SYNC)
            p.seekTo(hold.positionMs)
        }
        p.playWhenReady = hold.playWhenReady
        p.prepare()
        if (speechWindows != null) rescheduleSpeechTick()
        listener.onPlaybackChanged()
        return true
    }

    /** Replaces the held item with a freshly resolved URL for the same candidate without flashing IDLE. */
    fun replaceHeldMedia(next: Session, startPositionSecs: Double, playWhenReady: Boolean): Boolean {
        val url = allowedUrl(next.url) ?: return false
        connectionHold = null
        val keepAudio = manualAudioOverride
        val keepAudioSig = manualAudioSignature
        val keepSubId = activeExternalSubtitleId
        val keepSubOverride = manualSubtitleOverride
        stage(null)
        session = next
        mode = Mode.MEDIA
        isHoldingMediaForFallback = false
        mediaReady = false
        telemetry.startItem()
        val inferredMime = MkvIgnitionController.inferContainerMimeType(url, next.releaseFilename)
        val requestedStartMs = (startPositionSecs * 1000).toLong().coerceAtLeast(0L)
        val effectiveStartMs = mkvIgnition.armSession(
            url = url,
            capsuleKey = MkvIgnitionController.buildCapsuleKey(next.infoHash, next.fileIdx, next.viewer),
            isMkv = inferredMime == MimeTypes.VIDEO_MATROSKA,
            startPositionMs = requestedStartMs,
            enableFastStart = true,
            brainResume = next.mkvResume,
        )
        prepare(url, mimeType = inferredMime, effectiveStartMs, muted = false)
        if (keepAudio && keepAudioSig != null) {
            manualAudioOverride = true
            manualAudioSignature = keepAudioSig
            reapplyManualAudioAfterMerge = true
        }
        if (keepSubOverride && keepSubId != null) {
            manualSubtitleOverride = true
            pendingSelectSubtitleId = keepSubId
        }
        player?.playWhenReady = playWhenReady
        listener.onPlaybackChanged()
        return true
    }

    /** Hands a held failure back to the normal source-fallback / error path (State D). */
    fun releaseRecoveryHoldForFallback(
        failedSession: Session?,
        errorCodeName: String,
        errorCode: Int,
        describedError: String = errorCodeName,
    ) {
        connectionHold = null
        if (mode != Mode.MEDIA) return
        telemetry.onError(describedError)
        logMediaState("playback_error", "error_code" to errorCodeName)
        if (listener.canFallbackFromMediaError()) {
            holdMediaForFallback()
            listener.onPlaybackError(Mode.MEDIA, errorCodeName, failedSession, errorCode)
            return
        }
        close(ended = false)
        listener.onPlaybackError(Mode.MEDIA, errorCodeName, failedSession, errorCode)
    }

    /** Whether the next item may open a Dolby Vision decoder (tests and diagnostics). */
    internal val currentAllowDolbyVision: Boolean get() = allowDolbyVision

    /**
     * Updates the effective Dolby Vision playback policy for the next [prepare], without tearing
     * down the player. The current item keeps the policy it was prepared with.
     */
    fun setSupportsDolbyVision(supported: Boolean) {
        allowDolbyVision = supported
    }

    /** Why [adoptNext] cannot take a successor into the live player right now, or null when it can. */
    internal fun adoptionBlocker(): SeamlessBinge.Blocker? {
        if (allowDolbyVision != itemPreparedAllowDolbyVision) {
            return SeamlessBinge.Blocker.VIDEO_POLICY_CHANGED
        }
        val p = player
        return SeamlessBinge.playerBlocker(
            modeIsMedia = mode == Mode.MEDIA,
            holdingForFallback = isHoldingMediaForFallback || isHoldingForRecovery,
            hasSession = session != null,
            playerState = p?.playbackState,
            hasPlayerError = p?.playerError != null,
            mediaItemCount = p?.mediaItemCount ?: 0,
            currentIsExpected = p != null && expectedMediaId != null && isExpectedItem(),
        )
    }

    /**
     * Seamless binge (Sol B4/B5): moves the SAME ExoPlayer onto [next] instead of
     * stop/clear/setMediaItem. One item-boundary transaction on the main looper: close the
     * outgoing session (its last position and [Listener.onMediaClosing], as [playMedia] does),
     * reset per-item state, register the successor's id, then append it, seek to its looked-up
     * index and prune the predecessor by id, leaving a one-item playlist.
     *
     * False, with nothing changed, when adoption is impossible ([adoptionBlocker], the URL guard,
     * or off the main looper); the caller then uses [playMedia]. If Media3 throws mid-way, the
     * captured target is retried once as a full prepare, and true is returned.
     */
    fun adoptNext(next: Session, startPositionSecs: Double): Boolean {
        if (Looper.myLooper() != Looper.getMainLooper()) return false
        if (adoptionBlocker() != null) return false
        val p = player ?: return false
        val url = allowedUrl(next.url) ?: return false
        val startMs = (startPositionSecs * 1000).toLong().coerceAtLeast(0L)
        stage(null)
        closeCurrentMedia()
        session = next
        isHoldingMediaForFallback = false
        fallbackTitle = ""
        fallbackBadge = ""
        mediaReady = false
        telemetry.startItem()
        bypassVolumeLevelingForCurrentItem = false
        syncAudioPipelineState()
        if (videoSurface.visibility != View.VISIBLE) videoSurface.visibility = View.VISIBLE
        val inferredMime = MkvIgnitionController.inferContainerMimeType(url, next.releaseFilename)
        mkvIgnition.armSession(
            url = url,
            capsuleKey = MkvIgnitionController.buildCapsuleKey(next.infoHash, next.fileIdx, next.viewer),
            isMkv = inferredMime == MimeTypes.VIDEO_MATROSKA,
        )
        resetItemTracking(url, mimeType = inferredMime, isTrailer = false)
        itemPreparedAllowDolbyVision = allowDolbyVision
        val nextId = nextMediaId()
        expectedMediaId = nextId
        try {
            // Track picks belong to the outgoing item; the successor starts from current defaults.
            p.trackSelectionParameters = applyPreferenceParams(
                p.trackSelectionParameters.buildUpon().clearOverrides(),
            ).build()
            p.setSeekParameters(if (startMs > 0L) SeekParameters.PREVIOUS_SYNC else SeekParameters.EXACT)
            p.volume = 1f
            p.addMediaItem(
                MediaItem.Builder()
                    .setMediaId(nextId)
                    .setUri(url)
                    .apply { if (inferredMime != null) setMimeType(inferredMime) }
                    .build(),
            )
            val index = SeamlessBinge.indexOfMediaId(mediaIds(p), nextId)
            check(index >= 0) { "adopted item missing from the playlist" }
            p.seekTo(index, startMs)
            for (i in SeamlessBinge.pruneIndices(mediaIds(p), nextId)) p.removeMediaItem(i)
            p.playWhenReady = true
            adoptedItems++
            logMediaState("playback_adopted")
        } catch (e: RuntimeException) {
            // Never the exception text: Media3 messages can echo the URI.
            Log.w(TAG, "Seamless adoption failed (${e.javaClass.simpleName}); restarting the player")
            prepare(url, mimeType = inferredMime, startMs, muted = false)
        }
        listener.onPlaybackChanged()
        return true
    }

    /**
     * Switches the active online subtitle between its Cue-Clock copy (`original = false`) and
     * its published timing (`original = true`), re-attaching it in place (position,
     * `playWhenReady` and audio choice kept) when it has a sync lease. True when re-attached.
     */
    fun setOriginalSubtitleTiming(original: Boolean, reattach: Boolean = true): Boolean {
        if (originalSubtitleTiming == original) return false
        originalSubtitleTiming = original
        if (original) clearTimedCaptions()
        if (!reattach || mode != Mode.MEDIA || isHoldingMediaForFallback || player == null) return false
        val activeId = activeExternalSubtitleId ?: return false
        val ext = externalSubtitles.firstOrNull { "ext:${it.id}" == activeId } ?: return false
        if (ext.syncId == null) return false
        // Tracks arrive again through onTracksChanged once the re-prepared item loads.
        attachExternalSubtitles(activateId = activeId)
        return true
    }

    /** The fetched online subtitle behind catalog id `ext:<id>`, if any. */
    fun externalTrack(catalogId: String): TrackCatalog.ExternalTrack? =
        externalSubtitles.firstOrNull { "ext:${it.id}" == catalogId }

    /**
     * Ignored while a feature is playing: a preview must never replace what is being watched.
     * False when nothing was started.
     */
    fun playTrailer(
        url: String,
        title: String,
        mimeType: String?,
        muted: Boolean,
        rect: TrailerRect? = null,
    ): Boolean {
        if (mode == Mode.MEDIA) return false
        val allowed = allowedUrl(url) ?: return false
        mode = Mode.TRAILER
        trailerTitle = title
        mkvIgnition.clearSession()
        stage(rect)
        prepare(allowed, mimeType, startPositionMs = 0, muted = muted)
        listener.onPlaybackChanged()
        return true
    }

    private fun allowedUrl(url: String): String? = PlaybackUrlGuard.sanitize(url, brainUrl()).also {
        // The URL itself can carry debrid tokens, so it is not logged.
        if (it == null) Log.w(TAG, "Refused to play a non-http or local-network URL")
    }

    fun stopTrailer() {
        stage(null)
        if (mode == Mode.TRAILER) close(ended = false)
    }

    fun setTrailerMuted(muted: Boolean) {
        val p = player ?: return
        if (mode != Mode.TRAILER) return
        // Audible trailers take audio focus and silent ones give it back.
        p.setAudioAttributes(movieAudio, /* handleAudioFocus = */ !muted)
        p.volume = if (muted) 0f else 1f
    }

    fun stop() {
        if (mode != Mode.IDLE) close(ended = false)
    }

    /** Picture › Fit / Fill for the feature; takes effect at once when it is fullscreen. */
    fun setVideoFill(fill: Boolean) {
        videoFill = fill
        applyResizeMode()
    }

    /** Whether the feature is zoomed right now (Fill, fullscreen, not a trailer). */
    val isVideoFilled: Boolean
        get() = videoFillEffective(videoFill, stageBox != null, mode)

    /**
     * ZOOM only for a fullscreen feature set to Fill; every trailer (boxed or fullscreen
     * dwell) and every boxed stage is FIT. Fullscreen never keeps a stale centring offset.
     */
    private fun applyResizeMode() {
        val fill = isVideoFilled
        val wanted = if (fill) AspectRatioFrameLayout.RESIZE_MODE_ZOOM else AspectRatioFrameLayout.RESIZE_MODE_FIT
        if (videoFrame.resizeMode != wanted) videoFrame.resizeMode = wanted
        if (stageBox == null) {
            videoFrame.translationX = 0f
            videoFrame.translationY = 0f
        }
        subtitles.setVideoFill(fill)
    }

    /** Called just before an actual window mode change, including restoring the UI mode. */
    fun onDisplayModeSwitchRequested(delaySecs: Int = 0) {
        val delayMs = frameRateDelay(delaySecs) * 1_000L
        val holdMs = maxOf(delayMs, RouteHoldingOutputProvider.HOLD_MS)
        // Playing or not: the next item may select its tracks while HDMI is still coming back.
        player?.let { audioSinkWrapper?.holdRoute(Handler(it.playbackLooper), holdMs) }
        if (mode == Mode.MEDIA && !isHoldingMediaForFallback) notifyDropDiscontinuity()
        if (!isMeantToPlay && switchResume == null) return
        ignoreNoisyUntilMs = SystemClock.elapsedRealtime() + holdMs
        if (delayMs == 0L) {
            resumeSwitchPause()
            return
        }
        val p = player ?: return
        cancelSwitchResume()
        // Install the timer before pause() so synchronous callbacks know who owns this pause.
        val resume = Runnable { if (player === p) resumeSwitchPause() }
        switchResume = resume
        mainHandler.postDelayed(resume, delayMs)
        p.pause()
    }

    private fun resumeSwitchPause() {
        if (switchResume == null) return
        cancelSwitchResume()
        val p = player ?: return
        if (mode == Mode.MEDIA && !isHoldingMediaForFallback && !isHoldingForRecovery &&
            p.playbackState != Player.STATE_ENDED && p.playerError == null
        ) p.play()
    }

    private fun cancelSwitchResume() {
        switchResume?.let { mainHandler.removeCallbacks(it) }
        switchResume = null
    }

    private fun onAudioBecomingNoisy() {
        if (SystemClock.elapsedRealtime() < ignoreNoisyUntilMs) {
            Log.i(TAG, "Ignoring noisy audio route during display mode switch")
            return
        }
        Log.i(TAG, "Pausing for noisy audio route")
        if (mode == Mode.MEDIA) pause() else player?.pause()
    }

    fun play() {
        cancelSwitchResume()
        if (mode != Mode.MEDIA || isHoldingMediaForFallback) return
        if (isHoldingForRecovery) {
            setRecoveryPlayWhenReady(true)
            return
        }
        player?.play()
    }

    fun pause() {
        cancelSwitchResume()
        ignoreNoisyUntilMs = 0L
        if (mode != Mode.MEDIA || isHoldingMediaForFallback) return
        if (isHoldingForRecovery) {
            setRecoveryPlayWhenReady(false)
            return
        }
        player?.pause()
    }

    fun toggle() {
        cancelSwitchResume()
        if (mode != Mode.MEDIA || isHoldingMediaForFallback) return
        if (isHoldingForRecovery) {
            setRecoveryPlayWhenReady(!recoveryPlayWhenReady())
            return
        }
        val p = player ?: return
        if (p.playWhenReady) ignoreNoisyUntilMs = 0L
        p.playWhenReady = !p.playWhenReady
    }

    fun seekTo(positionSecs: Double, exact: Boolean = true, closestSync: Boolean = false) {
        val p = player ?: return
        if (mode != Mode.MEDIA || isHoldingMediaForFallback || isHoldingForRecovery) return
        val params = when {
            closestSync -> SeekParameters.CLOSEST_SYNC
            exact -> SeekParameters.EXACT
            else -> SeekParameters.PREVIOUS_SYNC
        }
        p.setSeekParameters(params)
        var target = (positionSecs * 1000).toLong().coerceAtLeast(0)
        if (p.duration != C.TIME_UNSET) target = target.coerceAtMost(p.duration)
        val counters = p.videoDecoderCounters
        session?.dropRate?.onSeek(SystemClock.elapsedRealtime(), snapshotDroppedCount(counters), counters)
        p.seekTo(target)
        resumeSwitchPause()
        listener.onPlaybackChanged()
    }

    fun seekBy(deltaSecs: Double) {
        val p = player ?: return
        seekTo(p.currentPosition / 1000.0 + deltaSecs, exact = false)
    }

    /** Current track catalog snapshot for the Zig Projectionist Rail and Web Remote. */
    fun currentTrackCatalog(): TrackCatalog.BuiltCatalog {
        val tracks = if (mode == Mode.MEDIA) player?.currentTracks ?: Tracks.EMPTY else Tracks.EMPTY
        return buildTrackCatalog(tracks)
    }

    /** Updates external subtitle search state and optionally attaches & activates the top match. */
    fun updateExternalSubtitles(
        tracks: List<TrackCatalog.ExternalTrack>,
        status: String,
        message: String = "",
        autoActivate: Boolean = false,
    ) {
        if (mode != Mode.MEDIA || isHoldingMediaForFallback) return
        externalSubtitles = tracks
        externalStatus = status
        externalMessage = message
        if (autoActivate && !manualSubtitleOverride && tracks.isNotEmpty()) {
            val top = tracks.first()
            rankedSubtitle = null
            attachExternalSubtitles(activateId = "ext:${top.id}")
            return
        }
        listener.onTracksUpdated(currentTrackCatalog())
        listener.onPlaybackChanged()
    }

    /** Directly selects a subtitle track by catalog id (`"off"`, `"<group>:<idx>"`, or `"ext:<id>"`). */
    fun selectSubtitle(id: String): String? {
        val p = player?.takeIf { mode == Mode.MEDIA && !isHoldingMediaForFallback } ?: return null
        if (id == "off") {
            manualSubtitleOverride = true
            rankedSubtitle = null
            pendingSelectSubtitleId = null
            activeExternalSubtitleId = null
            externalLoadErrorMessage = ""
            resetSubtitlesForTrackSwitch()
            p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
                .clearOverridesOfType(C.TRACK_TYPE_TEXT)
                .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true)
                .build()
            listener.onTracksUpdated(currentTrackCatalog())
            listener.onPlaybackChanged()
            return "Subtitles off"
        }
        if (id.startsWith("ext:")) {
            manualSubtitleOverride = true
            rankedSubtitle = null
            // A Brain file attached before the last Translate toggle still has the old merge.
            val staleMerge = sidecarNeedsReattach(
                active = externalSubtitles.firstOrNull { "ext:${it.id}" == id },
                attachedWithOverlay = sidecarsAttachedWithOverlay,
                overlayEnabled = forcedOverlayEnabled,
            )
            val needsRetryAttach = failedExternalSubtitleIds.remove(id) or staleMerge
            externalLoadErrorMessage = ""
            if (!needsRetryAttach && applyTrackSelectionById(p.currentTracks, id)) {
                pendingSelectSubtitleId = null
                activeExternalSubtitleId = id
                val cat = currentTrackCatalog()
                listener.onTracksUpdated(cat)
                listener.onPlaybackChanged()
                return "Subtitles: ${cat.subtitleLabel}"
            }
            if (externalSubtitles.any { "ext:${it.id}" == id }) {
                attachExternalSubtitles(activateId = id)
                val chosen = externalSubtitles.firstOrNull { "ext:${it.id}" == id }
                return "Subtitles: ${chosen?.languageName ?: "Online"}"
            }
            return null
        }
        if (applyTrackSelectionById(p.currentTracks, id)) {
            manualSubtitleOverride = true
            rankedSubtitle = null
            pendingSelectSubtitleId = null
            activeExternalSubtitleId = null
            externalLoadErrorMessage = ""
            val cat = currentTrackCatalog()
            listener.onTracksUpdated(cat)
            listener.onPlaybackChanged()
            return "Subtitles: ${cat.subtitleLabel}"
        }
        return null
    }

    /** Directly selects an audio track by catalog id (`"<group>:<idx>"`). */
    fun selectAudio(id: String): String? {
        val p = player?.takeIf { mode == Mode.MEDIA && !isHoldingMediaForFallback } ?: return null
        val (gIdx, tIdx) = parseGroupTrackId(id) ?: return null
        val groups = p.currentTracks.groups
        if (gIdx !in groups.indices) return null
        val group = groups[gIdx]
        if (group.type != C.TRACK_TYPE_AUDIO || tIdx !in 0 until group.length || !group.isTrackSupported(tIdx)) {
            return null
        }
        manualAudioOverride = true
        reapplyManualAudioAfterMerge = false
        val fmt = group.getTrackFormat(tIdx)
        val ordinal = supportedTracksWithGroupIndex(p.currentTracks, C.TRACK_TYPE_AUDIO)
            .indexOfFirst { (sgIdx, _, stIdx) -> sgIdx == gIdx && stIdx == tIdx }
            .coerceAtLeast(0)
        manualAudioSignature = AudioTrackSignature(
            baseFormatId = if (hasMergedSubtitles) stripMergingPrefix(fmt.id) else fmt.id,
            language = fmt.language,
            sampleMimeType = fmt.sampleMimeType,
            channelCount = fmt.channelCount,
            label = fmt.label,
            ordinal = ordinal,
        )
        p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
            .setOverrideForType(TrackSelectionOverride(group.mediaTrackGroup, tIdx))
            .build()
        val cat = currentTrackCatalog()
        listener.onTracksUpdated(cat)
        listener.onPlaybackChanged()
        return "Audio: ${cat.audioLabel}"
    }

    /** Selects the next playable audio track and describes it, or null if there is no choice. */
    fun cycleAudio(): String? {
        val p = player?.takeIf { mode == Mode.MEDIA } ?: return null
        val cat = currentTrackCatalog()
        if (cat.audioTracks.size < 2) return null
        val current = cat.audioTracks.indexOfFirst { it.selected }
        val next = cat.audioTracks[(current + 1) % cat.audioTracks.size]
        return selectAudio(next.id)
    }

    /** Cycles sorted subtitle catalog: off -> track 1 -> ... -> track n -> off. */
    fun cycleSubtitle(): String? {
        val p = player?.takeIf { mode == Mode.MEDIA } ?: return null
        val cat = currentTrackCatalog()
        if (cat.subtitleTracks.isEmpty()) return "No subtitle tracks"
        val current = if (cat.textDisabled) -1 else cat.subtitleTracks.indexOfFirst { it.selected }
        val next = current + 1
        if (next >= cat.subtitleTracks.size) {
            return selectSubtitle("off")
        }
        return selectSubtitle(cat.subtitleTracks[next].id)
    }

    /**
     * What the feature is decoding, plus the last feature failure. The same instance comes
     * back until something changes. Main thread only.
     */
    fun currentTelemetry(): PlaybackTelemetry = telemetry.current()

    private fun observePlayback(p: Player) {
        if (mode != Mode.MEDIA || session == null || !isExpectedItem()) return
        val nowMs = SystemClock.elapsedRealtime()
        val playingVideo = videoVisible && p.isPlaying && !isHoldingMediaForFallback && !isHoldingForRecovery
        bufferTracker.observe(
            nowMs,
            ready = p.playbackState == Player.STATE_READY,
            playingVideo = playingVideo,
            waitingToPlay = p.playbackState == Player.STATE_BUFFERING && p.playWhenReady &&
                p.playbackSuppressionReason == Player.PLAYBACK_SUPPRESSION_REASON_NONE,
        )
        val counters = (p as? ExoPlayer)?.videoDecoderCounters
        session?.dropRate?.sample(
            nowMs = nowMs,
            playing = playingVideo,
            expected = expectedMediaId != null && isExpectedItem(),
            cumulativeDrops = snapshotDroppedCount(counters),
            counterToken = counters,
        )
    }

    private fun notifyDropDiscontinuity() {
        val counters = player?.videoDecoderCounters
        session?.dropRate?.onDiscontinuity(SystemClock.elapsedRealtime(), snapshotDroppedCount(counters), counters)
    }

    private fun snapshotDroppedCount(counters: androidx.media3.exoplayer.DecoderCounters?): Long? {
        if (counters == null) return null
        counters.ensureUpdated()
        return counters.droppedBufferCount.toLong()
    }

    fun currentBuffer(): PlaybackBuffer? {
        val p = player ?: return null
        if (mode != Mode.MEDIA || session == null || !isExpectedItem()) return null
        return bufferTracker.sample(
            SystemClock.elapsedRealtime(), p.currentPosition, p.bufferedPosition, p.duration, p.isLoading,
        )
    }

    val isBuffering: Boolean
        get() = player?.playbackState == Player.STATE_BUFFERING

    /** playWhenReady drives the pause UI. Media3 isPlaying also excludes
     * buffering and suppression, including waits after the first frame. */
    internal fun watchedForOutcome(nowMs: Long, current: Session?): Double? {
        if (current == null || current !== session || current.viewer?.guest == true) return null
        val p = player
        val playing = p?.isPlaying == true && mode == Mode.MEDIA && videoVisible &&
            !isHoldingMediaForFallback && !isHoldingForRecovery
        val expected = expectedMediaId != null && isExpectedItem()
        val counters = p?.videoDecoderCounters
        current.dropRate.sample(
            nowMs = nowMs,
            playing = playing,
            expected = expected,
            cumulativeDrops = snapshotDroppedCount(counters),
            counterToken = counters,
        )
        return current.watch.sample(
            nowMs, p?.currentPosition ?: 0L,
            playing = playing,
            expected = expected,
        )
    }

    /** Steady-state `drops_per_min` for [current], or null below the steady-state sample floor. */
    internal fun steadyDropsPerMin(current: Session?): Double? {
        if (current == null || current !== session || current.viewer?.guest == true) return null
        return current.dropRate.dropsPerMinute()
    }

    fun snapshot(): Snapshot {
        val p = player
        val hold = connectionHold
        if (mode == Mode.MEDIA && hold != null) {
            return Snapshot(
                mode = mode,
                paused = !hold.playWhenReady,
                positionSecs = hold.positionMs / 1000.0,
                durationSecs = hold.durationMs / 1000.0,
                title = session?.title ?: fallbackTitle,
                badge = session?.badge ?: fallbackBadge,
                session = session,
                videoVisible = videoVisible,
                seekable = true,
            )
        }
        val active = mode != Mode.IDLE && !isHoldingMediaForFallback && p != null
        val duration = if (active && p!!.duration != C.TIME_UNSET) p.duration / 1000.0 else 0.0
        return Snapshot(
            mode = mode,
            paused = active && !p!!.playWhenReady,
            positionSecs = if (active) p!!.currentPosition / 1000.0 else 0.0,
            durationSecs = duration,
            title = when (mode) {
                Mode.MEDIA -> session?.title ?: fallbackTitle
                Mode.TRAILER -> trailerTitle
                Mode.IDLE -> ""
            },
            badge = if (mode == Mode.MEDIA) session?.badge ?: fallbackBadge else "",
            session = session,
            videoVisible = videoVisible,
            // Unknown until the timeline loads; assume seekable rather than flicker the chip off.
            seekable = !active || p!!.duration == C.TIME_UNSET || p.isCurrentMediaItemSeekable,
        )
    }

    /** Frees decoders and buffers. The next play call builds a new player. */
    fun release() {
        noisyManager?.setEnabled(false)
        noisyManager = null
        clearTimedCaptions()
        stop()
        cueBridge?.dispose()
        cueBridge = null
        player?.run {
            removeListener(playerListener)
            removeAnalyticsListener(analyticsListener)
            release()
        }
        player = null
        audioSinkWrapper = null
    }

    /**
     * Memory pressure: frees a prewarmed or finished player; the next Play builds another. Any
     * open title (trailer or feature, playing, paused or held) is left alone.
     */
    fun releaseIdlePlayer() {
        if (mode == Mode.IDLE) release()
    }

    /** Permanent teardown on Activity destroy: releases the player and shuts down MKV executors. */
    fun shutdown() {
        release()
        if (mkvIgnitionDelegate.isInitialized()) {
            mkvIgnition.release()
        }
    }

    /** Updates audio/subtitle track preferences live and for future titles. */
    fun updateTrackPreferences(
        audioOutput: AudioOutput = this.audioOutput,
        volumeLeveling: Boolean = this.volumeLeveling,
        audioLang: AudioLanguagePref = this.audioLang,
        subtitleDefaultMode: SubtitleDefaultMode = this.subtitleDefaultMode,
        subtitleLang: SubtitleLanguagePref = this.subtitleLang,
    ) {
        val prevDownmixToStereo = this.audioOutput != AudioOutput.HDMI_EARC
        val nextDownmixToStereo = audioOutput != AudioOutput.HDMI_EARC
        val levelingChanged = volumeLeveling != this.volumeLeveling
        val audioPipelineChanged = levelingChanged || (volumeLeveling && nextDownmixToStereo != prevDownmixToStereo)
        val audioChanged = audioOutput != this.audioOutput || audioLang != this.audioLang
        val subChanged = subtitleDefaultMode != this.subtitleDefaultMode || subtitleLang != this.subtitleLang
        this.audioOutput = audioOutput
        this.volumeLeveling = volumeLeveling
        if (levelingChanged) bypassVolumeLevelingForCurrentItem = false
        syncAudioPipelineState()
        telemetry.audioOutput = audioOutput.wire
        this.audioLang = audioLang
        this.subtitleDefaultMode = subtitleDefaultMode
        this.subtitleLang = subtitleLang
        val p = player ?: return
        if (audioChanged || subChanged) {
            val builder = p.trackSelectionParameters.buildUpon()
            if (audioChanged) {
                builder.clearOverridesOfType(C.TRACK_TYPE_AUDIO)
                manualAudioOverride = false
                manualAudioSignature = null
                reapplyManualAudioAfterMerge = false
            }
            if (subChanged) {
                builder.clearOverridesOfType(C.TRACK_TYPE_TEXT)
                manualSubtitleOverride = false
                rankedSubtitle = null
                pendingSelectSubtitleId = null
                activeExternalSubtitleId = null
                externalLoadErrorMessage = ""
                resetSubtitlesForTrackSwitch()
            }
            // When media tracks are already loaded, let applyDefaultSubtitleSelection below apply
            // the atomic enable+override update so Media3 1.6 doesn't eagerly fetch an unselected sidecar.
            val deferSubDefault = subChanged && mode == Mode.MEDIA && tracksLoaded
            p.trackSelectionParameters = applyPreferenceParams(
                builder,
                isTrailer = mode == Mode.TRAILER,
                applySubtitleDefault = subChanged && !deferSubDefault,
            ).build()
        }
        if (mode == Mode.MEDIA && audioPipelineChanged) {
            p.currentMediaItem?.let { rebindForAudioPipelineChange(p, it) }
        }
        if (mode == Mode.MEDIA && tracksLoaded && (audioChanged || subChanged || audioPipelineChanged)) {
            if (audioChanged) applyDefaultAudioSelection(p.currentTracks)
            if (subChanged) applyDefaultSubtitleSelection(p.currentTracks)
            listener.onTracksUpdated(currentTrackCatalog())
            listener.onPlaybackChanged()
        }
    }

    private fun syncAudioPipelineState() {
        val levelingActive = volumeLeveling && !bypassVolumeLevelingForCurrentItem
        levelingProcessor.enabled = levelingActive
        levelingProcessor.downmixToStereo = audioOutput != AudioOutput.HDMI_EARC
        audioSinkWrapper?.preferPcmForLeveling = levelingActive
    }

    private fun retryWithoutVolumeLeveling(error: PlaybackException): Boolean {
        if (mode == Mode.IDLE || !volumeLeveling || bypassVolumeLevelingForCurrentItem) return false
        val p = player ?: return false
        val item = p.currentMediaItem ?: return false
        val retryableAudioError = when (error.errorCode) {
            PlaybackException.ERROR_CODE_AUDIO_TRACK_INIT_FAILED,
            PlaybackException.ERROR_CODE_AUDIO_TRACK_OFFLOAD_INIT_FAILED -> true
            PlaybackException.ERROR_CODE_DECODER_INIT_FAILED,
            PlaybackException.ERROR_CODE_DECODER_QUERY_FAILED,
            PlaybackException.ERROR_CODE_DECODING_FAILED,
            PlaybackException.ERROR_CODE_DECODING_FORMAT_EXCEEDS_CAPABILITIES,
            PlaybackException.ERROR_CODE_DECODING_FORMAT_UNSUPPORTED,
            PlaybackException.ERROR_CODE_DECODING_RESOURCES_RECLAIMED ->
                error is ExoPlaybackException && error.type == ExoPlaybackException.TYPE_RENDERER &&
                    error.rendererIndex in 0 until p.rendererCount &&
                    p.getRendererType(error.rendererIndex) == C.TRACK_TYPE_AUDIO
            else -> false
        }
        if (!retryableAudioError) return false

        bypassVolumeLevelingForCurrentItem = true
        syncAudioPipelineState()
        // Let the raw sink offer its normal passthrough and PCM paths for this item.
        Log.i(TAG, "Retrying current item with volume leveling bypassed")
        rebindForAudioPipelineChange(p, item)
        return true
    }

    private fun rebindForAudioPipelineChange(p: ExoPlayer, item: MediaItem) {
        val resumePosMs = p.currentPosition.coerceAtLeast(0L)
        val wasPlaying = p.playWhenReady
        // Release the old renderer configuration even if the new track has the same format.
        bufferTracker.reprepare(SystemClock.elapsedRealtime())
        notifyDropDiscontinuity()
        p.stop()
        p.setMediaItem(item, resumePosMs)
        p.prepare()
        p.playWhenReady = wasPlaying
    }

    private fun prepare(url: String, mimeType: String?, startPositionMs: Long, muted: Boolean) {
        Trace.beginSection("Velvet.playPrepare")
        try {
            bypassVolumeLevelingForCurrentItem = false
            syncAudioPipelineState()
            if (videoSurface.visibility != View.VISIBLE) {
                videoSurface.visibility = View.VISIBLE
            }
            val p = player ?: buildPlayer().also { player = it }
            val isTrailer = mode == Mode.TRAILER
            resetItemTracking(url, mimeType, isTrailer)
            itemPreparedAllowDolbyVision = allowDolbyVision
            val itemId = nextMediaId()
            expectedMediaId = itemId
            p.stop()
            p.clearMediaItems()
            // Track picks belong to the previous item; apply current audio & subtitle defaults.
            p.trackSelectionParameters = applyPreferenceParams(
                p.trackSelectionParameters.buildUpon().clearOverrides(),
                isTrailer = isTrailer,
            ).build()
            // A silent preview must not take audio focus from whatever else is playing.
            p.setAudioAttributes(movieAudio, /* handleAudioFocus = */ !muted)
            p.setSeekParameters(if (!isTrailer && startPositionMs > 0L) SeekParameters.PREVIOUS_SYNC else SeekParameters.EXACT)
            p.volume = if (muted) 0f else 1f
            val item = MediaItem.Builder()
                .setMediaId(itemId)
                .setUri(url)
                .apply { if (mimeType != null) setMimeType(mimeType) }
                .build()
            p.setMediaItem(item, startPositionMs)
            ignitionLoadControl?.resetForNewItem()
            p.prepare()
            p.playWhenReady = true
        } finally {
            Trace.endSection()
        }
    }

    /**
     * The item a rendered frame belongs to, from the event's own timeline and window (null when
     * the window is not in it, as for a period already pruned from the playlist). Never
     * [Player.getCurrentMediaItem], which moves on the app thread before the playback thread
     * has finished switching.
     */
    private fun frameMediaId(eventTime: AnalyticsListener.EventTime): String? {
        val timeline = eventTime.timeline
        val index = eventTime.windowIndex
        if (index !in 0 until timeline.windowCount) return null
        return timeline.getWindow(index, Timeline.Window()).mediaItem.mediaId
    }

    /**
     * The item's first rendered frame. It counts only when Media3 attributes it to this item
     * ([frameMediaId] equals the registered id) and stamped it ([renderTimeMs], taken on the
     * playback thread when the frame is released) after the item began. A frame from the
     * outgoing episode, even one delivered after the player switched, must not reveal the
     * successor, report its outcome or mark it ready (Sol P1).
     */
    private fun onFirstFrame(frameMediaId: String?, renderTimeMs: Long) {
        if (isHoldingMediaForFallback || !isExpectedItem() || renderTimeMs < itemStartedAtMs) return
        val wanted = expectedMediaId
        if (wanted != null && frameMediaId != wanted) return
        videoVisible = true
        if (mode == Mode.MEDIA) {
            val counters = player?.videoDecoderCounters
            session?.dropRate?.onFirstFrame(SystemClock.elapsedRealtime(), snapshotDroppedCount(counters), counters)
        }
        player?.let(::observePlayback)
        // An adopted successor can go READY -> READY with no state callback (Sol B5).
        if (player?.playbackState == Player.STATE_READY) markMediaReadyIfCurrent()
        if (mode == Mode.MEDIA && !firstFrameNotifiedForItem) {
            firstFrameNotifiedForItem = true
            ignitionLoadControl?.onFirstFrameRendered()
            mkvIgnition.onFirstFrameRendered()
            val nowMs = SystemClock.elapsedRealtime()
            val prepareToFrameMs = (nowMs - itemStartedAtMs).coerceAtLeast(0L)
            // -1 for a stage not reached yet. Frame 0 can show before the player is ready.
            fun stageMs(at: Long): Long = if (at >= itemStartedAtMs) (at - itemStartedAtMs).coerceAtLeast(0L) else -1L
            val prepareToReadyMs = stageMs(mediaReadyAtMs)
            val src = if (currentMediaUrl?.contains("/api/v1/streams/lan/") == true) "lan" else "cdn"
            val stageSummary = "src=$src " +
                "load=${stageMs(firstLoadStartAtMs)}ms " +
                "tracks=${stageMs(tracksReadyAtMs)}ms " +
                "vdec=${stageMs(videoCodecInitAtMs)}ms " +
                "adec=${stageMs(audioCodecInitAtMs)}ms " +
                "overrides=$trackOverrideWrites " +
                mkvIgnition.currentSummary()
            listener.onFirstFrameRendered(prepareToReadyMs, prepareToFrameMs, stageSummary)
        }
        listener.onPlaybackChanged()
    }

    private fun publishFrameRate(fps: Float) {
        if (mediaFrameRate == fps) return
        mediaFrameRate = fps
        listener.onPlaybackChanged()
    }

    private fun startFrameRateProbe() {
        val p = player ?: return
        // Only the playback thread touches the estimator. Replacing the listener invalidates
        // a result already queued on the main looper before a seek, format change or close.
        val probe = object : VideoFrameMetadataListener {
            private val estimator = PresentationFrameRate()

            override fun onVideoFrameAboutToBeRendered(
                presentationTimeUs: Long,
                releaseTimeNs: Long,
                format: Format,
                mediaFormat: android.media.MediaFormat?,
            ) {
                val fps = estimator.sample(presentationTimeUs) ?: return
                mainHandler.post {
                    if (frameRateProbe === this && isExpectedItem()) publishFrameRate(fps)
                }
            }
        }
        frameRateProbe = probe
        p.setVideoFrameMetadataListener(probe)
    }

    private fun stopFrameRateProbe() {
        frameRateProbe?.let { player?.clearVideoFrameMetadataListener(it) }
        frameRateProbe = null
    }

    private fun resetCadence() {
        cancelSwitchResume()
        ignoreNoisyUntilMs = 0L
        stopFrameRateProbe()
        mediaFrameRate = 0f
    }

    /** Per-item track, subtitle and frame state, shared by [prepare] and [adoptNext]. */
    private fun resetItemTracking(url: String, mimeType: String?, isTrailer: Boolean) {
        clearTimedCaptions()
        bufferTracker = PlaybackBufferTracker()
        itemStartedAtMs = SystemClock.elapsedRealtime()
        mediaReadyAtMs = 0L
        session?.watch?.reset()
        session?.dropRate?.reset()
        firstFrameNotifiedForItem = false
        firstLoadStartAtMs = 0L
        tracksReadyAtMs = 0L
        videoCodecInitAtMs = 0L
        audioCodecInitAtMs = 0L
        trackOverrideWrites = 0
        videoUnsupportedReportedForItem = false
        videoVisible = false
        resetCadence()
        lastVideoWidth = 0
        lastVideoHeight = 0
        tracksLoaded = false
        manualAudioOverride = false
        manualAudioSignature = null
        reapplyManualAudioAfterMerge = false
        hasMergedSubtitles = false
        manualSubtitleOverride = false
        rankedSubtitle = null
        pendingSelectSubtitleId = null
        activeExternalSubtitleId = null
        failedExternalSubtitleIds.clear()
        brainMergedExternalIds.clear()
        sidecarsAttachedWithOverlay = null
        lastPublishedPrimaryStream = null
        stalePrimaryStreamGate = null
        lastCompanionStreamActive = false
        lastDualSnapshot = null
        overlayMerger.reset()
        externalSubtitles = emptyList()
        externalStatus = if (!isTrailer && session?.context != null) "idle" else "unavailable"
        externalMessage = ""
        externalLoadErrorMessage = ""
        originalSubtitleTiming = false
        currentMediaUrl = if (isTrailer) null else url
        currentMediaMimeType = if (isTrailer) null else mimeType
        subtitles.resetTrack()
    }

    private fun nextMediaId(): String = "velvet-item-${++itemSerial}"

    private fun mediaIds(p: ExoPlayer): List<String?> = (0 until p.mediaItemCount).map { p.getMediaItemAt(it).mediaId }

    /** True when the player's current item is the one the session registered (or nothing is registered). */
    private fun isExpectedItem(): Boolean {
        val wanted = expectedMediaId ?: return true
        return player?.currentMediaItem?.mediaId == wanted
    }

    /** The feature's first READY, attributed to its own item exactly once. */
    private fun markMediaReadyIfCurrent() {
        if (mode != Mode.MEDIA || mediaReady || !isExpectedItem()) return
        mediaReady = true
        mediaReadyAtMs = SystemClock.elapsedRealtime()
        telemetry.onPlayingCleanly()
        logMediaState("playback_started")
    }

    /**
     * Attaches external sidecar subtitles to the active `MediaItem` via `SubtitleConfiguration`
     * while preserving exact playback position, `playWhenReady`, and active audio override.
     * Media3 1.6 loads sidecars lazily (with text kept disabled across `prepare()`), so unselected
     * tracks are not fetched and switching between online tracks avoids re-preparing playback.
     */
    private fun attachExternalSubtitles(activateId: String) {
        val p = player?.takeIf { mode == Mode.MEDIA } ?: return
        val url = currentMediaUrl ?: return
        sidecarsAttachedWithOverlay = forcedOverlayEnabled
        val configs = externalSubtitles.mapNotNull { ext ->
            val companionAuto = forcedOverlayEnabled && sidecarUrlFollowsOverlay(ext)
            markBrainMerged(ext)
            // Cue-Clock copy unless the viewer chose original timing; the URL is never logged.
            val sidecar = SubtitleSync.sidecarUrl(ext.url, ext.syncId, originalSubtitleTiming, companionAuto)
            val allowed = allowedUrl(sidecar) ?: return@mapNotNull null
            MediaItem.SubtitleConfiguration.Builder(Uri.parse(allowed))
                .setId("ext:${ext.id}")
                .setMimeType(ext.mimeType)
                .setLanguage(ext.language)
                .setLabel(ext.label)
                .setSelectionFlags(if (ext.forced) C.SELECTION_FLAG_FORCED else 0)
                .setRoleFlags(if (ext.hearingImpaired) C.ROLE_FLAG_DESCRIBES_MUSIC_AND_SOUND else 0)
                .build()
        }
        if (configs.isEmpty()) return

        val resumePosMs = p.currentPosition.coerceAtLeast(0L)
        val wasPlaying = p.playWhenReady
        // Stop the unmerged period before changing track parameters so ExoPlayer cannot fire a
        // stale pre-merge onTracksChanged that would consume reapplyManualAudioAfterMerge or
        // pendingSelectSubtitleId against the outgoing TrackGroups.
        bufferTracker.reprepare(SystemClock.elapsedRealtime())
        notifyDropDiscontinuity()
        p.stop()
        // MergingMediaPeriod prefixes primary audio TrackGroup IDs with "0:", invalidating any
        // prior TrackSelectionOverride keyed to the unmerged group; re-apply it once merged tracks load.
        hasMergedSubtitles = true
        reapplyManualAudioAfterMerge = manualAudioOverride && manualAudioSignature != null
        pendingSelectSubtitleId = activateId
        activeExternalSubtitleId = activateId
        failedExternalSubtitleIds.clear()
        externalLoadErrorMessage = ""
        resetSubtitlesForTrackSwitch()

        // Same registered id: after a seamless adoption this replaces the one-item playlist with
        // the CURRENT item (never a pruned predecessor), and the listener keeps attributing it.
        val itemId = expectedMediaId ?: nextMediaId().also { expectedMediaId = it }
        val item = MediaItem.Builder()
            .setMediaId(itemId)
            .setUri(url)
            .apply { currentMediaMimeType?.let { setMimeType(it) } }
            .setSubtitleConfigurations(configs)
            .build()
        // Keep text disabled across prepare() so Media3 1.6 lazy loading never eagerly downloads an
        // unselected sidecar before onTracksChanged applies pendingSelectSubtitleId.
        val paramsBuilder = p.trackSelectionParameters.buildUpon()
            .clearOverridesOfType(C.TRACK_TYPE_TEXT)
            .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true)
        if (reapplyManualAudioAfterMerge) {
            paramsBuilder.clearOverridesOfType(C.TRACK_TYPE_AUDIO)
        }
        p.trackSelectionParameters = paramsBuilder.build()
        p.setMediaItem(item, resumePosMs)
        p.prepare()
        p.playWhenReady = wasPlaying
    }

    private fun trackDefaults(isTrailer: Boolean = false) = PlaybackTrackDefaults(
        if (isTrailer) null else session?.context,
        audioLang,
        subtitleLang,
        Locale.getDefault().language,
    )

    private fun applyPreferenceParams(
        builder: androidx.media3.common.TrackSelectionParameters.Builder,
        isTrailer: Boolean = false,
        applySubtitleDefault: Boolean = true,
    ): androidx.media3.common.TrackSelectionParameters.Builder {
        val defaults = trackDefaults(isTrailer)
        if (defaults.preserveContainerDefault) {
            builder.setPreferredAudioMimeTypes()
        } else {
            builder.setPreferredAudioMimeTypes(*audioOutput.preferredAudioMimeTypes.toTypedArray())
        }
        // Always disable text for trailers (prevents captions over Browse UI) and start disabled
        // for FORCED_ONLY until `onTracksChanged` selects a verified matching forced track.
        val disableText = isTrailer ||
            subtitleDefaultMode == SubtitleDefaultMode.OFF ||
            subtitleDefaultMode == SubtitleDefaultMode.FORCED_ONLY
        builder
            .setPreferredAudioLanguages(*defaults.audio.toTypedArray())
            .setPreferredTextLanguages(*defaults.subtitles.toTypedArray())
        if (applySubtitleDefault) builder.setTrackTypeDisabled(C.TRACK_TYPE_TEXT, disableText)
        return builder
    }

    private fun applyDefaultAudioSelection(
        tracks: Tracks,
        batchBuilder: androidx.media3.common.TrackSelectionParameters.Builder? = null,
    ): Boolean {
        val p = player ?: return false
        val supported = supportedTracksWithGroupIndex(tracks, C.TRACK_TYPE_AUDIO)
        if (supported.isEmpty()) return false
        val inputs = supported.mapIndexed { idx, (gIdx, group, tIdx) ->
            toAudioInput(gIdx, group, tIdx, idx + 1)
        }
        val chosenIdx = trackDefaults().pickAudio(inputs, audioOutput) ?: return false
        val (_, group, tIdx) = supported[chosenIdx]
        if (!group.isTrackSelected(tIdx)) {
            val override = TrackSelectionOverride(group.mediaTrackGroup, tIdx)
            if (batchBuilder != null) {
                batchBuilder.setOverrideForType(override)
                return true
            }
            p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
                .setOverrideForType(override)
                .build()
            return true
        }
        return false
    }

    private fun reapplyManualAudioSelection(
        tracks: Tracks,
        batchBuilder: androidx.media3.common.TrackSelectionParameters.Builder? = null,
    ): Boolean {
        val p = player ?: return false
        val sig = manualAudioSignature ?: run {
            reapplyManualAudioAfterMerge = false
            return false
        }
        val supported = supportedTracksWithGroupIndex(tracks, C.TRACK_TYPE_AUDIO)
        if (supported.isEmpty()) return false
        reapplyManualAudioAfterMerge = false
        val match = supported.firstOrNull { (_, group, tIdx) ->
            val fmt = group.getTrackFormat(tIdx)
            val normalizedId = if (hasMergedSubtitles) stripMergingPrefix(fmt.id) else fmt.id
            sig.baseFormatId != null &&
                normalizedId == sig.baseFormatId &&
                fmt.sampleMimeType == sig.sampleMimeType &&
                fmt.channelCount == sig.channelCount &&
                fmt.language == sig.language
        } ?: supported.firstOrNull { (_, group, tIdx) ->
            val fmt = group.getTrackFormat(tIdx)
            fmt.language == sig.language &&
                fmt.sampleMimeType == sig.sampleMimeType &&
                fmt.channelCount == sig.channelCount &&
                fmt.label == sig.label
        } ?: supported.getOrNull(sig.ordinal) ?: return false
        val (_, group, tIdx) = match
        // Always write the explicit override: attachExternalSubtitles cleared the prior group
        // override, so skipping when Media3 happened to auto-pick this track would leave it unlocked.
        val override = TrackSelectionOverride(group.mediaTrackGroup, tIdx)
        if (batchBuilder != null) {
            batchBuilder.setOverrideForType(override)
            return true
        }
        p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
            .setOverrideForType(override)
            .build()
        return true
    }

    private fun resolveFailedExternalSubtitleId(
        loadEventInfo: LoadEventInfo,
        mediaLoadData: MediaLoadData,
    ): String? {
        extractExternalTrackId(mediaLoadData.trackFormat?.id)?.let { return it }
        val configs = player?.currentMediaItem?.localConfiguration?.subtitleConfigurations
        if (!configs.isNullOrEmpty()) {
            val reqUri = loadEventInfo.dataSpec.uri
            val resolvedUri = loadEventInfo.uri
            fun Uri.withoutQuery(): String = buildUpon().clearQuery().build().toString()
            val reqBase = reqUri.withoutQuery()
            val resBase = resolvedUri.withoutQuery()
            val matched = configs.firstOrNull { cfg ->
                cfg.uri == reqUri || cfg.uri == resolvedUri ||
                    cfg.uri.withoutQuery() == reqBase || cfg.uri.withoutQuery() == resBase
            }
            if (matched != null) {
                return extractExternalTrackId(matched.id)
            }
        }
        return null
    }

    private fun applyDefaultSubtitleSelection(
        tracks: Tracks,
        batchBuilder: androidx.media3.common.TrackSelectionParameters.Builder? = null,
    ): Boolean {
        val p = player ?: return false
        if (subtitleDefaultMode == SubtitleDefaultMode.OFF) {
            activeExternalSubtitleId = null
            externalLoadErrorMessage = ""
            if (C.TRACK_TYPE_TEXT !in p.trackSelectionParameters.disabledTrackTypes) {
                resetSubtitlesForTrackSwitch()
                if (batchBuilder != null) {
                    batchBuilder
                        .clearOverridesOfType(C.TRACK_TYPE_TEXT)
                        .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true)
                    return true
                }
                p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
                    .clearOverridesOfType(C.TRACK_TYPE_TEXT)
                    .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true)
                    .build()
                return true
            }
            return false
        }

        val supported = supportedTracksWithGroupIndex(tracks, C.TRACK_TYPE_TEXT)
        val inputs = supported.mapIndexed { idx, (gIdx, group, tIdx) ->
            toSubtitleInput(gIdx, group, tIdx, idx + 1)
        }
        val selectedAudio = tracks.groups.asSequence()
            .filter { it.type == C.TRACK_TYPE_AUDIO }
            .flatMap { group ->
                (0 until group.length).asSequence()
                    .filter { group.isTrackSelected(it) }
                    .map { group.getTrackFormat(it) }
            }
            .mapNotNull { fmt -> TrackCatalog.effectiveLanguage(fmt.language, fmt.label) }
            .firstOrNull()
        val chosenIdx = trackDefaults().pickSubtitle(inputs, subtitleDefaultMode, selectedAudio)

        if (chosenIdx == null) {
            activeExternalSubtitleId = null
            externalLoadErrorMessage = ""
            // Never fall back to a wrong-language forced track; for ON with only non-preferred tracks,
            // keep text off if external subtitles haven't arrived yet (avoiding unrequested foreign subs).
            if (C.TRACK_TYPE_TEXT !in p.trackSelectionParameters.disabledTrackTypes) {
                resetSubtitlesForTrackSwitch()
                val params = (batchBuilder ?: p.trackSelectionParameters.buildUpon())
                    .clearOverridesOfType(C.TRACK_TYPE_TEXT)
                    .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true)
                if (batchBuilder == null) p.trackSelectionParameters = params.build()
                return true
            }
            return false
        }

        val (_, group, tIdx) = supported[chosenIdx]
        val fmt = group.getTrackFormat(tIdx)
        val chosenExtId = extractExternalTrackId(fmt.id)
        if (activeExternalSubtitleId != chosenExtId) {
            externalLoadErrorMessage = ""
        }
        activeExternalSubtitleId = chosenExtId
        val textDisabled = C.TRACK_TYPE_TEXT in p.trackSelectionParameters.disabledTrackTypes
        if (textDisabled || !group.isTrackSelected(tIdx)) {
            resetSubtitlesForTrackSwitch()
            subtitles.setTrackIsSsa(TrackCatalog.subtitleFormat(fmt.sampleMimeType, fmt.codecs).first == "ASS")
            subtitles.setTrackIsForced(isForcedSubtitleFormat(fmt))
            val params = (batchBuilder ?: p.trackSelectionParameters.buildUpon())
                .clearOverridesOfType(C.TRACK_TYPE_TEXT)
                .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, false)
                .setOverrideForType(TrackSelectionOverride(group.mediaTrackGroup, tIdx))
            if (batchBuilder == null) p.trackSelectionParameters = params.build()
            return true
        }
        return false
    }

    private fun applyTrackSelectionById(
        tracks: Tracks,
        id: String,
        batchBuilder: androidx.media3.common.TrackSelectionParameters.Builder? = null,
    ): Boolean {
        val p = player ?: return false
        val target: Pair<Tracks.Group, Int>? = if (id.startsWith("ext:")) {
            tracks.groups
                .filter { it.type == C.TRACK_TYPE_TEXT }
                .firstNotNullOfOrNull { group ->
                    (0 until group.length)
                        .firstOrNull {
                            group.isTrackSupported(it) &&
                                extractExternalTrackId(group.getTrackFormat(it).id) == id
                        }
                        ?.let { group to it }
                }
        } else {
            parseGroupTrackId(id)?.let { (gIdx, tIdx) ->
                val group = tracks.groups.getOrNull(gIdx)
                if (group != null && group.type == C.TRACK_TYPE_TEXT &&
                    tIdx in 0 until group.length && group.isTrackSupported(tIdx)
                ) {
                    group to tIdx
                } else {
                    null
                }
            }
        }
        val (group, tIdx) = target ?: return false
        resetSubtitlesForTrackSwitch()
        val fmt = group.getTrackFormat(tIdx)
        subtitles.setTrackIsSsa(TrackCatalog.subtitleFormat(fmt.sampleMimeType, fmt.codecs).first == "ASS")
        subtitles.setTrackIsForced(isForcedSubtitleFormat(fmt))
        val params = (batchBuilder ?: p.trackSelectionParameters.buildUpon())
            .clearOverridesOfType(C.TRACK_TYPE_TEXT)
            .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, false)
            .setOverrideForType(TrackSelectionOverride(group.mediaTrackGroup, tIdx))
        if (batchBuilder == null) p.trackSelectionParameters = params.build()
        return true
    }

    private fun isForcedSubtitleFormat(fmt: androidx.media3.common.Format): Boolean {
        val extId = extractExternalTrackId(fmt.id)
        if (extId != null) {
            externalSubtitles.firstOrNull { "ext:${it.id}" == extId }?.let { return it.forced }
        }
        return TrackCatalog.isForcedTrack(
            forcedFlag = (fmt.selectionFlags and C.SELECTION_FLAG_FORCED) != 0,
            rawLabel = fmt.label,
        )
    }

    private fun resetSubtitlesForTrackSwitch() {
        clearTimedCaptions()
        stalePrimaryStreamGate = lastPublishedPrimaryStream
        lastDualSnapshot = null
        overlayMerger.reset()
        subtitles.resetTrack()
    }

    /**
     * Settings › Translate foreign dialogue. Enables or disables the automatic Forced + Full
     * companion overlay. Turning it off clears a visible companion cue at once (even while
     * paused) and keeps the primary cue. Only when the sidecar actually showing is a Brain
     * file is it re-attached, so its `?companion=auto` merge follows the change now; any other
     * track (embedded captions, a plain online file, a forced track) keeps playing untouched,
     * and an unselected Brain file picks up the change when it is next chosen.
     */
    fun setForcedOverlayEnabled(enabled: Boolean) {
        if (forcedOverlayEnabled == enabled) return
        forcedOverlayEnabled = enabled
        companionSelector?.setCompanionEnabled(enabled)
        if (!enabled) {
            overlayMerger.reset()
        }
        // Repaint from the last snapshot: the companion lines drop (or return) without
        // waiting for the next cue event, which never comes while paused.
        lastDualSnapshot?.let { handleDualCueSnapshot(it) }
        if (speechWindows != null) {
            speechRepaint = true
            rescheduleSpeechTick()
        }
        // The companion selector reads this set; it never needs a re-prepare.
        externalSubtitles.forEach(::markBrainMerged)
        if (mode == Mode.MEDIA && !isHoldingMediaForFallback) {
            val activeId = activeExternalSubtitleId
            if (activeId != null && activeSidecarFollowsOverlay(activeId)) {
                // Preserves position, play/pause and the manual audio override.
                attachExternalSubtitles(activeId)
            }
            listener.onTracksUpdated(currentTrackCatalog())
            listener.onPlaybackChanged()
        }
    }

    /**
     * True only when the sidecar now attached and selected ([activeId]) was loaded with the
     * other overlay setting, so its URL must change. Unselected tracks are never considered:
     * re-preparing for them would only rebuffer and clear the captions on screen.
     */
    private fun activeSidecarFollowsOverlay(activeId: String): Boolean = sidecarNeedsReattach(
        active = externalSubtitles.firstOrNull { "ext:${it.id}" == activeId },
        attachedWithOverlay = sidecarsAttachedWithOverlay,
        overlayEnabled = forcedOverlayEnabled,
    )

    /** Full tracks with a compatible online forced companion count as merged while Translate is on. */
    private fun markBrainMerged(ext: TrackCatalog.ExternalTrack) {
        val merged = forcedOverlayEnabled && !ext.forced &&
            externalSubtitles.any { other ->
                other.id != ext.id && other.forced && CompanionPolicy.languagesCompatible(ext.language, other.language)
            }
        if (merged) brainMergedExternalIds += "ext:${ext.id}" else brainMergedExternalIds -= "ext:${ext.id}"
    }

    private var speechWindows: TimedCaptionWindows? = null
    private var speechVisible = false
    private var speechReady: ((Boolean) -> Unit)? = null

    /** The timed and companion cues last painted, so an unchanged line is never laid out again. */
    private var speechPainted: Pair<List<Cue>, List<Cue>>? = null
    private var speechRepaint = false
    private val speechTick = object : Runnable {
        override fun run() {
            val windows = speechWindows ?: return
            val p = player ?: return
            if (mode != Mode.MEDIA || isHoldingMediaForFallback) return
            val pos = captionPositionMs(p.currentPosition, audioDelayMs)
            val duration = p.duration
            windows.update(pos, duration)
            val timed = windows.at(pos)
            if (timed != null && stageBox == null) {
                val extra = if (forcedOverlayEnabled) lastDualSnapshot?.companionCues.orEmpty() else emptyList()
                val cues = timed to extra
                if (speechRepaint || cues != speechPainted) {
                    speechPainted = cues
                    speechRepaint = false
                    subtitles.setTrackIsSsa(false)
                    subtitles.setCues(overlayMerger.merge(timed, extra, pos))
                }
            } else if (speechPainted != null) {
                speechPainted = null
                lastDualSnapshot?.let(::handleDualCueSnapshot) ?: subtitles.setCues(emptyList())
            }
            if (speechVisible != (timed != null)) {
                speechVisible = timed != null
                speechReady?.invoke(speechVisible)
            }
            if (windows === speechWindows) scheduleNextSpeechTick(windows, p, pos, duration)
        }
    }

    private fun rescheduleSpeechTick() {
        mainHandler.removeCallbacks(speechTick)
        if (speechWindows != null) mainHandler.post(speechTick)
    }

    private fun scheduleNextSpeechTick(
        windows: TimedCaptionWindows,
        p: ExoPlayer,
        posMs: Long,
        durationMs: Long,
    ) {
        mainHandler.removeCallbacks(speechTick)
        if (windows !== speechWindows || mode != Mode.MEDIA || isHoldingMediaForFallback) return
        val advancing = p.isPlaying && !isHoldingForRecovery
        val delayMs = windows.nextWakeDelayMs(
            positionMs = posMs,
            durationMs = durationMs,
            isPlaying = advancing,
            playbackSpeed = p.playbackParameters.speed,
        ) ?: return
        mainHandler.postDelayed(speechTick, delayMs)
    }

    internal fun useTimedCaptions(
        loader: (Long, (Result<SpeechCaptions>) -> Unit) -> Unit,
        ready: (Boolean) -> Unit,
    ) {
        clearTimedCaptions()
        lateinit var windows: TimedCaptionWindows
        windows = TimedCaptionWindows(
            onUpdated = {
                if (windows === speechWindows) rescheduleSpeechTick()
            },
            load = loader,
        )
        speechWindows = windows
        speechReady = ready
        rescheduleSpeechTick()
    }

    internal fun clearTimedCaptions() {
        mainHandler.removeCallbacks(speechTick)
        speechWindows = null
        speechReady = null
        speechVisible = false
        if (speechPainted != null) {
            speechPainted = null
            overlayMerger.reset()
            lastDualSnapshot?.let(::handleDualCueSnapshot) ?: subtitles.setCues(emptyList())
        }
    }

    internal fun selectedAudioOrdinal(): Int? {
        return audioOrdinal(player?.currentTracks ?: return null)
    }

    private fun audioOrdinal(tracks: Tracks): Int? {
        var ordinal = 0
        for (group in tracks.groups) if (group.type == C.TRACK_TYPE_AUDIO) {
            for (i in 0 until group.length) {
                if (group.isTrackSelected(i)) return ordinal
                ordinal++
            }
        }
        return null
    }

    internal fun subtitleNumber(id: String): Int? {
        val (g, t) = parseGroupTrackId(id) ?: return null
        val group = player?.currentTracks?.groups?.getOrNull(g) ?: return null
        if (t !in 0 until group.length) return null
        return stripMergingPrefix(group.getTrackFormat(t).id)?.toIntOrNull()
    }

    internal fun refreshTimingLeases(results: List<TrackCatalog.ExternalTrack>) {
        externalSubtitles = externalSubtitles.map { ext ->
            val match = results.firstOrNull { it.id == ext.id && it.url == ext.url }
            ext.copy(syncId = match?.syncId)
        }
        listener.onTracksUpdated(currentTrackCatalog())
    }

    internal fun preferRankedSubtitle(id: String): Boolean {
        val p = player ?: return false
        if (manualSubtitleOverride || originalSubtitleTiming || externalTrack(id) == null) return false
        if (!applyTrackSelectionById(p.currentTracks, id)) return false
        activeExternalSubtitleId = id
        rankedSubtitle = id to selectedAudioOrdinal()
        listener.onTracksUpdated(currentTrackCatalog())
        return true
    }

    /**
     * Keeps the ranked subtitle through track updates on the soundtrack it was ranked for, where
     * the default would pick another. Null once the default is to decide again.
     */
    private fun applyRankedSubtitle(
        tracks: Tracks,
        builder: androidx.media3.common.TrackSelectionParameters.Builder,
    ): Boolean? {
        val (id, audio) = rankedSubtitle ?: return null
        // No soundtrack is selected yet while an item prepares: that is not another one.
        if ((audioOrdinal(tracks) ?: audio) != audio) {
            rankedSubtitle = null
            return null
        }
        val on = C.TRACK_TYPE_TEXT !in builder.build().disabledTrackTypes && tracks.groups.any { group ->
            group.type == C.TRACK_TYPE_TEXT && (0 until group.length).any {
                group.isTrackSelected(it) && extractExternalTrackId(group.getTrackFormat(it).id) == id
            }
        }
        if (!on && !applyTrackSelectionById(tracks, id, builder)) return null
        activeExternalSubtitleId = id
        return !on
    }

    private fun handleDualCueSnapshot(snapshot: DualCueSnapshot) {
        // Never paint captions over boxed trailers or fullscreen browse dwell trailers.
        if (mode != Mode.MEDIA || isHoldingMediaForFallback || stageBox != null) {
            lastDualSnapshot = null
            subtitles.resetTrack()
            return
        }
        lastDualSnapshot = snapshot
        val gated = stalePrimaryStreamGate
        if (gated != null) {
            if (snapshot.primaryStream === gated && snapshot.primaryCues.isNotEmpty()) {
                return
            }
            if (snapshot.primaryStream !== gated) {
                stalePrimaryStreamGate = null
            }
        }
        if (snapshot.primaryStream !== lastPublishedPrimaryStream) {
            overlayMerger.reset()
            lastPublishedPrimaryStream = snapshot.primaryStream
        }
        lastCompanionStreamActive = snapshot.companionStream != null
        val companion = if (forcedOverlayEnabled) snapshot.companionCues else emptyList()
        val nowMs = if (snapshot.presentationTimeUs != C.TIME_UNSET) {
            snapshot.presentationTimeUs / 1_000L
        } else {
            player?.currentPosition?.coerceAtLeast(0L) ?: SystemClock.elapsedRealtime()
        }
        // The timed window paints this position, companion included.
        if (speechWindows?.at(captionPositionMs(player?.currentPosition ?: 0L, audioDelayMs)) != null) {
            val extra = if (forcedOverlayEnabled) snapshot.companionCues else emptyList()
            if (speechPainted == null || speechPainted?.second != extra) {
                rescheduleSpeechTick()
            }
            return
        }
        val merged = overlayMerger.merge(snapshot.primaryCues, companion, nowMs)
        subtitles.setCues(merged)
    }

    private fun buildTrackCatalog(tracks: Tracks): TrackCatalog.BuiltCatalog {
        val p = player
        val textDisabled = p != null && C.TRACK_TYPE_TEXT in p.trackSelectionParameters.disabledTrackTypes
        val defaults = trackDefaults()

        val supportedText = supportedTracksWithGroupIndex(tracks, C.TRACK_TYPE_TEXT)
        val totalTextCount = tracks.groups.filter { it.type == C.TRACK_TYPE_TEXT }.sumOf { it.length }
        val unsupportedSubCount = (totalTextCount - supportedText.size).coerceAtLeast(0)

        var embeddedCounter = 0
        val subInputs = ArrayList<TrackCatalog.SubtitleInput>(supportedText.size + externalSubtitles.size)
        val presentExtIds = HashSet<String>()
        for ((gIdx, group, tIdx) in supportedText) {
            val fmt = group.getTrackFormat(tIdx)
            val extId = extractExternalTrackId(fmt.id)
            if (extId != null) {
                presentExtIds += extId
                val extMeta = externalSubtitles.firstOrNull { "ext:${it.id}" == extId }
                subInputs += TrackCatalog.SubtitleInput(
                    id = extId,
                    containerIndex = 0,
                    rawLanguage = extMeta?.language ?: fmt.language,
                    rawLabel = extMeta?.label ?: fmt.label,
                    sampleMimeType = extMeta?.mimeType ?: fmt.sampleMimeType,
                    codecs = fmt.codecs,
                    forcedFlag = extMeta?.forced ?: ((fmt.selectionFlags and C.SELECTION_FLAG_FORCED) != 0),
                    defaultFlag = false,
                    captionRole = (fmt.roleFlags and C.ROLE_FLAG_CAPTION) != 0,
                    sdhRole = extMeta?.hearingImpaired ?: ((fmt.roleFlags and C.ROLE_FLAG_DESCRIBES_MUSIC_AND_SOUND) != 0),
                    commentaryRole = false,
                    selected = group.isTrackSelected(tIdx),
                    external = true,
                    provider = extMeta?.provider ?: "OpenSubtitles",
                )
            } else {
                embeddedCounter++
                subInputs += toSubtitleInput(gIdx, group, tIdx, embeddedCounter)
            }
        }
        // Include fetched-but-not-yet-attached external subtitles so the viewer can pick any of them with one OK press.
        for (ext in externalSubtitles) {
            val extKey = "ext:${ext.id}"
            if (extKey in presentExtIds) continue
            subInputs += TrackCatalog.SubtitleInput(
                id = extKey,
                containerIndex = 0,
                rawLanguage = ext.language,
                rawLabel = ext.label,
                sampleMimeType = ext.mimeType,
                codecs = null,
                forcedFlag = ext.forced,
                defaultFlag = false,
                captionRole = false,
                sdhRole = ext.hearingImpaired,
                commentaryRole = false,
                selected = false,
                external = true,
                provider = ext.provider,
            )
        }

        val supportedAudio = supportedTracksWithGroupIndex(tracks, C.TRACK_TYPE_AUDIO)
        val audioInputs = supportedAudio.mapIndexed { idx, (gIdx, group, tIdx) ->
            toAudioInput(gIdx, group, tIdx, idx + 1)
        }

        val effectiveExternalStatus = if (externalLoadErrorMessage.isNotEmpty()) "error" else externalStatus
        val effectiveExternalMessage = externalLoadErrorMessage.ifEmpty { externalMessage }
        val built = TrackCatalog.build(
            subtitleInputs = subInputs,
            audioInputs = audioInputs,
            textDisabled = textDisabled,
            unsupportedSubCount = unsupportedSubCount,
            preferredSubLangs = defaults.subtitles,
            preferredAudioLangs = defaults.audio,
            audioOutput = audioOutput,
            tracksLoaded = tracksLoaded,
            externalStatus = effectiveExternalStatus,
            externalMessage = effectiveExternalMessage,
        )
        val overlayMode = if (!textDisabled && tracksLoaded) {
            CompanionPolicy.describeOverlayMode(
                tracks = tracks,
                enabled = forcedOverlayEnabled,
                isBrainMergedExternal = { extId -> extId in brainMergedExternalIds },
            )
        } else {
            "none"
        }
        if (overlayMode == "none") return built
        val annotatedSubs = built.subtitleTracks.map { item ->
            if (!item.selected) {
                item
            } else {
                val suffix = "Includes forced translations"
                val detail = if (item.detail.isEmpty()) suffix else "${item.detail} · $suffix"
                item.copy(detail = detail)
            }
        }
        return built.copy(subtitleTracks = annotatedSubs, forcedOverlay = overlayMode)
    }

    private fun toAudioInput(
        gIdx: Int,
        group: Tracks.Group,
        tIdx: Int,
        containerIndex: Int,
    ): TrackCatalog.AudioInput {
        val fmt = group.getTrackFormat(tIdx)
        return TrackCatalog.AudioInput(
            id = "$gIdx:$tIdx",
            containerIndex = containerIndex,
            rawLanguage = fmt.language,
            rawLabel = fmt.label,
            sampleMimeType = fmt.sampleMimeType,
            channelCount = fmt.channelCount,
            defaultFlag = (fmt.selectionFlags and C.SELECTION_FLAG_DEFAULT) != 0,
            commentaryRole = (fmt.roleFlags and C.ROLE_FLAG_COMMENTARY) != 0,
            audioDescriptionRole = (fmt.roleFlags and C.ROLE_FLAG_DESCRIBES_VIDEO) != 0,
            selected = group.isTrackSelected(tIdx),
        )
    }

    private fun toSubtitleInput(
        gIdx: Int,
        group: Tracks.Group,
        tIdx: Int,
        containerIndex: Int,
    ): TrackCatalog.SubtitleInput {
        val fmt = group.getTrackFormat(tIdx)
        return TrackCatalog.SubtitleInput(
            id = "$gIdx:$tIdx",
            containerIndex = containerIndex,
            rawLanguage = fmt.language,
            rawLabel = fmt.label,
            sampleMimeType = fmt.sampleMimeType,
            codecs = fmt.codecs,
            forcedFlag = (fmt.selectionFlags and C.SELECTION_FLAG_FORCED) != 0,
            defaultFlag = (fmt.selectionFlags and C.SELECTION_FLAG_DEFAULT) != 0,
            captionRole = (fmt.roleFlags and C.ROLE_FLAG_CAPTION) != 0,
            sdhRole = (fmt.roleFlags and C.ROLE_FLAG_DESCRIBES_MUSIC_AND_SOUND) != 0,
            commentaryRole = (fmt.roleFlags and C.ROLE_FLAG_COMMENTARY) != 0,
            selected = group.isTrackSelected(tIdx),
        )
    }

    private fun supportedTracksWithGroupIndex(tracks: Tracks, type: Int): List<Triple<Int, Tracks.Group, Int>> {
        val out = ArrayList<Triple<Int, Tracks.Group, Int>>()
        tracks.groups.forEachIndexed { gIdx, group ->
            if (group.type == type) {
                for (tIdx in 0 until group.length) {
                    if (group.isTrackSupported(tIdx)) {
                        out += Triple(gIdx, group, tIdx)
                    }
                }
            }
        }
        return out
    }

    private fun parseGroupTrackId(id: String): Pair<Int, Int>? {
        val parts = id.split(':')
        if (parts.size != 2) return null
        val g = parts[0].toIntOrNull() ?: return null
        val t = parts[1].toIntOrNull() ?: return null
        return g to t
    }

    private fun logTracksLoaded(tracks: Tracks, catalog: TrackCatalog.BuiltCatalog) {
        val textDetails = tracks.groups.filter { it.type == C.TRACK_TYPE_TEXT }.flatMap { group ->
            (0 until group.length).map { idx ->
                val f = group.getTrackFormat(idx)
                val (fmt, _) = TrackCatalog.subtitleFormat(f.sampleMimeType, f.codecs)
                "${f.language ?: "und"}:${fmt.ifEmpty { f.sampleMimeType ?: "?" }}:${if (group.isTrackSupported(idx)) "ok" else "unsup"}"
            }
        }
        VelvetStateLog.emit(
            "tracks_loaded",
            "media_id" to session?.context?.mediaId,
            "audio_label" to catalog.audioLabel,
            "subtitle_label" to catalog.subtitleLabel,
            "sub_count" to catalog.subtitleTracks.size,
            "unsupported_sub_count" to catalog.unsupportedSubCount,
            "has_preferred_sub" to catalog.hasPreferredSub,
            "forced_overlay" to catalog.forcedOverlay,
            "raw_text_tracks" to textDetails.take(12).joinToString(","),
        )
    }

    /** Moves the video into a trailer box, or back to fullscreen for null. */
    @SuppressLint("RtlHardcoded") // engine coordinates are physical, never mirrored
    private fun stage(rect: TrailerRect?) {
        val parent = videoFrame.parent as? View
        val box = if (rect != null && parent != null) rect.toPixels(parent.width, parent.height) else null
        if (box == stageBox) {
            applyResizeMode()
            return
        }
        stageBox = box
        videoFrame.translationX = 0f
        videoFrame.translationY = 0f
        applyResizeMode()
        videoFrame.layoutParams = if (box == null) {
            FrameLayout.LayoutParams(MATCH_PARENT, MATCH_PARENT, Gravity.CENTER)
        } else {
            FrameLayout.LayoutParams(box.width, box.height, Gravity.TOP or Gravity.LEFT).apply {
                leftMargin = box.left
                topMargin = box.top
            }
        }
        if (box != null) subtitles.resetTrack()
        if (speechWindows != null) rescheduleSpeechTick()
    }

    /**
     * Builds an idle Media3 [ExoPlayer] once during post-boot idle so the viewer's first Play
     * skips ~190 ms of synchronous track-selector/renderer-factory/builder setup on the UI thread.
     * No codecs, media buffers, or audio focus are acquired until [prepare] runs.
     */
    fun prewarmPlayer() {
        if (player != null || mode != Mode.IDLE) return
        player = buildPlayer()
    }

    internal fun velvetExtractors(subtitleParserFactory: VelvetSubtitleParserFactory): ExtractorsFactory =
        object : ExtractorsFactory {
            override fun createExtractors(): Array<Extractor> = createExtractors(Uri.EMPTY, emptyMap())

            override fun createExtractors(uri: Uri, responseHeaders: Map<String, List<String>>): Array<Extractor> {
                val seekMapFactory = if (hasMergedSubtitles) null else mkvIgnition.captureSeekMapFactory(uri)
                if (seekMapFactory != null) {
                    return arrayOf(
                        FastStartMatroskaExtractor(
                            subtitleParserFactory = subtitleParserFactory,
                            allowDolbyVision = { itemPreparedAllowDolbyVision },
                            createDeferredSeekMap = seekMapFactory,
                        ),
                    )
                }
                // Without container hints Media3 can sniff an AVI's MP3 track before its RIFF header.
                return BoundedDtsMatroskaExtractor.createDefaultExtractors(
                    subtitleParserFactory = subtitleParserFactory,
                    allowDolbyVision = { itemPreparedAllowDolbyVision },
                    uri = uri,
                    responseHeaders = responseHeaders,
                )
            }
        }

    private fun buildPlayer(): ExoPlayer {
        val selector = CompanionTrackSelector(context) { extId -> extId in brainMergedExternalIds }
        selector.setCompanionEnabled(forcedOverlayEnabled)
        companionSelector = selector
        // Language outranks codec in Media3, so an optical-friendly dub can never win over
        // the viewer's language.
        selector.setParameters(applyPreferenceParams(selector.buildUponParameters()).build())

        // TV boxes have little RAM (and AFTDCT31 is 32-bit / 1.7 GB): cap buffer at 40 MiB there.
        val maxBufferBytes = resolveMaxBufferBytes()
        val baseLoadControl = DefaultLoadControl.Builder()
            .setBufferDurationsMs(
                MIN_BUFFER_MS,
                MAX_BUFFER_MS,
                BUFFER_FOR_PLAYBACK_MS,
                BUFFER_FOR_PLAYBACK_AFTER_REBUFFER_MS,
            )
            .setTargetBufferBytes(maxBufferBytes)
            .setPrioritizeTimeOverSizeThresholds(false)
            .build()
        // Assigned by buildAudioSink during ExoPlayer.Builder.build(), before playback can start.
        lateinit var playerAudioSink: PcmPreferringAudioSink
        val loadControl = IgnitionLoadControl(
            baseLoadControl,
            isHdmiBitstream = { audioOutput == AudioOutput.HDMI_EARC && playerAudioSink.isBitstream },
        ).also {
            ignitionLoadControl = it
        }

        val subtitleParserFactory = VelvetSubtitleParserFactory()
        // Fresh cue bridge per ExoPlayer instance so a quitting playback looper during release()
        // can never leave flushPending latched or deliver late cues into a rebuilt player.
        cueBridge?.dispose()
        lateinit var bridge: DualTextCueBridge
        bridge = DualTextCueBridge(mainHandler) { snapshot ->
            if (cueBridge === bridge) {
                handleDualCueSnapshot(snapshot)
            }
        }
        cueBridge = bridge
        val renderers = object : DefaultRenderersFactory(context) {
            override fun buildVideoRenderers(
                context: Context,
                extensionRendererMode: Int,
                mediaCodecSelector: MediaCodecSelector,
                enableDecoderFallback: Boolean,
                eventHandler: Handler,
                eventListener: VideoRendererEventListener,
                allowedVideoJoiningTimeMs: Long,
                out: ArrayList<Renderer>,
            ) {
                out.add(
                    VelvetVideoRenderer.create(
                        context = context,
                        codecAdapterFactory = codecAdapterFactory,
                        mediaCodecSelector = mediaCodecSelector,
                        allowedVideoJoiningTimeMs = allowedVideoJoiningTimeMs,
                        enableDecoderFallback = enableDecoderFallback,
                        eventHandler = eventHandler,
                        eventListener = eventListener,
                        allowDolbyVision = { itemPreparedAllowDolbyVision },
                        audioDelayMs = { audioDelayMs },
                    ),
                )
            }

            override fun buildTextRenderers(
                context: Context,
                output: TextOutput,
                outputLooper: Looper,
                extensionRendererMode: Int,
                out: ArrayList<Renderer>,
            ) {
                // Two plain stock TextRenderers with synchronous playback-thread capture
                // (outputLooper = null) so DualTextCueBridge keys cues by SampleStream identity
                // and coalesces both renderers before posting to the main thread.
                val primary = TextRenderer(bridge.primaryOutput, null)
                val companion = TextRenderer(bridge.companionOutput, null)
                bridge.attachRenderers(primary, companion)
                out.add(primary)
                out.add(companion)
            }

            override fun buildAudioRenderers(
                context: Context,
                extensionRendererMode: Int,
                mediaCodecSelector: MediaCodecSelector,
                enableDecoderFallback: Boolean,
                audioSink: AudioSink,
                eventHandler: Handler,
                eventListener: AudioRendererEventListener,
                out: ArrayList<Renderer>,
            ) {
                // Replaces the stock MediaCodecAudioRenderer; Velvet bundles no extension renderers.
                out.add(
                    VelvetAudioRenderer(
                        context,
                        codecAdapterFactory,
                        mediaCodecSelector,
                        enableDecoderFallback,
                        eventHandler,
                        eventListener,
                        audioSink as PcmPreferringAudioSink,
                        onPlaybackStarted = loadControl::onPlaybackStarted,
                    ),
                )
            }

            override fun buildAudioSink(
                context: Context,
                enableFloatOutput: Boolean,
                enableAudioTrackPlaybackParams: Boolean,
            ): AudioSink {
                val route = RouteHoldingOutputProvider(
                    AudioTrackAudioOutputProvider.Builder(context)
                        .setAudioTrackBufferSizeProvider(VelvetAudioTrackBufferSizes)
                        .build(),
                )
                val baseSink = DefaultAudioSink.Builder(context)
                    .setAudioOutputProvider(route)
                    .setEnableFloatOutput(enableFloatOutput)
                    .setEnableAudioOutputPlaybackParameters(enableAudioTrackPlaybackParams)
                    .setAudioProcessors(arrayOf(levelingProcessor))
                    .build()
                return PcmPreferringAudioSink(context, baseSink, route).also {
                    playerAudioSink = it
                    audioSinkWrapper = it
                    syncAudioPipelineState()
                }
            }
        }.setEnableDecoderFallback(true).apply {
            // Only enable async MediaCodec buffer queueing on Android 12+ (API 31+, Media3's own
            // safe floor). Forcing it on legacy API 28 OMX decoders (e.g. AFTDCT31 MStar/MediaTek
            // OMX.MS.HEVC.Decoder) can silently stall the output port after seek flushes.
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
                forceEnableMediaCodecAsynchronousQueueing()
            }
        }
        val mkvDataSourceFactory = mkvIgnition.wrapFactory(streamingHttp)
        val velvetExtractors = velvetExtractors(subtitleParserFactory)
        val loadErrorPolicy = object : DefaultLoadErrorHandlingPolicy() {
            override fun getRetryDelayMsFor(loadErrorInfo: LoadErrorHandlingPolicy.LoadErrorInfo): Long {
                val httpErr = findHttpStatusException(loadErrorInfo.exception)
                if (httpErr != null) {
                    val fault = httpErr.headerFields.entries
                        .firstOrNull { it.key.equals("X-Velvet-Fault", ignoreCase = true) }
                        ?.value?.firstOrNull()
                    if (httpErr.responseCode == 503 && fault == "brain_no_internet") {
                        return 5_000L
                    }
                    val reqOrigin = httpErr.dataSpec.uri.toString().toHttpUrlOrNull()?.let(HttpOrigin::of)
                    val currentBrain = HttpOrigin.parse(brainUrl())
                    if (reqOrigin != null && currentBrain != null && reqOrigin == currentBrain &&
                        httpErr.responseCode in setOf(401, 403, 404, 410)
                    ) {
                        return C.TIME_UNSET
                    }
                }
                return super.getRetryDelayMsFor(loadErrorInfo)
            }
        }
        val defaultMediaSourceFactory = DefaultMediaSourceFactory(mkvDataSourceFactory, velvetExtractors)
            .setSubtitleParserFactory(subtitleParserFactory)
            .setLoadErrorHandlingPolicy(loadErrorPolicy)
        val progressiveMkvFactory = ProgressiveMediaSource.Factory(mkvDataSourceFactory, velvetExtractors)
            .setContinueLoadingCheckIntervalBytes(MKV_CONTINUE_LOADING_CHECK_BYTES)
            .setLoadErrorHandlingPolicy(loadErrorPolicy)
        val mediaSourceFactory = object : MediaSource.Factory {
            override fun setDrmSessionManagerProvider(drmSessionManagerProvider: DrmSessionManagerProvider): MediaSource.Factory {
                defaultMediaSourceFactory.setDrmSessionManagerProvider(drmSessionManagerProvider)
                progressiveMkvFactory.setDrmSessionManagerProvider(drmSessionManagerProvider)
                return this
            }

            override fun setLoadErrorHandlingPolicy(loadErrorHandlingPolicy: LoadErrorHandlingPolicy): MediaSource.Factory {
                defaultMediaSourceFactory.setLoadErrorHandlingPolicy(loadErrorHandlingPolicy)
                progressiveMkvFactory.setLoadErrorHandlingPolicy(loadErrorHandlingPolicy)
                return this
            }

            override fun getSupportedTypes(): IntArray = defaultMediaSourceFactory.supportedTypes

            override fun createMediaSource(mediaItem: MediaItem): MediaSource {
                val local = mediaItem.localConfiguration
                val isFastProgressiveMkv = local != null &&
                    local.mimeType == MimeTypes.VIDEO_MATROSKA &&
                    local.subtitleConfigurations.isEmpty()
                val source = if (isFastProgressiveMkv) {
                    progressiveMkvFactory.createMediaSource(mediaItem)
                } else {
                    defaultMediaSourceFactory.createMediaSource(mediaItem)
                }
                return CaptionTimingSource(source) { audioDelayMs }
            }
        }
        return ExoPlayer.Builder(context, renderers)
            .setTrackSelector(selector)
            .setLoadControl(loadControl)
            .setMediaSourceFactory(mediaSourceFactory)
            .setHandleAudioBecomingNoisy(false)
            .build()
            .also {
                // Own Media3's receiver so HDMI renegotiation never pauses the decoder.
                // Audio focus and lifecycle pauses remain independent.
                noisyManager = AudioBecomingNoisyManager(
                    context, it.playbackLooper, it.applicationLooper, ::onAudioBecomingNoisy, Clock.DEFAULT,
                ).apply { setEnabled(true) }
                // Velvet owns display-mode requests. Media3's automatic surface vote on API
                // 30+ would let previews and opt-out playback influence the refresh rate.
                it.setVideoChangeFrameRateStrategy(C.VIDEO_CHANGE_FRAME_RATE_STRATEGY_OFF)
                it.addListener(playerListener)
                it.addAnalyticsListener(analyticsListener)
                it.setVideoSurfaceView(videoSurface)
            }
    }

    private fun handleUnsupportedVideoTrack() {
        val failedSession = session
        val errorCodeName = "ERROR_CODE_VIDEO_UNSUPPORTED"
        Log.w(TAG, "No supported video track (allowDolbyVision=$itemPreparedAllowDolbyVision); triggering fallback")
        telemetry.onError("Unsupported video format")
        logMediaState("playback_error", "error_code" to errorCodeName)
        // Use 3003 (3xxx range) so MainActivity routes through SourceRollback.Reason.DECODE and
        // auto-fallback without misrecording a deliberate policy refusal as a hardware decoder_error.
        val code = PlaybackException.ERROR_CODE_PARSING_CONTAINER_UNSUPPORTED
        if (listener.canFallbackFromMediaError()) {
            holdMediaForFallback()
            listener.onPlaybackError(Mode.MEDIA, errorCodeName, failedSession, code)
            return
        }
        close(ended = false)
        listener.onPlaybackError(Mode.MEDIA, errorCodeName, failedSession, code)
    }

    private fun endMedia() {
        val ending = session
        if (ending == null || !videoVisible || !listener.continuesAfterEnd(ending)) return close(ended = true)
        fallbackTitle = ending.title
        fallbackBadge = ending.badge
        closeCurrentMedia(ended = true, continuing = true)
        holdMediaForFallback()
    }

    private fun closeCurrentMedia(ended: Boolean = false, continuing: Boolean = false) {
        val closing = session ?: return
        val snapshot = snapshot()
        // Stop or Play Next can land between two ticks. Sample before detaching the item.
        watchedForOutcome(SystemClock.elapsedRealtime(), closing)
        session = null
        listener.onMediaClosing(
            closing, snapshot.positionSecs, snapshot.durationSecs, ended, snapshot.videoVisible, continuing,
        )
    }

    private fun resetStreamState() {
        clearTimedCaptions()
        rankedSubtitle = null
        expectedMediaId = null
        originalSubtitleTiming = false
        videoVisible = false
        resetCadence()
        lastVideoWidth = 0
        lastVideoHeight = 0
        tracksLoaded = false
        currentMediaUrl = null
        currentMediaMimeType = null
        externalSubtitles = emptyList()
        externalStatus = "idle"
        externalMessage = ""
        externalLoadErrorMessage = ""
        pendingSelectSubtitleId = null
        activeExternalSubtitleId = null
        failedExternalSubtitleIds.clear()
        brainMergedExternalIds.clear()
        sidecarsAttachedWithOverlay = null
        lastPublishedPrimaryStream = null
        stalePrimaryStreamGate = null
        lastCompanionStreamActive = false
        overlayMerger.reset()
        reapplyManualAudioAfterMerge = false
        hasMergedSubtitles = false
        manualAudioSignature = null
        trailerTitle = ""
    }

    /**
     * Stops the failing ExoPlayer item while keeping [Mode.MEDIA] active so the UI stays in
     * playback/loading rather than flashing back to browse while the next fallback URL resolves.
     */
    fun holdMediaForFallback() {
        connectionHold = null
        stage(null)
        val failedSession = session
        fallbackTitle = failedSession?.title ?: fallbackTitle
        fallbackBadge = failedSession?.badge ?: fallbackBadge
        session = null
        telemetry.endItem()
        mediaReady = false
        isHoldingMediaForFallback = true
        if (mkvIgnitionDelegate.isInitialized()) mkvIgnition.clearSession()
        resetStreamState()
        player?.run {
            stop()
            clearMediaItems()
        }
        if (videoSurface.visibility != View.GONE) {
            videoSurface.visibility = View.GONE
        }
        subtitles.resetTrack()
        listener.onPlaybackChanged()
    }

    private fun close(ended: Boolean) {
        stage(null)
        if (mode == Mode.MEDIA) {
            closeCurrentMedia(ended)
            telemetry.endItem()
            mediaReady = false
        }
        connectionHold = null
        // Leave IDLE before stop() so the callbacks it triggers see a closed controller.
        mode = Mode.IDLE
        videoAspect = 0f
        applyResizeMode()
        isHoldingMediaForFallback = false
        fallbackTitle = ""
        fallbackBadge = ""
        if (mkvIgnitionDelegate.isInitialized()) mkvIgnition.clearSession()
        resetStreamState()
        player?.run {
            stop()
            clearMediaItems()
        }
        if (videoSurface.visibility != View.GONE) {
            videoSurface.visibility = View.GONE
        }
        subtitles.resetTrack()
        listener.onPlaybackChanged()
    }

    /** A `VelvetState` line about the feature. Never the URL: it can carry debrid tokens. */
    private fun logMediaState(event: String, vararg extra: Pair<String, Any?>) {
        val t = telemetry.current()
        VelvetStateLog.emit(
            event,
            "media_id" to session?.context?.mediaId,
            "title" to session?.title,
            "video_codec" to t.videoCodec,
            "audio_codec" to t.audioCodec,
            "audio_output" to t.audioOutput,
            "volume_leveling" to volumeLeveling,
            "width" to t.width,
            "height" to t.height,
            "last_error" to t.lastError,
            *extra,
        )
    }

    private fun findHttpStatusException(error: Throwable?): HttpDataSource.InvalidResponseCodeException? {
        var cur = error
        var depth = 0
        while (cur != null && depth++ < 8) {
            if (cur is HttpDataSource.InvalidResponseCodeException) return cur
            cur = cur.cause
        }
        return null
    }

    private fun resolveMaxBufferBytes(): Int {
        val am = context.getSystemService(Context.ACTIVITY_SERVICE) as? ActivityManager
        val isLowRam = runCatching { am?.isLowRamDevice == true }.getOrDefault(false)
        val totalMem = runCatching {
            val info = ActivityManager.MemoryInfo()
            am?.getMemoryInfo(info)
            info.totalMem
        }.getOrDefault(0L)
        return selectMaxBufferBytes(
            model = Build.MODEL.orEmpty(),
            is32BitOnly = Build.SUPPORTED_64_BIT_ABIS.isEmpty(),
            isLowRamDevice = isLowRam,
            totalMemBytes = totalMem,
        )
    }

    internal companion object {
        /**
         * True when the media carries at least one video group, no video track is selected, and
         * every track in every video group is unsupported by the active video renderer (e.g. a
         * DV Profile 5 stream when Dolby Vision decoding is disabled).
         *
         * Media3 leaves out AVI video whose FourCC it doesn't know (e.g. `DIV3`), so an AVI with audio
         * and no video group counts as well.
         */
        fun hasOnlyUnsupportedVideoTracks(tracks: Tracks, isAvi: Boolean = false): Boolean {
            val videoGroups = tracks.groups.filter { it.type == C.TRACK_TYPE_VIDEO && it.length > 0 }
            if (videoGroups.isEmpty()) return isAvi && tracks.containsType(C.TRACK_TYPE_AUDIO)
            if (videoGroups.any { it.isSelected }) return false
            return videoGroups.all { group ->
                (0 until group.length).all { idx -> !group.isTrackSupported(idx, /* allowExceedsCapabilities = */ true) }
            }
        }

        fun isAvi(mimeType: String?, filename: String?, url: String?): Boolean =
            mimeType == MimeTypes.VIDEO_AVI ||
                listOf(filename?.trim(), url?.substringBefore('?')?.substringBefore('#'))
                    .any { it?.endsWith(".avi", ignoreCase = true) == true }

        /** A full (non-forced) Brain subtitle file: its sidecar URL asks for `?companion=auto`. */
        fun sidecarUrlFollowsOverlay(ext: TrackCatalog.ExternalTrack): Boolean =
            !ext.forced && ext.url.contains("/api/v1/subtitles/file/")

        /**
         * Settings › Translate foreign dialogue toggled: re-attach only when the selected sidecar
         * ([active], null for embedded captions or none) is a Brain file whose URL was built with
         * the other setting. Nothing else is worth a rebuffer.
         */
        fun sidecarNeedsReattach(
            active: TrackCatalog.ExternalTrack?,
            attachedWithOverlay: Boolean?,
            overlayEnabled: Boolean,
        ): Boolean = active != null && sidecarUrlFollowsOverlay(active) && attachedWithOverlay != overlayEnabled

        /** Fill zooms only a fullscreen feature; trailers and boxed stages always show the whole frame. */
        internal fun videoFillEffective(fill: Boolean, boxed: Boolean, mode: Mode): Boolean =
            fill && !boxed && mode == Mode.MEDIA

        val movieAudio: AudioAttributes = AudioAttributes.Builder()
            .setUsage(C.USAGE_MEDIA)
            .setContentType(C.AUDIO_CONTENT_TYPE_MOVIE)
            .build()

        const val TAG = "VelvetPlayback"
        const val MIN_BUFFER_MS = 15_000
        const val MAX_BUFFER_MS = 50_000
        /**
         * Initial playback start threshold (ms). Trimmed from 1,500 ms -> 600 ms -> 350 ms after
         * real AFTDCT31 Fire TV profiling showed warm-capsule starts spending 827 ms post-vdec
         * waiting to accumulate 600 ms of 4K DV bitstream, while steady-state rebuffer recovery
         * stays conservative at [BUFFER_FOR_PLAYBACK_AFTER_REBUFFER_MS].
         */
        const val BUFFER_FOR_PLAYBACK_MS = 350
        const val BUFFER_FOR_PLAYBACK_AFTER_REBUFFER_MS = 3_000
        private const val MKV_CONTINUE_LOADING_CHECK_BYTES = 128 * 1024
        const val MAX_BUFFER_BYTES = 64 * 1024 * 1024
        const val LOW_RAM_MAX_BUFFER_BYTES = 40 * 1024 * 1024
        private const val LOW_RAM_TOTAL_BYTES = 2_200L * 1024 * 1024
        private val codecWarmStarted = java.util.concurrent.atomic.AtomicBoolean(false)

        /**
         * Pre-warms Media3's decoder info cache, Android's full MediaCodecList, and OkHttp's TLS
         * trust store on a low-priority background thread after cold boot so the first trailer or
         * feature playback does not stall ~700 ms scanning OMX capabilities and CA certs.
         */
        fun warmCodecCacheAsync() {
            if (!codecWarmStarted.compareAndSet(false, true)) return
            // Run TLS store warmup and MediaCodecList/MediaCodecUtil warmup in parallel so a slow
            // CA-store init never delays codec-cache readiness before the first feature play.
            Thread({
                PlaybackHttp.warmTls()
            }, "velvet-tls-warm").apply {
                isDaemon = true
                priority = Thread.NORM_PRIORITY - 1
                start()
            }
            Thread({
                runCatching { MediaCodecList(MediaCodecList.ALL_CODECS).codecInfos }
                for (mime in arrayOf(
                    MimeTypes.VIDEO_H264,
                    MimeTypes.VIDEO_H265,
                    MimeTypes.VIDEO_DOLBY_VISION,
                    MimeTypes.VIDEO_VP9,
                    MimeTypes.AUDIO_AAC,
                    MimeTypes.AUDIO_AC3,
                    MimeTypes.AUDIO_E_AC3,
                    MimeTypes.AUDIO_TRUEHD,
                    MimeTypes.AUDIO_DTS,
                    MimeTypes.AUDIO_DTS_HD,
                )) {
                    runCatching { MediaCodecUtil.warmDecoderInfoCache(mime, false, false) }
                }
            }, "velvet-media-warm").apply {
                isDaemon = true
                priority = Thread.NORM_PRIORITY - 1
                start()
            }
        }

        fun selectMaxBufferBytes(
            model: String,
            is32BitOnly: Boolean,
            isLowRamDevice: Boolean,
            totalMemBytes: Long,
        ): Int {
            val lowRam = is32BitOnly ||
                isLowRamDevice ||
                model.equals("AFTDCT31", ignoreCase = true) ||
                (totalMemBytes in 1L..LOW_RAM_TOTAL_BYTES)
            return if (lowRam) LOW_RAM_MAX_BUFFER_BYTES else MAX_BUFFER_BYTES
        }

        /**
         * Resolves external sidecar IDs across Media3's `MergingMediaPeriod`, which prefixes
         * child track format IDs with `"<childIndex>:"` (e.g. `"1:ext:english"` → `"ext:english"`).
         */
        internal fun extractExternalTrackId(formatId: String?): String? {
            if (formatId.isNullOrEmpty()) return null
            if (formatId.startsWith("ext:")) return formatId
            val unprefixed = stripMergingPrefix(formatId) ?: return null
            return unprefixed.takeIf { it.startsWith("ext:") }
        }

        internal fun stripMergingPrefix(formatId: String?): String? {
            if (formatId.isNullOrEmpty()) return formatId
            val colon = formatId.indexOf(':')
            if (colon > 0 && (0 until colon).all { formatId[it] in '0'..'9' }) {
                return formatId.substring(colon + 1)
            }
            return formatId
        }
    }
}
