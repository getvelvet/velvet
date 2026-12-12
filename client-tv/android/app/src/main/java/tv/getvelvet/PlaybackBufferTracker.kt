package tv.getvelvet

import org.json.JSONObject

/** One heartbeat for the current item. Never part of the device-state change key. */
data class PlaybackBuffer(
    val bufferedMs: Long?,
    val loading: Boolean,
    val started: Boolean,
    val seekRecovery: Boolean,
    val rebuffering: Boolean,
    val rebufferCount: Long,
    val rebufferMs: Long,
) {
    fun toJson(): JSONObject = JSONObject()
        .put("buffered_ms", bufferedMs ?: JSONObject.NULL)
        .put("loading", loading)
        .put("started", started)
        .put("seek_recovery", seekRecovery)
        .put("rebuffering", rebuffering)
        .put("rebuffer_count", rebufferCount)
        .put("rebuffer_ms", rebufferMs)
}

/**
 * Main looper, one instance per item. Fold callbacks so even waits shorter than a
 * heartbeat count. All times here are monotonic elapsed milliseconds.
 */
internal class PlaybackBufferTracker {
    private var started = false
    private var playing = false
    private var seeking = false
    private var waitStart: Long? = null
    private var waits = 0L
    private var elapsed = 0L

    fun seek(now: Long) {
        finishWait(now)
        playing = false
        seeking = true
    }

    /** Only a transition from actual playback can open a wait. A pause or
     * suppression disarms it until playback really resumes. */
    fun observe(now: Long, ready: Boolean, playingVideo: Boolean, waitingToPlay: Boolean) {
        if (ready) seeking = false
        if (waitingToPlay && !seeking) {
            if (playing) {
                waitStart = now
                waits++
            }
        } else {
            finishWait(now)
        }
        playing = playingVideo
        if (playing) started = true
    }

    private fun activeMs(now: Long) = waitStart?.let { (now - it).coerceAtLeast(0L) } ?: 0L

    private fun finishWait(now: Long) {
        elapsed += activeMs(now)
        waitStart = null
    }

    fun sample(now: Long, position: Long, bufferedPosition: Long, duration: Long, loading: Boolean): PlaybackBuffer {
        // bufferedPosition is absolute within this item. totalBufferedDuration can
        // include a successor or ad. Media3's TIME_UNSET is negative.
        val ahead = if (position < 0L || bufferedPosition < 0L) {
            null
        } else {
            val end = if (duration > 0L) minOf(duration, bufferedPosition) else bufferedPosition
            (end - position).coerceAtLeast(0L)
        }
        return PlaybackBuffer(ahead, loading, started, seeking, waitStart != null, waits, elapsed + activeMs(now))
    }
}
