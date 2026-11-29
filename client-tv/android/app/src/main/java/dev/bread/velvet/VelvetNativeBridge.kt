package dev.bread.velvet

import android.util.Log

/**
 * JNI surface of `libvelvet_engine.so` (Zig + Clay + GLES 3.2, built by `client-tv/engine`).
 *
 * This is a Kotlin `object` without `@JvmStatic`, so every export has the shape
 * `Java_dev_bread_velvet_VelvetNativeBridge_<name>(JNIEnv*, jobject, ...)`.
 *
 * Threading: [VelvetEngineView] makes every call from the one GL thread with the EGL context
 * current. The engine needs no locking and may touch GL from any of these entry points.
 *
 * Value conventions are documented in `client-tv/android/README.md` ("Engine contract").
 */
object VelvetNativeBridge {
    private const val TAG = "VelvetNative"
    private const val LIBRARY = "velvet_engine"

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

    /** Optional directory for GLES 3.0 compiled shader binaries (`glProgramBinary`). Call before [nativeInit]. */
    external fun nativeSetShaderCacheDir(dirPath: String)
    external fun nativeInit(width: Int, height: Int)

    external fun nativeResize(width: Int, height: Int)

    external fun nativeFrame(dtSeconds: Float)

    /** See [DpadAction.code]. */
    external fun nativeOnDpad(actionCode: Int)

    external fun nativeSetHomeJson(json: String)

    external fun nativeSetStreamsJson(json: String)

    /** A `FeedPageResponse`. `append` adds a later page; otherwise the feed rail is replaced. */
    external fun nativeSetFeedJson(json: String, append: Boolean)

    /** A `DiscoveryCatalog`. */
    external fun nativeSetDiscoveryJson(json: String)

    /** A `SeriesDetailResponse` or a `SeasonEpisodesResponse`. */
    external fun nativeSetSeriesJson(json: String)

    /** A `PairingInfo` JSON payload, or empty string on fetch failure. */
    external fun nativeSetPairingJson(json: String)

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

    /** Pending [NavSound.code] cue to play for this frame (`0` when silent). */
    external fun nativePollNavSound(): Int

    /** One queued UI command as JSON, or null when the queue is empty. */
    external fun nativePollCommand(): String?

    /** `rgba` is tightly packed, top row first, straight (non-premultiplied) alpha. */
    external fun nativeUploadTextureRgba(key: String, width: Int, height: Int, rgba: ByteArray)

    external fun nativeDestroy()
}
