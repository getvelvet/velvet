@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.content.Context
import android.media.AudioFormat
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.Player
import androidx.media3.common.util.Clock
import androidx.media3.common.util.ParsableByteArray
import androidx.media3.datasource.ByteArrayDataSource
import androidx.media3.datasource.DataSource
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.Renderer
import androidx.media3.exoplayer.audio.AudioOutput
import androidx.media3.exoplayer.audio.AudioOutputProvider
import androidx.media3.exoplayer.audio.AudioRendererEventListener
import androidx.media3.exoplayer.audio.AudioSink
import androidx.media3.exoplayer.audio.DefaultAudioSink
import androidx.media3.exoplayer.audio.MediaCodecAudioRenderer
import androidx.media3.exoplayer.mediacodec.MediaCodecSelector
import androidx.media3.exoplayer.source.ProgressiveMediaSource
import androidx.media3.extractor.Extractor
import androidx.media3.extractor.ExtractorInput
import androidx.media3.extractor.ExtractorOutput
import androidx.media3.extractor.ExtractorsFactory
import androidx.media3.extractor.PositionHolder
import androidx.media3.extractor.SeekMap
import androidx.media3.extractor.SeekPoint
import androidx.media3.extractor.TrackOutput
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.shadows.ShadowSystemClock
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.time.Duration

/**
 * AC-3 passthrough across seeks, on the real ExoPlayer, audio renderer and `DefaultAudioSink`. Only the
 * platform below Media3's `AudioOutput` is fake. It behaves as Android 12's AudioFlinger does for
 * compressed direct tracks:
 *
 *  - `AudioTrack.getPosition()` is the render position of the HAL stream, not of the track.
 *  - Two tracks of one audio session share that stream.
 *  - Releasing a track flushes the stream, even while another track is playing on it.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [31])
class PassthroughSeekStallTest {
    private val context: Context = RuntimeEnvironment.getApplication()
    private var player: ExoPlayer? = null

    @After
    fun release() {
        player?.release()
    }

    private inner class DirectHal : AudioOutputProvider {
        val tracks = mutableListOf<Track>()
        var overlapped = false

        /** Whether the stream stops taking data, as if its parser never found another frame. */
        var wedged = false
            set(value) {
                tracks.forEach { it.rebase() }
                field = value
            }

        override fun getFormatSupport(formatConfig: AudioOutputProvider.FormatConfig): AudioOutputProvider.FormatSupport =
            AudioOutputProvider.FormatSupport.Builder()
                .setFormatSupportLevel(AudioOutputProvider.FORMAT_SUPPORTED_DIRECTLY).build()

        override fun getOutputConfig(formatConfig: AudioOutputProvider.FormatConfig): AudioOutputProvider.OutputConfig =
            AudioOutputProvider.OutputConfig.Builder().setEncoding(C.ENCODING_AC3).setSampleRate(48_000)
                .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).setBufferSize(20_000).setAudioSessionId(7).build()

        override fun getAudioOutput(config: AudioOutputProvider.OutputConfig): AudioOutput {
            if (tracks.any { !it.released }) overlapped = true
            return Track().also(tracks::add)
        }

        override fun addListener(listener: AudioOutputProvider.Listener) = Unit
        override fun removeListener(listener: AudioOutputProvider.Listener) = Unit
        override fun setClock(clock: Clock) = Unit
        override fun release() = Unit

        /** Holds 250 ms. Accepts partial frames, like a non-blocking `AudioTrack` write. */
        inner class Track : AudioOutput {
            val firstBytes = mutableListOf<Byte>()
            var released = false
            private val listeners = mutableListOf<AudioOutput.Listener>()
            private var writtenBytes = 0L
            private var playedUs = 0L
            private var resumedAtMs: Long? = null

            /** How far the HAL's position is off after another track's flush cut this one's data. */
            private var skewUs = 0L

            private fun usOf(bytes: Long) = bytes * 1_000_000L / BYTES_PER_SECOND

            private fun consumedUs(): Long {
                val sinceResumeUs = resumedAtMs?.let { (SystemClock.elapsedRealtime() - it) * 1_000 } ?: 0L
                return if (wedged) playedUs else minOf(usOf(writtenBytes), playedUs + sinceResumeUs)
            }

            override fun getPositionUs() = consumedUs() + skewUs

            /** Counts from here on, so that time spent wedged isn't made up for. */
            fun rebase() {
                playedUs = consumedUs()
                if (resumedAtMs != null) resumedAtMs = SystemClock.elapsedRealtime()
            }

            override fun play() {
                if (resumedAtMs == null) resumedAtMs = SystemClock.elapsedRealtime()
            }

            override fun pause() {
                playedUs = consumedUs()
                resumedAtMs = null
            }

            override fun write(buffer: ByteBuffer, encodedAccessUnitCount: Int, presentationTimeUs: Long): Boolean {
                val room = BUFFER_BYTES - (writtenBytes - consumedUs() * BYTES_PER_SECOND / 1_000_000L)
                val count = minOf(buffer.remaining().toLong(), maxOf(0L, room)).toInt()
                repeat(count) {
                    val byte = buffer.get()
                    if (firstBytes.size < 2) firstBytes += byte
                }
                writtenBytes += count
                return !buffer.hasRemaining()
            }

            /** `AudioTrackAudioOutput` pauses at once, then flushes and releases 20 ms later. */
            override fun release() {
                pause()
                Handler(checkNotNull(Looper.myLooper())).postDelayed(
                    {
                        released = true
                        tracks.lastOrNull { it !== this && !it.released && it.writtenBytes > 0 }?.skewUs = 5_000_000L
                        listeners.toList().forEach { it.onReleased() }
                    },
                    20,
                )
            }

            fun loseSync() {
                skewUs = 5_000_000L
            }

            override fun flush() = Unit
            override fun stop() = Unit
            override fun setVolume(volume: Float) = Unit
            override fun isOffloadedPlayback() = false
            override fun getAudioSessionId() = 7
            override fun getSampleRate() = 48_000
            override fun getBufferSizeInFrames() = BUFFER_BYTES
            override fun getPlaybackParameters(): PlaybackParameters = PlaybackParameters.DEFAULT
            override fun isStalled() = false
            override fun addListener(listener: AudioOutput.Listener) {
                listeners += listener
            }

            override fun removeListener(listener: AudioOutput.Listener) {
                listeners -= listener
            }

            override fun setPlaybackParameters(playbackParams: PlaybackParameters) = Unit
            override fun setOffloadDelayPadding(delayInFrames: Int, paddingInFrames: Int) = Unit
            override fun setOffloadEndOfStream() = Unit
            override fun attachAuxEffect(effectId: Int) = Unit
            override fun setAuxEffectSendLevel(level: Float) = Unit
            override fun setPreferredDevice(preferredDevice: android.media.AudioDeviceInfo?) = Unit
        }
    }

    /** Plays two minutes of AC-3, all buffered, and settles in. */
    private fun play(hal: DirectHal, velvet: Boolean): ExoPlayer {
        val renderers = object : DefaultRenderersFactory(context) {
            override fun buildAudioRenderers(
                context: Context, extensionRendererMode: Int, mediaCodecSelector: MediaCodecSelector,
                enableDecoderFallback: Boolean, audioSink: AudioSink, eventHandler: Handler,
                eventListener: AudioRendererEventListener, out: ArrayList<Renderer>,
            ) {
                fun sink(provider: AudioOutputProvider) =
                    DefaultAudioSink.Builder(context).setAudioOutputProvider(provider).build()
                out += if (velvet) {
                    val route = RouteHoldingOutputProvider(hal)
                    VelvetAudioRenderer(
                        context, codecAdapterFactory, mediaCodecSelector, enableDecoderFallback, eventHandler,
                        eventListener, PcmPreferringAudioSink(sink(route), { false }, route),
                    )
                } else {
                    MediaCodecAudioRenderer(
                        context, codecAdapterFactory, mediaCodecSelector, enableDecoderFallback, eventHandler,
                        eventListener, sink(hal),
                    )
                }
            }
        }
        val player = ExoPlayer.Builder(context, renderers).build().also { player = it }
        player.setMediaSource(
            ProgressiveMediaSource.Factory(
                DataSource.Factory { ByteArrayDataSource(ByteArray(1)) },
                ExtractorsFactory { arrayOf(Ac3Extractor()) },
            ).createMediaSource(MediaItem.fromUri("velvet://test/ac3")),
        )
        player.prepare()
        player.play()
        repeat(1_500) { if (!player.isPlaying) runFor(STEP_MS) }
        runFor(1_000)
        assertTrue(player.isPlaying)
        return player
    }

    private fun runFor(ms: Long) = repeat((ms / STEP_MS).toInt()) {
        ShadowSystemClock.advanceBy(Duration.ofMillis(STEP_MS))
        shadowOf(checkNotNull(player).playbackLooper).idle()
        shadowOf(Looper.getMainLooper()).idle()
        Thread.sleep(0, 200_000) // Loading is on a real thread.
    }

    private fun assertPlaysFrom(player: ExoPlayer, positionMs: Long) {
        assertNull(player.playerError)
        assertTrue("state=${player.playbackState}", player.isPlaying)
        assertTrue("at ${player.currentPosition}", player.currentPosition in positionMs + 1_000..positionMs + 3_500)
    }

    /** Why the fixes exist. If this fails after a Media3 upgrade, they may no longer be needed. */
    @Test
    fun stockMedia3BuffersForeverAfterASkipInsideTheBuffer() {
        val hal = DirectHal()
        val player = play(hal, velvet = false)
        player.seekTo(30_000)
        runFor(500)
        assertTrue("The new track opened before the old one was gone", hal.overlapped)
        assertEquals(Player.STATE_BUFFERING, player.playbackState)
        assertTrue(player.totalBufferedDuration > 20_000)
        runFor(240_000)
        player.pause()
        runFor(200)
        player.play()
        runFor(1_000)
        assertEquals("Neither time nor pausing brings it back", Player.STATE_BUFFERING, player.playbackState)
        assertNull(player.playerError)
    }

    @Test
    fun skipsInsideTheBufferWaitForTheOldTrackAndPlayOn() {
        val hal = DirectHal()
        val player = play(hal, velvet = true)
        for (target in listOf(30_000L, 45_000L, 20_000L)) {
            player.seekTo(target)
            runFor(3_000)
            assertPlaysFrom(player, target)
        }
        // Skips in quick succession, as with a held D-pad.
        repeat(5) {
            player.seekTo(50_000L + it * 10_000L)
            runFor(20)
        }
        runFor(3_000)
        assertPlaysFrom(player, 90_000)
        assertFalse("Two tracks never share the stream", hal.overlapped)
    }

    @Test
    fun aFullTrackKeepsPlayingWhenTheReportedPositionRunsAhead() {
        val hal = DirectHal()
        val player = play(hal, velvet = true)
        val before = player.currentPosition
        hal.tracks.last().loseSync()
        runFor(3_000)
        assertPlaysFrom(player, before)
        assertEquals("No need for another track", 1, hal.tracks.size)
    }

    @Test
    fun aTrackThatStopsTakingAudioIsReplacedWithGrowingPauses() {
        val hal = DirectHal()
        val player = play(hal, velvet = true)
        hal.wedged = true
        runFor(1_500)
        assertEquals("Could still be the receiver waking up", 1, hal.tracks.size)
        runFor(1_000)
        assertEquals(2, hal.tracks.size)
        runFor(3_000)
        assertEquals("The second attempt gets longer", 2, hal.tracks.size)
        runFor(2_000)
        assertEquals(3, hal.tracks.size)

        player.pause()
        runFor(60_000)
        assertEquals("A paused track is meant to be full", 3, hal.tracks.size)
        player.play()
        runFor(1_000)
        hal.wedged = false
        val before = player.currentPosition
        runFor(3_000)
        assertPlaysFrom(player, before)
        assertEquals(3, hal.tracks.size)
    }

    private fun sink(hal: DirectHal): PcmPreferringAudioSink {
        val route = RouteHoldingOutputProvider(hal)
        val stock = DefaultAudioSink.Builder(context).setAudioOutputProvider(route).build()
        return PcmPreferringAudioSink(stock, { false }, route).apply { configure(AC3, 0, null) }
    }

    private fun buffer(bytes: ByteArray): ByteBuffer =
        ByteBuffer.allocateDirect(bytes.size).order(ByteOrder.nativeOrder()).put(bytes).apply { flip() }

    @Test
    fun aNewTrackWaitsForTheOldOneButNotForever() {
        val hal = DirectHal()
        val sink = sink(hal)
        assertTrue(sink.handleBuffer(buffer(FRAME), 0, 1))
        sink.flush()
        assertFalse(sink.handleBuffer(buffer(FRAME), 1_000_000, 1))
        assertFalse("Nothing is queued while waiting", sink.hasPendingData())
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(20))
        assertTrue(sink.handleBuffer(buffer(FRAME), 1_000_000, 1))
        assertFalse(hal.overlapped)

        // A release that hangs, which Media3 would not notice either.
        sink.flush()
        assertFalse(sink.handleBuffer(buffer(FRAME), 2_000_000, 1))
        ShadowSystemClock.advanceBy(Duration.ofMillis(600))
        assertTrue(sink.handleBuffer(buffer(FRAME), 2_000_000, 1))
    }

    @Test
    fun anAc3TrackStartsOnASyncWord() {
        val hal = DirectHal()
        val sink = sink(hal)
        // The tail of a frame, then a buffer with one before the next frame, as AVI chunks can be cut.
        assertTrue(sink.handleBuffer(buffer(ByteArray(300) { 1 }), 0, 1))
        assertTrue("Dropped before a track opens", hal.tracks.isEmpty())
        assertTrue(sink.handleBuffer(buffer(ByteArray(300) { 1 } + FRAME), 32_000, 1))
        assertEquals(listOf<Byte>(0x0B, 0x77), hal.tracks.single().firstBytes)
        // From there on the bytes are one stream, however they are cut.
        assertTrue(sink.handleBuffer(buffer(ByteArray(300) { 1 }), 64_000, 1))

        // Audio with no sync word at all is left to the receiver rather than never started.
        sink.reset()
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(20))
        sink.configure(AC3, 0, null)
        repeat(40) { assertTrue(sink.handleBuffer(buffer(ByteArray(64) { 1 }), it * 2_666L, 1)) }
        assertEquals(2, hal.tracks.size)
    }

    /** Two minutes of AC-3, seekable to any frame. */
    private class Ac3Extractor : Extractor {
        private lateinit var track: TrackOutput
        private var startTimeUs = 0L

        override fun sniff(input: ExtractorInput) = true

        override fun init(output: ExtractorOutput) {
            track = output.track(0, C.TRACK_TYPE_AUDIO).apply { format(AC3) }
            output.endTracks()
            output.seekMap(object : SeekMap {
                override fun isSeekable() = true
                override fun getDurationUs() = DURATION_US
                override fun getSeekPoints(timeUs: Long) = SeekMap.SeekPoints(SeekPoint(timeUs, 0L))
            })
        }

        override fun read(input: ExtractorInput, seekPosition: PositionHolder): Int {
            for (timeUs in startTimeUs / FRAME_US * FRAME_US until DURATION_US step FRAME_US) {
                track.sampleData(ParsableByteArray(FRAME.copyOf()), FRAME.size)
                track.sampleMetadata(timeUs, C.BUFFER_FLAG_KEY_FRAME, FRAME.size, /* offset = */ 0, null)
            }
            return Extractor.RESULT_END_OF_INPUT
        }

        override fun seek(position: Long, timeUs: Long) {
            startTimeUs = timeUs
        }

        override fun release() = Unit
    }

    private companion object {
        const val STEP_MS = 10L
        const val DURATION_US = 120_000_000L

        /** 192 kbit/s, in frames of 1,536 samples or 32 ms. */
        const val BYTES_PER_SECOND = 24_000L
        const val FRAME_US = 32_000L
        const val BUFFER_BYTES = BYTES_PER_SECOND / 4
        val FRAME = ByteArray(768).apply { byteArrayOf(0x0B, 0x77, 0, 0, 0x14, 0x40).copyInto(this) }
        val AC3: Format = Format.Builder().setSampleMimeType(MimeTypes.AUDIO_AC3).setChannelCount(2).setSampleRate(48_000).build()
    }
}
