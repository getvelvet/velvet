@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.os.SystemClock
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.text.Cue
import androidx.media3.extractor.text.CuesWithTiming
import androidx.media3.extractor.text.SubtitleParser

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

    companion object {
        private val coverage = Regex("""(?m)^NOTE velvet from=([0-9.]+) until=([0-9.]+)(?: complete=([01]))?""")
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
        load((positionMs - LEAD_IN_MS).coerceAtLeast(0L)) { result ->
            if (asked != seek) return@load
            loading = false
            retryAt = clock() + if (result.isSuccess) 500L else 5_000L
            result.getOrNull()?.let {
                if (it.at(position) != null || window?.at(position) == null) window = it
            }
        }
    }

    private companion object {
        const val LOOKAHEAD_MS = 12_000L
        const val LEAD_IN_MS = 3_000L
    }
}
