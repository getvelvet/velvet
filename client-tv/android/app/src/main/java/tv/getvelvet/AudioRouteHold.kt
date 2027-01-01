@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.os.Handler
import android.os.SystemClock
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.util.Util
import androidx.media3.exoplayer.audio.AudioOutput
import androidx.media3.exoplayer.audio.AudioOutputProvider
import androidx.media3.exoplayer.audio.AudioOutputProvider.FormatConfig
import androidx.media3.exoplayer.audio.AudioOutputProvider.FormatSupport
import androidx.media3.exoplayer.audio.AudioOutputProvider.OutputConfig
import androidx.media3.exoplayer.audio.DefaultAudioTrackBufferSizeProvider
import androidx.media3.exoplayer.audio.ForwardingAudioOutput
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
 * Everything but [hold] and [isHeld] is for the playback thread. Changes are reported to
 * [CompanionTrackSelector], which reselects tracks.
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

    /** What the sink was last configured to play as a bitstream, or null for PCM. */
    private var configured: OutputConfig? = null
    private var configuredFor: FormatConfig? = null
    private val listeners = CopyOnWriteArrayList<AudioOutputProvider.Listener>()
    private val delegateListener = AudioOutputProvider.Listener {
        if (released || refreshing) return@Listener
        recheckArmed = true
        // The end of a hold reads the route anyway.
        if (!isHeld) reportChanges(gainsOnly = true)
    }
    private var lastConfig: FormatConfig? = null
    private var refreshing = false
    private var released = false

    /** Whether the next track lost outside a hold may have the route read again; see [onAudioTrackLost]. */
    private var recheckArmed = true

    /** [SystemClock.elapsedRealtime] when the hold ends, or 0. */
    private val heldUntilMs = AtomicLong()

    val isHeld: Boolean get() = heldUntilMs.get() != 0L

    /**
     * Whether what the sink was configured with no longer matches the route, so that the audio renderer
     * has to start over even if the same track stays selected. Read while listeners are being notified.
     */
    var isConfiguredOutputStale = false
        private set

    /** Called just before a display mode switch, from any thread. Replaces a hold still in place. */
    fun hold(playback: Handler, durationMs: Long = HOLD_MS) {
        val until = SystemClock.elapsedRealtime() + durationMs
        heldUntilMs.set(until)
        playback.postDelayed({ endHold(playback, until) }, durationMs)
    }

    private fun endHold(playback: Handler, until: Long) {
        if (released || heldUntilMs.get() != until) return
        val remainingMs = until - SystemClock.elapsedRealtime()
        if (remainingMs > 0L) {
            playback.postDelayed({ endHold(playback, until) }, remainingMs)
            return
        }
        if (!heldUntilMs.compareAndSet(until, 0L)) return
        refreshRoute()
        reportChanges(gainsOnly = false)
    }

    /**
     * An `AudioTrack` died outside a hold, so Media3 now assumes PCM only. Reads the route again once HDMI
     * had time to come back. Only once until [onSustainedPlayback] or a route change, as an output that
     * keeps failing would otherwise interrupt playback every time.
     */
    fun onAudioTrackLost(playback: Handler) {
        if (!recheckArmed) return
        recheckArmed = false
        playback.postDelayed(
            {
                if (!released && !isHeld) {
                    refreshRoute()
                    reportChanges(gainsOnly = true)
                }
            },
            RECHECK_MS,
        )
    }

    fun onSustainedPlayback() {
        recheckArmed = true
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
     * Has tracks reselected if the route no longer matches [answers] or [configured]. Losses count only
     * after a hold: at other times HDMI may just be flapping under a healthy `AudioTrack`, and if it does
     * die Media3 reselects by itself.
     */
    private fun reportChanges(gainsOnly: Boolean) {
        val answersChanged = answers.values.any { it.differsFromRoute(gainsOnly) }
        val stale = configuredFor?.let { config ->
            isChange(config.format, configured?.encoding, routeEncoding(config), gainsOnly)
        } == true
        // A hold can begin on another thread while the platform is being queried. Its end reports then.
        if (isHeld || (!answersChanged && !stale)) return
        answers.clear()
        isConfiguredOutputStale = stale
        try {
            listeners.forEach { it.onFormatSupportChanged() }
        } finally {
            isConfiguredOutputStale = false
        }
    }

    private fun Answer.differsFromRoute(gainsOnly: Boolean): Boolean {
        val playable = delegate.getFormatSupport(config).isPlayable
        if (playable != support.isPlayable) return playable || !gainsOnly
        // DTS-HD and E-AC-3 JOC stay playable as their core on lesser outputs, in another encoding.
        return output != null && isChange(config.format, output.encoding, routeEncoding(config), gainsOnly)
    }

    /** The encoding [config] would now be sent as, or null if it isn't playable. */
    private fun routeEncoding(config: FormatConfig): Int? {
        if (!delegate.getFormatSupport(config).isPlayable) return null
        return runCatching { delegate.getOutputConfig(config).encoding }.getOrNull()
    }

    private fun isChange(format: Format, old: Int?, new: Int?, gainsOnly: Boolean): Boolean =
        old != new && (!gainsOnly || new == MimeTypes.getEncoding(checkNotNull(format.sampleMimeType), format.codecs))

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

    /** Called only when the sink is configured. */
    override fun getOutputConfig(formatConfig: FormatConfig): OutputConfig {
        val held = if (isHeld) answers[FormatKey(formatConfig.format)]?.output else null
        val output = held?.buildUpon()
            ?.setAudioAttributes(formatConfig.audioAttributes)
            ?.setAudioSessionId(formatConfig.audioSessionId)
            ?.build()
            ?: super.getOutputConfig(formatConfig)
        val isBitstream = formatConfig.format.sampleMimeType != MimeTypes.AUDIO_RAW
        configured = output.takeIf { isBitstream }
        configuredFor = formatConfig.takeIf { isBitstream }
        return output
    }

    /** Bitstream outputs whose release is under way, by when it began. */
    private val closing = mutableMapOf<AudioOutput, Long>()

    /** Those that took over [MAX_CLOSE_MS], and may never finish. */
    private val hungReleases = mutableSetOf<AudioOutput>()
    private var openFailure: Exception? = null
    private var openFailedAtMs = 0L

    /**
     * Whether a bitstream `AudioTrack` is still on its way out, so that another must not open yet.
     *
     * Media3 flushes and releases a track on another thread, 20 ms after a seek is done with it. A seek
     * inside the buffer has audio for the next one at once. Android gives both the same HAL stream, as they
     * share an audio session, and the old track's flush then empties that stream under the new one. What is
     * left starts mid-frame, and the stream's position no longer matches what the new track was given.
     *
     * Gives up on each after [MAX_CLOSE_MS], in case its release hangs.
     */
    val isBitstreamClosing: Boolean
        get() {
            expireClosing()
            return closing.isNotEmpty()
        }

    /**
     * Why the last attempt to open an `AudioTrack` failed, if a release that hangs keeps Media3 from ever
     * making another: it waits for all releases first, and starts counting down to an error only then.
     *
     * Media3 counts the releases of the whole process, and never hears of one that outlives its player's
     * thread. So the release may be one this provider knows nothing about. Media3 otherwise tries again
     * within 50 ms, so a failure that is still the last one after [MAX_CLOSE_MS] gives it away. Once the
     * caller is [recovering] from that, it need not wait as long for each further failure.
     */
    fun openFailureBehindHungRelease(recovering: Boolean): Exception? {
        expireClosing()
        val hangs = recovering || hungReleases.isNotEmpty() ||
            SystemClock.elapsedRealtime() - openFailedAtMs >= MAX_CLOSE_MS
        return openFailure.takeIf { hangs }
    }

    private fun expireClosing() {
        val nowMs = SystemClock.elapsedRealtime()
        val expired = closing.filterValues { nowMs - it >= MAX_CLOSE_MS }.keys
        hungReleases += expired
        closing -= expired
    }

    override fun getAudioOutput(config: OutputConfig): AudioOutput {
        val output = try {
            super.getAudioOutput(config)
        } catch (e: AudioOutputProvider.InitializationException) {
            openFailure = e
            openFailedAtMs = SystemClock.elapsedRealtime()
            throw e
        }
        openFailure = null
        if (Util.isEncodingLinearPcm(config.encoding)) return output
        return object : ForwardingAudioOutput(output) {
            private var releasing = false

            override fun release() {
                if (releasing) return super.release()
                releasing = true
                val closed = this
                closing[closed] = SystemClock.elapsedRealtime()
                addListener(object : AudioOutput.Listener {
                    override fun onReleased() {
                        closing -= closed
                        hungReleases -= closed
                    }

                    override fun onPositionAdvancing(playoutStartSystemTimeMs: Long) = Unit
                    override fun onOffloadDataRequest() = Unit
                    override fun onOffloadPresentationEnded() = Unit
                    override fun onUnderrun() = Unit
                })
                super.release()
            }
        }
    }

    override fun addListener(listener: AudioOutputProvider.Listener) {
        if (listeners.isEmpty()) super.addListener(delegateListener)
        listeners += listener
    }

    override fun removeListener(listener: AudioOutputProvider.Listener) {
        listeners -= listener
        if (listeners.isEmpty()) super.removeListener(delegateListener)
    }

    override fun release() {
        released = true
        answers.clear()
        listeners.clear()
        super.release()
    }

    companion object {
        /** Minimum HDMI grace period. A longer display pause extends both the route and noisy holds. */
        const val HOLD_MS = 5_000L
        const val RECHECK_MS = 2_000L

        /** A release normally takes some 20 ms, but slow HALs need far longer. */
        private const val MAX_CLOSE_MS = 2_000L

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
