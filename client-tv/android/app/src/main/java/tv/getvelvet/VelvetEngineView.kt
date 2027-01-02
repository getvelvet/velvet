package tv.getvelvet

import android.annotation.SuppressLint
import android.annotation.TargetApi
import android.content.Context
import android.graphics.PixelFormat
import android.opengl.GLSurfaceView
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.util.Log
import android.view.SurfaceControl
import android.view.SurfaceHolder
import android.view.SurfaceView
import java.io.File
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong
import javax.microedition.khronos.egl.EGLConfig
import javax.microedition.khronos.opengles.GL10

/** Pure dirty-mode render, command-polling, and API 29+ surface-hiding rules driven by `nativeFrameStatus()`. */
internal object EngineRenderPolicy {
    const val STATUS_NEEDS_NEXT_FRAME = 1
    const val STATUS_HAS_COMMANDS = 2
    const val STATUS_TRANSPARENT_IDLE = 4
    /** No full-rate work, but the engine wants a slow wall-clock tick (House Lights arming / drift). */
    const val STATUS_LOW_RATE = 8
    const val LEGACY_STATUS = STATUS_NEEDS_NEXT_FRAME or STATUS_HAS_COMMANDS
    /** The slow tick: ~4 Hz keeps a paused film's overlay nearly free. */
    const val LOW_RATE_FRAME_MS = 250L
    /** Minimum Android API level that exposes [SurfaceView.getSurfaceControl] and [SurfaceControl.Transaction]. */
    const val SURFACE_CONTROL_MIN_SDK = Build.VERSION_CODES.Q
    /**
     * Settle window after `transparentIdle` before hiding the GL overlay via [SurfaceControl].
     * Covers >= 2 display vsyncs even at 23.976 Hz (~83 ms) so the final `(0, 0, 0, 0)` clear frame
     * has swapped and latched in SurfaceFlinger before hiding (preventing any 1-frame flash on
     * unhide) and coalesces rapid OSD toggles without churning binder transactions.
     */
    const val SURFACE_HIDE_SETTLE_MS = 100L

    fun wantsLowRateFrames(status: Int): Boolean =
        (status and STATUS_LOW_RATE) != 0

    /**
     * Longest frame step handed to the engine: the real elapsed time, up to 1 s, at any rate.
     * The engine clamps its own animation steps to 100 ms (a stall never jumps an animation)
     * and counts wall-clock deadlines (Up Next / post-episode countdowns, House Lights) on the
     * real time, so a hitched frame never stretches a countdown.
     */
    const val MAX_FRAME_DELTA_SECS = 1.0f

    fun shouldPollCommands(status: Int): Boolean =
        (status and STATUS_HAS_COMMANDS) != 0

    fun isTransparentIdle(status: Int): Boolean =
        (status and STATUS_TRANSPARENT_IDLE) != 0

    fun supportsSurfaceControlHiding(sdkInt: Int): Boolean =
        sdkInt >= SURFACE_CONTROL_MIN_SDK

    fun shouldScheduleSurfaceHide(
        sdkInt: Int,
        status: Int,
        hasPendingOpsOrState: Boolean,
    ): Boolean = supportsSurfaceControlHiding(sdkInt) &&
        isTransparentIdle(status) &&
        !hasPendingOpsOrState

    fun shouldRequestNextFrame(
        status: Int,
        hasPendingOpsOrState: Boolean,
        hasPendingTextures: Boolean,
    ): Boolean {
        if (hasPendingOpsOrState) return true
        if (isTransparentIdle(status)) return false
        return (status and STATUS_NEEDS_NEXT_FRAME) != 0 || hasPendingTextures
    }
}

/** Isolated API 29+ SurfaceControl helper so API 25-28 never load [SurfaceControl] classes. */
@TargetApi(Build.VERSION_CODES.Q)
private object Api29SurfaceControlVisibility {
    private const val TAG = "VelvetEngineView"

    fun setVisible(view: SurfaceView, visible: Boolean): Boolean {
        val sc = view.surfaceControl ?: return false
        if (!sc.isValid) return false
        return try {
            SurfaceControl.Transaction().use { tx ->
                tx.setVisibility(sc, visible).apply()
            }
            true
        } catch (e: RuntimeException) {
            Log.w(TAG, "SurfaceControl.setVisibility($visible) failed (${e.javaClass.simpleName})")
            false
        }
    }
}

/**
 * What the shell sends the engine. [VelvetEngineView] is the real one; tests record it.
 * Every method is safe to call from the main thread.
 */
interface EngineLink {
    fun sendDpad(action: DpadAction)

    fun sendDpad(action: DpadAction, repeat: Boolean) = sendDpad(action)

    /** Dedicated Fast Forward (`+1`) / Rewind (`-1`) key routed into the engine's seek state machine. */
    fun sendSeekInput(direction: Int, repeat: Boolean): Boolean = false

    fun setHomeJson(json: String)

    /** A Home the Brain has not confirmed yet: saved earlier, or only a blank to clear the last one. */
    fun setCachedHomeJson(json: String) = setHomeJson(json)

    fun setStreamsJson(json: String)

    /** Answers the `load_feed` that carried [gen]. */
    fun setFeedJson(json: String, append: Boolean, gen: Int)

    fun setDiscoveryJson(json: String)

    /** The same catalog with other smart playlists in it, because something was watched. */
    fun setDiscoveryAfterWatching(json: String) = setDiscoveryJson(json)

    /** What the open Library tab can be filtered by. */
    fun setLibraryFacetsJson(json: String) = Unit

    /** Answers the `load_collection` that carried [gen]. */
    fun setCollectionJson(json: String, gen: Int) = Unit

    /** Answers the `load_extras` that carried [gen]. */
    fun setExtrasJson(json: String, gen: Int) = Unit

    fun setSeriesJson(json: String)

    fun setPairingJson(json: String)

    /** Opens or closes the Resume / Start Fresh modal; returns false when unsupported. */
    fun setResumePromptJson(json: String): Boolean = false

    fun setPlaybackQueueJson(json: String) = Unit

    /**
     * Phone-remote skip (or undo) routed through the engine with exact `(playbackId, offerId)`
     * validation on the GL thread so its chip/undo state stays in step. Returns false when the
     * engine symbol is known unavailable; [onUnsupported] runs on the main thread ONLY if the
     * loaded `.so` lacks the symbol (never when the engine explicitly rejects a stale offer).
     */
    fun remoteSkipSegment(
        playbackId: String,
        offerId: String,
        onUnsupported: () -> Unit = {},
    ): Boolean = false

    fun setPlaybackOverlayNeedsArt(needsArt: Boolean) = Unit

    fun setPlaybackState(state: VelvetEngineView.PlaybackState)

    fun setSubtitleSettings(style: String, size: String, streamStyling: String) = Unit

    fun setNavSound(sound: String) = Unit

    fun setSettingsJson(json: String) = Unit

    /** `GET /api/v1/system/update` body (`""` clears the About notice); see [BrainUpdateCheck]. */
    fun setServiceStatusJson(json: String) = Unit
    fun setBrainUpdateJson(json: String) = Unit

    fun setPlaybackTracksJson(json: String) = Unit

    /** Playing item's chapters + Print; `PlaybackInfoPayloads.RESET_JSON` at every start/stop/item change. */
    fun setPlaybackInfoJson(json: String) = Unit

    /** `{"aspect":2.39,"fit":"fit"|"fill"}`; aspect 0 while unknown. */
    fun setVideoGeometryJson(json: String) = Unit

    fun setHistoryActionJson(json: String) = Unit

    /** A switch also retires commands already posted by the old GL frame. Same JNI entry point. */
    fun setHistoryActionJson(json: String, viewerChanged: Boolean) = setHistoryActionJson(json)

    /** `{"media_id":...,"connections":[...]}` for the open Detail's Connection Strip. */
    fun setConnectionsJson(json: String) = Unit

    /** One Connection Wall answer (local first, then enriched). */
    fun setConnectionWallJson(json: String) = Unit

    /** A trailer the engine asked for is over, and it was not the engine that stopped it. */
    fun notifyTrailerStopped()

    /** Thread-safe. Returns the keys of pending uploads dropped to make room. */
    fun uploadTexture(key: String, art: DecodedArt, priority: Boolean): List<String>

    /**
     * Thread-safe. Drops decoded art still waiting for upload and returns its keys; GPU textures
     * are not touched. [keepPriority] spares art for the screen.
     */
    fun dropStagedArt(keepPriority: Boolean): List<String> = emptyList()

    /**
     * Main thread, only while nothing is on screen. Frees every GPU texture until the next resume.
     * [onReleased] runs on the main thread once they are gone: at once, later if the release has
     * to wait, or never if a resume or teardown gets there first.
     */
    fun releaseGpu(onReleased: (() -> Unit)? = null) = Unit
}

/**
 * Translucent GLES 3 surface hosting the engine UI above the video `SurfaceView`.
 *
 * Runs in [RENDERMODE_WHEN_DIRTY] so idle browsing and fullscreen 4K playback with a hidden OSD
 * spend 0 fps on the GL overlay. Every public method is safe to call from the main thread: work
 * is queued, triggers a render, and runs inside `onDrawFrame` with the EGL context current.
 */
@SuppressLint("ViewConstructor")
class VelvetEngineView(
    context: Context,
    private val listener: Listener,
) : GLSurfaceView(context), GLSurfaceView.Renderer, EngineLink {

    /** All callbacks arrive on the main thread. */
    interface Listener {
        fun onEngineCommand(json: String)

        fun onNavSound(sound: NavSound) = Unit

        /**
         * The EGL context was rebuilt. The engine keeps its UI state, but every uploaded
         * texture is gone.
         */
        fun onEngineRecreated()

        fun onCompressedArtSupportChanged(supported: Boolean) = Unit

        fun onCompressedUploadFailed(key: String, permanent: Boolean) = Unit

        fun onEngineFailed(reason: String)
    }

    data class PlaybackState(
        val playing: Boolean,
        val paused: Boolean,
        val posSecs: Float,
        val durSecs: Float,
        val title: String,
        val badge: String,
    )

    private val main = Handler(Looper.getMainLooper())
    private val ops = ConcurrentLinkedQueue<() -> Unit>()
    private val textures = PendingTextureQueue()
    @Volatile private var requestedViewer = 0L
    private var renderedViewer = 0L // GL thread only
    private var renderedPlaying = false
    @Volatile private var homeRevision = 0L
    @Volatile private var destroyed = false

    // Where the GL lifecycle stands, for [releaseGpu]. Main thread only.
    private var glPaused = false
    private var gpuReleased = false
    private var pendingGpuRelease = false
    private var pendingOnReleased: (() -> Unit)? = null

    @Volatile private var failed = false
    @Volatile private var transparentIdle = false
    @Volatile internal var surfaceHidden = false
        private set
    private val surfaceWakeGen = AtomicLong(0L)
    private var surfaceAvailable = false
    @Volatile private var pendingHideToken = -1L

    /** Overridable hook for unit tests to observe dirty-mode `requestRender()` calls. */
    internal var renderRequester: () -> Unit = ::requestRender

    /** Overridable API 29+ SurfaceControl hooks for unit tests. */
    internal var sdkIntProvider: () -> Int = { Build.VERSION.SDK_INT }
    internal var surfaceAttachedProvider: () -> Boolean = { isAttachedToWindow }
    internal var surfaceVisibilityApplier: (Boolean) -> Boolean = { visible ->
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            Api29SurfaceControlVisibility.setVisible(this, visible)
        } else {
            false
        }
    }

    /** The pause cycle [releaseGpu] runs; unit tests observe it. */
    internal var contextBouncer: () -> Unit = {
        super@VelvetEngineView.onResume()
        super@VelvetEngineView.onPause()
    }

    /** Overridable JNI hooks for unit tests covering initialization and frame ordering. */
    internal var shaderCacheDirSetter: (String) -> Unit = VelvetNativeBridge::nativeSetShaderCacheDir
    internal var nativeInitializer: (Int, Int) -> Int = VelvetNativeBridge::nativeInit
    internal var compressedArtFormatsQuerier: () -> Int = VelvetNativeBridge::compressedArtFormats
    internal var historyActionSetter: (String) -> Unit = VelvetNativeBridge::nativeSetHistoryActionJson
    internal var dpadSender: (Int, Boolean) -> Unit = VelvetNativeBridge::onDpad
    internal var playbackSetter: (PlaybackState) -> Unit = {
        VelvetNativeBridge.nativeSetPlaybackState(it.playing, it.paused, it.posSecs, it.durSecs, it.title, it.badge)
    }
    internal var playbackQueueSetter: (String) -> Unit = VelvetNativeBridge::nativeSetPlaybackQueueJson
    internal var discoverySetter: (String) -> Unit = VelvetNativeBridge::nativeSetDiscoveryJson
    internal var homeSetter: (String, Boolean) -> Unit = VelvetNativeBridge::nativeSetHomeJson
    internal var frameRunner: (Float) -> Unit = VelvetNativeBridge::nativeFrame
    internal var navSoundPoller: () -> Int = VelvetNativeBridge::nativePollNavSound
    internal var frameStatusPoller: () -> Int = VelvetNativeBridge::frameStatus
    internal var commandPoller: () -> String? = VelvetNativeBridge::nativePollCommand

    // Sticky state: only the latest value matters, and it is replayed after a context loss.
    private class Discovery(val viewer: Long, val json: String, val afterWatching: Boolean) {
        @Volatile var applied = false
    }

    @Volatile private var discovery: Discovery? = null
    @Volatile private var discoveryDirty = false
    @Volatile private var pairingJson: String? = null
    @Volatile private var pairingDirty = false
    @Volatile private var playback: PlaybackState? = null
    @Volatile private var playbackDirty = false
    @Volatile private var subtitleSettings: Triple<String, String, String>? = null
    @Volatile private var subtitleSettingsDirty = false
    @Volatile private var navSound: String? = null
    @Volatile private var navSoundDirty = false
    @Volatile private var settingsJson: String? = null
    @Volatile private var settingsDirty = false
    @Volatile private var serviceStatusJson: String? = null
    @Volatile private var serviceStatusDirty = false
    @Volatile private var brainUpdateJson: String? = null
    @Volatile private var brainUpdateDirty = false
    @Volatile private var playbackQueueJson: String? = null
    @Volatile private var playbackQueueDirty = false
    @Volatile private var playbackOverlayNeedsArt = false
    @Volatile private var playbackTracksJson: String? = null
    @Volatile private var playbackTracksDirty = false
    @Volatile private var playbackInfoJson: String? = null
    @Volatile private var playbackInfoDirty = false
    @Volatile private var videoGeometryJson: String? = null
    @Volatile private var videoGeometryDirty = false

    // GL thread only.
    private var initialised = false
    private var freshContext = false
    private var lastFrameNanos = 0L
    private var lastFrameStatus = 0
    private val lowRateTick = Runnable { requestRenderOnly() }
    private val hideSurfaceTask = Runnable { applyPendingSurfaceHide() }
    private val ensureSurfaceVisibleTask = Runnable { ensureSurfaceVisibleOnMain() }

    init {
        setEGLContextClientVersion(3)
        // 2D overlay has no depth testing; dropping the 16-bit depth buffer saves ~4 MiB GPU RAM.
        setEGLConfigChooser(8, 8, 8, 8, 0, 0)
        holder.setFormat(PixelFormat.TRANSLUCENT)
        setZOrderMediaOverlay(true) // above the video surface, below the window's own views
        preserveEGLContextOnPause = true
        // The UI is authored for 1920x1080; never pay for a larger overlay on a 4K panel.
        if (resources.displayMetrics.widthPixels > UI_WIDTH) holder.setFixedSize(UI_WIDTH, UI_HEIGHT)
        setRenderer(this)
        renderMode = RENDERMODE_WHEN_DIRTY
        isFocusable = false // the Activity owns the remote
    }

    private fun requestRenderOnly() {
        if (!destroyed && !failed) renderRequester()
    }

    private fun scheduleRender() {
        ensureSurfaceVisible()
        requestRenderOnly()
    }

    /**
     * Cancels any pending API 29+ surface hide and synchronously restores `SurfaceControl`
     * visibility when called on the main thread. Safe to call from any thread or lifecycle hook.
     */
    fun ensureSurfaceVisible() {
        surfaceWakeGen.incrementAndGet()
        if (Looper.myLooper() == Looper.getMainLooper()) {
            ensureSurfaceVisibleOnMain()
        } else {
            main.removeCallbacks(hideSurfaceTask)
            if (surfaceHidden || pendingHideToken >= 0L) {
                main.postAtFrontOfQueue(ensureSurfaceVisibleTask)
            }
        }
    }

    private fun ensureSurfaceVisibleOnMain() {
        main.removeCallbacks(hideSurfaceTask)
        pendingHideToken = -1L
        if (!surfaceHidden) return
        if (!surfaceAvailable || !surfaceAttachedProvider() ||
            !EngineRenderPolicy.supportsSurfaceControlHiding(sdkIntProvider())
        ) {
            return
        }
        if (surfaceVisibilityApplier(true)) {
            surfaceHidden = false
        }
    }

    private fun scheduleSurfaceHide(token: Long) {
        if (destroyed || failed || surfaceHidden || pendingHideToken == token ||
            !EngineRenderPolicy.supportsSurfaceControlHiding(sdkIntProvider())
        ) {
            return
        }
        main.post {
            if (destroyed || failed || surfaceHidden) return@post
            if (surfaceWakeGen.get() != token) return@post
            if (!transparentIdle || hasPendingOpsOrState()) return@post
            if (pendingHideToken == token) return@post
            main.removeCallbacks(hideSurfaceTask)
            pendingHideToken = token
            main.postDelayed(hideSurfaceTask, EngineRenderPolicy.SURFACE_HIDE_SETTLE_MS)
        }
    }

    private fun applyPendingSurfaceHide() {
        val token = pendingHideToken
        pendingHideToken = -1L
        if (token < 0L || destroyed || failed || surfaceHidden) return
        if (!EngineRenderPolicy.supportsSurfaceControlHiding(sdkIntProvider())) return
        if (surfaceWakeGen.get() != token) return
        if (!transparentIdle || hasPendingOpsOrState()) return
        if (!surfaceAvailable || !surfaceAttachedProvider()) return
        // Publish surfaceHidden before hiding and before re-checking volatile wakeup state
        // (Dekker order): any concurrent off-main wakeup either bumps surfaceWakeGen before
        // our re-check or observes surfaceHidden == true and posts a show to main.
        surfaceHidden = true
        if (!surfaceVisibilityApplier(false)) {
            surfaceHidden = false
            return
        }
        if (surfaceWakeGen.get() != token || destroyed || failed || !transparentIdle ||
            !surfaceAvailable || !surfaceAttachedProvider()
        ) {
            ensureSurfaceVisibleOnMain()
        }
    }

    private fun resetSurfaceHideState() {
        surfaceWakeGen.incrementAndGet()
        main.removeCallbacks(hideSurfaceTask)
        main.removeCallbacks(ensureSurfaceVisibleTask)
        pendingHideToken = -1L
        surfaceHidden = false
    }

    override fun surfaceCreated(holder: SurfaceHolder) {
        super.surfaceCreated(holder)
        surfaceAvailable = true
        ensureSurfaceVisible()
    }

    override fun surfaceDestroyed(holder: SurfaceHolder) {
        surfaceAvailable = false
        resetSurfaceHideState()
        super.surfaceDestroyed(holder)
        if (pendingGpuRelease) {
            val onReleased = pendingOnReleased
            cancelPendingGpuRelease()
            releaseGpu(onReleased)
        }
    }

    override fun onDetachedFromWindow() {
        surfaceAvailable = false
        resetSurfaceHideState()
        super.onDetachedFromWindow()
    }

    override fun onPause() {
        main.removeCallbacks(lowRateTick)
        ensureSurfaceVisible()
        super.onPause()
        glPaused = true
    }

    override fun onResume() {
        cancelPendingGpuRelease()
        glPaused = false
        gpuReleased = false
        super.onResume()
        scheduleRender()
    }

    private fun cancelPendingGpuRelease() {
        pendingGpuRelease = false
        pendingOnReleased = null
    }

    override fun sendDpad(action: DpadAction) = sendDpad(action, repeat = false)

    override fun sendDpad(action: DpadAction, repeat: Boolean) {
        ops.add { dpadSender(action.code, repeat) }
        scheduleRender()
    }

    override fun sendSeekInput(direction: Int, repeat: Boolean): Boolean {
        if (!VelvetNativeBridge.seekInputAvailable()) return false
        ops.add {
            if (!VelvetNativeBridge.onSeekInput(direction, repeat)) {
                val fallbackAction = if (direction < 0) DpadAction.LEFT else DpadAction.RIGHT
                dpadSender(fallbackAction.code, repeat)
            }
        }
        scheduleRender()
        return true
    }

    override fun setHomeJson(json: String) = setHome(json, cached = false)

    override fun setCachedHomeJson(json: String) = setHome(json, cached = true)

    private fun setHome(json: String, cached: Boolean) {
        // Still coalesce Home, but keep its order relative to profile changes. A fast
        // replacement Home must never land just before the engine clears the old one.
        val revision = ++homeRevision
        ops.add { if (revision == homeRevision) homeSetter(json, cached) }
        scheduleRender()
    }

    override fun setStreamsJson(json: String) {
        ops.add { VelvetNativeBridge.nativeSetStreamsJson(json) }
        scheduleRender()
    }

    /** Queued, not sticky: every page matters and must arrive in order. */
    override fun setFeedJson(json: String, append: Boolean, gen: Int) {
        ops.add { VelvetNativeBridge.nativeSetFeedJson(json, append, gen) }
        scheduleRender()
    }

    /** Sticky, so it is replayed after a context loss, atomically paired with the active viewer generation. */
    override fun setDiscoveryJson(json: String) = setDiscovery(json, afterWatching = false)

    /** One that takes the place of a catalog the engine has not seen yet has more to say than what was watched. */
    override fun setDiscoveryAfterWatching(json: String) =
        setDiscovery(json, afterWatching = discovery?.let { it.applied || it.afterWatching } == true)

    private fun setDiscovery(json: String, afterWatching: Boolean) {
        discovery = Discovery(requestedViewer, json, afterWatching)
        discoveryDirty = true
        scheduleRender()
    }

    override fun setLibraryFacetsJson(json: String) {
        ops.add { VelvetNativeBridge.nativeSetLibraryFacetsJson(json) }
        scheduleRender()
    }

    override fun setCollectionJson(json: String, gen: Int) {
        ops.add { VelvetNativeBridge.nativeSetCollectionJson(json, gen) }
        scheduleRender()
    }

    override fun setExtrasJson(json: String, gen: Int) {
        ops.add { VelvetNativeBridge.nativeSetExtrasJson(json, gen) }
        scheduleRender()
    }

    override fun setSeriesJson(json: String) {
        ops.add { VelvetNativeBridge.nativeSetSeriesJson(json) }
        scheduleRender()
    }

    override fun setPairingJson(json: String) {
        if (json.isEmpty()) {
            ops.add { VelvetNativeBridge.nativeSetPairingJson(json) }
            scheduleRender()
            return
        }
        pairingJson = json
        pairingDirty = true
        scheduleRender()
    }

    override fun setResumePromptJson(json: String): Boolean {
        if (!VelvetNativeBridge.resumePromptAvailable()) return false
        ops.add { VelvetNativeBridge.setResumePromptJson(json) }
        scheduleRender()
        return true
    }

    override fun remoteSkipSegment(
        playbackId: String,
        offerId: String,
        onUnsupported: () -> Unit,
    ): Boolean {
        if (!VelvetNativeBridge.remoteSkipSegmentAvailable()) return false
        ops.add {
            if (VelvetNativeBridge.remoteSkipSegment(playbackId, offerId) ==
                VelvetNativeBridge.RemoteSkipResult.UNSUPPORTED
            ) {
                main.post(onUnsupported)
            }
        }
        scheduleRender()
        return true
    }

    override fun setPlaybackQueueJson(json: String) {
        playbackQueueJson = json
        playbackQueueDirty = true
        scheduleRender()
    }

    override fun setPlaybackOverlayNeedsArt(needsArt: Boolean) {
        playbackOverlayNeedsArt = needsArt
        if (needsArt && textures.isNotEmpty()) scheduleRender()
    }

    override fun setPlaybackState(state: PlaybackState) {
        if (state == playback) return
        playback = state
        playbackDirty = true
        scheduleRender()
    }

    override fun setSubtitleSettings(style: String, size: String, streamStyling: String) {
        val next = Triple(style, size, streamStyling)
        if (next == subtitleSettings) return
        subtitleSettings = next
        subtitleSettingsDirty = true
        scheduleRender()
    }

    override fun setNavSound(sound: String) {
        if (sound == navSound) return
        navSound = sound
        navSoundDirty = true
        scheduleRender()
    }

    override fun setSettingsJson(json: String) {
        if (json == settingsJson) return
        settingsJson = json
        settingsDirty = true
        scheduleRender()
    }

    override fun setServiceStatusJson(json: String) {
        if (json == serviceStatusJson) return
        serviceStatusJson = json
        serviceStatusDirty = true
        scheduleRender()
    }
    override fun setBrainUpdateJson(json: String) {
        if (json == brainUpdateJson) return
        brainUpdateJson = json
        brainUpdateDirty = true
        scheduleRender()
    }

    override fun setPlaybackTracksJson(json: String) {
        if (json == playbackTracksJson) return
        playbackTracksJson = json
        playbackTracksDirty = true
        scheduleRender()
    }

    override fun setPlaybackInfoJson(json: String) {
        if (json == playbackInfoJson) return
        playbackInfoJson = json
        playbackInfoDirty = true
        scheduleRender()
    }

    override fun setVideoGeometryJson(json: String) {
        if (json == videoGeometryJson) return
        videoGeometryJson = json
        videoGeometryDirty = true
        scheduleRender()
    }

    /** Queued, not sticky: one-shot history action results must not replay on surface recreate. */
    override fun setHistoryActionJson(json: String) {
        ops.add { historyActionSetter(json) }
        scheduleRender()
    }

    override fun setHistoryActionJson(json: String, viewerChanged: Boolean) {
        if (!viewerChanged) return setHistoryActionJson(json)
        val next = ++requestedViewer
        ops.add {
            // A fast stop/start may have coalesced to just the new session. End the old
            // viewer's active state before Zig resets it and emits a Stop for the new one.
            if (renderedPlaying) {
                playbackSetter(PlaybackState(false, false, 0f, 0f, "", ""))
                renderedPlaying = false
            }
            historyActionSetter(json)
            renderedViewer = next
        }
        scheduleRender()
    }

    /** Queued: a strip answer belongs to the Detail that asked for it, never a later one. */
    override fun setConnectionsJson(json: String) {
        ops.add { VelvetNativeBridge.nativeSetConnectionsJson(json) }
        scheduleRender()
    }

    /** Queued: the engine drops answers for any wall it is no longer showing. */
    override fun setConnectionWallJson(json: String) {
        ops.add { VelvetNativeBridge.nativeSetConnectionWallJson(json) }
        scheduleRender()
    }

    /**
     * Queued rather than sticky: the next idle state would overwrite a sticky one before the
     * GL thread saw it. If a feature has started by the time this runs, that already ended
     * the trailer, and sending "not playing" now would close the feature's OSD.
     */
    override fun notifyTrailerStopped() {
        ops.add {
            if (playback?.playing != true) {
                VelvetNativeBridge.nativeSetPlaybackState(false, false, 0f, 0f, "", TRAILER_STOPPED_BADGE)
            }
        }
        scheduleRender()
    }

    /** Called from the artwork decoder threads. */
    override fun uploadTexture(key: String, art: DecodedArt, priority: Boolean): List<String> {
        if (destroyed) {
            art.release()
            return emptyList()
        }
        val dropped = textures.offer(
            PendingTexture(
                key = key,
                width = art.width,
                height = art.height,
                buffer = art.buffer,
                byteCount = art.byteCount,
                variant = art.variant.ordinal,
                priority = priority,
                glFormat = art.glFormat,
                levels = art.levels,
                onRelease = { art.release() },
            ),
        )
        if (!transparentIdle && (playback?.playing != true || playbackOverlayNeedsArt)) {
            scheduleRender()
        }
        return dropped
    }

    override fun dropStagedArt(keepPriority: Boolean): List<String> = textures.drop(keepPriority)

    /**
     * [preserveEGLContextOnPause] keeps the textures across a stop, and the GL thread reads it only
     * as it pauses, so this resumes and pauses again with it off. The next resume creates a context
     * and takes the lost-context path: [onSurfaceCreated], `nativeInit`,
     * [Listener.onEngineRecreated].
     *
     * A stopped view can still have its surface (API 25 destroys it later, or keeps it), and a
     * resumed GL thread would draw on it, so the release waits for [surfaceDestroyed].
     */
    override fun releaseGpu(onReleased: (() -> Unit)?) {
        if (destroyed || !glPaused) return
        if (!gpuReleased) {
            if (surfaceAvailable) {
                pendingGpuRelease = true
                pendingOnReleased = onReleased
                return
            }
            try {
                preserveEGLContextOnPause = false
                contextBouncer()
                gpuReleased = true
            } finally {
                preserveEGLContextOnPause = true
            }
        }
        onReleased?.invoke()
    }

    /** Releases the engine on its own thread. Call before the view goes away. */
    fun destroyEngine() {
        if (destroyed) return
        destroyed = true
        cancelPendingGpuRelease()
        main.removeCallbacks(lowRateTick)
        ensureSurfaceVisible()
        val done = CountDownLatch(1)
        queueEvent {
            if (initialised) {
                guard("nativeDestroy") { VelvetNativeBridge.nativeDestroy() }
                initialised = false
            }
            done.countDown()
        }
        // Detaching ends the GL thread, so waiting then would only stall the main thread.
        if (isAttachedToWindow) {
            try {
                done.await(500, TimeUnit.MILLISECONDS)
            } catch (_: InterruptedException) {
                Thread.currentThread().interrupt()
            }
        }
        textures.clear()
        ops.clear()
    }

    override fun onSurfaceCreated(gl: GL10?, config: EGLConfig?) {
        freshContext = true
        transparentIdle = false
        ensureSurfaceVisible()
        // After a lost context, pending uploads are stale: the shell re-requests its art.
        // Before the first init they are simply early, and still wanted.
        if (initialised) textures.clear()
    }

    override fun onSurfaceChanged(gl: GL10?, width: Int, height: Int) {
        if (destroyed) return
        guard("nativeInit/nativeResize") {
            if (!freshContext && initialised) {
                VelvetNativeBridge.nativeResize(width, height)
                scheduleRender()
                return@guard
            }
            val recreated = initialised
            initialised = false
            // No nativeDestroy first: nativeInit keeps the UI state across a lost context and
            // only rebuilds GL resources.
            val startNanos = System.nanoTime()
            shaderCacheDirSetter(File(context.cacheDir, "velvet-shaders").absolutePath)
            val initResult = nativeInitializer(width, height)
            if (initResult != 0) {
                failed = true
                Log.e(TAG, "nativeInit ${width}x${height} failed with code $initResult (recreated=$recreated)")
                val reason = if (recreated) {
                    "nativeInit failed after EGL recreate (code=$initResult)"
                } else {
                    "nativeInit failed (code=$initResult)"
                }
                main.post { listener.onEngineFailed(reason) }
                return@guard
            }
            val compressedFormats = compressedArtFormatsQuerier()
            val etc2Supported = (compressedFormats and Etc2Art.COMPRESSED_FORMAT_BIT_ETC2_RGB8) != 0
            val ms = (System.nanoTime() - startNanos) / 1_000_000
            Log.i(TAG, "nativeInit ${width}x${height} took ${ms}ms (etc2=$etc2Supported)")
            main.post { listener.onCompressedArtSupportChanged(etc2Supported) }
            initialised = true
            freshContext = false
            transparentIdle = false
            lastFrameNanos = 0L
            lastFrameStatus = 0
            // Home is not replayed here: a home that leads with search results would pull the
            // viewer back to Search. onEngineRecreated republishes it without that.
            if (discovery?.viewer == requestedViewer) discoveryDirty = true
            pairingDirty = pairingJson != null
            playbackQueueDirty = playbackQueueJson != null
            playbackDirty = playback != null
            subtitleSettingsDirty = subtitleSettings != null
            navSoundDirty = navSound != null
            settingsDirty = settingsJson != null
            serviceStatusDirty = serviceStatusJson != null
            brainUpdateDirty = brainUpdateJson != null
            playbackTracksDirty = playbackTracksJson != null
            playbackInfoDirty = playbackInfoJson != null
            videoGeometryDirty = videoGeometryJson != null
            if (recreated) main.post { listener.onEngineRecreated() }
            scheduleRender()
        }
    }

    /** GL thread. Keep earlier operations ordered through the viewer change, then apply
     * that viewer's discovery, playhead, and skip markers before queued Home/feed ops. */
    internal fun applyViewerAndPlayback() {
        val viewer = requestedViewer
        while (renderedViewer != viewer) (ops.poll() ?: return).invoke()
        if (discoveryDirty) {
            discoveryDirty = false
            val entry = discovery
            if (viewer != requestedViewer || (entry != null && entry.viewer > renderedViewer)) {
                discoveryDirty = true
                return
            }
            if (entry != null && entry.viewer == renderedViewer) {
                entry.applied = true
                discoverySetter(if (entry.afterWatching) EnginePayloads.afterWatching(entry.json) else entry.json)
            }
        }
        if (playbackDirty) {
            playbackDirty = false
            val state = playback
            if (viewer != requestedViewer) {
                playbackDirty = true
                return
            }
            if (state != null) {
                playbackSetter(state)
                renderedPlaying = state.playing
            }
        }
        if (playbackQueueDirty) {
            playbackQueueDirty = false
            val queue = playbackQueueJson
            if (viewer != requestedViewer) {
                playbackQueueDirty = true
                return
            }
            queue?.let(playbackQueueSetter)
        }
    }

    override fun onDrawFrame(gl: GL10?) {
        if (failed || destroyed || !initialised) return
        guard("frame") {
            val frameWakeGen = surfaceWakeGen.get()
            applyViewerAndPlayback()
            if (pairingDirty) {
                pairingDirty = false
                pairingJson?.let { VelvetNativeBridge.nativeSetPairingJson(it) }
            }
            if (subtitleSettingsDirty) {
                subtitleSettingsDirty = false
                subtitleSettings?.let { (style, size, styling) ->
                    VelvetNativeBridge.nativeSetSubtitleSettings(style, size, styling)
                }
            }
            if (navSoundDirty) {
                navSoundDirty = false
                navSound?.let { VelvetNativeBridge.nativeSetNavSound(it) }
            }
            if (settingsDirty) {
                settingsDirty = false
                settingsJson?.let { VelvetNativeBridge.nativeSetSettingsJson(it) }
            }
            if (serviceStatusDirty) {
                serviceStatusDirty = false
                serviceStatusJson?.let { VelvetNativeBridge.setServiceStatusJson(it) }
            }
            if (brainUpdateDirty) {
                brainUpdateDirty = false
                brainUpdateJson?.let { VelvetNativeBridge.setBrainUpdateJson(it) }
            }
            if (playbackTracksDirty) {
                playbackTracksDirty = false
                playbackTracksJson?.let { VelvetNativeBridge.nativeSetPlaybackTracksJson(it) }
            }
            if (playbackInfoDirty) {
                playbackInfoDirty = false
                playbackInfoJson?.let { VelvetNativeBridge.setPlaybackInfoJson(it) }
            }
            if (videoGeometryDirty) {
                videoGeometryDirty = false
                videoGeometryJson?.let { VelvetNativeBridge.setVideoGeometryJson(it) }
            }
            while (true) (ops.poll() ?: break).invoke()

            val inMediaPlayback = playback?.playing == true
            val allowTextureUploads = !inMediaPlayback || playbackOverlayNeedsArt
            if (allowTextureUploads) {
                uploadWithinBudget()
            }

            val now = System.nanoTime()
            val dt = if (lastFrameNanos == 0L) 1f / 60f else (now - lastFrameNanos) / 1_000_000_000f
            lastFrameNanos = now
            frameRunner(dt.coerceIn(0f, EngineRenderPolicy.MAX_FRAME_DELTA_SECS))

            // Every frame, not gated on frameStatus(): a D-pad move wakes exactly one dirty-mode
            // frame, and its tick must reach NavSoundPlayer from that same frame.
            val navCode = navSoundPoller()
            if (navCode != 0) {
                NavSound.fromCode(navCode)?.takeIf { it != NavSound.OFF }?.let { sound ->
                    main.post { listener.onNavSound(sound) }
                }
            }

            val status = frameStatusPoller()
            lastFrameStatus = status
            val nowTransparentIdle = EngineRenderPolicy.isTransparentIdle(status)
            transparentIdle = nowTransparentIdle
            if (!nowTransparentIdle && (surfaceHidden || pendingHideToken >= 0L)) {
                ensureSurfaceVisible()
            }

            if (EngineRenderPolicy.shouldPollCommands(status)) {
                val viewer = renderedViewer
                for (i in 0 until MAX_COMMANDS_PER_FRAME) {
                    val command = commandPoller() ?: break
                    main.post { if (viewer == requestedViewer) listener.onEngineCommand(command) }
                }
            }

            val hasPendingOpsOrState = hasPendingOpsOrState()
            val hasPendingTextures = allowTextureUploads && textures.isNotEmpty()
            if (EngineRenderPolicy.shouldRequestNextFrame(status, hasPendingOpsOrState, hasPendingTextures)) {
                main.removeCallbacks(lowRateTick)
                requestRenderOnly()
            } else if (EngineRenderPolicy.wantsLowRateFrames(status)) {
                // Keep lastFrameNanos: the next frame carries the real elapsed time.
                main.removeCallbacks(lowRateTick)
                main.postDelayed(lowRateTick, EngineRenderPolicy.LOW_RATE_FRAME_MS)
            } else {
                // Idle: no slow tick may wake a frame later, and the next wakeup gets a clean
                // 16.7 ms step.
                main.removeCallbacks(lowRateTick)
                lastFrameNanos = 0L
            }

            if (EngineRenderPolicy.shouldScheduleSurfaceHide(
                    sdkInt = sdkIntProvider(),
                    status = status,
                    hasPendingOpsOrState = hasPendingOpsOrState,
                ) && surfaceWakeGen.get() == frameWakeGen
            ) {
                scheduleSurfaceHide(frameWakeGen)
            }
        }
    }

    internal fun hasPendingOpsOrState(): Boolean =
        !ops.isEmpty() || discoveryDirty || pairingDirty || playbackQueueDirty ||
            playbackDirty || subtitleSettingsDirty || navSoundDirty || settingsDirty ||
            serviceStatusDirty ||
            brainUpdateDirty || playbackTracksDirty || playbackInfoDirty || videoGeometryDirty

    /** Spreads artwork across frames without overshooting budget so Mali stays at 60 fps. */
    private fun uploadWithinBudget() {
        var uploaded = 0
        var count = 0
        while (count < MAX_UPLOADS_PER_FRAME) {
            val remaining = UPLOAD_BYTES_PER_FRAME - uploaded
            val t = textures.pollWithinBudget(remaining, forceOne = count == 0) ?: return
            var compressedStatus = 0
            try {
                if (t.glFormat != 0) {
                    compressedStatus = VelvetNativeBridge.uploadTextureCompressed(
                        t.key, t.buffer, t.byteCount, t.width, t.height, t.glFormat, t.levels,
                    )
                } else {
                    VelvetNativeBridge.uploadTexture(t.key, t.buffer, t.byteCount, t.width, t.height, t.variant)
                }
            } finally {
                t.release()
            }
            if (compressedStatus != 0) {
                val permanent = compressedStatus == 1
                main.post { listener.onCompressedUploadFailed(t.key, permanent) }
            }
            uploaded += t.byteCount
            count++
        }
    }

    /** A missing symbol or a Java-side throw drops to the fallback canvas instead of crashing. */
    private inline fun guard(stage: String, block: () -> Unit) {
        if (failed) return
        try {
            block()
        } catch (e: Throwable) {
            failed = true
            main.removeCallbacks(lowRateTick)
            ensureSurfaceVisible()
            Log.e(TAG, "Engine failed during $stage", e)
            val reason = "$stage failed: ${e.javaClass.simpleName}: ${e.message}"
            main.post { listener.onEngineFailed(reason) }
        }
    }

    companion object {
        const val TRAILER_STOPPED_BADGE = "TRAILER_STOPPED"

        private const val TAG = "VelvetEngineView"
        private const val UI_WIDTH = 1920
        private const val UI_HEIGHT = 1080
        /** Cap per-frame upload budget at 4 MiB (always allowing at least 1 texture) for smooth Mali pacing. */
        const val UPLOAD_BYTES_PER_FRAME = 4 * 1024 * 1024
        /** Cap per-frame upload count so 8x-smaller ETC2 textures never burst-upload dozens in one frame. */
        const val MAX_UPLOADS_PER_FRAME = 8
        private const val MAX_COMMANDS_PER_FRAME = 16
    }
}
