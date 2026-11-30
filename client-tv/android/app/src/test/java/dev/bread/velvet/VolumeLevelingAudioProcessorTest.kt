@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import androidx.media3.common.AudioAttributes
import androidx.media3.common.AuxEffectInfo
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.audio.AudioProcessor.AudioFormat
import androidx.media3.exoplayer.audio.AudioOffloadSupport
import androidx.media3.exoplayer.audio.AudioSink
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import java.nio.ByteBuffer
import java.nio.ByteOrder
import kotlin.math.PI
import kotlin.math.abs
import kotlin.math.ln
import kotlin.math.sin
import kotlin.math.sqrt

class VolumeLevelingAudioProcessorTest {

    @Test
    fun disabledProcessorIsInactiveAndBypassesCompletely() {
        val processor = VolumeLevelingAudioProcessor().apply {
            enabled = false
            downmixToStereo = true
        }
        val out = processor.configure(AudioFormat(48_000, 6, C.ENCODING_PCM_16BIT))
        assertEquals(AudioFormat.NOT_SET, out)
        assertFalse(processor.isActive())
    }

    @Test
    fun quietCinema51AndHotAnimeStereoConvergeToSimilarOutputLoudness() {
        val sampleRate = 48_000

        // Quiet theatrical 5.1 film: dialogue in Center channel at ~-30 dBFS RMS (amplitude ~0.044).
        val quietCinema = VolumeLevelingAudioProcessor().apply {
            enabled = true
            downmixToStereo = true
        }
        val cinemaOutFmt = quietCinema.configure(AudioFormat(sampleRate, 6, C.ENCODING_PCM_16BIT))
        assertEquals(2, cinemaOutFmt.channelCount)
        assertEquals(C.ENCODING_PCM_16BIT, cinemaOutFmt.encoding)
        quietCinema.flush()

        val cinemaIn = makeMultiChannelSine(
            sampleRate = sampleRate,
            durationSecs = 3.0,
            channels = 6,
            channelAmplitudes = floatArrayOf(0.01f, 0.01f, 0.045f, 0f, 0.005f, 0.005f),
            freqHz = 440.0,
        )
        val cinemaOut = processInChunks(quietCinema, cinemaIn, chunkFrames = 1024)
        // Measure steady-state RMS over the final second of output.
        val cinemaRmsDb = measureTailRmsDb(cinemaOut, channels = 2, tailFrames = sampleRate)

        // Hot 2.0 anime broadcast: stereo dialogue/action at ~-13 dBFS RMS (amplitude ~0.316).
        val hotAnime = VolumeLevelingAudioProcessor().apply {
            enabled = true
            downmixToStereo = true
        }
        val animeOutFmt = hotAnime.configure(AudioFormat(sampleRate, 2, C.ENCODING_PCM_16BIT))
        assertEquals(2, animeOutFmt.channelCount)
        hotAnime.flush()

        val animeIn = makeMultiChannelSine(
            sampleRate = sampleRate,
            durationSecs = 3.0,
            channels = 2,
            channelAmplitudes = floatArrayOf(0.316f, 0.316f),
            freqHz = 440.0,
        )
        val animeOut = processInChunks(hotAnime, animeIn, chunkFrames = 1024)
        val animeRmsDb = measureTailRmsDb(animeOut, channels = 2, tailFrames = sampleRate)

        // Without leveling these two streams are ~17+ dB apart; leveled they should sit within 2.5 dB
        // and both land close to the -18 dBFS target.
        val gapDb = abs(cinemaRmsDb - animeRmsDb)
        assertTrue("Expected cinema ($cinemaRmsDb dB) and anime ($animeRmsDb dB) within 2.5 dB, got $gapDb dB", gapDb < 2.5)
        assertTrue("Expected cinema lifted near -18 dBFS, got $cinemaRmsDb dB", cinemaRmsDb in -21.0..-15.0)
        assertTrue("Expected hot anime tamed near -18 dBFS, got $animeRmsDb dB", animeRmsDb in -21.0..-15.0)
    }

    @Test
    fun discreteEarcPreservesMultichannelLayoutAndLevelsCleanly() {
        val sampleRate = 48_000
        val processor = VolumeLevelingAudioProcessor().apply {
            enabled = true
            downmixToStereo = false
        }
        val outFmt = processor.configure(AudioFormat(sampleRate, 6, C.ENCODING_PCM_16BIT))
        assertEquals(6, outFmt.channelCount)
        processor.flush()

        // Quiet 5.1 center-only dialogue (-30 dBFS in C, silent surrounds).
        val input = makeMultiChannelSine(
            sampleRate = sampleRate,
            durationSecs = 2.5,
            channels = 6,
            channelAmplitudes = floatArrayOf(0f, 0f, 0.045f, 0f, 0f, 0f),
            freqHz = 500.0,
        )
        val output = processInChunks(processor, input, chunkFrames = 960)
        assertEquals(input.size, output.size)

        // Surrounds remain silent (no cross-bleed on discrete eARC), while center is lifted.
        var maxSurround = 0
        var centerSqSum = 0.0
        val tailStartFrame = (sampleRate * 1.5).toInt()
        val totalFrames = output.size / 6
        for (f in tailStartFrame until totalFrames) {
            val base = f * 6
            val c = output[base + 2].toDouble() / 32768.0
            centerSqSum += c * c
            maxSurround = maxOf(maxSurround, abs(output[base + 4].toInt()), abs(output[base + 5].toInt()))
        }
        assertEquals("Discrete surround channels must remain silent", 0, maxSurround)
        val centerRmsDb = 20.0 * ln(sqrt(centerSqSum / (totalFrames - tailStartFrame))) / ln(10.0)
        assertTrue("Expected lifted 5.1 center channel (> -20 dBFS), got $centerRmsDb dB", centerRmsDb > -20.0)
    }

    @Test
    fun noiseGateFreezesGainDuringSilenceSoRoomToneNeverPumps() {
        val sampleRate = 48_000
        val processor = VolumeLevelingAudioProcessor().apply {
            enabled = true
            downmixToStereo = true
        }
        processor.configure(AudioFormat(sampleRate, 2, C.ENCODING_PCM_16BIT))
        processor.flush()

        // 1.5s of quiet speech (-28 dBFS) so AGC settles at positive boost, followed by 2.0s of -60 dBFS room tone.
        val speech = makeMultiChannelSine(sampleRate, 1.5, 2, floatArrayOf(0.056f, 0.056f), 440.0)
        processInChunks(processor, speech, 960)
        val gainAfterSpeech = processor.currentGainDbForTest
        assertTrue("Expected positive gain on quiet speech, got $gainAfterSpeech dB", gainAfterSpeech > 4.0f)

        // Room tone at -60 dBFS (amplitude 0.001) is well below the -48 dBFS noise gate.
        val silence = makeMultiChannelSine(sampleRate, 2.0, 2, floatArrayOf(0.001f, 0.001f), 440.0)
        processInChunks(processor, silence, 960)
        val gainAfterSilence = processor.currentGainDbForTest

        assertEquals(
            "AGC gain must remain frozen during sub-gate silence (no pumping)",
            gainAfterSpeech,
            gainAfterSilence,
            0.01f,
        )
    }

    @Test
    fun loudTransientAfterQuietDialogueIsCompressedWithoutClipping() {
        val sampleRate = 48_000
        val processor = VolumeLevelingAudioProcessor().apply {
            enabled = true
            downmixToStereo = true
        }
        processor.configure(AudioFormat(sampleRate, 2, C.ENCODING_PCM_16BIT))
        processor.flush()

        // Prime AGC with quiet dialogue (+10 dB boost).
        val quiet = makeMultiChannelSine(sampleRate, 2.0, 2, floatArrayOf(0.04f, 0.04f), 400.0)
        processInChunks(processor, quiet, 960)
        assertTrue(processor.currentGainDbForTest > 6.0f)

        // Sudden full-scale explosion / T-Rex roar (0.95 amplitude).
        val roar = makeMultiChannelSine(sampleRate, 0.25, 2, floatArrayOf(0.95f, 0.95f), 220.0)
        val roarOut = processInChunks(processor, roar, 512)

        var maxAbs = 0
        for (s in roarOut) {
            val a = abs(s.toInt())
            if (a > maxAbs) maxAbs = a
        }
        // Soft limiter keeps every sample strictly below Short.MAX_VALUE (32767) with headroom.
        assertTrue("Expected soft-limited output strictly below clipping (< 32200), got $maxAbs", maxAbs < 32_200)
        assertTrue("Expected audible transient impact (> 15000), got $maxAbs", maxAbs > 15_000)
    }

    @Test
    fun pcmPreferringAudioSinkRoutesDecodableFormatsToPcmAndPreservesDtsFallback() {
        val fakeDelegate = FakePassthroughAudioSink(
            supportedMimes = setOf(MimeTypes.AUDIO_RAW, MimeTypes.AUDIO_AC3, MimeTypes.AUDIO_E_AC3, MimeTypes.AUDIO_DTS),
        )
        val ac3 = Format.Builder().setSampleMimeType(MimeTypes.AUDIO_AC3).setChannelCount(6).setSampleRate(48_000).build()
        val dts = Format.Builder().setSampleMimeType(MimeTypes.AUDIO_DTS).setChannelCount(6).setSampleRate(48_000).build()
        val pcm = Format.Builder().setSampleMimeType(MimeTypes.AUDIO_RAW).setPcmEncoding(C.ENCODING_PCM_16BIT).setChannelCount(2).setSampleRate(48_000).build()

        // Pretend platform has a MediaCodec decoder for AC-3, but NOT for DTS.
        val sink = PcmPreferringAudioSink(fakeDelegate) { fmt ->
            fmt.sampleMimeType == MimeTypes.AUDIO_AC3
        }

        // Disabled (default): untouched passthrough for both AC-3 and DTS.
        assertFalse(sink.preferPcmForLeveling)
        assertTrue(sink.supportsFormat(ac3))
        assertTrue(sink.supportsFormat(dts))
        assertTrue(sink.supportsFormat(pcm))
        assertEquals(AudioSink.SINK_FORMAT_SUPPORTED_DIRECTLY, sink.getFormatSupport(ac3))

        // Enabled: AC-3 forces PCM decode so AudioProcessor runs; DTS falls back to passthrough rather than silence; PCM stays supported.
        sink.preferPcmForLeveling = true
        assertFalse("AC-3 should decode to PCM when leveling is on", sink.supportsFormat(ac3))
        assertEquals(AudioSink.SINK_FORMAT_UNSUPPORTED, sink.getFormatSupport(ac3))
        assertEquals(AudioOffloadSupport.DEFAULT_UNSUPPORTED, sink.getFormatOffloadSupport(ac3))
        assertTrue("DTS without a PCM decoder must fall back to passthrough", sink.supportsFormat(dts))
        assertEquals(AudioSink.SINK_FORMAT_SUPPORTED_DIRECTLY, sink.getFormatSupport(dts))
        assertTrue("PCM audio/raw must always stay supported", sink.supportsFormat(pcm))
    }

    private fun makeMultiChannelSine(
        sampleRate: Int,
        durationSecs: Double,
        channels: Int,
        channelAmplitudes: FloatArray,
        freqHz: Double,
    ): ShortArray {
        val frames = (sampleRate * durationSecs).toInt()
        val out = ShortArray(frames * channels)
        val omega = 2.0 * PI * freqHz / sampleRate
        for (f in 0 until frames) {
            val wave = sin(omega * f)
            val base = f * channels
            for (c in 0 until channels) {
                val sample = (wave * channelAmplitudes[c] * 32767.0).toInt().coerceIn(-32768, 32767)
                out[base + c] = sample.toShort()
            }
        }
        return out
    }

    private fun processInChunks(
        processor: VolumeLevelingAudioProcessor,
        input: ShortArray,
        chunkFrames: Int,
    ): ShortArray {
        val inChannels = processor.inputAudioFormatForRead(input)
        val out = ArrayList<Short>(input.size)
        val inBytesPerFrame = inChannels * 2
        val totalFrames = input.size / inChannels
        var offsetFrame = 0
        while (offsetFrame < totalFrames) {
            val take = minOf(chunkFrames, totalFrames - offsetFrame)
            val buf = ByteBuffer.allocate(take * inBytesPerFrame).order(ByteOrder.LITTLE_ENDIAN)
            val startIdx = offsetFrame * inChannels
            for (i in 0 until take * inChannels) {
                buf.putShort(input[startIdx + i])
            }
            buf.flip()
            processor.queueInput(buf)
            val outBuf = processor.output
            while (outBuf.remaining() >= 2) {
                out.add(outBuf.short)
            }
            offsetFrame += take
        }
        return ShortArray(out.size) { out[it] }
    }

    private fun VolumeLevelingAudioProcessor.inputAudioFormatForRead(input: ShortArray): Int {
        // Test helper: infer channel count from configured format via reflection-free convention.
        // We know the tests only pass 2ch or 6ch; inspect the configured input format.
        val field = androidx.media3.common.audio.BaseAudioProcessor::class.java.getDeclaredField("inputAudioFormat")
        field.isAccessible = true
        return (field.get(this) as AudioFormat).channelCount
    }

    private fun measureTailRmsDb(samples: ShortArray, channels: Int, tailFrames: Int): Double {
        val totalFrames = samples.size / channels
        val startFrame = (totalFrames - tailFrames).coerceAtLeast(0)
        var powerSum = 0.0
        var count = 0
        for (f in startFrame until totalFrames) {
            val base = f * channels
            for (c in 0 until channels) {
                val s = samples[base + c].toDouble() / 32768.0
                powerSum += s * s
            }
            count++
        }
        val rms = sqrt(powerSum / (count * channels))
        return 20.0 * ln(rms.coerceAtLeast(1e-9)) / ln(10.0)
    }

    private class FakePassthroughAudioSink(
        private val supportedMimes: Set<String>,
    ) : AudioSink {
        override fun setListener(listener: AudioSink.Listener) = Unit
        override fun supportsFormat(format: Format): Boolean = format.sampleMimeType in supportedMimes
        override fun getFormatSupport(format: Format): Int =
            if (supportsFormat(format)) AudioSink.SINK_FORMAT_SUPPORTED_DIRECTLY else AudioSink.SINK_FORMAT_UNSUPPORTED

        override fun getFormatOffloadSupport(format: Format): AudioOffloadSupport =
            if (supportsFormat(format)) {
                AudioOffloadSupport.Builder().setIsFormatSupported(true).build()
            } else {
                AudioOffloadSupport.DEFAULT_UNSUPPORTED
            }

        override fun getCurrentPositionUs(sourceEnded: Boolean): Long = 0L
        override fun configure(inputFormat: Format, specifiedBufferSize: Int, outputChannels: IntArray?) = Unit
        override fun play() = Unit
        override fun handleDiscontinuity() = Unit
        override fun handleBuffer(buffer: ByteBuffer, presentationTimeUs: Long, encodedAccessUnitCount: Int): Boolean = true
        override fun playToEndOfStream() = Unit
        override fun isEnded(): Boolean = false
        override fun hasPendingData(): Boolean = false
        override fun setPlaybackParameters(playbackParameters: PlaybackParameters) = Unit
        override fun getPlaybackParameters(): PlaybackParameters = PlaybackParameters.DEFAULT
        override fun setSkipSilenceEnabled(skipSilenceEnabled: Boolean) = Unit
        override fun getSkipSilenceEnabled(): Boolean = false
        override fun setAudioAttributes(audioAttributes: AudioAttributes) = Unit
        override fun getAudioAttributes(): AudioAttributes? = null
        override fun setAudioSessionId(audioSessionId: Int) = Unit
        override fun setAuxEffectInfo(auxEffectInfo: AuxEffectInfo) = Unit
        override fun enableTunnelingV21() = Unit
        override fun disableTunneling() = Unit
        override fun setVolume(volume: Float) = Unit
        override fun pause() = Unit
        override fun flush() = Unit
        override fun reset() = Unit
    }
}
