@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.os.SystemClock
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.text.Cue
import androidx.media3.extractor.text.CuesWithTiming
import androidx.media3.extractor.text.SubtitleParser
import kotlin.math.ceil

/** An immutable title-time window. Parsing runs on the network worker. */
internal class SpeechCaptions(
    val from: Long,
    val until: Long,
    private val cues: List<CuesWithTiming>,
) {
    fun at(ms: Long): List<Cue>? {
        if (ms !in from until until) return null
        val us = ms * 1000
        val i = cues.binarySearch { it.startTimeUs.compareTo(us) }
        val group = cues.getOrNull(if (i >= 0) i else -i - 2) ?: return emptyList()
        return if (us < group.endTimeUs) group.cues else emptyList()
    }

    /**
     * Earliest media timestamp strictly greater than [ms] where [at] can change (active cue end,
     * next cue start, or window boundary [from]/[until]), or null if [at] cannot change after [ms].
     */
    fun nextTransitionMs(ms: Long): Long? {
        if (ms >= until || ms >= Long.MAX_VALUE / 1000L) return null
        if (ms < from) return from
        val us = ms * 1000L
        val i = cues.binarySearch { it.startTimeUs.compareTo(us) }
        val activeIdx = if (i >= 0) i else -i - 2
        var nextMs = if (until < Long.MAX_VALUE) until else Long.MAX_VALUE

        if (activeIdx >= 0) {
            val group = cues[activeIdx]
            if (group.endTimeUs != C.TIME_UNSET && us < group.endTimeUs) {
                val endMs = ceilUsToMs(group.endTimeUs)
                if (endMs in (ms + 1L) until nextMs) nextMs = endMs
            }
        }

        var nextIdx = activeIdx + 1
        while (nextIdx < cues.size && cues[nextIdx].startTimeUs <= us) nextIdx++
        if (nextIdx < cues.size) {
            val startMs = ceilUsToMs(cues[nextIdx].startTimeUs)
            if (startMs in (ms + 1L) until nextMs) nextMs = startMs
        }

        return if (nextMs == Long.MAX_VALUE) null else nextMs
    }

    companion object {
        private val coverage = Regex("""(?m)^NOTE velvet from=([0-9.]+) until=([0-9.]+)(?: complete=([01]))?""")

        private fun ceilUsToMs(us: Long): Long =
            if (us <= 0L) 0L else if (us > Long.MAX_VALUE - 999L) Long.MAX_VALUE / 1000L else (us + 999L) / 1000L

        fun parse(text: String): SpeechCaptions {
            require(text.startsWith("WEBVTT"))
            val meta = coverage.find(text)?.groupValues
            val start = meta?.get(1)?.toDouble()?.times(1000)?.toLong() ?: 0L
            // Nothing follows a `complete` window, whatever the player thinks the duration is.
            val end = meta?.get(2)?.toDouble()?.times(1000)?.toLong()?.takeIf { meta[3] != "1" } ?: Long.MAX_VALUE
            require(end > start)
            val format = Format.Builder().setSampleMimeType(MimeTypes.TEXT_VTT).build()
            val bytes = text.toByteArray()
            val cues = ArrayList<CuesWithTiming>()
            VelvetSubtitleParserFactory().create(format).parse(bytes, 0, bytes.size, SubtitleParser.OutputOptions.allCues()) {
                cues += it
            }
            require(cues.isNotEmpty() || meta != null)
            return SpeechCaptions(start, end, cues.sortedBy { it.startTimeUs })
        }
    }
}

/**
 * Keeps the timed caption window around the playhead loaded. Main thread only. A request belongs
 * to the seek it was made after, and an answer never replaces a window that covers the playhead
 * with one that does not, so a slow prefetch cannot blank the captions after a jump back.
 */
internal class TimedCaptionWindows(
    private val clock: () -> Long = SystemClock::elapsedRealtime,
    private val onUpdated: () -> Unit = {},
    private val load: (Long, (Result<SpeechCaptions>) -> Unit) -> Unit,
) {
    private var window: SpeechCaptions? = null
    private var seek = 0
    private var loading = false
    private var retryAt = 0L
    private var position = 0L

    fun at(positionMs: Long): List<Cue>? = window?.at(positionMs)

    /** The playhead jumped: whatever is on its way was asked for somewhere else. */
    fun onSeek() {
        seek++
        loading = false
        retryAt = 0L
    }

    fun update(positionMs: Long, durationMs: Long) {
        position = positionMs
        if (loading || clock() < retryAt) return
        val held = window?.takeIf { it.at(positionMs) != null }
        if (held != null) {
            val endsSoon = positionMs + LOOKAHEAD_MS >= held.until
            if (!endsSoon || (durationMs > 0 && held.until >= durationMs - 500)) return
        }
        loading = true
        val asked = seek
        var synchronous = true
        load((positionMs - LEAD_IN_MS).coerceAtLeast(0L)) { result ->
            if (asked != seek) return@load
            loading = false
            retryAt = clock() + if (result.isSuccess) 500L else 5_000L
            result.getOrNull()?.let {
                if (it.at(position) != null || window?.at(position) == null) window = it
            }
            if (!synchronous) onUpdated()
        }
        synchronous = false
    }

    /**
     * Wall-clock milliseconds until the next cue transition, window lookahead prefetch boundary,
     * or fetch retry backoff—or null when no timed wakeup is needed (e.g. paused with no pending
     * retry, waiting on an in-flight load with no loaded window, or past the final cue of a
     * complete window).
     */
    fun nextWakeDelayMs(
        positionMs: Long,
        durationMs: Long,
        isPlaying: Boolean,
        playbackSpeed: Float = 1f,
    ): Long? {
        val now = clock()
        val held = window?.takeIf { it.at(positionMs) != null }
        val needsFetchNow = if (held == null) {
            true
        } else {
            val endsSoon = positionMs + LOOKAHEAD_MS >= held.until
            endsSoon && !(durationMs > 0 && held.until >= durationMs - 500)
        }

        val retryDelayMs: Long? = if (needsFetchNow && !loading) {
            (retryAt - now).coerceAtLeast(MIN_WAKE_DELAY_MS)
        } else {
            null
        }

        if (!isPlaying) return retryDelayMs

        var nextMediaMs: Long? = window?.nextTransitionMs(positionMs)
        if (held != null && !loading && held.until < Long.MAX_VALUE &&
            !(durationMs > 0 && held.until >= durationMs - 500)
        ) {
            val prefetchAtMs = held.until - LOOKAHEAD_MS
            if (prefetchAtMs > positionMs && (nextMediaMs == null || prefetchAtMs < nextMediaMs)) {
                nextMediaMs = prefetchAtMs
            }
        }

        val mediaDelayMs: Long? = nextMediaMs?.let { targetMs ->
            mediaDeltaToWallDelayMs(targetMs - positionMs, playbackSpeed)
        }

        return when {
            retryDelayMs == null -> mediaDelayMs
            mediaDelayMs == null -> retryDelayMs
            else -> minOf(retryDelayMs, mediaDelayMs)
        }
    }

    internal companion object {
        const val LOOKAHEAD_MS = 12_000L
        const val LEAD_IN_MS = 3_000L
        const val MIN_WAKE_DELAY_MS = 10L
        const val MAX_WAKE_DELAY_MS = 60_000L

        fun mediaDeltaToWallDelayMs(deltaMediaMs: Long, playbackSpeed: Float): Long {
            if (deltaMediaMs <= 0L) return MIN_WAKE_DELAY_MS
            val speed = if (playbackSpeed.isFinite() && playbackSpeed > 0f) playbackSpeed.toDouble() else 1.0
            val scaled = ceil(deltaMediaMs.toDouble() / speed)
            if (!scaled.isFinite() || scaled >= MAX_WAKE_DELAY_MS.toDouble()) return MAX_WAKE_DELAY_MS
            return scaled.toLong().coerceIn(MIN_WAKE_DELAY_MS, MAX_WAKE_DELAY_MS)
        }
    }
}
