package tv.getvelvet

import org.json.JSONObject

/** One heartbeat for the current item. Never part of the device-state change key. */
data class PlaybackBuffer(
    val bufferedMs: Long?,
    val loading: Boolean,
    val started: Boolean,
    val seekRecovery: Boolean,
    val seekRecoveryMs: Long?,
    val rebuffering: Boolean,
    val rebufferCount: Long,
    val rebufferMs: Long,
) {
    fun toJson(): JSONObject = JSONObject()
        .put("buffered_ms", bufferedMs ?: JSONObject.NULL)
        .put("loading", loading)
        .put("started", started)
        .put("seek_recovery", seekRecovery)
        .put("seek_recovery_ms", seekRecoveryMs ?: JSONObject.NULL)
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
    private var seekStart: Long? = null
    private var lastRecoveryMs: Long? = null
    private var waitStart: Long? = null
    private var waits = 0L
    private var elapsed = 0L

    fun seek(now: Long) {
        reprepare(now)
        seekStart = now
    }

    /** An explicit renderer/sidecar restart is neither a stall nor a new item. */
    fun reprepare(now: Long) {
        finishWait(now)
        playing = false
        seekStart = null
    }

    /** Only a transition from actual playback can open a wait. A pause or
     * suppression disarms it until playback really resumes. */
    fun observe(now: Long, ready: Boolean, playingVideo: Boolean, waitingToPlay: Boolean) {
        if (ready && seekStart != null) {
            lastRecoveryMs = recoveryMs(now)
            seekStart = null
        }
        if (waitingToPlay && seekStart == null) {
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
    private fun recoveryMs(now: Long) = seekStart?.let { (now - it).coerceAtLeast(0L) } ?: lastRecoveryMs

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
        return PlaybackBuffer(
            ahead, loading, started, seekStart != null, recoveryMs(now), waitStart != null, waits, elapsed + activeMs(now),
        )
    }
}
