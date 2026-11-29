@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import android.annotation.SuppressLint
import android.app.ActivityManager
import android.content.Context
import android.os.Build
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
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.common.Tracks
import androidx.media3.common.VideoSize
import androidx.media3.common.text.CueGroup
import androidx.media3.common.util.Util
import androidx.media3.datasource.okhttp.OkHttpDataSource
import androidx.media3.exoplayer.DefaultLoadControl
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.DecoderReuseEvaluation
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.analytics.AnalyticsListener
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.exoplayer.trackselection.DefaultTrackSelector
import androidx.media3.ui.AspectRatioFrameLayout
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
) {
    enum class Mode { IDLE, TRAILER, MEDIA }

    data class Session(
        val url: String,
        val title: String,
        val badge: String,
        /** Null for streams with no catalog identity; progress is not reported for those. */
        val context: PlayContext?,
    )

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
    )

    interface Listener {
        fun onPlaybackChanged()

        /** A feature is going away (stop, replace, end): last chance to save its position. */
        fun onMediaClosing(session: Session, positionSecs: Double, durationSecs: Double, ended: Boolean)

        fun onPlaybackError(mode: Mode, message: String)

        /** A trailer played to its end. Errors arrive through [onPlaybackError]. */
        fun onTrailerFinished()
    }

    var mode = Mode.IDLE
        private set
    var session: Session? = null
        private set

    private var player: ExoPlayer? = null
    private var trailerTitle = ""
    private var videoVisible = false
    private var audioLang: AudioLanguagePref = AudioLanguagePref.DEVICE_DEFAULT
    private var subtitleDefaultMode: SubtitleDefaultMode = SubtitleDefaultMode.ON
    private var subtitleLang: SubtitleLanguagePref = SubtitleLanguagePref.DEVICE_DEFAULT
    private var manualSubtitleOverride = false

    /** Codecs, size, drops and the last failure of the feature, for `device_state`. */
    private val telemetry = PlaybackTelemetryTracker(audioOutput.wire)

    /** The current feature has reached READY once, so it counts as playing cleanly. */
    private var mediaReady = false

    /** Where a boxed trailer sits; null while the video is fullscreen. */
    private var stageBox: PixelBox? = null

    // Every request the player sends (the stream, HLS playlists and segments, each redirect
    // hop) goes through PlaybackHttp, which checks the destination and every address its name
    // resolves to. Only the brain's exact origin may be local.
    private val streamingHttp = OkHttpDataSource.Factory(PlaybackHttp.callFactory(brainUrl))
        .setUserAgent(Util.getUserAgent(context, "Velvet"))

    private val playerListener = object : Player.Listener {
        override fun onPlaybackStateChanged(playbackState: Int) {
            if (playbackState == Player.STATE_READY && mode == Mode.MEDIA && !mediaReady) {
                mediaReady = true
                telemetry.onPlayingCleanly()
                logMediaState("playback_started")
            }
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

        override fun onPlayWhenReadyChanged(playWhenReady: Boolean, reason: Int) = listener.onPlaybackChanged()

        override fun onVideoSizeChanged(videoSize: VideoSize) {
            if (videoSize.width == 0 || videoSize.height == 0) return
            videoFrame.setAspectRatio(videoSize.width * videoSize.pixelWidthHeightRatio / videoSize.height)
            if (mode == Mode.MEDIA) telemetry.onVideoSize(videoSize.width, videoSize.height)
        }

        override fun onRenderedFirstFrame() {
            videoVisible = true
            listener.onPlaybackChanged()
        }

        override fun onTracksChanged(tracks: Tracks) {
            if (mode == Mode.MEDIA && subtitleDefaultMode == SubtitleDefaultMode.FORCED_ONLY && !manualSubtitleOverride) {
                applyForcedOnlySelection(tracks)
            }
        }

        override fun onCues(cueGroup: CueGroup) {
            // The subtitle layer is fullscreen, so a boxed trailer's cues would land on the UI.
            subtitles.setCues(if (stageBox == null) cueGroup.cues else emptyList())
        }

        override fun onPlayerError(error: PlaybackException) {
            Log.w(TAG, "Playback error ${error.errorCodeName}", error)
            val failedMode = mode
            // A trailer failing says nothing about the feature, so only features are kept.
            if (failedMode == Mode.MEDIA) {
                telemetry.onError(PlaybackErrors.describe(error.errorCodeName, error.message, error.cause?.message))
                logMediaState("playback_error", "error_code" to error.errorCodeName)
            }
            close(ended = false)
            listener.onPlaybackError(failedMode, error.errorCodeName)
        }
    }

    /** Decoder-side facts the player listener does not carry. Features only. */
    private val analyticsListener = object : AnalyticsListener {
        override fun onVideoInputFormatChanged(
            eventTime: AnalyticsListener.EventTime,
            format: Format,
            decoderReuseEvaluation: DecoderReuseEvaluation?,
        ) {
            if (mode == Mode.MEDIA) telemetry.onVideoFormat(format.sampleMimeType, format.width, format.height)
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
        mediaReady = false
        telemetry.startItem()
        prepare(url, mimeType = null, (startPositionSecs * 1000).toLong(), muted = false)
        listener.onPlaybackChanged()
        return true
    }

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

    fun play() {
        if (mode == Mode.MEDIA) player?.play()
    }

    fun pause() {
        if (mode == Mode.MEDIA) player?.pause()
    }

    fun toggle() {
        val p = player ?: return
        if (mode == Mode.MEDIA) p.playWhenReady = !p.playWhenReady
    }

    fun seekTo(positionSecs: Double) {
        val p = player ?: return
        if (mode != Mode.MEDIA) return
        var target = (positionSecs * 1000).toLong().coerceAtLeast(0)
        if (p.duration != C.TIME_UNSET) target = target.coerceAtMost(p.duration)
        p.seekTo(target)
        listener.onPlaybackChanged()
    }

    fun seekBy(deltaSecs: Double) {
        val p = player ?: return
        seekTo(p.currentPosition / 1000.0 + deltaSecs)
    }

    /** Selects the next playable audio track and describes it, or null if there is no choice. */
    fun cycleAudio(): String? {
        val p = player?.takeIf { mode == Mode.MEDIA } ?: return null
        val tracks = supportedTracks(p.currentTracks, C.TRACK_TYPE_AUDIO)
        if (tracks.size < 2) return null
        val current = tracks.indexOfFirst { (group, index) -> group.isTrackSelected(index) }
        val (group, index) = tracks[(current + 1) % tracks.size]
        p.trackSelectionParameters = p.trackSelectionParameters.buildUpon()
            .setOverrideForType(TrackSelectionOverride(group.mediaTrackGroup, index))
            .build()
        return "Audio: ${describeAudio(group.getTrackFormat(index))}"
    }

    /** Cycles off -> track 1 -> ... -> track n -> off. */
    fun cycleSubtitle(): String? {
        val p = player?.takeIf { mode == Mode.MEDIA } ?: return null
        manualSubtitleOverride = true
        val tracks = supportedTracks(p.currentTracks, C.TRACK_TYPE_TEXT)
        if (tracks.isEmpty()) return "No subtitle tracks"
        val textDisabled = C.TRACK_TYPE_TEXT in p.trackSelectionParameters.disabledTrackTypes
        val current = if (textDisabled) {
            -1
        } else {
            tracks.indexOfFirst { (group, index) -> group.isTrackSelected(index) }
        }
        val next = current + 1
        val builder = p.trackSelectionParameters.buildUpon().clearOverridesOfType(C.TRACK_TYPE_TEXT)
        if (next == tracks.size) {
            p.trackSelectionParameters = builder.setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true).build()
            subtitles.resetTrack()
            return "Subtitles off"
        }
        val (group, index) = tracks[next]
        subtitles.resetTrack()
        p.trackSelectionParameters = builder
            .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, false)
            .setOverrideForType(TrackSelectionOverride(group.mediaTrackGroup, index))
            .build()
        val format = group.getTrackFormat(index)
        return "Subtitles: ${format.label ?: languageName(format.language) ?: "Track ${next + 1}"}"
    }

    /**
     * What the feature is decoding, plus the last feature failure. The same instance comes
     * back until something changes. Main thread only.
     */
    fun currentTelemetry(): PlaybackTelemetry = telemetry.current()

    fun snapshot(): Snapshot {
        val p = player
        val active = mode != Mode.IDLE && p != null
        val duration = if (active && p!!.duration != C.TIME_UNSET) p.duration / 1000.0 else 0.0
        return Snapshot(
            mode = mode,
            paused = active && !p!!.playWhenReady,
            positionSecs = if (active) p!!.currentPosition / 1000.0 else 0.0,
            durationSecs = duration,
            title = when (mode) {
                Mode.MEDIA -> session?.title.orEmpty()
                Mode.TRAILER -> trailerTitle
                Mode.IDLE -> ""
            },
            badge = if (mode == Mode.MEDIA) session?.badge.orEmpty() else "",
            session = session,
            videoVisible = videoVisible,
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
    }

    /** Updates audio/subtitle track preferences live and for future titles. */
    fun updateTrackPreferences(
        audioOutput: AudioOutput = this.audioOutput,
        audioLang: AudioLanguagePref = this.audioLang,
        subtitleDefaultMode: SubtitleDefaultMode = this.subtitleDefaultMode,
        subtitleLang: SubtitleLanguagePref = this.subtitleLang,
    ) {
        this.audioOutput = audioOutput
        telemetry.audioOutput = audioOutput.wire
        this.audioLang = audioLang
        this.subtitleDefaultMode = subtitleDefaultMode
        this.subtitleLang = subtitleLang
        val p = player ?: return
        p.trackSelectionParameters = applyPreferenceParams(p.trackSelectionParameters.buildUpon()).build()
    }

    private fun prepare(url: String, mimeType: String?, startPositionMs: Long, muted: Boolean) {
        if (videoSurface.visibility != View.VISIBLE) {
            videoSurface.visibility = View.VISIBLE
        }
        val p = player ?: buildPlayer().also { player = it }
        videoVisible = false
        manualSubtitleOverride = false
        subtitles.resetTrack()
        p.stop()
        p.clearMediaItems()
        // Track picks belong to the previous item; apply current audio & subtitle defaults.
        p.trackSelectionParameters = applyPreferenceParams(
            p.trackSelectionParameters.buildUpon().clearOverrides(),
        ).build()
        // A silent preview must not take audio focus from whatever else is playing.
        p.setAudioAttributes(movieAudio, /* handleAudioFocus = */ !muted)
        p.volume = if (muted) 0f else 1f
        val item = MediaItem.Builder().setUri(url).apply { if (mimeType != null) setMimeType(mimeType) }.build()
        p.setMediaItem(item, startPositionMs)
        p.prepare()
        p.playWhenReady = true
    }

    private fun applyPreferenceParams(
        builder: androidx.media3.common.TrackSelectionParameters.Builder,
    ): androidx.media3.common.TrackSelectionParameters.Builder {
        val localeLang = Locale.getDefault().language
        val audioLangs = audioLang.preferredLanguages(localeLang)
        val textLangs = subtitleLang.preferredLanguages(localeLang)
        builder
            .setPreferredAudioMimeTypes(*audioOutput.preferredAudioMimeTypes.toTypedArray())
            .setPreferredAudioLanguages(*audioLangs)
            .setPreferredTextLanguages(*textLangs)
            .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, subtitleDefaultMode == SubtitleDefaultMode.OFF)
        return builder
    }

    private fun applyForcedOnlySelection(tracks: Tracks) {
        val p = player ?: return
        val supported = supportedTracks(tracks, C.TRACK_TYPE_TEXT)
        val forced = supported.filter { (group, idx) ->
            val fmt = group.getTrackFormat(idx)
            (fmt.selectionFlags and C.SELECTION_FLAG_FORCED) != 0
        }
        val params = p.trackSelectionParameters.buildUpon().clearOverridesOfType(C.TRACK_TYPE_TEXT)
        if (forced.isEmpty()) {
            if (C.TRACK_TYPE_TEXT !in p.trackSelectionParameters.disabledTrackTypes) {
                p.trackSelectionParameters = params.setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true).build()
                subtitles.resetTrack()
            }
            return
        }
        val preferredLangs = subtitleLang.preferredLanguages(Locale.getDefault().language)
        val picked = preferredLangs.firstNotNullOfOrNull { lang ->
            forced.firstOrNull { (group, idx) ->
                group.getTrackFormat(idx).language?.startsWith(lang, ignoreCase = true) == true
            }
        } ?: forced.first()
        val (group, index) = picked
        if (!group.isTrackSelected(index)) {
            p.trackSelectionParameters = params
                .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, false)
                .setOverrideForType(TrackSelectionOverride(group.mediaTrackGroup, index))
                .build()
        }
    }

    /** Moves the video into a trailer box, or back to fullscreen for null. */
    @SuppressLint("RtlHardcoded") // engine coordinates are physical, never mirrored
    private fun stage(rect: TrailerRect?) {
        val parent = videoFrame.parent as? View
        val box = if (rect != null && parent != null) rect.toPixels(parent.width, parent.height) else null
        if (box == stageBox) return
        stageBox = box
        videoFrame.translationX = 0f
        videoFrame.translationY = 0f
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
        val selector = DefaultTrackSelector(context)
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

        val renderers = DefaultRenderersFactory(context).setEnableDecoderFallback(true)
        return ExoPlayer.Builder(context, renderers)
            .setTrackSelector(selector)
            .setLoadControl(loadControl)
            .setMediaSourceFactory(
                DefaultMediaSourceFactory(context)
                    .setDataSourceFactory(streamingHttp),
            )
            .setHandleAudioBecomingNoisy(true)
            .build()
            .also {
                it.addListener(playerListener)
                it.addAnalyticsListener(analyticsListener)
                it.setVideoSurfaceView(videoSurface)
            }
    }

    private fun closeCurrentMedia(ended: Boolean = false) {
        val closing = session ?: return
        val snapshot = snapshot()
        session = null
        listener.onMediaClosing(closing, snapshot.positionSecs, snapshot.durationSecs, ended)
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
        videoVisible = false
        trailerTitle = ""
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

    private fun supportedTracks(tracks: Tracks, type: Int): List<Pair<Tracks.Group, Int>> =
        tracks.groups.filter { it.type == type }.flatMap { group ->
            (0 until group.length).filter { group.isTrackSupported(it) }.map { group to it }
        }

    private fun describeAudio(format: Format): String {
        val codec = when (format.sampleMimeType) {
            "audio/ac3" -> "AC-3"
            "audio/eac3", "audio/eac3-joc" -> "DD+"
            "audio/true-hd" -> "TrueHD"
            "audio/vnd.dts" -> "DTS"
            "audio/vnd.dts.hd" -> "DTS-HD"
            "audio/mp4a-latm" -> "AAC"
            "audio/raw" -> "PCM"
            else -> format.sampleMimeType?.substringAfter('/')?.uppercase(Locale.ROOT)
        }
        val channels = when (format.channelCount) {
            Format.NO_VALUE -> null
            1 -> "mono"
            2 -> "2.0"
            6 -> "5.1"
            8 -> "7.1"
            else -> "${format.channelCount}ch"
        }
        return listOfNotNull(
            format.label ?: languageName(format.language),
            listOfNotNull(codec, channels).joinToString(" ").takeIf { it.isNotEmpty() },
        ).joinToString(" · ").ifEmpty { "next track" }
    }

    private fun languageName(code: String?): String? =
        code?.takeIf { it != "und" }?.let { Locale.forLanguageTag(it).displayLanguage.ifEmpty { it } }

    internal companion object {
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
    }
}
