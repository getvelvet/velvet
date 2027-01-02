package tv.getvelvet

import android.os.SystemClock
import android.util.Log
import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean

/**
 * JNI surface of `libvelvet_engine.so` (Zig + Clay + GLES 3.2, built by `client-tv/engine`).
 *
 * This is a Kotlin `object` without `@JvmStatic`, so every export has the shape
 * `Java_tv_getvelvet_VelvetNativeBridge_<name>(JNIEnv*, jobject, ...)`.
 *
 * Threading: [VelvetEngineView] makes every GL call from the one GL thread with the EGL context
 * current. [nativePreloadAtlas] is the sole entry point designed to run early on a background
 * thread before EGL/GL init.
 *
 * Value conventions are documented in `client-tv/android/README.md` ("Engine contract").
 */
object VelvetNativeBridge {
    private const val TAG = "VelvetNative"
    private const val LIBRARY = "velvet_engine"

    private val atlasPreloadStarted = AtomicBoolean(false)
    @Volatile private var frameStatusSupported = true
    @Volatile private var directUploadSupported = true
    @Volatile private var dpadExSupported = true
    @Volatile private var seekInputSupported = true
    @Volatile private var resumePromptSupported = true
    @Volatile private var remoteSkipSegmentSupported = true
    @Volatile private var playbackInfoSupported = true
    @Volatile private var videoGeometrySupported = true
    @Volatile private var compressedArtSupported = true
    @Volatile private var brainUpdateSupported = true
    @Volatile private var serviceStatusSupported = true

    /** Null when the library loaded; otherwise why the shell is running its fallback canvas. */
    val loadError: String? = try {
        System.loadLibrary(LIBRARY)
        Log.i(TAG, "Loaded lib$LIBRARY.so")
        null
    } catch (e: UnsatisfiedLinkError) {
        Log.w(TAG, "lib$LIBRARY.so is not available, using the fallback canvas: ${e.message}")
        "lib$LIBRARY.so not bundled for this ABI"
    } catch (e: SecurityException) {
        Log.w(TAG, "lib$LIBRARY.so was blocked: ${e.message}")
        "lib$LIBRARY.so could not be loaded"
    }

    /** Inflates the embedded glyph atlas on a background thread to overlap with view/EGL setup. */
    fun preloadAtlasAsync() {
        if (loadError != null || !atlasPreloadStarted.compareAndSet(false, true)) return
        Thread({
            val startMs = SystemClock.elapsedRealtime()
            try {
                nativePreloadAtlas()
                Log.i(TAG, "nativePreloadAtlas took ${SystemClock.elapsedRealtime() - startMs}ms")
            } catch (_: UnsatisfiedLinkError) {
                Log.d(TAG, "nativePreloadAtlas not exported by this lib$LIBRARY.so")
            }
        }, "velvet-atlas-preload").apply {
            isDaemon = true
            start()
        }
    }

    /** Returns frame status bitmask, falling back to legacy continuous+poll flags if unexported. */
    fun frameStatus(): Int {
        if (!frameStatusSupported) return EngineRenderPolicy.LEGACY_STATUS
        return try {
            nativeFrameStatus()
        } catch (_: UnsatisfiedLinkError) {
            frameStatusSupported = false
            Log.d(TAG, "nativeFrameStatus not exported by this lib$LIBRARY.so; using legacy flags")
            EngineRenderPolicy.LEGACY_STATUS
        }
    }

    /** Zero-copy direct-buffer upload when exported, falling back to ByteArray upload otherwise. */
    fun uploadTexture(key: String, rgba: ByteBuffer, byteCount: Int, width: Int, height: Int, variant: Int) {
        if (directUploadSupported && rgba.isDirect) {
            try {
                rgba.position(0)
                rgba.limit(byteCount)
                if (nativeUploadTextureDirect(key, rgba, width, height, variant)) return
            } catch (_: UnsatisfiedLinkError) {
                directUploadSupported = false
                Log.d(TAG, "nativeUploadTextureDirect not exported by this lib$LIBRARY.so; using ByteArray fallback")
            }
        }
        val bytes = bufferToByteArray(rgba, byteCount)
        nativeUploadTextureRgba(key, width, height, bytes)
    }

    /** Returns the active GL context's supported compressed artwork bitmask, or 0 if unsupported/unexported. */
    fun compressedArtFormats(): Int {
        if (!compressedArtSupported) return 0
        return try {
            nativeCompressedArtFormats()
        } catch (_: UnsatisfiedLinkError) {
            compressedArtSupported = false
            Log.d(TAG, "nativeCompressedArtFormats not exported by this lib$LIBRARY.so")
            0
        }
    }

    /**
     * Zero-copy direct-buffer compressed texture upload (ETC2 mip chain).
     * Returns `0` on success, `1` on permanent format/GL rejection or missing export,
     * or `2` on transient/budget failure.
     */
    fun uploadTextureCompressed(
        key: String,
        data: ByteBuffer,
        byteCount: Int,
        width: Int,
        height: Int,
        glFormat: Int,
        levels: Int,
    ): Int {
        if (!compressedArtSupported) return 1
        if (!data.isDirect || byteCount <= 0 || byteCount > data.capacity()) return 2
        return try {
            data.position(0)
            data.limit(byteCount)
            nativeUploadTextureCompressed(key, data, byteCount, width, height, glFormat, levels)
        } catch (_: UnsatisfiedLinkError) {
            compressedArtSupported = false
            Log.d(TAG, "nativeUploadTextureCompressed not exported by this lib$LIBRARY.so")
            1
        }
    }

    /** Optional background pre-inflation of the embedded glyph atlas; safe before [nativeInit]. */
    external fun nativePreloadAtlas()

    /** Optional directory for GLES 3.0 compiled shader binaries (`glProgramBinary`). Call before [nativeInit]. */
    external fun nativeSetShaderCacheDir(dirPath: String)

    /** Initializes or rebuilds GL resources; returns `0` on success or a non-zero error code. */
    external fun nativeInit(width: Int, height: Int): Int

    external fun nativeResize(width: Int, height: Int)

    external fun nativeFrame(dtSeconds: Float)

    /** Bitmask after [nativeFrame]: bit 0 = needs_next_frame, bit 1 = has_commands, bit 2 = transparent_idle. */
    external fun nativeFrameStatus(): Int

    /** Sends a D-pad input with repeat flag, falling back to legacy `nativeOnDpad` when unexported. */
    fun onDpad(actionCode: Int, repeat: Boolean) {
        if (dpadExSupported) {
            try {
                nativeOnDpadEx(actionCode, repeat)
                return
            } catch (_: UnsatisfiedLinkError) {
                dpadExSupported = false
                Log.d(TAG, "nativeOnDpadEx not exported by this lib$LIBRARY.so; falling back to nativeOnDpad")
            }
        }
        nativeOnDpad(actionCode)
    }

    /** True while `nativeOnSeekInput` has not failed lookup on the loaded native library. */
    fun seekInputAvailable(): Boolean = loadError == null && seekInputSupported

    /** Sends dedicated FF/REW seek input; returns false if the loaded `.so` lacks the symbol. */
    fun onSeekInput(direction: Int, repeat: Boolean): Boolean {
        if (!seekInputSupported) return false
        return try {
            nativeOnSeekInput(direction, repeat)
            true
        } catch (_: UnsatisfiedLinkError) {
            seekInputSupported = false
            Log.d(TAG, "nativeOnSeekInput not exported by this lib$LIBRARY.so")
            false
        }
    }

    /** True while `nativeSetResumePromptJson` has not failed lookup on the loaded native library. */
    fun resumePromptAvailable(): Boolean = loadError == null && resumePromptSupported

    /** Triggers or closes the engine's Resume / Start Fresh modal; returns false if symbol is unexported. */
    fun setResumePromptJson(json: String): Boolean {
        if (!resumePromptSupported) return false
        return try {
            nativeSetResumePromptJson(json)
            true
        } catch (_: UnsatisfiedLinkError) {
            resumePromptSupported = false
            Log.d(TAG, "nativeSetResumePromptJson not exported by this lib$LIBRARY.so")
            false
        }
    }

    /** Outcome of [remoteSkipSegment], keeping "symbol missing" distinct from "engine declined". */
    enum class RemoteSkipResult { HANDLED, REJECTED, UNSUPPORTED }

    /** True while `nativeRemoteSkipSegment` has not failed lookup on the loaded native library. */
    fun remoteSkipSegmentAvailable(): Boolean = loadError == null && remoteSkipSegmentSupported

    /**
     * Asks the engine to execute the phone remote's exact `(playbackId, offerId)` skip or undo
     * on the GL thread. Returns [RemoteSkipResult.HANDLED] when taken, [RemoteSkipResult.REJECTED]
     * when the engine declined a stale or mismatched offer (shell must NOT fall back to a raw
     * seek), and [RemoteSkipResult.UNSUPPORTED] only when the loaded `.so` lacks the symbol.
     */
    fun remoteSkipSegment(playbackId: String, offerId: String): RemoteSkipResult {
        if (!remoteSkipSegmentSupported) return RemoteSkipResult.UNSUPPORTED
        return try {
            if (nativeRemoteSkipSegment(playbackId, offerId) != 0) {
                RemoteSkipResult.HANDLED
            } else {
                RemoteSkipResult.REJECTED
            }
        } catch (_: UnsatisfiedLinkError) {
            remoteSkipSegmentSupported = false
            Log.d(TAG, "nativeRemoteSkipSegment not exported by this lib$LIBRARY.so")
            RemoteSkipResult.UNSUPPORTED
        }
    }

    /**
     * Sends playback info (chapters + Print) on the GL thread. A `.so` that predates the export
     * makes this a no-op instead of failing the whole engine over an optional channel.
     */
    fun setPlaybackInfoJson(json: String) {
        if (!playbackInfoSupported) return
        try {
            nativeSetPlaybackInfoJson(json)
        } catch (_: UnsatisfiedLinkError) {
            playbackInfoSupported = false
            Log.d(TAG, "nativeSetPlaybackInfoJson not exported by this lib$LIBRARY.so")
        }
    }

    /** Brain release status for Settings › About on the GL thread; a no-op on a `.so` without the export. */
    fun setBrainUpdateJson(json: String) {
        if (!brainUpdateSupported) return
        try {
            nativeSetBrainUpdateJson(json)
        } catch (_: UnsatisfiedLinkError) {
            brainUpdateSupported = false
            Log.d(TAG, "nativeSetBrainUpdateJson not exported by this lib$LIBRARY.so")
        }
    }

    fun setServiceStatusJson(json: String) {
        if (!serviceStatusSupported) return
        try {
            nativeSetServiceStatusJson(json)
        } catch (_: UnsatisfiedLinkError) {
            serviceStatusSupported = false
            Log.d(TAG, "nativeSetServiceStatusJson not exported by this lib$LIBRARY.so")
        }
    }

    /** Video aspect + applied Fit / Fill on the GL thread; a no-op on a `.so` without the export. */
    fun setVideoGeometryJson(json: String) {
        if (!videoGeometrySupported) return
        try {
            nativeSetVideoGeometryJson(json)
        } catch (_: UnsatisfiedLinkError) {
            videoGeometrySupported = false
            Log.d(TAG, "nativeSetVideoGeometryJson not exported by this lib$LIBRARY.so")
        }
    }

    /** See [DpadAction.code]. */
    external fun nativeOnDpad(actionCode: Int)

    /** See [DpadAction.code]; `repeat` is true for held auto-repeat events. */
    external fun nativeOnDpadEx(actionCode: Int, repeat: Boolean)

    /** Dedicated Fast Forward (`+1`) / Rewind (`-1`) seek key with hold-repeat flag. */
    external fun nativeOnSeekInput(direction: Int, repeat: Boolean)

    /** A `HomeSnapshot`. [cached] marks one saved earlier, shown until the Brain answers. */
    external fun nativeSetHomeJson(json: String, cached: Boolean)

    external fun nativeSetStreamsJson(json: String)

    /**
     * A `FeedPageResponse`. `append` adds a later page; otherwise the feed rail is replaced. [gen]
     * is the one the answered `load_feed` carried: the engine drops the answer once it has moved on.
     */
    external fun nativeSetFeedJson(json: String, append: Boolean, gen: Int)

    /** A `DiscoveryCatalog`. */
    external fun nativeSetDiscoveryJson(json: String)

    /** A `SeriesDetailResponse` or a `SeasonEpisodesResponse`. */
    external fun nativeSetSeriesJson(json: String)

    /** A `PairingInfo` JSON payload, or empty string on fetch failure. */
    external fun nativeSetPairingJson(json: String)

    /** A Resume / Start Fresh prompt JSON payload, or `{"close":true}`. */
    external fun nativeSetResumePromptJson(json: String)

    /** Phone-remote Skip Intro / Skip Recap (or its undo); `1` handled, `0` rejected. */
    external fun nativeRemoteSkipSegment(playbackId: String, offerId: String): Int

    /** Active episodic playback queue + tray state JSON, or `{"active":false}`. */
    external fun nativeSetPlaybackQueueJson(json: String)

    external fun nativeSetPlaybackState(
        playing: Boolean,
        paused: Boolean,
        posSecs: Float,
        durSecs: Float,
        title: String,
        badge: String,
    )

    external fun nativeSetSubtitleSettings(style: String, size: String, streamStyling: String)

    /** Persisted [NavSound.wire] preference (`"velvet_felt"` default, `"off"` silent). */
    external fun nativeSetNavSound(sound: String)

    /** Full persisted settings + live device/Brain runtime telemetry JSON snapshot. */
    external fun nativeSetSettingsJson(json: String)

    /** `GET /api/v1/system/update` body verbatim (`""` clears); see [BrainUpdateCheck]. */
    external fun nativeSetBrainUpdateJson(json: String)
    external fun nativeSetServiceStatusJson(json: String)

    /** `GET /api/v1/library/facets` body verbatim; [EnginePayloads.REQUEST_FAILED] ends the wait for it. */
    external fun nativeSetLibraryFacetsJson(json: String)

    /**
     * `GET /api/v1/library/collection/{id}` body verbatim for the `load_collection` that carried [gen],
     * [EnginePayloads.COLLECTION_MISSING] once it is gone or blocked, or [EnginePayloads.REQUEST_FAILED].
     */
    external fun nativeSetCollectionJson(json: String, gen: Int)

    /** The `extras` of a detail body, as `{"extras":[…]}`, for the `load_extras` that carried [gen]. */
    external fun nativeSetExtrasJson(json: String, gen: Int)

    /** Live playback audio & subtitle tracks + OSD pill labels for the Projectionist Rail. */
    external fun nativeSetPlaybackTracksJson(json: String)

    /** Playing item's chapters + Print (`{"chapters":[...],"print":...,"print_verified":...}`), movies and episodes. */
    external fun nativeSetPlaybackInfoJson(json: String)

    /** `{"aspect":2.39,"fit":"fit"|"fill"}` for the playing feature (Projectionist Rail › Picture). */
    external fun nativeSetVideoGeometryJson(json: String)

    /** Watch history mutation result (remove/restore/external_remove) JSON for the engine. */
    external fun nativeSetHistoryActionJson(json: String)

    /** `{"media_id":...,"connections":[...]}` for the open Detail's Connection Strip. */
    external fun nativeSetConnectionsJson(json: String)

    /** One `GET /api/v1/connections/{kind}/{id}` answer (local first, then enriched). */
    external fun nativeSetConnectionWallJson(json: String)

    /** Pending [NavSound.code] cue to play for this frame (`0` when silent). */
    external fun nativePollNavSound(): Int

    /** One queued UI command as JSON, or null when the queue is empty. */
    external fun nativePollCommand(): String?

    /** `rgba` is tightly packed, top row first, straight (non-premultiplied) alpha. */
    external fun nativeUploadTextureRgba(key: String, width: Int, height: Int, rgba: ByteArray)

    /** Zero-copy direct ByteBuffer texture upload; `variant` matches [ArtVariant.ordinal]. */
    external fun nativeUploadTextureDirect(
        key: String,
        rgba: ByteBuffer,
        width: Int,
        height: Int,
        variant: Int,
    ): Boolean

    /** Bitmask of compressed artwork formats supported by the active GL context (bit 0 = ETC2 RGB8). */
    external fun nativeCompressedArtFormats(): Int

    /** Zero-copy direct ByteBuffer compressed texture upload (0 = ok, 1 = format/GL rejected, 2 = transient). */
    external fun nativeUploadTextureCompressed(
        key: String,
        data: ByteBuffer,
        byteCount: Int,
        width: Int,
        height: Int,
        glFormat: Int,
        levels: Int,
    ): Int

    external fun nativeDestroy()
}
