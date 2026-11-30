@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.audio.AudioProcessor.AudioFormat
import androidx.media3.common.audio.AudioProcessor.UnhandledAudioFormatException
import androidx.media3.common.audio.BaseAudioProcessor
import androidx.media3.exoplayer.audio.AudioOffloadSupport
import androidx.media3.exoplayer.audio.AudioSink
import androidx.media3.exoplayer.audio.ForwardingAudioSink
import androidx.media3.exoplayer.mediacodec.MediaCodecSelector
import androidx.media3.exoplayer.mediacodec.MediaCodecUtil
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

    private var activeDownmix = false
    private var inChannels = 0
    private var outChannels = 0

    // Sample-rate derived DSP parameters (recomputed in onConfigure).
    private var blockFrames = 960
    private var hpfAlpha = 0.98f
    private var agcAttackCoeff = 0.055f
    private var agcReleaseCoeff = 0.01f
    private var agcFastCoeff = 0.08f
    private var gainSmoothCoeff = 0.0014f
    private var compAttackCoeff = 0.0069f
    private var compReleaseCoeff = 0.00017f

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
        if (!enabled) {
            return AudioFormat.NOT_SET
        }
        if (inputAudioFormat.encoding != C.ENCODING_PCM_16BIT) {
            throw UnhandledAudioFormatException(inputAudioFormat)
        }
        if (inputAudioFormat.channelCount !in 1..MAX_CHANNELS || inputAudioFormat.sampleRate <= 0) {
            return AudioFormat.NOT_SET
        }

        inChannels = inputAudioFormat.channelCount
        activeDownmix = downmixToStereo && inChannels > 2
        outChannels = if (activeDownmix) 2 else inChannels

        val sr = inputAudioFormat.sampleRate.toFloat()
        blockFrames = (sr * BLOCK_SECONDS).roundToInt().coerceAtLeast(64)
        val dtBlock = blockFrames / sr
        val dtSample = 1f / sr

        hpfAlpha = 1f / (1f + (2.0 * PI * DETECTOR_HPF_HZ / sr).toFloat())
        agcAttackCoeff = 1f - exp(-dtBlock / AGC_ATTACK_SECS)
        agcReleaseCoeff = 1f - exp(-dtBlock / AGC_RELEASE_SECS)
        agcFastCoeff = 1f - exp(-dtBlock / AGC_FAST_CONVERGE_SECS)
        gainSmoothCoeff = 1f - exp(-dtSample / GAIN_SMOOTH_SECS)
        compAttackCoeff = 1f - exp(-dtSample / COMP_ATTACK_SECS)
        compReleaseCoeff = 1f - exp(-dtSample / COMP_RELEASE_SECS)

        resetDspState()
        return AudioFormat(inputAudioFormat.sampleRate, outChannels, C.ENCODING_PCM_16BIT)
    }

    override fun queueInput(inputBuffer: ByteBuffer) {
        val remaining = inputBuffer.remaining()
        if (remaining == 0) return

        val bytesPerInFrame = inChannels * BYTES_PER_SAMPLE
        val frameCount = remaining / bytesPerInFrame
        if (frameCount == 0) return

        val outputBuffer = replaceOutputBuffer(frameCount * outChannels * BYTES_PER_SAMPLE)
        val inCh = inChannels
        val outCh = outChannels
        val downmix = activeDownmix
        val powerNorm = if (outCh >= 2) 2.0 else 1.0

        for (f in 0 until frameCount) {
            // 1. Read 16-bit PCM frame normalized to [-1, 1] and apply stage-1 channel routing.
            if (downmix) {
                for (c in 0 until inCh) {
                    frameBuf[c] = inputBuffer.short * INV_SHORT_MAX
                }
                downmixFrameToStereo(inCh)
            } else {
                for (c in 0 until outCh) {
                    frameBuf[c] = inputBuffer.short * INV_SHORT_MAX
                }
                // Subtle dialogue trim on discrete 5.1/7.1 center channel (index 2).
                if (outCh == 6 || outCh == 8) {
                    frameBuf[2] *= DISCRETE_CENTER_LIFT
                }
            }

            // 2. Sidechain detector (150 Hz HPF + ITU-style power sum, ignoring LFE on 5.1/7.1).
            var framePower = 0.0
            for (c in 0 until outCh) {
                if ((outCh == 6 || outCh == 8) && c == 3) continue // skip LFE in loudness estimate
                val x = frameBuf[c]
                val y = hpfAlpha * (hpfPrevOut[c] + x - hpfPrevIn[c])
                hpfPrevIn[c] = x
                hpfPrevOut[c] = y
                framePower += (y * y).toDouble()
            }
            blockPowerSum += framePower
            blockFrameCount++

            if (blockFrameCount >= blockFrames) {
                val rms = sqrt(blockPowerSum / (blockFrameCount * powerNorm)).toFloat()
                updateAgcBlock(rms)
                blockPowerSum = 0.0
                blockFrameCount = 0
            }

            // Smooth gain sample-by-sample so block updates never click or zipper.
            smoothedLinearGain += (targetLinearGain - smoothedLinearGain) * gainSmoothCoeff
            val agcGain = smoothedLinearGain

            // 3. Apply AGC gain, measure linked peak, and apply soft-knee DRC + soft limiter.
            var peak = 0f
            for (c in 0 until outCh) {
                val s = frameBuf[c] * agcGain
                frameBuf[c] = s
                val a = abs(s)
                if (a > peak) peak = a
            }

            val envCoeff = if (peak > compEnvelope) compAttackCoeff else compReleaseCoeff
            compEnvelope += (peak - compEnvelope) * envCoeff
            val compGain = computeCompressorGain(compEnvelope)

            for (c in 0 until outCh) {
                val limited = softLimit(frameBuf[c] * compGain)
                val pcm = (limited * SHORT_MAX_F).roundToInt().coerceIn(Short.MIN_VALUE.toInt(), Short.MAX_VALUE.toInt())
                outputBuffer.putShort(pcm.toShort())
            }
        }

        // Consume any trailing partial frame bytes defensively (should never happen for aligned PCM).
        val leftover = remaining - frameCount * bytesPerInFrame
        if (leftover > 0) {
            inputBuffer.position(inputBuffer.position() + leftover)
        }
        outputBuffer.flip()
    }

    override fun onFlush() {
        resetDspState()
    }

    override fun onReset() {
        inChannels = 0
        outChannels = 0
        activeDownmix = false
        resetDspState()
    }

    private fun resetDspState() {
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

    private fun updateAgcBlock(rms: Float) {
        if (rms < NOISE_GATE_LINEAR) {
            // Freeze gain during silence / pauses so room tone never swells.
            return
        }
        val rmsDb = linearToDb(rms)
        val desiredGainDb = (TARGET_RMS_DB - rmsDb).coerceIn(MIN_GAIN_DB, MAX_GAIN_DB)
        val coeff = when {
            activeBlocks < FAST_CONVERGE_BLOCKS -> agcFastCoeff
            desiredGainDb < currentGainDb -> agcAttackCoeff
            else -> agcReleaseCoeff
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
            // 5.1 (SMPTE / Android CHANNEL_OUT_5POINT1): L, R, C, LFE, Ls, Rs
            6 -> {
                val centerAndLfe = frameBuf[2] * DOWNMIX_CENTER + frameBuf[3] * DOWNMIX_LFE
                left = frameBuf[0] * DOWNMIX_FRONT + centerAndLfe + frameBuf[4] * DOWNMIX_SURROUND
                right = frameBuf[1] * DOWNMIX_FRONT + centerAndLfe + frameBuf[5] * DOWNMIX_SURROUND
            }
            // 6.1: L, R, C, LFE, BC, SL, SR
            7 -> {
                val centerAndLfe = frameBuf[2] * DOWNMIX_CENTER + frameBuf[3] * DOWNMIX_LFE + frameBuf[4] * DOWNMIX_71_SURROUND
                left = frameBuf[0] * DOWNMIX_FRONT + centerAndLfe + frameBuf[5] * DOWNMIX_71_SURROUND
                right = frameBuf[1] * DOWNMIX_FRONT + centerAndLfe + frameBuf[6] * DOWNMIX_71_SURROUND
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
 */
internal class PcmPreferringAudioSink(
    delegate: AudioSink,
    private val hasPcmDecoder: (Format) -> Boolean = ::defaultHasPcmDecoder,
) : ForwardingAudioSink(delegate) {

    @Volatile
    var preferPcmForLeveling: Boolean = false

    private fun shouldDecodeToPcm(format: Format): Boolean {
        if (!preferPcmForLeveling) return false
        val mime = format.sampleMimeType ?: return false
        if (mime == MimeTypes.AUDIO_RAW) return false
        return hasPcmDecoder(format)
    }

    override fun supportsFormat(format: Format): Boolean =
        if (shouldDecodeToPcm(format)) false else super.supportsFormat(format)

    override fun getFormatSupport(format: Format): Int =
        if (shouldDecodeToPcm(format)) AudioSink.SINK_FORMAT_UNSUPPORTED else super.getFormatSupport(format)

    override fun getFormatOffloadSupport(format: Format): AudioOffloadSupport =
        if (shouldDecodeToPcm(format)) AudioOffloadSupport.DEFAULT_UNSUPPORTED else super.getFormatOffloadSupport(format)

    internal companion object {
        private val decoderCache = ConcurrentHashMap<String, Boolean>()

        internal fun defaultHasPcmDecoder(format: Format): Boolean {
            val mime = format.sampleMimeType ?: return false
            if (mime == MimeTypes.AUDIO_RAW) return false
            val cacheKey = "$mime|${format.codecs.orEmpty()}"
            return decoderCache.getOrPut(cacheKey) {
                runCatching {
                    MediaCodecUtil.getDecoderInfosSoftMatch(
                        MediaCodecSelector.DEFAULT,
                        format,
                        /* requiresSecureDecoder = */ false,
                        /* requiresTunnelingDecoder = */ false,
                    ).isNotEmpty()
                }.getOrDefault(false)
            }
        }
    }
}
