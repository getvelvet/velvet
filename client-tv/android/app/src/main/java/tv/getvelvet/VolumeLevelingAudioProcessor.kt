@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.content.Context
import android.media.AudioTrack
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import android.util.Log
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.audio.AudioProcessor
import androidx.media3.common.audio.AudioProcessor.AudioFormat
import androidx.media3.common.audio.AudioProcessor.UnhandledAudioFormatException
import androidx.media3.common.audio.BaseAudioProcessor
import androidx.media3.exoplayer.DecoderReuseEvaluation
import androidx.media3.exoplayer.FormatHolder
import androidx.media3.exoplayer.audio.AudioOffloadSupport
import androidx.media3.exoplayer.audio.AudioRendererEventListener
import androidx.media3.exoplayer.audio.AudioSink
import androidx.media3.exoplayer.audio.ForwardingAudioSink
import androidx.media3.exoplayer.audio.MediaCodecAudioRenderer
import androidx.media3.exoplayer.mediacodec.MediaCodecAdapter
import androidx.media3.exoplayer.mediacodec.MediaCodecSelector
import androidx.media3.exoplayer.mediacodec.MediaCodecUtil
import androidx.media3.extractor.FlacStreamMetadata
import java.nio.ByteBuffer
import java.util.concurrent.ConcurrentHashMap
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.exp
import kotlin.math.ln
import kotlin.math.max
import kotlin.math.roundToInt
import kotlin.math.sqrt

/**
 * Real-time PCM volume leveler for TV / soundbar listening.
 *
 * Smooths out large loudness differences across streams (e.g. quiet theatrical 5.1 cinema
 * mixes vs. hot 2.0 TV/anime streams) using three stages:
 *
 * 1. **Dialogue-aware downmix** (when [downmixToStereo] is true and input has >2 channels):
 *    preserves center-channel speech instead of burying it under standard ITU attenuation.
 *    When [downmixToStereo] is false (e.g. HDMI eARC), all input channels remain discrete
 *    with a subtle center lift and linked multichannel gain so spatial imaging stays intact.
 * 2. **Gated slow loudness leveler (AGC):** measures short 20 ms blocks through a 150 Hz
 *    detector high-pass filter (so subwoofer rumble doesn't duck speech), holds gain frozen
 *    below the -48 dBFS noise gate to avoid breathing/pumping during silence, and converges
 *    smoothly toward -18 dBFS RMS within [-9 dB, +15 dB].
 * 3. **Linked soft-knee DRC + C1 soft limiter:** leaves dialogue below -13 dBFS untouched,
 *    gently reins in sudden explosions/roars above -10 dBFS (4:1), and softly caps peaks
 *    below digital full scale so output never hard-clips.
 *
 * When [enabled] is false, [onConfigure] returns [AudioFormat.NOT_SET] and ExoPlayer skips
 * this processor completely with zero runtime overhead.
 */
internal class VolumeLevelingAudioProcessor : BaseAudioProcessor() {

    @Volatile
    var enabled: Boolean = false

    /**
     * Fold >2ch PCM down to 2.0 stereo with center-channel emphasis. True for Optical S/PDIF
     * and Stereo PCM outputs (where PCM is stereo-only); false for HDMI eARC so discrete
     * multichannel PCM stays intact.
     */
    @Volatile
    var downmixToStereo: Boolean = true

    private class DspConfig(val input: AudioFormat, val output: AudioFormat) {
        val downmix = input.channelCount != output.channelCount
        private val sampleRate = input.sampleRate.toFloat()
        val blockFrames = (sampleRate * BLOCK_SECONDS).roundToInt().coerceAtLeast(64)
        private val dtBlock = blockFrames / sampleRate
        private val dtSample = 1f / sampleRate

        val hpfAlpha = 1f / (1f + (2.0 * PI * DETECTOR_HPF_HZ / sampleRate).toFloat())
        val agcAttackCoeff = 1f - exp(-dtBlock / AGC_ATTACK_SECS)
        val agcReleaseCoeff = 1f - exp(-dtBlock / AGC_RELEASE_SECS)
        val agcFastCoeff = 1f - exp(-dtBlock / AGC_FAST_CONVERGE_SECS)
        val gainSmoothCoeff = 1f - exp(-dtSample / GAIN_SMOOTH_SECS)
        val compAttackCoeff = 1f - exp(-dtSample / COMP_ATTACK_SECS)
        val compReleaseCoeff = 1f - exp(-dtSample / COMP_RELEASE_SECS)
    }

    // Media3 may still queue old-format audio between configure() and flush().
    private var pendingConfig: DspConfig? = null
    private var activeConfig: DspConfig? = null
    private val partialFrameBuf = ByteArray(MAX_CHANNELS * BYTES_PER_SAMPLE)
    private val partialFrameView = ByteBuffer.wrap(partialFrameBuf)
    private var partialFrameLen = 0

    // Reusable zero-alloc per-channel scratch & detector state (up to 8ch / 7.1).
    private val frameBuf = FloatArray(MAX_CHANNELS)
    private val hpfPrevIn = FloatArray(MAX_CHANNELS)
    private val hpfPrevOut = FloatArray(MAX_CHANNELS)

    // Leveler & compressor running state (reset on flush/reset).
    private var blockPowerSum = 0.0
    private var blockFrameCount = 0
    private var activeBlocks = 0
    private var currentGainDb = 0f
    private var targetLinearGain = 1f
    private var smoothedLinearGain = 1f
    private var compEnvelope = 0f

    /** Last computed AGC gain in dB, exposed for unit tests and diagnostics. */
    internal val currentGainDbForTest: Float
        get() = currentGainDb

    override fun onConfigure(inputAudioFormat: AudioFormat): AudioFormat {
        pendingConfig = null
        if (!enabled) return AudioFormat.NOT_SET
        if (inputAudioFormat.encoding != C.ENCODING_PCM_16BIT) {
            throw UnhandledAudioFormatException(inputAudioFormat)
        }
        if (inputAudioFormat.channelCount !in 1..MAX_CHANNELS || inputAudioFormat.sampleRate <= 0) {
            return AudioFormat.NOT_SET
        }

        val outChannels = if (downmixToStereo && inputAudioFormat.channelCount > 2) 2 else inputAudioFormat.channelCount
        val output = AudioFormat(inputAudioFormat.sampleRate, outChannels, C.ENCODING_PCM_16BIT)
        pendingConfig = DspConfig(inputAudioFormat, output)
        return output
    }

    override fun queueInput(inputBuffer: ByteBuffer) {
        if (!inputBuffer.hasRemaining()) return
        val config = checkNotNull(activeConfig)
        val bytesPerInFrame = config.input.bytesPerFrame

        val frameCount = (inputBuffer.remaining() + partialFrameLen) / bytesPerInFrame
        if (frameCount == 0) {
            val added = inputBuffer.remaining()
            inputBuffer.get(partialFrameBuf, partialFrameLen, added)
            partialFrameLen += added
            return
        }

        val outputBuffer = replaceOutputBuffer(frameCount * config.output.bytesPerFrame)
        if (partialFrameLen > 0) {
            inputBuffer.get(partialFrameBuf, partialFrameLen, bytesPerInFrame - partialFrameLen)
            partialFrameView.clear()
            partialFrameView.order(inputBuffer.order())
            processFrame(partialFrameView, outputBuffer, config)
        }
        while (inputBuffer.remaining() >= bytesPerInFrame) {
            processFrame(inputBuffer, outputBuffer, config)
        }
        partialFrameLen = inputBuffer.remaining()
        inputBuffer.get(partialFrameBuf, 0, partialFrameLen)
        outputBuffer.flip()
    }

    private fun processFrame(input: ByteBuffer, output: ByteBuffer, config: DspConfig) {
        val inCh = config.input.channelCount
        val outCh = config.output.channelCount
        val powerNorm = if (outCh >= 2) 2.0 else 1.0

        // 1. Read 16-bit PCM frame normalized to [-1, 1] and apply stage-1 channel routing.
        for (c in 0 until inCh) {
            frameBuf[c] = input.short * INV_SHORT_MAX
        }
        if (config.downmix) {
            downmixFrameToStereo(inCh)
        } else if (outCh == 6 || outCh == 8) {
            // Subtle dialogue trim on discrete 5.1/7.1 center channel (index 2).
            frameBuf[2] *= DISCRETE_CENTER_LIFT
        }

        // 2. Sidechain detector (150 Hz HPF + ITU-style power sum, ignoring LFE on 5.1/7.1).
        var framePower = 0.0
        for (c in 0 until outCh) {
            if ((outCh == 6 || outCh == 8) && c == 3) continue // skip LFE in loudness estimate
            val x = frameBuf[c]
            val y = config.hpfAlpha * (hpfPrevOut[c] + x - hpfPrevIn[c])
            hpfPrevIn[c] = x
            hpfPrevOut[c] = y
            framePower += (y * y).toDouble()
        }
        blockPowerSum += framePower
        blockFrameCount++

        if (blockFrameCount >= config.blockFrames) {
            val rms = sqrt(blockPowerSum / (blockFrameCount * powerNorm)).toFloat()
            updateAgcBlock(rms, config)
            blockPowerSum = 0.0
            blockFrameCount = 0
        }

        // Smooth gain sample-by-sample so block updates never click or zipper.
        smoothedLinearGain += (targetLinearGain - smoothedLinearGain) * config.gainSmoothCoeff
        val agcGain = smoothedLinearGain

        // 3. Apply AGC gain, measure linked peak, and apply soft-knee DRC + soft limiter.
        var peak = 0f
        for (c in 0 until outCh) {
            val s = frameBuf[c] * agcGain
            frameBuf[c] = s
            val a = abs(s)
            if (a > peak) peak = a
        }

        val envCoeff = if (peak > compEnvelope) config.compAttackCoeff else config.compReleaseCoeff
        compEnvelope += (peak - compEnvelope) * envCoeff
        val compGain = computeCompressorGain(compEnvelope)

        for (c in 0 until outCh) {
            val limited = softLimit(frameBuf[c] * compGain)
            val pcm = (limited * SHORT_MAX_F).roundToInt().coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt())
            output.putShort(pcm.toShort())
        }
    }

    override fun onQueueEndOfStream() {
        // A truncated final frame has no remaining samples to complete it.
        partialFrameLen = 0
    }

    override fun onFlush(streamMetadata: AudioProcessor.StreamMetadata) {
        activeConfig = pendingConfig
        resetDspState()
    }

    override fun onReset() {
        pendingConfig = null
        activeConfig = null
        resetDspState()
    }

    private fun resetDspState() {
        partialFrameLen = 0
        hpfPrevIn.fill(0f)
        hpfPrevOut.fill(0f)
        blockPowerSum = 0.0
        blockFrameCount = 0
        activeBlocks = 0
        currentGainDb = 0f
        targetLinearGain = 1f
        smoothedLinearGain = 1f
        compEnvelope = 0f
    }

    private fun updateAgcBlock(rms: Float, config: DspConfig) {
        if (rms < NOISE_GATE_LINEAR) {
            // Freeze gain during silence / pauses so room tone never swells.
            return
        }
        val rmsDb = linearToDb(rms)
        val desiredGainDb = (TARGET_RMS_DB - rmsDb).coerceIn(MIN_GAIN_DB, MAX_GAIN_DB)
        val coeff = when {
            activeBlocks < FAST_CONVERGE_BLOCKS -> config.agcFastCoeff
            desiredGainDb < currentGainDb -> config.agcAttackCoeff
            else -> config.agcReleaseCoeff
        }
        activeBlocks++
        currentGainDb += (desiredGainDb - currentGainDb) * coeff
        targetLinearGain = dbToLinear(currentGainDb)
    }

    private fun downmixFrameToStereo(channels: Int) {
        val left: Float
        val right: Float
        when (channels) {
            // 3.0: L, R, C
            3 -> {
                val c = frameBuf[2] * DOWNMIX_CENTER
                left = frameBuf[0] * DOWNMIX_FRONT + c
                right = frameBuf[1] * DOWNMIX_FRONT + c
            }
            // 4.0 quad: L, R, Ls, Rs
            4 -> {
                left = frameBuf[0] * DOWNMIX_FRONT + frameBuf[2] * DOWNMIX_SURROUND
                right = frameBuf[1] * DOWNMIX_FRONT + frameBuf[3] * DOWNMIX_SURROUND
            }
            // 5.0: L, R, C, Ls, Rs
            5 -> {
                val c = frameBuf[2] * DOWNMIX_CENTER
                left = frameBuf[0] * DOWNMIX_FRONT + c + frameBuf[3] * DOWNMIX_SURROUND
                right = frameBuf[1] * DOWNMIX_FRONT + c + frameBuf[4] * DOWNMIX_SURROUND
            }
            // 5.1 (SMPTE / Android CHANNEL_OUT_5POINT1): L, R, C, LFE, BL, BR
            6 -> {
                val centerAndLfe = frameBuf[2] * DOWNMIX_CENTER + frameBuf[3] * DOWNMIX_LFE
                left = frameBuf[0] * DOWNMIX_FRONT + centerAndLfe + frameBuf[4] * DOWNMIX_SURROUND
                right = frameBuf[1] * DOWNMIX_FRONT + centerAndLfe + frameBuf[5] * DOWNMIX_SURROUND
            }
            // 6.1 (Android CHANNEL_OUT_6POINT1): L, R, C, LFE, BL, BR, BC
            7 -> {
                val shared = frameBuf[2] * DOWNMIX_CENTER + frameBuf[3] * DOWNMIX_LFE +
                    frameBuf[6] * DOWNMIX_71_SURROUND
                left = frameBuf[0] * DOWNMIX_FRONT + shared + frameBuf[4] * DOWNMIX_71_SURROUND
                right = frameBuf[1] * DOWNMIX_FRONT + shared + frameBuf[5] * DOWNMIX_71_SURROUND
            }
            // 7.1 (SMPTE / Android CHANNEL_OUT_7POINT1_SURROUND): L, R, C, LFE, BL, BR, SL, SR
            8 -> {
                val centerAndLfe = frameBuf[2] * DOWNMIX_CENTER + frameBuf[3] * DOWNMIX_LFE
                left = frameBuf[0] * DOWNMIX_FRONT + centerAndLfe +
                    frameBuf[4] * DOWNMIX_71_SURROUND + frameBuf[6] * DOWNMIX_71_SURROUND
                right = frameBuf[1] * DOWNMIX_FRONT + centerAndLfe +
                    frameBuf[5] * DOWNMIX_71_SURROUND + frameBuf[7] * DOWNMIX_71_SURROUND
            }
            else -> {
                left = frameBuf[0]
                right = if (channels > 1) frameBuf[1] else frameBuf[0]
            }
        }
        frameBuf[0] = left
        frameBuf[1] = right
    }

    internal companion object {
        private const val MAX_CHANNELS = 8
        private const val BYTES_PER_SAMPLE = 2
        private const val SHORT_MAX_F = 32767f
        private const val INV_SHORT_MAX = 1f / 32768f

        // Stage 1: Dialogue-preserving downmix weights (vs ITU's heavily attenuated center).
        private const val DOWNMIX_FRONT = 0.68f
        private const val DOWNMIX_CENTER = 0.78f
        private const val DOWNMIX_SURROUND = 0.40f
        private const val DOWNMIX_71_SURROUND = 0.30f
        private const val DOWNMIX_LFE = 0.20f
        private const val DISCRETE_CENTER_LIFT = 1.2589254f // +2.0 dB on 5.1/7.1 eARC

        // Stage 2: Gated slow loudness leveler (AGC).
        private const val BLOCK_SECONDS = 0.020f
        private const val DETECTOR_HPF_HZ = 150.0
        internal const val TARGET_RMS_DB = -18.0f
        internal const val NOISE_GATE_DB = -48.0f
        private val NOISE_GATE_LINEAR = dbToLinear(NOISE_GATE_DB)
        internal const val MIN_GAIN_DB = -9.0f
        internal const val MAX_GAIN_DB = 15.0f
        private const val AGC_ATTACK_SECS = 0.35f
        private const val AGC_RELEASE_SECS = 2.0f
        private const val AGC_FAST_CONVERGE_SECS = 0.28f
        private const val FAST_CONVERGE_BLOCKS = 75 // ~1.5 s of active audio
        private const val GAIN_SMOOTH_SECS = 0.015f

        // Stage 3: Soft-knee DRC + C1-continuous soft peak limiter.
        private const val COMP_ATTACK_SECS = 0.003f
        private const val COMP_RELEASE_SECS = 0.120f
        private const val COMP_THRESHOLD_DB = -10.0f
        private const val COMP_KNEE_DB = 6.0f
        private const val COMP_RATIO = 4.0f
        private const val COMP_SLOPE = (1f / COMP_RATIO) - 1f // -0.75
        private val COMP_KNEE_START_LINEAR = dbToLinear(COMP_THRESHOLD_DB - COMP_KNEE_DB * 0.5f)
        private const val LIMIT_KNEE = 0.85f
        private const val LIMIT_HEADROOM = 0.13f // asymptotic ceiling 0.98 (-0.18 dBFS)

        private const val LN10_OVER_20 = 0.115129255f
        private const val TWENTY_OVER_LN10 = 8.6858896f

        internal fun dbToLinear(db: Float): Float = exp(db * LN10_OVER_20)

        internal fun linearToDb(linear: Float): Float =
            TWENTY_OVER_LN10 * ln(max(linear, 1e-9f))

        internal fun computeCompressorGain(envelope: Float): Float {
            if (envelope <= COMP_KNEE_START_LINEAR) return 1f
            val envDb = linearToDb(envelope)
            val overDb = envDb - COMP_THRESHOLD_DB
            val halfKnee = COMP_KNEE_DB * 0.5f
            val gainReductionDb = if (overDb <= halfKnee) {
                val delta = overDb + halfKnee
                COMP_SLOPE * (delta * delta) / (2f * COMP_KNEE_DB)
            } else {
                COMP_SLOPE * overDb
            }
            return dbToLinear(gainReductionDb)
        }

        internal fun softLimit(sample: Float): Float {
            val a = abs(sample)
            if (a <= LIMIT_KNEE) return sample
            val excess = a - LIMIT_KNEE
            val limited = LIMIT_KNEE + LIMIT_HEADROOM * (excess / (excess + LIMIT_HEADROOM))
            return if (sample >= 0f) limited else -limited
        }
    }
}

/**
 * Wraps [AudioSink] so that when volume leveling is enabled, encoded formats with a platform
 * MediaCodec decoder (e.g. AC-3, E-AC-3) decode to PCM and pass through
 * [VolumeLevelingAudioProcessor] rather than bypassing DSP via bitstream passthrough.
 *
 * Formats with no platform PCM decoder (e.g. DTS on devices that only support DTS passthrough)
 * fall back to passthrough instead of going silent.
 *
 * Also decides how DTS-HD tracks play on this device; see [playableFormat]. While [route] is held for a
 * display mode switch, it waits for HDMI to come back instead of failing playback.
 *
 * Keeps bitstreams from getting stuck, which Media3 leaves to the platform: see
 * [RouteHoldingOutputProvider.isBitstreamClosing], [hasPendingData], [isStalled] and [reopenLater].
 */
internal class PcmPreferringAudioSink(
    delegate: AudioSink,
    private val hasPcmDecoder: (Format) -> Boolean,
    private val route: RouteHoldingOutputProvider?,
) : ForwardingAudioSink(delegate) {
    constructor(delegate: AudioSink, hasPcmDecoder: (Format) -> Boolean) : this(delegate, hasPcmDecoder, route = null)

    constructor(context: Context, delegate: AudioSink, route: RouteHoldingOutputProvider) : this(
        delegate = delegate,
        hasPcmDecoder = { format -> defaultHasPcmDecoder(context.applicationContext ?: context, format) },
        route = route,
    )

    @Volatile
    var preferPcmForLeveling: Boolean = false

    /**
     * Whether this sink was last configured with an encoded format, which it passes through, rather
     * than PCM. Playback thread only. [MediaCodecAudioRenderer] is ready only once the sink holds
     * audio, so this is current whenever Media3 decides whether to start playback.
     */
    var isBitstream: Boolean = false
        private set

    override fun configure(inputFormat: Format, specifiedBufferSize: Int, outputChannels: IntArray?) {
        super.configure(inputFormat, specifiedBufferSize, outputChannels)
        this.inputFormat = inputFormat
        isBitstream = inputFormat.sampleMimeType != MimeTypes.AUDIO_RAW
        hasDolbySyncWords = inputFormat.sampleMimeType in DOLBY_SYNC_WORD_TYPES
        // The next item may play on in the same track, but can start inside a frame and in another byte order.
        syncNeeded = true
        unsyncedBuffers = 0
    }

    // Media3 resets the audio renderer, and so this sink, when an item has no audio to play.
    override fun reset() {
        super.reset()
        isBitstream = false
        playing = false
        forgetTrack()
    }

    /** Whether playback started since Media3 last recovered from a lost `AudioTrack`. Playback thread only. */
    private var startedSinceRecovery = false
    private var nextTrackAtMs = 0L

    /** First timestamp taken since the last [flush], and so since the last seek or lost track. */
    private var takenFromUs = C.TIME_UNSET

    /** See [RouteHoldingOutputProvider.isConfiguredOutputStale]. */
    val isConfiguredOutputStale: Boolean get() = route?.isConfiguredOutputStale == true

    /** Rides out a display mode switch that is about to be requested. [playback] is the playback thread. */
    fun holdRoute(playback: Handler, durationMs: Long) {
        route?.hold(playback, durationMs)
    }

    private var playing = false
    private var inputFormat: Format? = null
    private var hasDolbySyncWords = false

    /** Whether the audio is AC-3 stored as little-endian words, which [inByteOrder] puts right. */
    private var isByteSwapped = false

    /** Whether [startsOnSyncWord] has yet to find where the frames of this item or track start. */
    private var syncNeeded = true

    /** The first byte of a word that the last buffer ended in the middle of. */
    private var splitWord: Byte? = null

    /** The reordered copy of the buffer on offer, until the sink has taken all of it. */
    private var reordered: ByteBuffer? = null
    private var reorderedStorage: ByteBuffer = ByteBuffer.allocateDirect(0)

    /** Buffers dropped since the last [configure] or [flush] for want of a sync word. */
    private var unsyncedBuffers = 0

    /** Whether the sink has yet to take all of the last buffer it was offered. */
    private var refusedLast = false

    /** When a playing `AudioTrack` last went from taking audio to taking none, or [C.TIME_UNSET]. */
    private var fullSinceMs = C.TIME_UNSET

    /** Tracks replaced in a row by [isStalled] without one having played. */
    private var stalledTracks = 0

    /** Attempts in a row to open an `AudioTrack` that failed behind a release that hangs. */
    private var failedOpens = 0

    override fun play() {
        super.play()
        startedSinceRecovery = true
        playing = true
    }

    override fun pause() {
        super.pause()
        playing = false
        fullSinceMs = C.TIME_UNSET
    }

    override fun flush() {
        super.flush()
        forgetTrack()
    }

    private fun forgetTrack() {
        takenFromUs = C.TIME_UNSET
        unsyncedBuffers = 0
        refusedLast = false
        fullSinceMs = C.TIME_UNSET
        stalledTracks = 0
        failedOpens = 0
        isByteSwapped = false
        syncNeeded = true
        splitWord = null
        reordered = null
    }

    /**
     * A bitstream `AudioTrack` too full to take more always has audio left to play.
     *
     * Media3 compares what it wrote with the track's position instead. For bitstreams Android reports the
     * position of the HAL's stream, which can run ahead of the track after a flush or a parser error. Media3
     * then takes a full track for an empty one and pauses it to buffer. Paused, the track never has room for
     * the audio that would end the buffering, so playback hangs for good.
     */
    override fun hasPendingData(): Boolean = super.hasPendingData() ||
        (isBitstream && refusedLast && super.getCurrentPositionUs(false) != AudioSink.CURRENT_POSITION_NOT_SET)

    /**
     * Whether a bitstream `AudioTrack` has to be replaced: it is playing, full, and has not taken a byte for
     * [STALL_MS]. The time doubles for each replacement that stalls too, up to eight times, as a receiver
     * may take a while to lock on.
     */
    private fun isStalled(moved: Boolean, nowMs: Long): Boolean {
        if (moved) {
            if (fullSinceMs != C.TIME_UNSET) stalledTracks = 0
            fullSinceMs = C.TIME_UNSET
            return false
        }
        if (!isBitstream || !playing) return false
        if (fullSinceMs == C.TIME_UNSET) fullSinceMs = nowMs
        return nowMs - fullSinceMs >= STALL_MS shl minOf(stalledTracks, 3)
    }

    /**
     * Moves the first [buffer] of a new AC-3 or E-AC-3 track or item to its first sync word, so that the
     * receiver starts on a whole frame, and learns the byte order from it. Containers such as AVI may cut
     * frames anywhere. Later buffers continue the same stream of bytes and are left alone. Returns false to
     * drop a [buffer] that has no sync word.
     *
     * Media3 reads the whole header of the first buffer without checking its size, so never pass it less.
     */
    private fun startsOnSyncWord(buffer: ByteBuffer): Boolean {
        if (!hasDolbySyncWords || !syncNeeded || refusedLast) return true
        val start = buffer.position()
        val positions = start..buffer.limit() - DOLBY_HEADER_SIZE
        // Some files store AC-3 as little-endian words; see [inByteOrder]. Further in, where a header may
        // turn up by chance, the usual order comes first.
        val swappedAtStart = !positions.isEmpty() && isDolbyHeader(buffer, start, swapped = true)
        val usual = if (swappedAtStart) null else positions.firstOrNull { isDolbyHeader(buffer, it) }
        val sync = usual ?: positions.firstOrNull { isDolbyHeader(buffer, it, swapped = true) }
        // After that many, not a stream this can judge.
        if (sync == null && (unsyncedBuffers++ < MAX_UNSYNCED_BUFFERS || positions.isEmpty())) return false
        buffer.position(sync ?: start)
        isByteSwapped = sync != null && usual == null
        splitWord = null
        syncNeeded = false
        return true
    }

    /**
     * What to give Media3 for [buffer]: the same bytes, but AC-3 stored as little-endian words as the
     * big-endian ones that Media3 and Android expect. Media3 only half knows the other order. It takes the
     * sample rate and frame size for the bitstream ID, so it can count 256 samples in a frame of 1,536.
     *
     * Media3 wants the very same buffer again until it has taken all of it, so a copy lasts until then.
     */
    private fun inByteOrder(buffer: ByteBuffer): ByteBuffer {
        if (!hasDolbySyncWords) return buffer
        reordered?.let { return it }
        if (!isByteSwapped) return buffer
        val source = buffer.duplicate()
        if (reorderedStorage.capacity() <= source.remaining()) {
            reorderedStorage = ByteBuffer.allocateDirect(source.remaining() + 1)
        }
        val words = reorderedStorage
        words.clear()
        words.order(buffer.order())
        while (source.hasRemaining()) {
            val first = splitWord ?: source.get()
            splitWord = null
            if (source.hasRemaining()) words.put(source.get()).put(first) else splitWord = first
        }
        words.flip()
        reordered = words
        return words
    }

    /** Passes on [buffer] by way of [inByteOrder], and moves its position by as much as was taken. */
    private fun offer(buffer: ByteBuffer, presentationTimeUs: Long, encodedAccessUnitCount: Int): Boolean {
        val bytes = inByteOrder(buffer)
        if (bytes === buffer) return super.handleBuffer(buffer, presentationTimeUs, encodedAccessUnitCount)
        val before = bytes.position()
        val taken = super.handleBuffer(bytes, presentationTimeUs, encodedAccessUnitCount)
        if (taken) {
            reordered = null
            buffer.position(buffer.limit())
        } else {
            // With a byte from the buffer before, the copy can be one longer.
            buffer.position(minOf(buffer.position() + bytes.position() - before, buffer.limit()))
        }
        return taken
    }

    /**
     * Clears a failure to open an `AudioTrack`, so that the next buffer after a pause tries again. Media3
     * would wait for all earlier tracks to be released first, which one of them may never be.
     */
    private fun reopenLater(nowMs: Long) {
        val unsynced = unsyncedBuffers
        val failed = failedOpens
        flush()
        unsyncedBuffers = unsynced
        failedOpens = failed
        nextTrackAtMs = nowMs + TRACK_RETRY_MS
    }

    override fun handleBuffer(buffer: ByteBuffer, presentationTimeUs: Long, encodedAccessUnitCount: Int): Boolean {
        val held = route?.isHeld == true
        val nowMs = SystemClock.elapsedRealtime()
        if (nowMs < nextTrackAtMs) return false
        if (isBitstream && route?.isBitstreamClosing == true) return false
        if (!startsOnSyncWord(buffer)) return true
        val offered = buffer.remaining()
        refusedLast = false
        try {
            val taken = offer(buffer, presentationTimeUs, encodedAccessUnitCount)
            refusedLast = !taken
            if (isStalled(moved = taken || buffer.remaining() < offered, nowMs)) {
                Log.w(VelvetPlaybackController.TAG, "Audio track stalled; replacing it")
                val stalled = stalledTracks + 1
                flush()
                stalledTracks = stalled
                // The buffer may be partly written, so drop it with the track, as Media3 does.
                return true
            }
            if (taken || super.getCurrentPositionUs(false) != AudioSink.CURRENT_POSITION_NOT_SET) {
                failedOpens = 0
            } else if (held) {
                // The AudioTrack can't open while HDMI is down. Clear the failure, so that Media3 neither
                // gives up after 200 ms nor waits for the track of a released player, whose release it
                // never sees. It offers this buffer again, and playback buffers until it is taken.
                reopenLater(nowMs)
            } else {
                route?.openFailureBehindHungRelease(recovering = failedOpens > 0)?.let { recoverOpening(it, nowMs) }
            }
            if (taken) {
                if (takenFromUs == C.TIME_UNSET) takenFromUs = presentationTimeUs
                if (presentationTimeUs - takenFromUs >= SUSTAINED_PLAYBACK_US) route?.onSustainedPlayback()
            }
            return taken
        } catch (e: AudioSink.InitializationException) {
            if (held) return false
            // Media3 handles recoverable ones itself. Out of attempts, this is the error from [recoverOpening].
            if (e.isRecoverable || failedOpens >= MAX_FAILED_OPENS) throw e
            if (route?.openFailureBehindHungRelease(recovering = failedOpens > 0) == null) throw e
            recoverOpening(e, nowMs)
            return false
        } catch (e: AudioSink.WriteException) {
            if (e.isRecoverable && (startedSinceRecovery || !held)) {
                startedSinceRecovery = false
                Log.i(VelvetPlaybackController.TAG, "Audio track lost; recovering (display mode switch=$held)")
                if (!held) route?.onAudioTrackLost(Handler(checkNotNull(Looper.myLooper())))
                throw e
            }
            if (!held) throw e
            // Media3 fails playback if a track is lost again before the last recovery got it going. The
            // buffer may be partly written, so drop it with the dead track, as Media3 does when one stalls.
            flush()
            nextTrackAtMs = nowMs + TRACK_RETRY_MS
            return true
        }
    }

    /** Has another attempt made at what failed with [cause], or ends playback after [MAX_FAILED_OPENS]. */
    private fun recoverOpening(cause: Exception, nowMs: Long) {
        if (++failedOpens < MAX_FAILED_OPENS) return reopenLater(nowMs)
        throw cause as? AudioSink.InitializationException ?: AudioSink.InitializationException(
            "AudioTrack can't open while an earlier one hangs in its release",
            AudioTrack.STATE_UNINITIALIZED, checkNotNull(inputFormat), /* isRecoverable = */ false, cause,
        )
    }

    private fun shouldDecodeToPcm(format: Format): Boolean {
        if (!preferPcmForLeveling) return false
        val mime = format.sampleMimeType ?: return false
        if (mime == MimeTypes.AUDIO_RAW) return false
        // A core decoder plays DTS-HD too, once [playableFormat] presents it as core DTS.
        return hasPcmDecoder(format) || dtsCoreOf(format)?.let(hasPcmDecoder) == true
    }

    /**
     * The format [format] should be rendered as: [format] itself, or for DTS-HD the core DTS stream
     * embedded in every access unit when only that is playable here.
     *
     * Media3 already sends DTS-HD to core-only sinks, but keeps the DTS-HD channel count, so a 7.1
     * track exceeds the 5.1 limit of optical S/PDIF. It has no such fallback for core DTS decoders.
     */
    fun playableFormat(format: Format): Format {
        val core = dtsCoreOf(format) ?: return format
        return when {
            supportsFormat(format) -> format
            preferPcmForLeveling && hasPcmDecoder(format) -> format
            supportsFormat(core) -> core
            hasPcmDecoder(format) -> format
            hasPcmDecoder(core) -> core
            // Nothing fully supports either. Keep DTS-HD only if it has a decoder at all, so the
            // track selector can still try a decoder whose limits the track exceeds.
            hasPcmDecoder(
                format.buildUpon().setChannelCount(Format.NO_VALUE).setSampleRate(Format.NO_VALUE).build(),
            ) -> format
            else -> core
        }
    }

    override fun supportsFormat(format: Format): Boolean =
        if (shouldDecodeToPcm(format)) false else super.supportsFormat(format)

    override fun getFormatSupport(format: Format): Int =
        if (shouldDecodeToPcm(format)) AudioSink.SINK_FORMAT_UNSUPPORTED else super.getFormatSupport(format)

    override fun getFormatOffloadSupport(format: Format): AudioOffloadSupport =
        if (shouldDecodeToPcm(format)) AudioOffloadSupport.DEFAULT_UNSUPPORTED else super.getFormatOffloadSupport(format)

    internal companion object {
        private val DOLBY_SYNC_WORD_TYPES = setOf(MimeTypes.AUDIO_AC3, MimeTypes.AUDIO_E_AC3, MimeTypes.AUDIO_E_AC3_JOC)

        /** Sync word, CRC or frame size, sample rate and bitstream ID. */
        private const val DOLBY_HEADER_SIZE = 6

        /** The highest `frmsizecod` of AC-3. */
        private const val MAX_AC3_FRAME_SIZE_CODE = 37

        /**
         * Whether the [DOLBY_HEADER_SIZE] bytes of [buffer] from index [at] are a valid AC-3 or E-AC-3
         * header. A sync word alone turns up in compressed audio too. With [swapped], the two bytes of each word are in reverse order.
         */
        private fun isDolbyHeader(buffer: ByteBuffer, at: Int, swapped: Boolean = false): Boolean {
            fun byte(i: Int) = buffer.get(at + if (swapped) i xor 1 else i).toInt() and 0xFF
            if (byte(0) != 0x0B || byte(1) != 0x77) return false
            val sampleRateCode = byte(4) shr 6
            return when (byte(5) shr 3) {
                in 0..10 -> sampleRateCode != 3 && (byte(4) and 0x3F) <= MAX_AC3_FRAME_SIZE_CODE
                // E-AC-3: the stream type, the half sample rates, and a size that exceeds the header's.
                in 11..16 -> byte(2) shr 6 != 3 && (sampleRateCode != 3 || (byte(4) shr 4 and 3) != 3) &&
                    (((byte(2) and 7) shl 8 or byte(3)) + 1) * 2 > DOLBY_HEADER_SIZE
                else -> false
            }
        }

        /** About a second of AC-3, after which a stream without sync words is passed on as it is. */
        private const val MAX_UNSYNCED_BUFFERS = 32

        /** How long a playing bitstream `AudioTrack` may take nothing. It normally has room every few tens of ms. */
        private const val STALL_MS = 2_000L

        /** Pause between attempts to open an `AudioTrack` that this, rather than Media3, makes. */
        private const val TRACK_RETRY_MS = 50L

        /** About a second of them. Playback has by then waited longer still for the release to finish. */
        private const val MAX_FAILED_OPENS = 20

        /** How much audio has to play without a break before another lost `AudioTrack` counts as a new problem. */
        private const val SUSTAINED_PLAYBACK_US = 30_000_000L

        /** Core DTS carries at most 5.1. */
        private const val MAX_DTS_CORE_CHANNELS = 6

        /**
         * The core DTS stream inside [format], or null if there is none or [format] already is it.
         * A 7.1 DTS-HD track that [BoundedDtsMatroskaExtractor] stopped waiting for is declared as
         * plain DTS with 8 channels, so that counts too.
         */
        private fun dtsCoreOf(format: Format): Format? {
            val hasCore = format.sampleMimeType == MimeTypes.AUDIO_DTS_HD ||
                (format.sampleMimeType == MimeTypes.AUDIO_DTS && format.channelCount > MAX_DTS_CORE_CHANNELS)
            if (!hasCore) return null
            return format.buildUpon()
                .setSampleMimeType(MimeTypes.AUDIO_DTS)
                .setChannelCount(minOf(format.channelCount, MAX_DTS_CORE_CHANNELS))
                .build()
        }

        private data class DecoderKey(
            val mime: String,
            val sampleRate: Int,
            val channelCount: Int,
            val codecs: String?,
        )

        private val decoderCache = ConcurrentHashMap<DecoderKey, Boolean>()

        internal fun defaultHasPcmDecoder(context: Context, format: Format): Boolean {
            val mime = format.sampleMimeType ?: return false
            if (mime == MimeTypes.AUDIO_RAW) return false
            val cacheKey = DecoderKey(mime, format.sampleRate, format.channelCount, format.codecs)
            return decoderCache.getOrPut(cacheKey) {
                runCatching {
                    val decoders = MediaCodecUtil.getDecoderInfos(mime, /* secure = */ false, /* tunneling = */ false)
                    decoders.any { it.isFormatSupported(context, format) } ||
                        MediaCodecUtil.getAlternativeDecoderInfos(
                            MediaCodecSelector.DEFAULT,
                            format,
                            /* requiresSecureDecoder = */ false,
                            /* requiresTunnelingDecoder = */ false,
                        ).any { it.isFormatSupported(context, format) }
                }.getOrDefault(false)
            }
        }
    }
}

/**
 * Media3 1.9.5 passes A_FLAC CodecPrivate through without a maximum input size (androidx/media#3586).
 * Shield otherwise allocates only 32 KiB. Require the marker and a complete first STREAMINFO block.
 */
internal fun withFlacInputSize(format: Format): Format {
    if (format.sampleMimeType != MimeTypes.AUDIO_FLAC || format.maxInputSize != Format.NO_VALUE) return format
    val header = format.initializationData.firstOrNull() ?: return format
    if (header.size < 8 + 34) return format
    val prefix = ByteBuffer.wrap(header)
    // Ignore the last-metadata-block flag. STREAMINFO has type 0 and length 34.
    if (prefix.int != 0x664C6143 || (prefix.int and Int.MAX_VALUE) != 34) return format
    val info = FlacStreamMetadata(header, 8)
    if (info.minBlockSizeSamples < 16 || info.maxBlockSizeSamples < info.minBlockSizeSamples ||
        info.sampleRate == 0 || info.bitsPerSample < 4
    ) return format
    // Encoders writing to a pipe can't backfill the maximum. Allow a verbatim block plus framing.
    val size = if (info.maxFrameSize == 0) {
        val decoded = info.maxDecodedFrameSize
        if (decoded !in 1..(Int.MAX_VALUE - 64)) return format
        decoded + 64
    } else info.maxFrameSize
    if (size < info.minFrameSize) return format
    return format.buildUpon().setMaxInputSize(size).build()
}

/**
 * Stock audio renderer that renders every track as [PcmPreferringAudioSink.playableFormat], both when
 * reporting support to the track selector and when choosing passthrough or a decoder for playback.
 */
internal class VelvetAudioRenderer(
    context: Context,
    codecAdapterFactory: MediaCodecAdapter.Factory,
    mediaCodecSelector: MediaCodecSelector,
    enableDecoderFallback: Boolean,
    eventHandler: Handler?,
    eventListener: AudioRendererEventListener?,
    private val sink: PcmPreferringAudioSink,
    /** Called on the playback thread each time playback starts or resumes. */
    private val onPlaybackStarted: () -> Unit = {},
) : MediaCodecAudioRenderer(
    context,
    codecAdapterFactory,
    mediaCodecSelector,
    enableDecoderFallback,
    eventHandler,
    eventListener,
    sink,
) {
    override fun supportsFormat(mediaCodecSelector: MediaCodecSelector, format: Format): Int =
        super.supportsFormat(mediaCodecSelector, sink.playableFormat(format))

    /** The playing track's own format, and what [PcmPreferringAudioSink.playableFormat] made of it. */
    private var trackFormat: Format? = null
    private var renderedFormat: Format? = null

    /**
     * Whether the route changed under what this renderer is playing, or can now take the track in a better
     * form: as more than its DTS core, or as a bitstream instead of decoded. The sink only knows what it
     * was given, so it can't tell that. Media3 asks neither while the same track stays selected.
     *
     * For the capabilities listener only, on the playback thread.
     */
    val isOutputStale: Boolean
        get() {
            if (sink.isConfiguredOutputStale) return true
            val playable = sink.playableFormat(trackFormat ?: return false)
            return playable != renderedFormat || (!sink.isBitstream && sink.supportsFormat(playable))
        }

    override fun onStarted() {
        super.onStarted()
        onPlaybackStarted()
    }

    override fun onInputFormatChanged(formatHolder: FormatHolder): DecoderReuseEvaluation? {
        trackFormat = formatHolder.format?.let(::withFlacInputSize)
        renderedFormat = trackFormat?.let(sink::playableFormat)
        formatHolder.format = renderedFormat
        return super.onInputFormatChanged(formatHolder)
    }

    override fun onDisabled() {
        trackFormat = null
        renderedFormat = null
        super.onDisabled()
    }
}
