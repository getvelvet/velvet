package dev.bread.velvet

import android.util.Log

/**
 * Folds player events into a [PlaybackTelemetry] for the feature that is playing. Main thread
 * only (Media3 calls back on the thread that built the player). [current] hands back the same
 * instance until something changes, so reading it on every tick allocates nothing.
 *
 * Decoder state (codecs, size, dropped frames) belongs to one item and is cleared between
 * items. [PlaybackTelemetry.lastError] outlives its item on purpose: it is what the brain
 * needs to see after a failure, and it is cleared only once a later item plays cleanly.
 */
class PlaybackTelemetryTracker(
    audioOutput: String,
    private val clock: () -> Long = System::currentTimeMillis,
) {
    private var videoCodec: String? = null
    private var audioCodec: String? = null
    private var formatWidth = 0
    private var formatHeight = 0
    private var decodedWidth = 0
    private var decodedHeight = 0
    private var droppedFrames = 0L
    private var lastError: String? = null
    private var updatedAtMs = 0L
    private var cached: PlaybackTelemetry? = null

    /** The output path in use; Settings can change it mid-session. */
    var audioOutput: String = audioOutput
        set(value) {
            if (field == value) return
            field = value
            changed()
        }

    val lastErrorText: String? get() = lastError

    /** A new item is being prepared. Its predecessor's error stays until it plays. */
    fun startItem() {
        clearDecoderState()
        changed() // a new item is news even before its first format arrives
    }

    /** The item went away (stop, end, failure). */
    fun endItem() = clearDecoderState()

    fun onVideoFormat(mimeType: String?, width: Int, height: Int) {
        val mime = mimeType?.takeIf { it.isNotEmpty() }
        if (mime == videoCodec && width == formatWidth && height == formatHeight) return
        videoCodec = mime
        formatWidth = width
        formatHeight = height
        changed()
    }

    /** What the decoder actually outputs; it wins over the container's claim. */
    fun onVideoSize(width: Int, height: Int) {
        if (width <= 0 || height <= 0 || (width == decodedWidth && height == decodedHeight)) return
        decodedWidth = width
        decodedHeight = height
        changed()
    }

    fun onAudioFormat(mimeType: String?) {
        val mime = mimeType?.takeIf { it.isNotEmpty() }
        if (mime == audioCodec) return
        audioCodec = mime
        changed()
    }

    /** Media3 reports drops in batches (each ≥ 1); they add up per item. */
    fun onDroppedFrames(count: Int) {
        if (count <= 0) return
        droppedFrames += count
        changed()
    }

    fun onError(description: String) {
        if (description == lastError) return
        lastError = description
        changed()
    }

    /** The current item reached READY: whatever failed before is history. */
    fun onPlayingCleanly() {
        if (lastError == null) return
        lastError = null
        changed()
    }

    fun current(): PlaybackTelemetry = cached ?: build().also { cached = it }

    private fun build(): PlaybackTelemetry {
        val decoded = decodedWidth > 0 && decodedHeight > 0
        return PlaybackTelemetry(
            videoCodec = videoCodec,
            audioCodec = audioCodec,
            audioOutput = audioOutput,
            width = PlaybackTelemetry.dimension(if (decoded) decodedWidth else formatWidth),
            height = PlaybackTelemetry.dimension(if (decoded) decodedHeight else formatHeight),
            droppedFrames = droppedFrames,
            lastError = lastError,
            updatedAtMs = updatedAtMs,
        )
    }

    private fun clearDecoderState() {
        if (videoCodec == null && audioCodec == null && formatWidth <= 0 && formatHeight <= 0 &&
            decodedWidth == 0 && decodedHeight == 0 && droppedFrames == 0L
        ) {
            return
        }
        videoCodec = null
        audioCodec = null
        formatWidth = 0
        formatHeight = 0
        decodedWidth = 0
        decodedHeight = 0
        droppedFrames = 0
        changed()
    }

    private fun changed() {
        cached = null
        updatedAtMs = clock()
    }
}

/** Writes [VelvetStateLines] to logcat under [TAG]. */
object VelvetStateLog {
    const val TAG = "VelvetState"

    fun emit(event: String, vararg fields: Pair<String, Any?>) {
        Log.i(TAG, VelvetStateLines.line(event, fields.toMap()))
    }
}
