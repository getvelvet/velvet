@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.os.Handler
import android.os.SystemClock
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.exoplayer.audio.AudioOutputProvider
import androidx.media3.exoplayer.audio.AudioOutputProvider.FormatConfig
import androidx.media3.exoplayer.audio.AudioOutputProvider.FormatSupport
import androidx.media3.exoplayer.audio.AudioOutputProvider.OutputConfig
import androidx.media3.exoplayer.audio.DefaultAudioTrackBufferSizeProvider
import androidx.media3.exoplayer.audio.ForwardingAudioOutputProvider
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicLong

/**
 * Keeps bitstream audio playable while Velvet's own display mode switch drops and renegotiates HDMI.
 *
 * AudioFlinger invalidates the `AudioTrack` during the switch. On that write error Media3 replaces the
 * audio capabilities with PCM only, until the next hotplug event, and reselects tracks. The HDMI events
 * have often all arrived by then, and TrueHD or DTS-HD, which most TV boxes can't decode, leaves no
 * `AudioTrack` whose routing callback would refresh them. The audio track is then lost for good.
 *
 * During a [hold], every bitstream format that was playable before stays playable. Afterwards the real
 * route is read again and the track selector is told about any difference.
 *
 * Everything but [hold] and [isHeld] is for the playback thread.
 */
internal class RouteHoldingOutputProvider(
    private val delegate: AudioOutputProvider,
) : ForwardingAudioOutputProvider(delegate) {
    private data class FormatKey(val mime: String?, val codecs: String?, val channels: Int, val sampleRate: Int) {
        constructor(format: Format) :
            this(format.sampleMimeType, format.codecs, format.channelCount, format.sampleRate)
    }

    private class Answer(val config: FormatConfig, val support: FormatSupport, val output: OutputConfig?)

    /** What the track selector was last told about each encoded format. */
    private val answers = HashMap<FormatKey, Answer>()
    private val listeners = CopyOnWriteArrayList<AudioOutputProvider.Listener>()
    private val delegateListener = AudioOutputProvider.Listener {
        if (!isHeld && !refreshing) reportChanges(gainsOnly = true)
    }
    private var lastConfig: FormatConfig? = null
    private var refreshing = false

    /** [SystemClock.elapsedRealtime] when the hold ends, or 0. Cleared only by [settle]. */
    private val heldUntilMs = AtomicLong()

    val isHeld: Boolean get() = heldUntilMs.get() != 0L

    /** Called just before a display mode switch, from any thread. */
    fun hold(playback: Handler) {
        heldUntilMs.set(SystemClock.elapsedRealtime() + HOLD_MS)
        playback.postDelayed({ settle(playback) }, HOLD_MS)
    }

    /** The `AudioTrack` died outside a hold, so Media3 now assumes PCM only. Check once HDMI is back. */
    fun recheckAfterTrackLoss(playback: Handler) {
        playback.postDelayed({ settle(playback) }, RECHECK_MS)
    }

    private fun settle(playback: Handler) {
        val until = heldUntilMs.get()
        val remainingMs = until - SystemClock.elapsedRealtime()
        if (remainingMs > 0L) {
            playback.postDelayed({ settle(playback) }, remainingMs)
            return
        }
        if (!heldUntilMs.compareAndSet(until, 0L)) return
        refreshRoute()
        reportChanges(gainsOnly = until == 0L)
    }

    /**
     * Makes Media3 query the platform again. It has no call for that, but its receiver does so
     * whenever the audio attributes change.
     */
    private fun refreshRoute() {
        val config = lastConfig ?: return
        val other = if (config.audioAttributes == AudioAttributes.DEFAULT) {
            VelvetPlaybackController.movieAudio
        } else {
            AudioAttributes.DEFAULT
        }
        refreshing = true
        try {
            delegate.getFormatSupport(config.buildUpon().setAudioAttributes(other).build())
            delegate.getFormatSupport(config)
        } finally {
            refreshing = false
        }
    }

    /**
     * Has tracks reselected, which rebuffers, if the route no longer matches [answers]. Losses count
     * only after a hold: at other times HDMI may just be flapping under a healthy `AudioTrack`, and if
     * it does die Media3 reselects by itself.
     */
    private fun reportChanges(gainsOnly: Boolean) {
        val changed = answers.values.any { answer ->
            val playable = delegate.getFormatSupport(answer.config).isPlayable
            playable != answer.support.isPlayable && (playable || !gainsOnly)
        }
        if (!changed) return
        answers.clear()
        listeners.forEach { it.onFormatSupportChanged() }
    }

    override fun getFormatSupport(formatConfig: FormatConfig): FormatSupport {
        lastConfig = formatConfig
        if (formatConfig.format.sampleMimeType == MimeTypes.AUDIO_RAW) return super.getFormatSupport(formatConfig)
        val key = FormatKey(formatConfig.format)
        if (isHeld) answers[key]?.let { if (it.output != null) return it.support }
        val support = super.getFormatSupport(formatConfig)
        // Media3 can't build this once the route is gone, so keep it with the answer.
        val output = if (support.isPlayable) runCatching { super.getOutputConfig(formatConfig) }.getOrNull() else null
        answers[key] = Answer(formatConfig, support, output)
        return support
    }

    override fun getOutputConfig(formatConfig: FormatConfig): OutputConfig {
        val held = if (isHeld) answers[FormatKey(formatConfig.format)]?.output else null
        if (held == null) return super.getOutputConfig(formatConfig)
        return held.buildUpon()
            .setAudioAttributes(formatConfig.audioAttributes)
            .setAudioSessionId(formatConfig.audioSessionId)
            .build()
    }

    override fun addListener(listener: AudioOutputProvider.Listener) {
        if (listeners.isEmpty()) super.addListener(delegateListener)
        listeners += listener
    }

    override fun removeListener(listener: AudioOutputProvider.Listener) {
        listeners -= listener
        if (listeners.isEmpty()) super.removeListener(delegateListener)
    }

    companion object {
        /** Longest HDMI renegotiation to ride out, the same as for the becoming-noisy broadcast. */
        const val HOLD_MS = 5_000L
        const val RECHECK_MS = 2_000L

        private val FormatSupport.isPlayable get() = supportLevel != AudioOutputProvider.FORMAT_UNSUPPORTED
    }
}

/**
 * Media3's buffer sizes, except for DTS-HD of unknown bitrate, which is every DTS-HD MA track in an MKV.
 *
 * Media3 multiplies the DTS-HD buffer by four for low-bitrate DTS Express, whose bitrate it always
 * supplies. Without a bitrate it assumes the 18 Mbps maximum, so DTS-HD MA got four times 250 ms of that:
 * 2.25 MB, often over 4 s of actual audio. AudioFlinger starts a compressed track only once its buffer is
 * full, which holds the first frame until that much of the file has loaded. Drop the factor there, so
 * DTS-HD MA gets 250 ms at its maximum bitrate, like TrueHD.
 */
internal object VelvetAudioTrackBufferSizes : DefaultAudioTrackBufferSizeProvider(DefaultAudioTrackBufferSizeProvider.Builder()) {
    override fun getPassthroughBufferSizeInBytes(encoding: Int, bitrate: Int): Int {
        val size = super.getPassthroughBufferSizeInBytes(encoding, bitrate)
        val oversized = encoding == C.ENCODING_DTS_HD && bitrate == Format.NO_VALUE
        return if (oversized) size / dtshdBufferMultiplicationFactor else size
    }
}
