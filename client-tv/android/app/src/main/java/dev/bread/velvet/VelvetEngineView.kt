package dev.bread.velvet

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.PixelFormat
import android.opengl.GLSurfaceView
import android.os.Handler
import android.os.Looper
import android.util.Log
import java.util.concurrent.ConcurrentLinkedQueue
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import javax.microedition.khronos.egl.EGLConfig
import javax.microedition.khronos.opengles.GL10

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
) : GLSurfaceView(context), GLSurfaceView.Renderer {

    /** All callbacks arrive on the main thread. */
    interface Listener {
        fun onEngineCommand(json: String)

        /** The EGL context was rebuilt, so every uploaded texture is gone. */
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

    private class Texture(val key: String, val width: Int, val height: Int, val rgba: ByteArray)

    private val main = Handler(Looper.getMainLooper())
    private val ops = ConcurrentLinkedQueue<() -> Unit>()
    private val textures = ConcurrentLinkedQueue<Texture>()

    // Sticky state: only the latest value matters, and it is replayed after a context loss.
    @Volatile private var homeJson: String? = null
    @Volatile private var homeDirty = false
    @Volatile private var discoveryJson: String? = null
    @Volatile private var discoveryDirty = false
    @Volatile private var playback: PlaybackState? = null
    @Volatile private var playbackDirty = false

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

    fun sendDpad(action: DpadAction) {
        ops.add { VelvetNativeBridge.nativeOnDpad(action.code) }
    }

    fun setHomeJson(json: String) {
        homeJson = json
        homeDirty = true
    }

    fun setStreamsJson(json: String) {
        ops.add { VelvetNativeBridge.nativeSetStreamsJson(json) }
    }

    /** Queued, not sticky: every page matters and must arrive in order. */
    fun setFeedJson(json: String, append: Boolean) {
        ops.add { VelvetNativeBridge.nativeSetFeedJson(json, append) }
    }

    /** Sticky, so it is replayed after a context loss. */
    fun setDiscoveryJson(json: String) {
        discoveryJson = json
        discoveryDirty = true
    }

    fun setSeriesJson(json: String) {
        ops.add { VelvetNativeBridge.nativeSetSeriesJson(json) }
    }

    fun setPlaybackState(state: PlaybackState) {
        if (state == playback) return
        playback = state
        playbackDirty = true
    }

    /** Thread-safe; called from the artwork decoder threads. */
    fun uploadTexture(key: String, width: Int, height: Int, rgba: ByteArray) {
        textures.add(Texture(key, width, height, rgba))
    }

    /** Releases the engine on its own thread. Call before the view goes away. */
    fun destroyEngine() {
        val done = CountDownLatch(1)
        queueEvent {
            if (initialised) {
                guard("nativeDestroy") { VelvetNativeBridge.nativeDestroy() }
                initialised = false
            }
            done.countDown()
        }
        try {
            done.await(500, TimeUnit.MILLISECONDS)
        } catch (_: InterruptedException) {
            Thread.currentThread().interrupt()
        }
        textures.clear()
        ops.clear()
    }

    override fun onSurfaceCreated(gl: GL10?, config: EGLConfig?) {
        freshContext = true
    }

    override fun onSurfaceChanged(gl: GL10?, width: Int, height: Int) {
        guard("nativeInit/nativeResize") {
            if (!freshContext && initialised) {
                VelvetNativeBridge.nativeResize(width, height)
                return@guard
            }
            val recreated = initialised
            if (recreated) VelvetNativeBridge.nativeDestroy()
            initialised = false
            VelvetNativeBridge.nativeInit(width, height)
            initialised = true
            freshContext = false
            lastFrameNanos = 0L
            discoveryDirty = discoveryJson != null
            homeDirty = homeJson != null
            playbackDirty = playback != null
            if (recreated) main.post { listener.onEngineRecreated() }
        }
    }

    override fun onDrawFrame(gl: GL10?) {
        if (failed || !initialised) return
        guard("frame") {
            // Before home and the queued feed pages, which belong to its categories.
            if (discoveryDirty) {
                discoveryDirty = false
                discoveryJson?.let { VelvetNativeBridge.nativeSetDiscoveryJson(it) }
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
            while (true) (ops.poll() ?: break).invoke()
            uploadWithinBudget()

            val now = System.nanoTime()
            val dt = if (lastFrameNanos == 0L) 1f / 60f else (now - lastFrameNanos) / 1_000_000_000f
            lastFrameNanos = now
            VelvetNativeBridge.nativeFrame(dt.coerceIn(0f, 0.1f))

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

    private companion object {
        const val TAG = "VelvetEngineView"
        const val UI_WIDTH = 1920
        const val UI_HEIGHT = 1080
        const val UPLOAD_BYTES_PER_FRAME = 3 * 1024 * 1024
        const val MAX_COMMANDS_PER_FRAME = 16
    }
}
