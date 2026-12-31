@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.app.UiModeManager
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.media.AudioDeviceInfo
import android.media.AudioFormat
import android.media.AudioManager
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.Player
import androidx.media3.common.Tracks
import androidx.media3.common.util.ParsableByteArray
import androidx.media3.datasource.ByteArrayDataSource
import androidx.media3.datasource.DataSource
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.Renderer
import androidx.media3.exoplayer.analytics.AnalyticsListener
import androidx.media3.exoplayer.audio.AudioOutput
import androidx.media3.exoplayer.audio.AudioOutputProvider
import androidx.media3.exoplayer.audio.AudioRendererEventListener
import androidx.media3.exoplayer.audio.AudioSink
import androidx.media3.exoplayer.audio.AudioTrackAudioOutputProvider
import androidx.media3.exoplayer.audio.DefaultAudioSink
import androidx.media3.exoplayer.audio.ForwardingAudioOutput
import androidx.media3.exoplayer.audio.ForwardingAudioOutputProvider
import androidx.media3.exoplayer.mediacodec.MediaCodecSelector
import androidx.media3.exoplayer.source.ProgressiveMediaSource
import androidx.media3.exoplayer.trackselection.DefaultTrackSelector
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
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.shadows.AudioDeviceInfoBuilder
import org.robolectric.shadows.AudioProfileBuilder
import org.robolectric.shadows.ShadowAudioTrack
import org.robolectric.shadows.ShadowSystemClock
import java.nio.ByteBuffer
import java.time.Duration

/**
 * Bitstream audio across an HDMI renegotiation, on the real ExoPlayer, audio sink and capability
 * receiver. Only Android's `AudioTrack` and route queries are fake, and there is no PCM decoder for any
 * of these formats, as on Shield. Media3 reads the route from the HDMI plug broadcast on API 28, from
 * direct playback support on API 30 and from direct audio profiles on API 33.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28, 30, 33])
class DisplayModeSwitchAudioTest {
    private val context: Context = RuntimeEnvironment.getApplication()
    private val audioManager = shadowOf(context.getSystemService(AudioManager::class.java))
    private var current: Harness? = null

    /** Android 9's `AudioTrack.getMinBufferSize` rejects TrueHD, with or without Velvet. */
    private val lossless = listOf(MimeTypes.AUDIO_TRUEHD, MimeTypes.AUDIO_DTS_HD)
        .filter { Build.VERSION.SDK_INT >= 29 || it != MimeTypes.AUDIO_TRUEHD }

    /**
     * How many of the next `AudioTrack`s open but die before playback starts: by turns before and after
     * taking some audio, since Media3 calls only the latter recoverable.
     */
    @Volatile
    private var doomedTracks = 0
    private lateinit var hdmi: AudioDeviceInfo

    @Before
    fun tv() {
        shadowOf(context.getSystemService(UiModeManager::class.java)).currentModeType =
            Configuration.UI_MODE_TYPE_TELEVISION
        plugHdmi()
    }

    @After
    fun release() {
        current?.player?.release()
        current = null
    }

    /** Lets an `AudioTrack` open and take writes. Without this it dies with `ERROR_DEAD_OBJECT`. */
    private fun reviveAudioTracks() = ENCODINGS.forEach(ShadowAudioTrack::addAllowedNonPcmEncoding)

    /** The sticky broadcast that carries the capabilities before API 29. */
    @Suppress("DEPRECATION")
    private fun broadcastHdmiPlug(encodings: List<Int>) = context.sendStickyBroadcast(
        Intent(AudioManager.ACTION_HDMI_AUDIO_PLUG)
            .putExtra(AudioManager.EXTRA_AUDIO_PLUG_STATE, if (encodings.isEmpty()) 0 else 1)
            .putExtra(AudioManager.EXTRA_ENCODINGS, encodings.toIntArray())
            .putExtra(AudioManager.EXTRA_MAX_CHANNEL_COUNT, 8),
    )

    private fun plugHdmi() {
        reviveAudioTracks()
        broadcastHdmiPlug(ENCODINGS)
        if (Build.VERSION.SDK_INT >= 29) for (encoding in ENCODINGS) {
            ShadowAudioTrack.addDirectPlaybackSupport(
                AudioFormat.Builder().setEncoding(encoding).setSampleRate(48_000)
                    .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).build(),
                VelvetPlaybackController.movieAudio.platformAudioAttributes,
            )
        }
        val builder = AudioDeviceInfoBuilder.newBuilder().setType(AudioDeviceInfo.TYPE_HDMI)
        if (Build.VERSION.SDK_INT >= 33) {
            builder.setProfiles(
                ENCODINGS.map {
                    AudioProfileBuilder.newBuilder().setFormat(it).setSamplingRates(intArrayOf(48_000))
                        .setChannelMasks(intArrayOf(AudioFormat.CHANNEL_OUT_7POINT1_SURROUND))
                        .setChannelIndexMasks(intArrayOf())
                        .setEncapsulationType(android.media.AudioProfile.AUDIO_ENCAPSULATION_TYPE_NONE)
                        .build()
                },
            )
        }
        hdmi = builder.build()
        onPlaybackThread {
            if (Build.VERSION.SDK_INT >= 33) audioManager.addOutputDeviceWithDirectProfiles(hdmi)
            audioManager.addOutputDevice(hdmi, /* notifyAudioDeviceCallbacks = */ true)
        }
    }

    private fun dropHdmi() {
        ShadowAudioTrack.clearAllowedNonPcmEncodings()
        ShadowAudioTrack.clearDirectPlaybackSupportedFormats()
        broadcastHdmiPlug(emptyList())
        onPlaybackThread {
            if (Build.VERSION.SDK_INT >= 33) audioManager.removeOutputDeviceWithDirectProfiles(hdmi)
            audioManager.removeOutputDevice(hdmi, /* notifyAudioDeviceCallbacks = */ true)
        }
    }

    /** Robolectric calls device callbacks in place, where Android posts them to Media3's playback thread. */
    private fun onPlaybackThread(block: () -> Unit) {
        val looper = current?.player?.playbackLooper ?: return block()
        Handler(looper).post(block)
        shadowOf(looper).idle()
    }

    /**
     * Stock outputs with 250 ms `AudioTrack`s that play in real time. Robolectric's take any amount of
     * audio at once and count it as played.
     */
    private inner class PacedOutputs :
        ForwardingAudioOutputProvider(AudioTrackAudioOutputProvider.Builder(context).build()) {
        override fun getAudioOutput(config: AudioOutputProvider.OutputConfig): AudioOutput {
            val sampleUs = if (config.encoding == C.ENCODING_DOLBY_TRUEHD) TRUEHD_SAMPLE_US else DTS_HD_SAMPLE_US
            val output = super.getAudioOutput(config)
            val doomed = doomedTracks > 0
            var writesLeft = if (doomed) doomedTracks-- % 2 else Int.MAX_VALUE
            return object : ForwardingAudioOutput(output) {
                private var writtenUs = 0L
                private var playedUs = 0L
                private var resumedAtMs: Long? = null

                override fun getPositionUs(): Long {
                    val sinceResumeUs = resumedAtMs?.let { (SystemClock.elapsedRealtime() - it) * 1_000 } ?: 0L
                    return minOf(writtenUs, playedUs + sinceResumeUs)
                }

                override fun play() {
                    super.play()
                    if (resumedAtMs == null) resumedAtMs = SystemClock.elapsedRealtime()
                }

                override fun pause() {
                    playedUs = positionUs
                    resumedAtMs = null
                    super.pause()
                }

                override fun write(buffer: ByteBuffer, encodedAccessUnitCount: Int, presentationTimeUs: Long): Boolean {
                    if (writtenUs - positionUs >= 250_000L) return false
                    if (writesLeft-- == 0) ShadowAudioTrack.clearAllowedNonPcmEncodings()
                    try {
                        return super.write(buffer, encodedAccessUnitCount, presentationTimeUs).also {
                            if (it) writtenUs += sampleUs
                        }
                    } catch (e: AudioOutput.WriteException) {
                        checkNotNull(current).deadWrites++
                        if (doomed) reviveAudioTracks()
                        throw e
                    }
                }
            }
        }
    }

    /** Plays [mime], through stock Media3 outputs if [route] is null. */
    private inner class Harness(mime: String, private val route: RouteHoldingOutputProvider?) {
        private val renderers = object : DefaultRenderersFactory(context) {
            override fun buildAudioRenderers(
                context: Context,
                extensionRendererMode: Int,
                mediaCodecSelector: MediaCodecSelector,
                enableDecoderFallback: Boolean,
                audioSink: AudioSink,
                eventHandler: Handler,
                eventListener: AudioRendererEventListener,
                out: ArrayList<Renderer>,
            ) {
                val stock = DefaultAudioSink.Builder(context).setAudioOutputProvider(route ?: PacedOutputs()).build()
                out.add(
                    VelvetAudioRenderer(
                        context, codecAdapterFactory, mediaCodecSelector, enableDecoderFallback,
                        eventHandler, eventListener, PcmPreferringAudioSink(stock, { false }, route),
                    ),
                )
            }
        }
        val player: ExoPlayer = ExoPlayer.Builder(context, renderers)
            .setTrackSelector(
                DefaultTrackSelector(context).apply {
                    setParameters(
                        buildUponParameters()
                            .setAllowInvalidateSelectionsOnRendererCapabilitiesChange(route != null),
                    )
                },
            )
            .build()
        private val playback = Handler(player.playbackLooper)

        /** `AudioTrack`s opened so far. */
        var audioTracks = 0

        @Volatile
        var deadWrites = 0

        /** Whether the track list was ever without selected audio since the last [watchTracks]. */
        var lostAudio = false

        val audioSelected get() = player.currentTracks.isTypeSelected(C.TRACK_TYPE_AUDIO)
        val isHeld get() = checkNotNull(route).isHeld

        init {
            release()
            current = this
            player.setAudioAttributes(VelvetPlaybackController.movieAudio, /* handleAudioFocus = */ false)
            player.addAnalyticsListener(object : AnalyticsListener {
                override fun onAudioTrackInitialized(
                    eventTime: AnalyticsListener.EventTime,
                    audioTrackConfig: AudioSink.AudioTrackConfig,
                ) {
                    audioTracks++
                }
            })
            player.addListener(object : Player.Listener {
                override fun onTracksChanged(tracks: Tracks) {
                    if (!tracks.isTypeSelected(C.TRACK_TYPE_AUDIO)) lostAudio = true
                }
            })
            player.setMediaSource(source(mime))
            player.prepare()
            player.play()
            runUntil("playing") { player.isPlaying }
            runFor(500)
            assertTrue(audioSelected)
            watchTracks()
        }

        fun watchTracks() {
            lostAudio = false
        }

        fun switchDisplayMode() = checkNotNull(route).hold(playback)

        fun step() {
            ShadowSystemClock.advanceBy(Duration.ofMillis(STEP_MS))
            shadowOf(player.playbackLooper).idle()
            shadowOf(Looper.getMainLooper()).idle()
            // Media3 loads and releases AudioTracks on real threads.
            Thread.sleep(1)
        }

        fun runFor(ms: Long) = repeat((ms / STEP_MS).toInt()) { step() }

        fun runUntil(what: String, condition: () -> Boolean) {
            repeat(1_500) {
                if (condition()) return
                step()
            }
            throw AssertionError("Not $what: state=${player.playbackState}, audio=$audioSelected", player.playerError)
        }

        /**
         * AudioFlinger's order in the field: HDMI has already settled when a write finds the track dead.
         * No capability event follows.
         */
        fun loseAudioTrack() {
            val before = deadWrites
            ShadowAudioTrack.clearAllowedNonPcmEncodings()
            runUntil("writing to the dead track") { deadWrites > before }
            reviveAudioTracks()
        }

        fun assertPlaysOnWithoutEverLosingAudio() {
            val from = player.currentPosition
            runUntil("playing on") { player.isPlaying && player.currentPosition > from }
            assertNull(player.playerError)
            assertTrue(audioSelected)
            assertFalse("Audio left the track list", lostAudio)
        }
    }

    private fun velvet(mime: String) = Harness(mime, RouteHoldingOutputProvider(PacedOutputs()))

    /** Why the hold exists. If this fails after a Media3 upgrade, the hold may no longer be needed. */
    @Test
    fun stockMedia3LosesTheTrackForGood() {
        val stock = Harness(lossless.first(), route = null)
        stock.loseAudioTrack()
        stock.runUntil("without audio") { !stock.audioSelected }
        stock.runFor(8_000)
        stock.player.pause()
        stock.runFor(100)
        stock.player.play()
        stock.player.seekTo(20_000)
        stock.runFor(500)
        assertFalse("Neither time, pausing nor seeking brings it back", stock.audioSelected)
    }

    @Test
    fun losslessSurvivesATrackLostAfterHdmiSettled() {
        for (mime in lossless) {
            val velvet = velvet(mime)
            val before = velvet.audioTracks
            velvet.switchDisplayMode()
            velvet.loseAudioTrack()
            // The second format plays in a new player, as after Velvet releases one with audio still playing.
            // Past the end of the hold, where Media3's PCM-only capabilities would otherwise take over.
            velvet.runFor(6_000)
            velvet.assertPlaysOnWithoutEverLosingAudio()
            assertFalse(velvet.isHeld)
            assertEquals("$mime: one recovery, and no rebuffer when the hold ends", before + 1, velvet.audioTracks)
            // Nothing stale is left for the next reselection, such as a subtitle change.
            velvet.player.trackSelectionParameters =
                velvet.player.trackSelectionParameters.buildUpon().setPreferredAudioLanguage("fr").build()
            velvet.runFor(500)
            velvet.assertPlaysOnWithoutEverLosingAudio()
        }
    }

    @Test
    fun losslessSurvivesDegradedCapabilitiesAndAnAudioTrackThatCannotOpen() {
        for (mime in lossless) {
            val velvet = velvet(mime)
            velvet.switchDisplayMode()
            velvet.runFor(500)
            dropHdmi()
            // Media3 gives an AudioTrack 200 ms to open before it fails playback.
            velvet.runFor(2_000)
            assertNull(velvet.player.playerError)
            assertFalse("Waits for HDMI rather than running on without audio", velvet.player.isPlaying)
            plugHdmi()
            velvet.runFor(4_000)
            velvet.assertPlaysOnWithoutEverLosingAudio()
        }
    }

    @Test
    fun losingSeveralTracksBeforePlaybackResumesIsNotFatal() {
        val velvet = velvet(lossless.first())
        velvet.switchDisplayMode()
        doomedTracks = 10
        velvet.loseAudioTrack()
        velvet.runUntil("out of dead tracks") { doomedTracks == 0 }
        assertFalse("Must not have resumed in between", velvet.player.isPlaying)
        velvet.runFor(6_000)
        velvet.assertPlaysOnWithoutEverLosingAudio()
    }

    @Test
    fun preparingAnItemDuringTheDropSelectsItsLosslessTrack() {
        for (mime in lossless) {
            val velvet = velvet(mime)
            velvet.switchDisplayMode()
            dropHdmi()
            velvet.runFor(300)
            // As when an online subtitle is merged in, or the next episode starts.
            velvet.player.setMediaSource(source(mime), velvet.player.currentPosition)
            velvet.player.prepare()
            velvet.runUntil("prepared") { !velvet.player.currentTracks.isEmpty }
            velvet.watchTracks()
            assertTrue(velvet.audioSelected)
            velvet.runFor(1_000)
            plugHdmi()
            velvet.assertPlaysOnWithoutEverLosingAudio()
        }
    }

    @Test
    fun anOutputThatIsReallyGoneIsReportedAfterTheHoldAndRestoredWhenItReturns() {
        val velvet = velvet(lossless.first())
        velvet.switchDisplayMode()
        velvet.runFor(100)
        dropHdmi()
        velvet.runFor(4_000)
        assertTrue("Still held", velvet.audioSelected)
        velvet.runUntil("without audio") { !velvet.audioSelected }
        velvet.runFor(1_000)
        assertNull("Losing the output must not fail playback", velvet.player.playerError)

        plugHdmi()
        velvet.runUntil("playing with audio") { velvet.audioSelected && velvet.player.isPlaying }
        assertNull(velvet.player.playerError)
    }

    @Test
    fun hotplugOutsideASwitchTakesEffectAtOnce() {
        val velvet = velvet(MimeTypes.AUDIO_DTS_HD)
        dropHdmi()
        velvet.runFor(200)
        assertFalse("Nothing holds the old route", velvet.audioSelected)
        assertNull(velvet.player.playerError)
        plugHdmi()
        velvet.runUntil("playing with audio") { velvet.audioSelected && velvet.player.isPlaying }
    }

    @Test
    fun aTrackLostOutsideASwitchComesBackOnceTheRouteIsReadAgain() {
        val velvet = velvet(lossless.first())
        velvet.loseAudioTrack()
        velvet.runFor(1_000)
        assertFalse(velvet.audioSelected)
        velvet.runUntil("playing with audio") { velvet.audioSelected && velvet.player.isPlaying }
        assertNull(velvet.player.playerError)
    }

    /** An HDR switch by the platform, say, that leaves the `AudioTrack` valid. */
    @Test
    fun capabilitiesFlappingUnderAHealthyTrackDoNotInterruptIt() {
        val velvet = velvet(lossless.first())
        val before = velvet.audioTracks
        dropHdmi()
        reviveAudioTracks()
        velvet.runFor(200)
        plugHdmi()
        velvet.runFor(1_000)
        velvet.assertPlaysOnWithoutEverLosingAudio()
        assertEquals(before, velvet.audioTracks)
    }

    @Test
    fun anotherSwitchExtendsTheHold() {
        val velvet = velvet(lossless.first())
        velvet.switchDisplayMode()
        velvet.runFor(3_000)
        velvet.switchDisplayMode()
        velvet.runFor(4_900)
        assertTrue(velvet.isHeld)
        velvet.runFor(200)
        assertFalse(velvet.isHeld)
    }

    @Test
    fun dtsHdMaGetsTrueHdsBufferDurationInsteadOfDtsExpresss() {
        fun DefaultAudioSink.AudioTrackBufferSizeProvider.size(encoding: Int, bitrate: Int) = getBufferSizeInBytes(
            /* minBufferSizeInBytes = */ 1, encoding, DefaultAudioSink.OUTPUT_MODE_PASSTHROUGH,
            /* pcmFrameSize = */ 1, /* sampleRate = */ 48_000, bitrate, /* maxAudioTrackPlaybackSpeed = */ 1.0,
        )
        val media3 = DefaultAudioSink.AudioTrackBufferSizeProvider.DEFAULT
        assertEquals(2_250_000, media3.size(C.ENCODING_DTS_HD, Format.NO_VALUE))
        assertEquals("250 ms at 18 Mbps", 562_500, VelvetAudioTrackBufferSizes.size(C.ENCODING_DTS_HD, Format.NO_VALUE))
        // DTS Express, whose bitrate Media3 always supplies, and every other format are unchanged.
        val unchanged = listOf(
            C.ENCODING_DTS_HD to 768_000,
            C.ENCODING_DOLBY_TRUEHD to Format.NO_VALUE,
            C.ENCODING_E_AC3 to Format.NO_VALUE,
            C.ENCODING_E_AC3_JOC to Format.NO_VALUE,
            C.ENCODING_AC3 to Format.NO_VALUE,
            C.ENCODING_DTS to Format.NO_VALUE,
        )
        for ((encoding, bitrate) in unchanged) {
            assertEquals(media3.size(encoding, bitrate), VelvetAudioTrackBufferSizes.size(encoding, bitrate))
        }
    }

    private fun source(mime: String) = ProgressiveMediaSource.Factory(
        DataSource.Factory { ByteArrayDataSource(ByteArray(1)) },
        ExtractorsFactory { arrayOf(BitstreamExtractor(mime)) },
    ).createMediaSource(MediaItem.fromUri("velvet://test/bitstream"))

    /** A minute of one bitstream track, seekable to any sample. */
    private class BitstreamExtractor(private val mime: String) : Extractor {
        private lateinit var track: TrackOutput
        private var startTimeUs = 0L

        override fun sniff(input: ExtractorInput) = true

        override fun init(output: ExtractorOutput) {
            track = output.track(1, C.TRACK_TYPE_AUDIO)
            track.format(Format.Builder().setSampleMimeType(mime).setChannelCount(8).setSampleRate(48_000).build())
            output.endTracks()
            output.seekMap(object : SeekMap {
                override fun isSeekable() = true
                override fun getDurationUs() = DURATION_US
                override fun getSeekPoints(timeUs: Long) = SeekMap.SeekPoints(SeekPoint(timeUs, 0L))
            })
        }

        override fun read(input: ExtractorInput, seekPosition: PositionHolder): Int {
            val trueHd = mime == MimeTypes.AUDIO_TRUEHD
            val sample = if (trueHd) TRUEHD_SAMPLE else DTS_HD_SAMPLE
            val sampleUs = if (trueHd) TRUEHD_SAMPLE_US else DTS_HD_SAMPLE_US
            for (timeUs in startTimeUs / sampleUs * sampleUs until DURATION_US step sampleUs) {
                track.sampleData(ParsableByteArray(sample.copyOf()), sample.size)
                track.sampleMetadata(timeUs, C.BUFFER_FLAG_KEY_FRAME, sample.size, /* offset = */ 0, null)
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
        const val DURATION_US = 60_000_000L
        val ENCODINGS = listOf(C.ENCODING_DOLBY_TRUEHD, C.ENCODING_DTS_HD, C.ENCODING_DTS)

        const val TRUEHD_SAMPLE_US = 640 * 1_000_000L / 48_000
        const val DTS_HD_SAMPLE_US = 512 * 1_000_000L / 48_000

        /** Media3's 16 chunked access units (640 frames), found by the major sync word. */
        val TRUEHD_SAMPLE = ByteArray(640).apply {
            byteArrayOf(0xF8.toByte(), 0x72, 0x6F, 0xBA.toByte()).copyInto(this, destinationOffset = 4)
        }

        /** A core DTS header for 512 frames, which is all the sink reads of a DTS-HD access unit. */
        val DTS_HD_SAMPLE = ByteArray(512).apply {
            byteArrayOf(0x7F, 0xFE.toByte(), 0x80.toByte(), 0x01, 0xFC.toByte(), 0x3C).copyInto(this)
        }
    }
}
