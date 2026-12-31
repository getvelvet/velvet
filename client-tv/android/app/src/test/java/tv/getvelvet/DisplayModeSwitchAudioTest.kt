@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.app.UiModeManager
import android.content.Context
import android.content.Intent
import android.content.res.Configuration
import android.media.AudioDeviceInfo
import android.media.AudioFormat
import android.media.AudioManager
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.os.SystemClock
import androidx.media3.common.AudioAttributes
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.Player
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.common.Tracks
import androidx.media3.common.util.Clock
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
import androidx.media3.exoplayer.mediacodec.MediaCodecUtil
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
import androidx.media3.test.utils.robolectric.ShadowMediaCodecConfig
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Rule
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.shadows.AudioDeviceInfoBuilder
import org.robolectric.shadows.AudioProfileBuilder
import org.robolectric.shadows.MediaCodecInfoBuilder
import org.robolectric.shadows.ShadowAudioTrack
import org.robolectric.shadows.ShadowMediaCodec
import org.robolectric.shadows.ShadowMediaCodecList
import org.robolectric.shadows.ShadowSystemClock
import java.nio.ByteBuffer
import java.time.Duration
import java.util.concurrent.CountDownLatch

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

    /** No decoders but those a test adds. */
    @get:Rule
    val codecs: ShadowMediaCodecConfig = ShadowMediaCodecConfig.withNoDefaultSupportedCodecs()

    /** Android 9's `AudioTrack.getMinBufferSize` rejects TrueHD, with or without Velvet. */
    private val lossless = listOf(MimeTypes.AUDIO_TRUEHD, MimeTypes.AUDIO_DTS_HD)
        .filter { Build.VERSION.SDK_INT >= 29 || it != MimeTypes.AUDIO_TRUEHD }

    /**
     * How many of the next `AudioTrack`s open but die before playback starts: by turns before and after
     * taking some audio, since Media3 calls only the latter recoverable.
     */
    @Volatile
    private var doomedTracks = 0
    private var hdmi: AudioDeviceInfo? = null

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
    private fun reviveAudioTracks(encodings: List<Int> = ENCODINGS) =
        encodings.forEach(ShadowAudioTrack::addAllowedNonPcmEncoding)

    /** The sticky broadcast that carries the capabilities before API 29. */
    @Suppress("DEPRECATION")
    private fun broadcastHdmiPlug(encodings: List<Int>, maxChannels: Int = 8) = context.sendStickyBroadcast(
        Intent(AudioManager.ACTION_HDMI_AUDIO_PLUG)
            .putExtra(AudioManager.EXTRA_AUDIO_PLUG_STATE, if (encodings.isEmpty()) 0 else 1)
            .putExtra(AudioManager.EXTRA_ENCODINGS, encodings.toIntArray())
            .putExtra(AudioManager.EXTRA_MAX_CHANNEL_COUNT, maxChannels),
    )

    /**
     * Plugs in an output for [encodings], in place of the current one. Like real ones, it takes 7.1 only
     * as DTS-HD or Dolby. Media3 can't see such limits on API 30.
     */
    private fun plugHdmi(encodings: List<Int> = ENCODINGS) {
        reviveAudioTracks(encodings)
        broadcastHdmiPlug(encodings, maxChannels = if (encodings == listOf(C.ENCODING_DTS)) 6 else 8)
        if (Build.VERSION.SDK_INT >= 29) for (encoding in encodings) {
            ShadowAudioTrack.addDirectPlaybackSupport(
                AudioFormat.Builder().setEncoding(encoding).setSampleRate(48_000)
                    .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).build(),
                VelvetPlaybackController.movieAudio.platformAudioAttributes,
            )
        }
        val builder = AudioDeviceInfoBuilder.newBuilder().setType(AudioDeviceInfo.TYPE_HDMI)
        if (Build.VERSION.SDK_INT >= 33) {
            builder.setProfiles(
                encodings.map {
                    val masks = listOf(AudioFormat.CHANNEL_OUT_5POINT1, AudioFormat.CHANNEL_OUT_7POINT1_SURROUND)
                    AudioProfileBuilder.newBuilder().setFormat(it).setSamplingRates(intArrayOf(48_000))
                        .setChannelMasks(masks.take(if (it == C.ENCODING_DTS) 1 else 2).toIntArray())
                        .setChannelIndexMasks(intArrayOf())
                        .setEncapsulationType(android.media.AudioProfile.AUDIO_ENCAPSULATION_TYPE_NONE)
                        .build()
                },
            )
        }
        unplugDevice()
        val device = builder.build()
        hdmi = device
        onPlaybackThread {
            if (Build.VERSION.SDK_INT >= 33) audioManager.addOutputDeviceWithDirectProfiles(device)
            audioManager.addOutputDevice(device, /* notifyAudioDeviceCallbacks = */ true)
        }
    }

    private fun dropHdmi() {
        ShadowAudioTrack.clearAllowedNonPcmEncodings()
        ShadowAudioTrack.clearDirectPlaybackSupportedFormats()
        broadcastHdmiPlug(emptyList())
        unplugDevice()
    }

    private fun unplugDevice() {
        val device = hdmi ?: return
        hdmi = null
        onPlaybackThread {
            if (Build.VERSION.SDK_INT >= 33) audioManager.removeOutputDeviceWithDirectProfiles(device)
            audioManager.removeOutputDevice(device, /* notifyAudioDeviceCallbacks = */ true)
        }
    }

    /** Robolectric calls device callbacks in place, where Android posts them to Media3's playback thread. */
    private fun onPlaybackThread(block: () -> Unit) {
        val looper = current?.player?.playbackLooper ?: return block()
        if (looper == Looper.myLooper()) return block()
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
            val sampleUs = when (config.encoding) {
                C.ENCODING_DOLBY_TRUEHD -> TRUEHD_SAMPLE_US
                C.ENCODING_DTS, C.ENCODING_DTS_HD -> DTS_HD_SAMPLE_US
                // Also as PCM: the fake decoder passes samples through, and theirs are sized to match.
                else -> EAC3_SAMPLE_US
            }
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

    /** Plays a file with [tracks], through stock Media3 outputs and track selection if [route] is null. */
    private inner class Harness(tracks: List<Format>, private val route: RouteHoldingOutputProvider?) {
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
            .setTrackSelector(if (route == null) DefaultTrackSelector(context) else CompanionTrackSelector(context))
            .build()
        val playback = Handler(player.playbackLooper)

        /** `AudioTrack`s opened so far. */
        var audioTracks = 0

        /** The [C.Encoding] of the last one. */
        var encoding = C.ENCODING_INVALID

        @Volatile
        var deadWrites = 0

        /** Whether the track list was ever without selected audio since the last [watchTracks]. */
        var lostAudio = false

        val selectedAudio: Tracks.Group?
            get() = player.currentTracks.groups.singleOrNull { it.type == C.TRACK_TYPE_AUDIO && it.isSelected }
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
                    encoding = audioTrackConfig.encoding
                }
            })
            player.addListener(object : Player.Listener {
                override fun onTracksChanged(tracks: Tracks) {
                    if (!tracks.isTypeSelected(C.TRACK_TYPE_AUDIO)) lostAudio = true
                }
            })
            player.setMediaSource(source(tracks))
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

    private fun format(mime: String, channels: Int = 8): Format =
        Format.Builder().setSampleMimeType(mime).setChannelCount(channels).setSampleRate(48_000).build()

    private fun velvet(vararg tracks: Format) = Harness(tracks.asList(), RouteHoldingOutputProvider(PacedOutputs()))

    private fun velvet(mime: String) = velvet(format(mime))

    /** Why the hold exists. If this fails after a Media3 upgrade, the hold may no longer be needed. */
    @Test
    fun stockMedia3LosesTheTrackForGood() {
        val stock = Harness(listOf(format(lossless.first())), route = null)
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
            velvet.player.setMediaSource(source(listOf(format(mime))), velvet.player.currentPosition)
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

    @Test
    fun aTrackThatKeepsDyingIsRetriedOnceUntilPlaybackHoldsOrTheRouteChanges() {
        val velvet = velvet(lossless.first())
        fun loseItFor(ms: Long) {
            velvet.loseAudioTrack()
            velvet.runUntil("without audio") { !velvet.audioSelected }
            velvet.runFor(ms)
        }
        loseItFor(2_500)
        assertTrue("The first loss is retried", velvet.audioSelected)
        velvet.runFor(1_000)
        val before = velvet.audioTracks
        loseItFor(6_000)
        assertFalse("The next one is not", velvet.audioSelected)
        assertEquals(before, velvet.audioTracks)
        assertNull(velvet.player.playerError)

        dropHdmi()
        plugHdmi()
        velvet.runUntil("playing with audio") { velvet.audioSelected && velvet.player.isPlaying }
        // A new problem after half a minute of playback, not the same one.
        velvet.runFor(1_000)
        loseItFor(2_500)
        assertTrue("The route change allows another retry", velvet.audioSelected)
        velvet.runFor(31_000)
        loseItFor(2_500)
        assertTrue("So does sustained playback", velvet.audioSelected)
    }

    @Test
    fun stoppingDuringASwitchThatLosesHdmiIsNotAPlaybackError() {
        val velvet = velvet(lossless.first())
        velvet.switchDisplayMode()
        velvet.player.stop()
        velvet.player.clearMediaItems()
        dropHdmi()
        velvet.runFor(6_000)
        plugHdmi()
        velvet.runFor(500)
        assertNull(velvet.player.playerError)

        // The next item gets the route as it is now.
        velvet.player.setMediaSource(source(listOf(format(lossless.first()))))
        velvet.player.prepare()
        velvet.runUntil("playing with audio") { velvet.audioSelected && velvet.player.isPlaying }

        // Media3 may also be told of a change with the stop already queued behind it.
        dropHdmi()
        velvet.runUntil("without audio") { !velvet.audioSelected }
        val stopQueued = CountDownLatch(1)
        velvet.playback.post {
            stopQueued.await()
            plugHdmi()
        }
        velvet.player.stop()
        velvet.player.clearMediaItems()
        stopQueued.countDown()
        velvet.runFor(500)
        assertNull(velvet.player.playerError)
    }

    @Test
    fun anOverrideForATrackTheOutputCanNoLongerPlayIsSetAsideUntilItCan() {
        val dtsHd = format(MimeTypes.AUDIO_DTS_HD)
        // Core DTS as an alternative in another language, so Media3 can't tell them apart by quality alone.
        val core = format(MimeTypes.AUDIO_DTS, channels = 6).buildUpon().setLanguage("fr").build()
        for (tracks in listOf(listOf(format(lossless.first())), listOf(core, format(lossless.first())), listOf(core, dtsHd))) {
            val velvet = velvet(*tracks.toTypedArray())
            val wanted = velvet.player.currentTracks.groups.last().mediaTrackGroup
            velvet.player.trackSelectionParameters = velvet.player.trackSelectionParameters.buildUpon()
                .setOverrideForType(TrackSelectionOverride(wanted, 0)).build()
            velvet.runUntil("playing the override") {
                velvet.selectedAudio?.mediaTrackGroup == wanted && velvet.player.isPlaying
            }
            val coreIsLeft = lossless.first() == MimeTypes.AUDIO_TRUEHD && tracks.last() != dtsHd && tracks.size > 1

            velvet.switchDisplayMode()
            dropHdmi()
            if (coreIsLeft) plugHdmi(listOf(C.ENCODING_DTS))
            velvet.runFor(6_000)
            assertNull(velvet.player.playerError)
            assertEquals(core.takeIf { coreIsLeft }?.sampleMimeType, velvet.selectedAudio?.getTrackFormat(0)?.sampleMimeType)
            if (coreIsLeft) velvet.runUntil("playing core DTS") { velvet.player.isPlaying }

            plugHdmi()
            velvet.runUntil("back on the override") {
                velvet.selectedAudio?.mediaTrackGroup == wanted && velvet.player.isPlaying
            }
        }
    }

    @Test
    fun dtsHdMovesToItsCoreAndBackWithTheOutput() {
        for (channels in listOf(6, 8)) {
            val velvet = velvet(format(MimeTypes.AUDIO_DTS_HD, channels))
            assertEquals(C.ENCODING_DTS_HD, velvet.encoding)
            velvet.switchDisplayMode()
            dropHdmi()
            plugHdmi(listOf(C.ENCODING_DTS))
            velvet.runFor(4_000)
            assertFalse("Held as DTS-HD, which this output can't open", velvet.player.isPlaying)
            velvet.runFor(1_500)
            velvet.assertPlaysOnWithoutEverLosingAudio()
            assertEquals(C.ENCODING_DTS, velvet.encoding)

            // An upgrade is worth a restart outside a switch too.
            plugHdmi()
            velvet.runUntil("playing DTS-HD") { velvet.encoding == C.ENCODING_DTS_HD && velvet.player.isPlaying }
            velvet.assertPlaysOnWithoutEverLosingAudio()
        }
    }

    /** Makes an E-AC-3 decoder, whose "PCM" is its input, available to Media3. */
    private fun addEac3Decoder() {
        ShadowMediaCodecList.addCodec(
            MediaCodecInfoBuilder.newBuilder()
                .setName(EAC3_DECODER)
                .setCapabilities(
                    MediaCodecInfoBuilder.CodecCapabilitiesBuilder.newBuilder()
                        .setMediaFormat(
                            MediaFormat().apply {
                                setString(MediaFormat.KEY_MIME, MimeTypes.AUDIO_E_AC3)
                                setString("max-channel-count", "8")
                                setString("sample-rate-ranges", "48000")
                            },
                        )
                        .build(),
                )
                .build(),
        )
        ShadowMediaCodec.addDecoder(
            EAC3_DECODER,
            ShadowMediaCodec.CodecConfig(20_000, 20_000) { input, output -> output.put(input) },
        )
        MediaCodecUtil.clearDecoderInfoCache()
    }

    @Test
    fun audioDecodedForLackOfAnOutputReturnsToPassthroughWithIt() {
        addEac3Decoder()
        val passthrough = mapOf(
            MimeTypes.AUDIO_E_AC3 to C.ENCODING_E_AC3,
            MimeTypes.AUDIO_E_AC3_JOC to C.ENCODING_E_AC3_JOC,
        )
        for ((mime, encoding) in passthrough) {
            // The viewer picked this one over a DTS track.
            val velvet = velvet(format(mime, channels = 6), format(MimeTypes.AUDIO_DTS, channels = 6))
            val picked = velvet.player.currentTracks.groups.first().mediaTrackGroup
            velvet.player.trackSelectionParameters = velvet.player.trackSelectionParameters.buildUpon()
                .setOverrideForType(TrackSelectionOverride(picked, 0)).build()
            velvet.runUntil("passing through") { velvet.encoding == encoding && velvet.player.isPlaying }
            velvet.switchDisplayMode()
            dropHdmi()
            velvet.runUntil("decoding") { velvet.encoding == C.ENCODING_PCM_16BIT && velvet.player.isPlaying }
            velvet.assertPlaysOnWithoutEverLosingAudio()
            val decoding = velvet.audioTracks

            // An output for the other track only: a change to report, but no reason to interrupt this one.
            plugHdmi(listOf(C.ENCODING_DTS))
            velvet.runFor(500)
            assertEquals(decoding, velvet.audioTracks)

            plugHdmi()
            velvet.runUntil("passing through") { velvet.encoding == encoding && velvet.player.isPlaying }
            velvet.assertPlaysOnWithoutEverLosingAudio()
            velvet.runFor(1_000)
            assertEquals("Restarted once", decoding + 1, velvet.audioTracks)
        }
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

    /** A route that plays everything or nothing, and counts how often it is read afresh. */
    private class FakeRoute : AudioOutputProvider {
        var playable = true
        var refreshes = 0
        var queries = 0
        var onRefresh = {}
        var listener: AudioOutputProvider.Listener? = null

        override fun getFormatSupport(formatConfig: AudioOutputProvider.FormatConfig): AudioOutputProvider.FormatSupport {
            queries++
            // RouteHoldingOutputProvider's detour through other attributes.
            if (formatConfig.audioAttributes == AudioAttributes.DEFAULT) {
                refreshes++
                onRefresh()
            }
            val level =
                if (playable) AudioOutputProvider.FORMAT_SUPPORTED_DIRECTLY else AudioOutputProvider.FORMAT_UNSUPPORTED
            return AudioOutputProvider.FormatSupport.Builder().setFormatSupportLevel(level).build()
        }

        override fun getOutputConfig(formatConfig: AudioOutputProvider.FormatConfig): AudioOutputProvider.OutputConfig =
            AudioOutputProvider.OutputConfig.Builder().setEncoding(C.ENCODING_DOLBY_TRUEHD).build()

        override fun getAudioOutput(config: AudioOutputProvider.OutputConfig) = throw UnsupportedOperationException()
        override fun addListener(listener: AudioOutputProvider.Listener) {
            this.listener = listener
        }

        override fun removeListener(listener: AudioOutputProvider.Listener) = Unit
        override fun setClock(clock: Clock) = Unit
        override fun release() = Unit
    }

    private fun advance(ms: Long) = shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(ms))

    @Test
    fun onlyTheLatestOfOverlappingHoldsEndsAndReadsTheRouteOnce() {
        val fake = FakeRoute()
        val route = RouteHoldingOutputProvider(fake)
        val main = Handler(Looper.getMainLooper())
        val config = AudioOutputProvider.FormatConfig.Builder(format(MimeTypes.AUDIO_TRUEHD))
            .setAudioAttributes(VelvetPlaybackController.movieAudio).build()
        fun isPlayable() =
            route.getFormatSupport(config).supportLevel == AudioOutputProvider.FORMAT_SUPPORTED_DIRECTLY
        var reported = 0
        route.addListener { reported++ }
        assertTrue(isPlayable())
        fake.playable = false

        // Two at once, then one more: only the last one's end counts.
        repeat(2) { route.hold(main) }
        advance(3_000)
        route.hold(main)
        route.onAudioTrackLost(main)
        val queries = fake.queries
        checkNotNull(fake.listener).onFormatSupportChanged()
        advance(4_900)
        assertEquals("Nothing reads the route during a hold", queries, fake.queries)
        assertTrue(route.isHeld)
        assertTrue("Still held", isPlayable())

        // Another switch begins just as that end queries the platform.
        fake.onRefresh = {
            fake.onRefresh = {}
            route.hold(main)
        }
        advance(200)
        assertEquals(1, fake.refreshes)
        assertTrue(route.isHeld)
        assertEquals("The new hold decides", 0, reported)
        assertTrue("It keeps what was playable", isPlayable())
        advance(5_000)
        assertFalse(route.isHeld)
        assertEquals(2, fake.refreshes)
        assertEquals(1, reported)
        assertFalse(isPlayable())
    }

    @Test
    fun aReleasedRouteIsLeftAlone() {
        val fake = FakeRoute()
        val route = RouteHoldingOutputProvider(fake)
        var reported = 0
        route.addListener { reported++ }
        route.getFormatSupport(
            AudioOutputProvider.FormatConfig.Builder(format(MimeTypes.AUDIO_TRUEHD))
                .setAudioAttributes(VelvetPlaybackController.movieAudio).build(),
        )
        route.onAudioTrackLost(Handler(Looper.getMainLooper()))
        route.release()
        route.hold(Handler(Looper.getMainLooper()))
        fake.playable = false
        advance(6_000)
        assertEquals(0, fake.refreshes)
        assertEquals(0, reported)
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

    private fun source(tracks: List<Format>) = ProgressiveMediaSource.Factory(
        DataSource.Factory { ByteArrayDataSource(ByteArray(1)) },
        ExtractorsFactory { arrayOf(BitstreamExtractor(tracks)) },
    ).createMediaSource(MediaItem.fromUri("velvet://test/bitstream"))

    /** A minute of bitstream audio, seekable to any sample. */
    private class BitstreamExtractor(private val formats: List<Format>) : Extractor {
        private lateinit var outputs: List<TrackOutput>
        private var startTimeUs = 0L

        override fun sniff(input: ExtractorInput) = true

        override fun init(output: ExtractorOutput) {
            outputs = formats.indices.map { output.track(it, C.TRACK_TYPE_AUDIO) }
            outputs.zip(formats) { track, format -> track.format(format) }
            output.endTracks()
            output.seekMap(object : SeekMap {
                override fun isSeekable() = true
                override fun getDurationUs() = DURATION_US
                override fun getSeekPoints(timeUs: Long) = SeekMap.SeekPoints(SeekPoint(timeUs, 0L))
            })
        }

        override fun read(input: ExtractorInput, seekPosition: PositionHolder): Int {
            outputs.zip(formats) { track, format ->
                val (sample, sampleUs) = when (format.sampleMimeType) {
                    MimeTypes.AUDIO_TRUEHD -> TRUEHD_SAMPLE to TRUEHD_SAMPLE_US
                    MimeTypes.AUDIO_E_AC3, MimeTypes.AUDIO_E_AC3_JOC -> EAC3_SAMPLE to EAC3_SAMPLE_US
                    else -> DTS_HD_SAMPLE to DTS_HD_SAMPLE_US
                }
                for (timeUs in startTimeUs / sampleUs * sampleUs until DURATION_US step sampleUs) {
                    track.sampleData(ParsableByteArray(sample.copyOf()), sample.size)
                    track.sampleMetadata(timeUs, C.BUFFER_FLAG_KEY_FRAME, sample.size, /* offset = */ 0, null)
                }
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
        val ENCODINGS = listOf(C.ENCODING_DOLBY_TRUEHD, C.ENCODING_DTS_HD, C.ENCODING_DTS, C.ENCODING_E_AC3, C.ENCODING_E_AC3_JOC)
        const val EAC3_DECODER = "OMX.test.eac3.decoder"

        const val TRUEHD_SAMPLE_US = 640 * 1_000_000L / 48_000
        const val DTS_HD_SAMPLE_US = 512 * 1_000_000L / 48_000

        const val EAC3_SAMPLE_US = 1_536 * 1_000_000L / 48_000

        /** An E-AC-3 header for six blocks, or 1,536 frames, in as many bytes as those take in 5.1 PCM. */
        val EAC3_SAMPLE = ByteArray(1_536 * 12).apply {
            byteArrayOf(0x0B, 0x77, 0, 0, 0x30, 0x80.toByte()).copyInto(this)
        }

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
