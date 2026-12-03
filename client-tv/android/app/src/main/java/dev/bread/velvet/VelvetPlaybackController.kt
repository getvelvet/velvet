@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import android.annotation.SuppressLint
import android.app.ActivityManager
import android.content.Context
import android.net.Uri
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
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
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.Timeline
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.common.Tracks
import androidx.media3.common.VideoSize
import androidx.media3.common.util.Util
import androidx.media3.datasource.okhttp.OkHttpDataSource
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.DecoderReuseEvaluation
import androidx.media3.exoplayer.ExoPlaybackException
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.Renderer
import androidx.media3.exoplayer.analytics.AnalyticsListener
import androidx.media3.exoplayer.audio.AudioSink
import androidx.media3.exoplayer.audio.DefaultAudioSink
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.exoplayer.source.LoadEventInfo
import androidx.media3.exoplayer.source.MediaLoadData
import androidx.media3.exoplayer.source.SampleStream
import androidx.media3.exoplayer.text.TextOutput
import androidx.media3.exoplayer.text.TextRenderer
import androidx.media3.exoplayer.trackselection.DefaultTrackSelector
import androidx.media3.ui.AspectRatioFrameLayout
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
    private var audioOutput: AudioOutput,
    private val videoSurface: SurfaceView,
    private val videoFrame: AspectRatioFrameLayout,
    private val subtitles: VelvetSubtitleView,
    private val listener: Listener,
    /** True when a brain URL was typed by hand on the TV; see [PlaybackHttp.callFactory]. */
    private val manualBrain: (String) -> Boolean = { false },
    private val manualResolver: (String) -> List<java.net.InetAddress> = ManualBrainDns.SYSTEM_RESOLVER,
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
    ) {
        /**
         * Cumulative seconds jumped forward via Skip Intro / Skip Recap in this session.
         * Added to the 2-minute Start Fresh bookmark-protection window (capped at
         * [protectedBookmarkSecs]) so auto-skipping a long intro does not immediately
         * overwrite a saved bookmark before the viewer has watched 2 minutes of content.
         */
        @Volatile var protectedSkipOffsetSecs: Double = 0.0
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
        )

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
    }

    var mode = Mode.IDLE
        private set
    var session: Session? = null
        private set

    /** True while [Mode.MEDIA] is held across an automatic fallback lookup after a player error. */
    var isHoldingMediaForFallback: Boolean = false
        private set

    private var player: ExoPlayer? = null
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
    private val cueBridge = DualTextCueBridge(mainHandler, ::handleDualCueSnapshot)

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

    /** The current feature has reached READY once, so it counts as playing cleanly. */
    private var mediaReady = false

    /** Where a boxed trailer sits; null while the video is fullscreen. */
    private var stageBox: PixelBox? = null

    /** Picture › Fill for the feature (zoom to cover). Trailers and boxed stages always Fit. */
    private var videoFill = false

    /** The feature's last displayed aspect, 0 until known. */
    var videoAspect = 0f
        private set

    // Every request the player sends (the stream, HLS playlists and segments, each redirect
    // hop) goes through PlaybackHttp, which checks the destination and every address its name
    // resolves to. Only the brain's exact origin may be local.
    private val streamingHttp = OkHttpDataSource.Factory(PlaybackHttp.callFactory(brainUrl, manualBrain = manualBrain, manualResolver = manualResolver))
        .setUserAgent(Util.getUserAgent(context, "Velvet"))

    private val playerListener = object : Player.Listener {
        override fun onPlaybackStateChanged(playbackState: Int) {
            if (isHoldingMediaForFallback) return
            if (playbackState == Player.STATE_READY) markMediaReadyIfCurrent()
            if (playbackState == Player.STATE_ENDED) {
                when (mode) {
                    Mode.MEDIA -> close(ended = true)
                    Mode.TRAILER -> {
                        close(ended = false)
                        listener.onTrailerFinished()
                    }
                    Mode.IDLE -> Unit
                }
            }
            listener.onPlaybackChanged()
        }

        override fun onPlayWhenReadyChanged(playWhenReady: Boolean, reason: Int) {
            if (!isHoldingMediaForFallback) listener.onPlaybackChanged()
        }

        override fun onVideoSizeChanged(videoSize: VideoSize) {
            if (isHoldingMediaForFallback || videoSize.width == 0 || videoSize.height == 0) return
            val ratio = videoSize.width * videoSize.pixelWidthHeightRatio / videoSize.height
            videoFrame.setAspectRatio(ratio)
            subtitles.setVideoAspectRatio(ratio)
            if (mode == Mode.MEDIA) {
                telemetry.onVideoSize(videoSize.width, videoSize.height)
                if (ratio.isFinite() && kotlin.math.abs(ratio - videoAspect) > 0.001f) {
                    videoAspect = ratio
                    listener.onVideoAspect(ratio)
                }
            }
        }

        override fun onMediaItemTransition(mediaItem: MediaItem?, reason: Int) {
            val id = mediaItem?.mediaId ?: return
            if (isHoldingMediaForFallback || id != expectedMediaId) return
            if (player?.playbackState == Player.STATE_READY) markMediaReadyIfCurrent()
        }

        override fun onTracksChanged(tracks: Tracks) {
            if (mode != Mode.MEDIA || isHoldingMediaForFallback || !isExpectedItem()) return
            tracksLoaded = tracks.groups.isNotEmpty()
            if (tracksLoaded) {
                if (!manualAudioOverride) {
                    applyDefaultAudioSelection(tracks)
                } else if (reapplyManualAudioAfterMerge) {
                    reapplyManualAudioSelection(tracks)
                }
            }
            val pendingId = pendingSelectSubtitleId
            if (pendingId != null) {
                if (applyTrackSelectionById(tracks, pendingId)) {
                    pendingSelectSubtitleId = null
                }
            } else if (!manualSubtitleOverride && tracksLoaded) {
                applyDefaultSubtitleSelection(tracks)
            }
            val catalog = buildTrackCatalog(tracks)
            catalog.subtitleTracks.firstOrNull { it.selected }?.let { active ->
                subtitles.setTrackIsSsa(active.format == "ASS")
            }
            logTracksLoaded(tracks, catalog)
            listener.onTracksUpdated(catalog)
            listener.onPlaybackChanged()
        }

        override fun onPositionDiscontinuity(
            oldPosition: Player.PositionInfo,
            newPosition: Player.PositionInfo,
            reason: Int,
        ) {
            if (reason == Player.DISCONTINUITY_REASON_SEEK ||
                reason == Player.DISCONTINUITY_REASON_SEEK_ADJUSTMENT ||
                reason == Player.DISCONTINUITY_REASON_AUTO_TRANSITION
            ) {
                overlayMerger.reset()
            }
        }

        override fun onPlayerError(error: PlaybackException) {
            Log.w(TAG, "Playback error ${error.errorCodeName}", error)
            if (retryWithoutVolumeLeveling(error)) return
            val failedMode = mode
            val failedSession = session
            // A trailer failing says nothing about the feature, so only features are kept.
            if (failedMode == Mode.MEDIA) {
                telemetry.onError(PlaybackErrors.describe(error.errorCodeName, error.message, error.cause?.message))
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
            telemetry.onVideoFormat(format.sampleMimeType, format.width, format.height)
            val fps = format.frameRate.takeIf { it.isFinite() && it > 0f } ?: 0f
            if (mediaFrameRate != fps) {
                mediaFrameRate = fps
                listener.onPlaybackChanged()
            }
        }

        override fun onAudioInputFormatChanged(
            eventTime: AnalyticsListener.EventTime,
            format: Format,
            decoderReuseEvaluation: DecoderReuseEvaluation?,
        ) {
            if (mode == Mode.MEDIA) telemetry.onAudioFormat(format.sampleMimeType)
        }

        override fun onDroppedVideoFrames(eventTime: AnalyticsListener.EventTime, droppedFrames: Int, elapsedMs: Long) {
            if (mode == Mode.MEDIA) telemetry.onDroppedFrames(droppedFrames)
        }

        override fun onLoadError(
            eventTime: AnalyticsListener.EventTime,
            loadEventInfo: LoadEventInfo,
            mediaLoadData: MediaLoadData,
            error: IOException,
            wasCanceled: Boolean,
        ) {
            if (mode != Mode.MEDIA || isHoldingMediaForFallback) return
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
        prepare(url, mimeType = null, (startPositionSecs * 1000).toLong(), muted = false)
        listener.onPlaybackChanged()
        return true
    }

    /** Why [adoptNext] cannot take a successor into the live player right now, or null when it can. */
    internal fun adoptionBlocker(): SeamlessBinge.Blocker? {
        val p = player
        return SeamlessBinge.playerBlocker(
            modeIsMedia = mode == Mode.MEDIA,
            holdingForFallback = isHoldingMediaForFallback,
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
        resetItemTracking(url, mimeType = null, isTrailer = false)
        val nextId = nextMediaId()
        expectedMediaId = nextId
        try {
            // Track picks belong to the outgoing item; the successor starts from current defaults.
            p.trackSelectionParameters = applyPreferenceParams(
                p.trackSelectionParameters.buildUpon().clearOverrides(),
            ).build()
            p.volume = 1f
            p.addMediaItem(MediaItem.Builder().setMediaId(nextId).setUri(url).build())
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
            prepare(url, mimeType = null, startMs, muted = false)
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

    fun play() {
        if (mode == Mode.MEDIA && !isHoldingMediaForFallback) player?.play()
    }

    fun pause() {
        if (mode == Mode.MEDIA && !isHoldingMediaForFallback) player?.pause()
    }

    fun toggle() {
        val p = player ?: return
        if (mode == Mode.MEDIA && !isHoldingMediaForFallback) p.playWhenReady = !p.playWhenReady
    }

    fun seekTo(positionSecs: Double) {
        val p = player ?: return
        if (mode != Mode.MEDIA || isHoldingMediaForFallback) return
        var target = (positionSecs * 1000).toLong().coerceAtLeast(0)
        if (p.duration != C.TIME_UNSET) target = target.coerceAtMost(p.duration)
        p.seekTo(target)
        listener.onPlaybackChanged()
    }

    fun seekBy(deltaSecs: Double) {
        val p = player ?: return
        seekTo(p.currentPosition / 1000.0 + deltaSecs)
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

    val isBuffering: Boolean
        get() = player?.playbackState == Player.STATE_BUFFERING

    fun snapshot(): Snapshot {
        val p = player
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
        stop()
        player?.run {
            removeListener(playerListener)
            removeAnalyticsListener(analyticsListener)
            release()
        }
        player = null
        audioSinkWrapper = null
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
        p.stop()
        p.setMediaItem(item, resumePosMs)
        p.prepare()
        p.playWhenReady = wasPlaying
    }

    private fun prepare(url: String, mimeType: String?, startPositionMs: Long, muted: Boolean) {
        bypassVolumeLevelingForCurrentItem = false
        syncAudioPipelineState()
        if (videoSurface.visibility != View.VISIBLE) {
            videoSurface.visibility = View.VISIBLE
        }
        val p = player ?: buildPlayer().also { player = it }
        val isTrailer = mode == Mode.TRAILER
        resetItemTracking(url, mimeType, isTrailer)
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
        p.volume = if (muted) 0f else 1f
        val item = MediaItem.Builder()
            .setMediaId(itemId)
            .setUri(url)
            .apply { if (mimeType != null) setMimeType(mimeType) }
            .build()
        p.setMediaItem(item, startPositionMs)
        p.prepare()
        p.playWhenReady = true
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
        // An adopted successor can go READY -> READY with no state callback (Sol B5).
        if (player?.playbackState == Player.STATE_READY) markMediaReadyIfCurrent()
        listener.onPlaybackChanged()
    }

    /** Per-item track, subtitle and frame state, shared by [prepare] and [adoptNext]. */
    private fun resetItemTracking(url: String, mimeType: String?, isTrailer: Boolean) {
        itemStartedAtMs = SystemClock.elapsedRealtime()
        videoVisible = false
        mediaFrameRate = 0f
        tracksLoaded = false
        manualAudioOverride = false
        manualAudioSignature = null
        reapplyManualAudioAfterMerge = false
        hasMergedSubtitles = false
        manualSubtitleOverride = false
        pendingSelectSubtitleId = null
        activeExternalSubtitleId = null
        failedExternalSubtitleIds.clear()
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

    private fun applyPreferenceParams(
        builder: androidx.media3.common.TrackSelectionParameters.Builder,
        isTrailer: Boolean = false,
        applySubtitleDefault: Boolean = true,
    ): androidx.media3.common.TrackSelectionParameters.Builder {
        val localeLang = Locale.getDefault().language
        val originalLang = if (isTrailer) null else session?.context?.originalLanguage
        val audioLangs = audioLang.preferredLanguages(localeLang, originalLang)
        val textLangs = subtitleLang.preferredLanguages(localeLang)
        if (audioLang == AudioLanguagePref.ORIGINAL && audioLangs.isEmpty()) {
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
            .setPreferredAudioLanguages(*audioLangs)
            .setPreferredTextLanguages(*textLangs)
        if (applySubtitleDefault) builder.setTrackTypeDisabled(C.TRACK_TYPE_TEXT, disableText)
        return builder
    }

    private fun applyDefaultAudioSelection(tracks: Tracks) {
        val p = player ?: return
        val supported = supportedTracksWithGroupIndex(tracks, C.TRACK_TYPE_AUDIO)
        if (supported.isEmpty()) return
        val inputs = supported.mapIndexed { idx, (gIdx, group, tIdx) ->
            toAudioInput(gIdx, group, tIdx, idx + 1)
        }
        val localeLang = Locale.getDefault().language
        val originalLang = session?.context?.originalLanguage
        val preferredLangs = audioLang.preferredLanguages(localeLang, originalLang).toList()
        val fallbackLangs = AudioLanguagePref.DEVICE_DEFAULT.preferredLanguages(localeLang).toList()
        val isAnime = session?.context?.let {
            it.kind == "anime" || it.mediaId.startsWith("anime:") || it.mediaId.startsWith("al:") || it.mediaId.startsWith("work:")
        } == true
        val chosenIdx = if (isAnime && (audioLang == AudioLanguagePref.ORIGINAL || audioLang == AudioLanguagePref.DEVICE_DEFAULT)) {
            val mode = if (audioLang == AudioLanguagePref.ORIGINAL) "sub" else "dub"
            val prefAudio = fallbackLangs.firstOrNull() ?: "en"
            TrackCatalog.pickAnimeTracks(
                mode = mode,
                originalLang = originalLang ?: "ja",
                preferredAudioLang = prefAudio,
                preferredSubLang = prefAudio,
                audioTracks = inputs,
                subtitleTracks = emptyList(),
            ).audioIndex ?: TrackCatalog.pickBestDefaultAudioIndex(
                tracks = inputs,
                preferredLangs = preferredLangs,
                audioOutput = audioOutput,
                preferContainerDefaultOnNoMatch = audioLang == AudioLanguagePref.ORIGINAL,
                fallbackLangs = fallbackLangs,
            )
        } else {
            TrackCatalog.pickBestDefaultAudioIndex(
                tracks = inputs,
                preferredLangs = preferredLangs,
                audioOutput = audioOutput,
                preferContainerDefaultOnNoMatch = audioLang == AudioLanguagePref.ORIGINAL,
                fallbackLangs = fallbackLangs,
            )
        } ?: return
        val (_, group, tIdx) = supported[chosenIdx]
        if (!group.isTrackSelected(tIdx)) {
            p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
                .setOverrideForType(TrackSelectionOverride(group.mediaTrackGroup, tIdx))
                .build()
        }
    }

    private fun reapplyManualAudioSelection(tracks: Tracks) {
        val p = player ?: return
        val sig = manualAudioSignature ?: run {
            reapplyManualAudioAfterMerge = false
            return
        }
        val supported = supportedTracksWithGroupIndex(tracks, C.TRACK_TYPE_AUDIO)
        if (supported.isEmpty()) return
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
        } ?: supported.getOrNull(sig.ordinal) ?: return
        val (_, group, tIdx) = match
        // Always write the explicit override: attachExternalSubtitles cleared the prior group
        // override, so skipping when Media3 happened to auto-pick this track would leave it unlocked.
        p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
            .setOverrideForType(TrackSelectionOverride(group.mediaTrackGroup, tIdx))
            .build()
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

    private fun applyDefaultSubtitleSelection(tracks: Tracks) {
        val p = player ?: return
        if (subtitleDefaultMode == SubtitleDefaultMode.OFF) {
            activeExternalSubtitleId = null
            externalLoadErrorMessage = ""
            if (C.TRACK_TYPE_TEXT !in p.trackSelectionParameters.disabledTrackTypes) {
                resetSubtitlesForTrackSwitch()
                p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
                    .clearOverridesOfType(C.TRACK_TYPE_TEXT)
                    .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true)
                    .build()
            }
            return
        }

        val supported = supportedTracksWithGroupIndex(tracks, C.TRACK_TYPE_TEXT)
        val inputs = supported.mapIndexed { idx, (gIdx, group, tIdx) ->
            toSubtitleInput(gIdx, group, tIdx, idx + 1)
        }
        val preferredLangs = subtitleLang.preferredLanguages(Locale.getDefault().language).toList()
        val isAnime = session?.context?.let {
            it.kind == "anime" || it.mediaId.startsWith("anime:") || it.mediaId.startsWith("al:") || it.mediaId.startsWith("work:")
        } == true

        val chosenIdx = when (subtitleDefaultMode) {
            SubtitleDefaultMode.FORCED_ONLY -> TrackCatalog.pickBestForcedSubtitleIndex(inputs, preferredLangs)
            SubtitleDefaultMode.ON -> {
                if (isAnime && (audioLang == AudioLanguagePref.ORIGINAL || audioLang == AudioLanguagePref.DEVICE_DEFAULT)) {
                    val prefSub = preferredLangs.firstOrNull() ?: "en"
                    val origLang = session?.context?.originalLanguage ?: "ja"
                    // Only apply dub/signs-only subtitle mode when the selected audio track is
                    // positively identified as a non-original preferred-language dub. Untagged /
                    // `und` audio defaults to `"sub"` so full-dialogue subtitles stay enabled.
                    val selectedAudioLang = tracks.groups
                        .asSequence()
                        .filter { it.type == C.TRACK_TYPE_AUDIO }
                        .flatMap { group ->
                            (0 until group.length)
                                .asSequence()
                                .filter { group.isTrackSelected(it) }
                                .map { group.getTrackFormat(it) }
                        }
                        .mapNotNull { fmt -> TrackCatalog.effectiveLanguage(fmt.language, fmt.label) }
                        .firstOrNull()
                    val isPositiveDub = selectedAudioLang != null &&
                        TrackCatalog.matchesLanguage(selectedAudioLang, prefSub) &&
                        !TrackCatalog.matchesLanguage(selectedAudioLang, origLang)
                    val mode = if (isPositiveDub) "dub" else "sub"
                    val animePick = TrackCatalog.pickAnimeTracks(
                        mode = mode,
                        originalLang = origLang,
                        preferredAudioLang = prefSub,
                        preferredSubLang = prefSub,
                        audioTracks = emptyList(),
                        subtitleTracks = inputs,
                    ).subtitleIndex
                    if (animePick != null || mode == "dub") {
                        animePick
                    } else {
                        TrackCatalog.pickBestDefaultSubtitleIndex(inputs, preferredLangs)
                    }
                } else {
                    TrackCatalog.pickBestDefaultSubtitleIndex(inputs, preferredLangs)
                }
            }
            SubtitleDefaultMode.OFF -> null
        }

        val params = p.trackSelectionParameters.buildUpon().clearOverridesOfType(C.TRACK_TYPE_TEXT)
        if (chosenIdx == null) {
            activeExternalSubtitleId = null
            externalLoadErrorMessage = ""
            // Never fall back to a wrong-language forced track; for ON with only non-preferred tracks,
            // keep text off if external subtitles haven't arrived yet (avoiding unrequested foreign subs).
            if (C.TRACK_TYPE_TEXT !in p.trackSelectionParameters.disabledTrackTypes) {
                resetSubtitlesForTrackSwitch()
                p.trackSelectionParameters = params.setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true).build()
            }
            return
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
            p.trackSelectionParameters = params
                .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, false)
                .setOverrideForType(TrackSelectionOverride(group.mediaTrackGroup, tIdx))
                .build()
        }
    }

    private fun applyTrackSelectionById(tracks: Tracks, id: String): Boolean {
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
        p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
            .clearOverridesOfType(C.TRACK_TYPE_TEXT)
            .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, false)
            .setOverrideForType(TrackSelectionOverride(group.mediaTrackGroup, tIdx))
            .build()
        return true
    }

    private fun resetSubtitlesForTrackSwitch() {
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

    private fun handleDualCueSnapshot(snapshot: DualCueSnapshot) {
        // Never paint captions over boxed trailers or fullscreen browse dwell trailers.
        if (mode != Mode.MEDIA || isHoldingMediaForFallback || stageBox != null) {
            lastDualSnapshot = null
            subtitles.setCues(emptyList())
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
        val merged = overlayMerger.merge(snapshot.primaryCues, companion, nowMs)
        subtitles.setCues(merged)
    }

    private fun buildTrackCatalog(tracks: Tracks): TrackCatalog.BuiltCatalog {
        val p = player
        val textDisabled = p != null && C.TRACK_TYPE_TEXT in p.trackSelectionParameters.disabledTrackTypes
        val localeLang = Locale.getDefault().language
        val prefSubLangs = subtitleLang.preferredLanguages(localeLang).toList()
        val prefAudioLangs = audioLang.preferredLanguages(localeLang, session?.context?.originalLanguage).toList()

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
            preferredSubLangs = prefSubLangs,
            preferredAudioLangs = prefAudioLangs,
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
        if (box != null) subtitles.setCues(emptyList())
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
        val loadControl = DefaultLoadControl.Builder()
            .setBufferDurationsMs(15_000, 50_000, 1_500, 3_000)
            .setTargetBufferBytes(maxBufferBytes)
            .setPrioritizeTimeOverSizeThresholds(false)
            .build()

        val subtitleParserFactory = VelvetSubtitleParserFactory()
        val renderers = object : DefaultRenderersFactory(context) {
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
                val primary = TextRenderer(cueBridge.primaryOutput, null)
                val companion = TextRenderer(cueBridge.companionOutput, null)
                cueBridge.attachRenderers(primary, companion)
                out.add(primary)
                out.add(companion)
            }

            override fun buildAudioSink(
                context: Context,
                enableFloatOutput: Boolean,
                enableAudioTrackPlaybackParams: Boolean,
            ): AudioSink {
                val baseSink = DefaultAudioSink.Builder(context)
                    .setEnableFloatOutput(enableFloatOutput)
                    .setEnableAudioTrackPlaybackParams(enableAudioTrackPlaybackParams)
                    .setAudioProcessors(arrayOf(levelingProcessor))
                    .build()
                return PcmPreferringAudioSink(baseSink).also {
                    audioSinkWrapper = it
                    syncAudioPipelineState()
                }
            }
        }.setEnableDecoderFallback(true)
        return ExoPlayer.Builder(context, renderers)
            .setTrackSelector(selector)
            .setLoadControl(loadControl)
            .setMediaSourceFactory(
                DefaultMediaSourceFactory(context)
                    .setDataSourceFactory(streamingHttp)
                    .setSubtitleParserFactory(subtitleParserFactory),
            )
            .setHandleAudioBecomingNoisy(true)
            .build()
            .also {
                // Velvet owns display-mode requests. Media3's automatic surface vote on API
                // 30+ would let previews and opt-out playback influence the refresh rate.
                it.setVideoChangeFrameRateStrategy(C.VIDEO_CHANGE_FRAME_RATE_STRATEGY_OFF)
                it.addListener(playerListener)
                it.addAnalyticsListener(analyticsListener)
                it.setVideoSurfaceView(videoSurface)
            }
    }

    private fun closeCurrentMedia(ended: Boolean = false) {
        val closing = session ?: return
        val snapshot = snapshot()
        session = null
        listener.onMediaClosing(closing, snapshot.positionSecs, snapshot.durationSecs, ended, snapshot.videoVisible)
    }

    private fun resetStreamState() {
        expectedMediaId = null
        originalSubtitleTiming = false
        videoVisible = false
        mediaFrameRate = 0f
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
    private fun holdMediaForFallback() {
        stage(null)
        val failedSession = session
        fallbackTitle = failedSession?.title ?: fallbackTitle
        fallbackBadge = failedSession?.badge ?: fallbackBadge
        session = null
        telemetry.endItem()
        mediaReady = false
        isHoldingMediaForFallback = true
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
        // Leave IDLE before stop() so the callbacks it triggers see a closed controller.
        mode = Mode.IDLE
        videoAspect = 0f
        applyResizeMode()
        isHoldingMediaForFallback = false
        fallbackTitle = ""
        fallbackBadge = ""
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
        const val MAX_BUFFER_BYTES = 64 * 1024 * 1024
        const val LOW_RAM_MAX_BUFFER_BYTES = 40 * 1024 * 1024
        private const val LOW_RAM_TOTAL_BYTES = 2_200L * 1024 * 1024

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
