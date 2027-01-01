@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.decoder.DecoderInputBuffer
import androidx.media3.exoplayer.FormatHolder
import androidx.media3.exoplayer.source.MediaPeriod
import androidx.media3.exoplayer.source.MediaSource
import androidx.media3.exoplayer.source.SampleStream
import androidx.media3.exoplayer.source.WrappingMediaSource
import androidx.media3.exoplayer.trackselection.ExoTrackSelection
import androidx.media3.exoplayer.upstream.Allocator

internal fun captionPositionMs(positionMs: Long, audioDelayMs: Int): Long =
    (positionMs + audioDelay(audioDelayMs)).coerceAtLeast(0L)

// Media3 checks for a concrete TextRenderer when ending a stream. Shift only the
// selected text samples so both stock renderers retain those hooks and share the
// video clock. A cue at T is due when the audio playhead reaches T - delay.
internal class CaptionTimingSource(source: MediaSource, private val audioDelayMs: () -> Int) : WrappingMediaSource(source) {
    override fun createPeriod(id: MediaSource.MediaPeriodId, allocator: Allocator, startPositionUs: Long): MediaPeriod =
        CaptionPeriod(super.createPeriod(id, allocator, startPositionUs), audioDelayMs)

    override fun releasePeriod(mediaPeriod: MediaPeriod) = super.releasePeriod((mediaPeriod as CaptionPeriod).child)
}

private class CaptionPeriod(val child: MediaPeriod, private val audioDelayMs: () -> Int) : MediaPeriod by child {
    override fun prepare(callback: MediaPeriod.Callback, positionUs: Long) {
        child.prepare(object : MediaPeriod.Callback {
            override fun onPrepared(mediaPeriod: MediaPeriod) = callback.onPrepared(this@CaptionPeriod)
            override fun onContinueLoadingRequested(source: MediaPeriod) =
                callback.onContinueLoadingRequested(this@CaptionPeriod)
        }, positionUs)
    }

    override fun selectTracks(
        selections: Array<out ExoTrackSelection?>,
        mayRetainStreamFlags: BooleanArray,
        streams: Array<SampleStream?>,
        streamResetFlags: BooleanArray,
        positionUs: Long,
    ): Long {
        val raw = Array(streams.size) { i -> (streams[i] as? CaptionStream)?.child ?: streams[i] }
        val selected = child.selectTracks(selections, mayRetainStreamFlags, raw, streamResetFlags, positionUs)
        for (i in streams.indices) {
            val stream = raw[i]
            val previous = streams[i] as? CaptionStream
            streams[i] = when {
                stream == null || selections[i]?.trackGroup?.type != C.TRACK_TYPE_TEXT -> stream
                previous?.child === stream -> previous
                else -> CaptionStream(stream, audioDelayMs)
            }
        }
        return selected
    }
}

internal class CaptionStream(val child: SampleStream, private val audioDelayMs: () -> Int) : SampleStream by child {
    private val delayUs: Long get() = audioDelay(audioDelayMs()) * 1_000L

    override fun readData(holder: FormatHolder, buffer: DecoderInputBuffer, flags: Int): Int {
        val result = child.readData(holder, buffer, flags)
        if (result == C.RESULT_BUFFER_READ && !buffer.isEndOfStream) {
            buffer.timeUs -= delayUs
        } else if (result == C.RESULT_FORMAT_READ) {
            // Relative subsamples already follow the shifted sample timestamp.
            holder.format?.let { format ->
                val shift = delayUs
                if (shift != 0L && format.subsampleOffsetUs != Format.OFFSET_SAMPLE_RELATIVE && format.subsampleOffsetUs != C.TIME_UNSET) {
                    holder.format = format.buildUpon().setSubsampleOffsetUs(format.subsampleOffsetUs - shift).build()
                }
            }
        }
        return result
    }

    override fun skipData(positionUs: Long): Int = child.skipData((positionUs + delayUs).coerceAtLeast(0L))
}
