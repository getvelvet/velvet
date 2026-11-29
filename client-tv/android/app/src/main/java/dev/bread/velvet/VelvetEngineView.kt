package dev.bread.velvet

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.PixelFormat
import android.opengl.GLSurfaceView
import android.os.Handler
import android.os.Looper
import android.util.Log
import java.io.File
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import javax.microedition.khronos.egl.EGLConfig
import javax.microedition.khronos.opengles.GL10

/**
 * What the shell sends the engine. [VelvetEngineView] is the real one; tests record it.
 * Every method is safe to call from the main thread.
 */
interface EngineLink {
    fun sendDpad(action: DpadAction)

    fun setHomeJson(json: String)

    fun setStreamsJson(json: String)

    fun setFeedJson(json: String, append: Boolean)

    fun setDiscoveryJson(json: String)

    fun setSeriesJson(json: String)

    fun setPairingJson(json: String)

    fun setPlaybackState(state: VelvetEngineView.PlaybackState)

    fun setSubtitleSettings(style: String, size: String, streamStyling: String) = Unit

    fun setNavSound(sound: String) = Unit

    fun setSettingsJson(json: String) = Unit

    /** A trailer the engine asked for is over, and it was not the engine that stopped it. */
    fun notifyTrailerStopped()

    /** Thread-safe. Returns the keys of pending uploads dropped to make room. */
    fun uploadTexture(key: String, art: DecodedArt, priority: Boolean): List<String>
}

/**
 * Translucent GLES 3 surface hosting the engine UI above the video `SurfaceView`.
 *
 * Every public method is safe to call from the main thread: work is queued and run inside
 * `onDrawFrame`, which is the only point where the engine is initialised and a context is
 * guaranteed current.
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
    @Volatile private var destroyed = false

    // Sticky state: only the latest value matters, and it is replayed after a context loss.
    @Volatile private var homeJson: String? = null
    @Volatile private var homeDirty = false
    @Volatile private var discoveryJson: String? = null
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

    // GL thread only.
    private var initialised = false
    private var freshContext = false
    private var failed = false
    private var lastFrameNanos = 0L

    init {
        setEGLContextClientVersion(3)
        setEGLConfigChooser(8, 8, 8, 8, 16, 0)
        holder.setFormat(PixelFormat.TRANSLUCENT)
        setZOrderMediaOverlay(true) // above the video surface, below the window's own views
        preserveEGLContextOnPause = true
        // The UI is authored for 1920x1080; never pay for a larger overlay on a 4K panel.
        if (resources.displayMetrics.widthPixels > UI_WIDTH) holder.setFixedSize(UI_WIDTH, UI_HEIGHT)
        setRenderer(this)
        renderMode = RENDERMODE_CONTINUOUSLY
        isFocusable = false // the Activity owns the remote
    }

    override fun sendDpad(action: DpadAction) {
        ops.add { VelvetNativeBridge.nativeOnDpad(action.code) }
    }

    override fun setHomeJson(json: String) {
        homeJson = json
        homeDirty = true
    }

    override fun setStreamsJson(json: String) {
        ops.add { VelvetNativeBridge.nativeSetStreamsJson(json) }
    }

    /** Queued, not sticky: every page matters and must arrive in order. */
    override fun setFeedJson(json: String, append: Boolean) {
        ops.add { VelvetNativeBridge.nativeSetFeedJson(json, append) }
    }

    /** Sticky, so it is replayed after a context loss. */
    override fun setDiscoveryJson(json: String) {
        discoveryJson = json
        discoveryDirty = true
    }

    override fun setSeriesJson(json: String) {
        ops.add { VelvetNativeBridge.nativeSetSeriesJson(json) }
    }

    override fun setPairingJson(json: String) {
        if (json.isEmpty()) {
            ops.add { VelvetNativeBridge.nativeSetPairingJson(json) }
            return
        }
        pairingJson = json
        pairingDirty = true
    }

    override fun setPlaybackState(state: PlaybackState) {
        if (state == playback) return
        playback = state
        playbackDirty = true
    }

    override fun setSubtitleSettings(style: String, size: String, streamStyling: String) {
        val next = Triple(style, size, streamStyling)
        if (next == subtitleSettings) return
        subtitleSettings = next
        subtitleSettingsDirty = true
    }

    override fun setNavSound(sound: String) {
        if (sound == navSound) return
        navSound = sound
        navSoundDirty = true
    }

    override fun setSettingsJson(json: String) {
        if (json == settingsJson) return
        settingsJson = json
        settingsDirty = true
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
    }

    /** Called from the artwork decoder threads. */
    override fun uploadTexture(key: String, art: DecodedArt, priority: Boolean): List<String> {
        if (destroyed) return emptyList()
        return textures.offer(PendingTexture(key, art.width, art.height, art.rgba, priority))
    }

    /** Releases the engine on its own thread. Call before the view goes away. */
    fun destroyEngine() {
        if (destroyed) return
        destroyed = true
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
        // After a lost context, pending uploads are stale: the shell re-requests its art.
        // Before the first init they are simply early, and still wanted.
        if (initialised) textures.clear()
    }

    override fun onSurfaceChanged(gl: GL10?, width: Int, height: Int) {
        if (destroyed) return
        guard("nativeInit/nativeResize") {
            if (!freshContext && initialised) {
                VelvetNativeBridge.nativeResize(width, height)
                return@guard
            }
            val recreated = initialised
            initialised = false
            // No nativeDestroy first: nativeInit keeps the UI state across a lost context and
            // only rebuilds GL resources.
            val startNanos = System.nanoTime()
            VelvetNativeBridge.nativeSetShaderCacheDir(File(context.cacheDir, "velvet-shaders").absolutePath)
            VelvetNativeBridge.nativeInit(width, height)
            val ms = (System.nanoTime() - startNanos) / 1_000_000
            Log.i(TAG, "nativeInit ${width}x${height} took ${ms}ms")
            initialised = true
            freshContext = false
            lastFrameNanos = 0L
            // Home is not replayed here: a home that leads with search results would pull the
            // viewer back to Search. onEngineRecreated republishes it without that.
            discoveryDirty = discoveryJson != null
            pairingDirty = pairingJson != null
            playbackDirty = playback != null
            subtitleSettingsDirty = subtitleSettings != null
            navSoundDirty = navSound != null
            settingsDirty = settingsJson != null
            if (recreated) main.post { listener.onEngineRecreated() }
        }
    }

    override fun onDrawFrame(gl: GL10?) {
        if (failed || destroyed || !initialised) return
        guard("frame") {
            // Before home and the queued feed pages, which belong to its categories.
            if (discoveryDirty) {
                discoveryDirty = false
                discoveryJson?.let { VelvetNativeBridge.nativeSetDiscoveryJson(it) }
            }
            if (pairingDirty) {
                pairingDirty = false
                pairingJson?.let { VelvetNativeBridge.nativeSetPairingJson(it) }
            }
            if (homeDirty) {
                homeDirty = false
                homeJson?.let { VelvetNativeBridge.nativeSetHomeJson(it) }
            }
            if (playbackDirty) {
                playbackDirty = false
                playback?.let {
                    VelvetNativeBridge.nativeSetPlaybackState(
                        it.playing, it.paused, it.posSecs, it.durSecs, it.title, it.badge,
                    )
                }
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
            while (true) (ops.poll() ?: break).invoke()
            uploadWithinBudget()

            val now = System.nanoTime()
            val dt = if (lastFrameNanos == 0L) 1f / 60f else (now - lastFrameNanos) / 1_000_000_000f
            lastFrameNanos = now
            VelvetNativeBridge.nativeFrame(dt.coerceIn(0f, 0.1f))

            val navCode = VelvetNativeBridge.nativePollNavSound()
            if (navCode != 0) {
                NavSound.fromCode(navCode)?.takeIf { it != NavSound.OFF }?.let { sound ->
                    main.post { listener.onNavSound(sound) }
                }
            }

            for (i in 0 until MAX_COMMANDS_PER_FRAME) {
                val command = VelvetNativeBridge.nativePollCommand() ?: break
                main.post { listener.onEngineCommand(command) }
            }
        }
    }

    /** Spreads artwork across frames so a burst of decodes cannot drop the UI below 60 fps. */
    private fun uploadWithinBudget() {
        var uploaded = 0
        while (uploaded < UPLOAD_BYTES_PER_FRAME) {
            val t = textures.poll() ?: return
            VelvetNativeBridge.nativeUploadTextureRgba(t.key, t.width, t.height, t.rgba)
            uploaded += t.rgba.size
        }
    }

    /** A missing symbol or a Java-side throw drops to the fallback canvas instead of crashing. */
    private inline fun guard(stage: String, block: () -> Unit) {
        if (failed) return
        try {
            block()
        } catch (e: Throwable) {
            failed = true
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
        /** Room for one 1280x720 backdrop and a few posters. */
        private const val UPLOAD_BYTES_PER_FRAME = 6 * 1024 * 1024
        private const val MAX_COMMANDS_PER_FRAME = 16
    }
}
