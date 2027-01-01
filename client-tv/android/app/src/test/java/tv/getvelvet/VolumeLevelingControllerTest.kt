@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.media.MediaFormat
import android.view.SurfaceView
import androidx.media3.common.C
import androidx.media3.common.FlagSet
import androidx.media3.common.text.Cue
import androidx.media3.common.Format
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.PlaybackParameters
import androidx.media3.common.Player
import androidx.media3.common.Timeline
import androidx.media3.common.TrackGroup
import androidx.media3.common.TrackSelectionParameters
import androidx.media3.common.Tracks
import androidx.media3.datasource.DataSpec
import androidx.media3.exoplayer.ExoPlaybackException
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.LoadControl
import androidx.media3.exoplayer.analytics.AnalyticsListener
import androidx.media3.exoplayer.analytics.PlayerId
import androidx.media3.exoplayer.audio.AudioSink
import androidx.media3.exoplayer.mediacodec.MediaCodecUtil
import androidx.media3.exoplayer.source.LoadEventInfo
import androidx.media3.exoplayer.source.MediaLoadData
import androidx.media3.exoplayer.source.MediaSource
import androidx.media3.exoplayer.source.SinglePeriodTimeline
import androidx.media3.exoplayer.video.VideoFrameMetadataListener
import androidx.media3.ui.AspectRatioFrameLayout
import android.net.Uri
import android.os.SystemClock
import java.io.IOException
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import org.robolectric.shadows.MediaCodecInfoBuilder
import org.robolectric.shadows.ShadowMediaCodecList
import java.lang.reflect.Proxy

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class VolumeLevelingControllerTest {
    @Test
    fun levelingTogglePreservesManualSubtitlesOffWithDefaultOn() {
        val playback = PlaybackFixture()
        playback.load()
        playback.deliverTracks(subtitleGroup())
        playback.controller.selectSubtitle("off")
        val parameters = playback.parameters
        assertTrue(C.TRACK_TYPE_TEXT in parameters.disabledTrackTypes)

        playback.controller.updateTrackPreferences(volumeLeveling = true)
        playback.deliverTracks()
        assertEquals(parameters, playback.parameters)
        playback.deliverTracks(subtitleGroup())

        assertEquals(2, playback.prepares)
        assertEquals(parameters, playback.parameters)
    }

    @Test
    fun levelingTogglePreservesManualEmbeddedSubtitleWithDefaultOff() {
        val playback = PlaybackFixture()
        playback.controller.updateTrackPreferences(subtitleDefaultMode = SubtitleDefaultMode.OFF)
        playback.load()
        val embedded = subtitleGroup()
        playback.deliverTracks(embedded)
        assertNotNull(playback.controller.selectSubtitle("0:0"))
        val parameters = playback.parameters
        assertFalse(C.TRACK_TYPE_TEXT in parameters.disabledTrackTypes)
        assertEquals(listOf(0), parameters.overrides[embedded]?.trackIndices)

        playback.controller.updateTrackPreferences(volumeLeveling = true)
        playback.deliverTracks(embedded)

        assertEquals(2, playback.prepares)
        assertEquals(parameters, playback.parameters)
    }

    @Test
    fun levelingTogglePreservesManualExternalSubtitleWithForcedOnlyDefault() {
        val playback = PlaybackFixture()
        playback.controller.updateTrackPreferences(
            volumeLeveling = true,
            subtitleDefaultMode = SubtitleDefaultMode.FORCED_ONLY,
        )
        playback.load()
        playback.controller.updateExternalSubtitles(
            tracks = listOf(
                TrackCatalog.ExternalTrack(
                    id = "english",
                    provider = "test",
                    language = "en",
                    languageName = "English",
                    label = "English",
                    format = "srt",
                    mimeType = MimeTypes.APPLICATION_SUBRIP,
                    url = "$BRAIN_URL/english.srt",
                    hearingImpaired = false,
                    forced = false,
                ),
            ),
            status = "ready",
        )
        assertNotNull(playback.controller.selectSubtitle("ext:english"))
        val external = subtitleGroup("ext:english")
        playback.deliverTracks(external)
        val parameters = playback.parameters
        val item = playback.item
        assertEquals("ext:english", item?.localConfiguration?.subtitleConfigurations?.single()?.id)
        assertEquals(listOf(0), parameters.overrides[external]?.trackIndices)
        assertFalse(C.TRACK_TYPE_TEXT in parameters.disabledTrackTypes)

        playback.controller.updateTrackPreferences(volumeLeveling = false)
        playback.deliverTracks(external)

        assertEquals(3, playback.prepares)
        assertSame(item, playback.item)
        assertEquals(parameters, playback.parameters)
    }

    @Test
    fun attachingExternalSubtitlesLazilySwitchesWithoutRePrepareAndIgnoresLateUpdatesDuringFallbackHold() {
        val playback = PlaybackFixture()
        playback.load()
        playback.controller.updateExternalSubtitles(
            tracks = listOf(
                externalTrack("first", "en", "English #1"),
                externalTrack("second", "en", "English #2"),
                externalTrack("third", "es", "Spanish"),
            ),
            status = "loaded",
        )

        assertNotNull(playback.controller.selectSubtitle("ext:second"))
        val attachedIds = playback.item?.localConfiguration?.subtitleConfigurations?.mapNotNull { it.id }
        assertEquals(listOf("ext:first", "ext:second", "ext:third"), attachedIds)
        assertTrue(C.TRACK_TYPE_TEXT in playback.parameters.disabledTrackTypes)
        assertEquals(2, playback.prepares)

        // Media3 1.6 prefixes merged sidecars ("1:ext:...", "2:ext:...", "3:ext:...").
        playback.deliverTracks(
            subtitleGroup("1:ext:first"),
            subtitleGroup("2:ext:second"),
            subtitleGroup("3:ext:third"),
        )
        val catalogIds = playback.controller.currentTrackCatalog().subtitleTracks.map { it.id }
        assertTrue(catalogIds.containsAll(listOf("ext:first", "ext:second", "ext:third")))

        // Switching to another already-attached sidecar selects it directly without re-preparing.
        assertNotNull(playback.controller.selectSubtitle("ext:third"))
        assertEquals(2, playback.prepares)

        // Late external subtitle arrivals and track picks while holding a failed stream for fallback
        // must be ignored so they cannot rebuild the MediaItem or clobber the hold state.
        val holdField = VelvetPlaybackController::class.java.getDeclaredField("isHoldingMediaForFallback")
            .apply { isAccessible = true }
        holdField.setBoolean(playback.controller, true)
        playback.controller.updateExternalSubtitles(
            tracks = listOf(externalTrack("stale", "en", "Stale")),
            status = "loaded",
            autoActivate = true,
        )
        assertNull(playback.controller.selectSubtitle("off"))
        assertNull(playback.controller.selectAudio("0:0"))
        assertEquals(2, playback.prepares)
        assertEquals(
            listOf("ext:first", "ext:second", "ext:third"),
            playback.item?.localConfiguration?.subtitleConfigurations?.mapNotNull { it.id },
        )
    }

    @Test
    fun audioDecoderFailureRetriesOnceAtSamePositionWithSelectionsAndPlaybackIntent() {
        val playback = PlaybackFixture()
        playback.controller.updateTrackPreferences(volumeLeveling = true)
        playback.load()
        val audio = TrackGroup("audio", encodedAudio)
        val text = subtitleGroup()
        playback.deliverTracks(audio, text)
        assertNotNull(playback.controller.selectAudio("0:0"))
        assertNotNull(playback.controller.selectSubtitle("1:0"))
        playback.positionMs = 45_678
        playback.playWhenReady = false
        val item = playback.item
        val parameters = playback.parameters
        assertFalse(playback.sink.supportsFormat(encodedAudio))

        val failure = rendererError(rendererIndex = 1)
        playback.callbacks.onPlayerError(failure)
        playback.deliverTracks(audio, text)

        assertEquals(2, playback.prepares)
        assertSame(item, playback.item)
        assertEquals(parameters, playback.parameters)
        assertEquals(45_678L, playback.positionMs)
        assertFalse(playback.playWhenReady)
        assertTrue(playback.sink.supportsFormat(encodedAudio))
        assertFalse(playback.processor.enabled)
        assertTrue(playback.errors.isEmpty())

        playback.callbacks.onPlayerError(failure)

        assertEquals(2, playback.prepares)
        assertEquals(listOf(failure.errorCodeName), playback.errors)
        assertEquals(VelvetPlaybackController.Mode.IDLE, playback.controller.mode)
    }

    @Test
    fun sinkConfigurationFailureCanRetryAgainAfterToggleOrNewStream() {
        val playback = PlaybackFixture()
        playback.controller.updateTrackPreferences(volumeLeveling = true)
        playback.load()
        val failure = PlaybackException(
            "Sink configuration failed",
            AudioSink.ConfigurationException("Invalid PCM config", encodedAudio),
            PlaybackException.ERROR_CODE_AUDIO_TRACK_INIT_FAILED,
        )

        playback.callbacks.onPlayerError(failure)
        assertTrue(playback.playWhenReady)
        assertFalse(playback.processor.enabled)

        playback.controller.updateTrackPreferences(volumeLeveling = false)
        playback.controller.updateTrackPreferences(volumeLeveling = true)
        assertTrue(playback.processor.enabled)
        assertFalse(playback.sink.supportsFormat(encodedAudio))
        playback.callbacks.onPlayerError(failure)
        assertFalse(playback.processor.enabled)

        playback.load("next")
        assertTrue(playback.processor.enabled)
        assertFalse(playback.sink.supportsFormat(encodedAudio))
        playback.callbacks.onPlayerError(failure)
        assertTrue(playback.sink.supportsFormat(encodedAudio))
        assertEquals(7, playback.prepares)
        assertTrue(playback.errors.isEmpty())
    }

    @Test
    fun videoDecoderFailureReportsErrorWithoutRetryingAudio() {
        val playback = PlaybackFixture()
        playback.controller.updateTrackPreferences(volumeLeveling = true)
        playback.load()

        val failure = rendererError(rendererIndex = 0)
        playback.callbacks.onPlayerError(failure)

        assertEquals(1, playback.prepares)
        assertEquals(listOf(failure.errorCodeName), playback.errors)
    }

    @Test
    fun realPlayerRendersAudioThroughVelvetsDtsHdFallback() {
        val player = VelvetPlaybackController::class.java.getDeclaredMethod("buildPlayer")
            .apply { isAccessible = true }
            .invoke(PlaybackFixture().controller) as ExoPlayer
        try {
            val audio = (0 until player.rendererCount)
                .filter { player.getRendererType(it) == C.TRACK_TYPE_AUDIO }
                .map { player.getRenderer(it) }
            assertTrue("Got $audio", audio.single() is VelvetAudioRenderer)
        } finally {
            player.release()
        }
    }

    @Test
    fun bitstreamRunwayNeedsBothTheHdmiEarcOutputAndABitstream() {
        val controller = PlaybackFixture().controller
        fun field(name: String) = VelvetPlaybackController::class.java.getDeclaredField(name).apply { isAccessible = true }
        val player = VelvetPlaybackController::class.java.getDeclaredMethod("buildPlayer")
            .apply { isAccessible = true }
            .invoke(controller) as ExoPlayer
        try {
            val loadControl = field("ignitionLoadControl").get(controller) as IgnitionLoadControl
            val sink = field("audioSinkWrapper").get(controller)
            val sinkBitstream = PcmPreferringAudioSink::class.java.getDeclaredField("isBitstream")
                .apply { isAccessible = true }
            val timeline = SinglePeriodTimeline(60_000_000L, true, false, false, null, MediaItem.EMPTY)
            val oneFrame = LoadControl.Parameters(
                PlayerId.UNSET, timeline, MediaSource.MediaPeriodId(timeline.getUidOfPeriod(0)), 0L, 42_000L, 1f,
                true, false, C.TIME_UNSET, C.TIME_UNSET,
            )
            for (output in AudioOutput.entries) {
                // Applies to the player that already exists, as when the HDMI route changes.
                controller.updateTrackPreferences(audioOutput = output)
                for (bitstream in listOf(false, true)) {
                    sinkBitstream.setBoolean(sink, bitstream)
                    loadControl.onPrepared(PlayerId.UNSET)
                    assertEquals(
                        "$output, bitstream=$bitstream",
                        !(output == AudioOutput.HDMI_EARC && bitstream),
                        loadControl.shouldStartPlayback(oneFrame),
                    )
                }
            }

            // The audio renderer reports every start, including those the load control wasn't asked about.
            controller.updateTrackPreferences(audioOutput = AudioOutput.HDMI_EARC)
            sinkBitstream.setBoolean(sink, true)
            loadControl.onPrepared(PlayerId.UNSET)
            val renderer = (0 until player.rendererCount).map(player::getRenderer).single { it is VelvetAudioRenderer }
            VelvetAudioRenderer::class.java.getDeclaredMethod("onStarted").apply { isAccessible = true }.invoke(renderer)
            val runway = LoadControl.Parameters(
                PlayerId.UNSET, timeline, oneFrame.mediaPeriodId, 0L, IgnitionLoadControl.INITIAL_BITSTREAM_BUFFER_US,
                1f, true, false, C.TIME_UNSET, C.TIME_UNSET,
            )
            assertFalse("The runway is only for the first start", loadControl.shouldStartPlayback(runway))
        } finally {
            player.release()
        }
    }

    @Test
    fun platformDecoderProbeChecksRateChannelCountAndProfileForMatchingMime() {
        val mime = MimeTypes.AUDIO_AAC
        val caps = MediaCodecInfoBuilder.CodecCapabilitiesBuilder.newBuilder()
            .setMediaFormat(MediaFormat.createAudioFormat(mime, 48_000, 2))
            .build()
        ShadowMediaCodecList.addCodec(
            MediaCodecInfoBuilder.newBuilder()
                .setName("OMX.google.aac.decoder")
                .setCapabilities(caps)
                .build(),
        )
        MediaCodecUtil.clearDecoderInfoCache()
        val stereo = Format.Builder().setSampleMimeType(mime).setSampleRate(48_000).setChannelCount(2).build()

        val app = RuntimeEnvironment.getApplication()
        assertFalse(PcmPreferringAudioSink.defaultHasPcmDecoder(app, stereo.buildUpon().setChannelCount(64).build()))
        assertTrue(PcmPreferringAudioSink.defaultHasPcmDecoder(app, stereo))
        assertFalse(PcmPreferringAudioSink.defaultHasPcmDecoder(app, stereo.buildUpon().setSampleRate(384_000).build()))
        assertFalse(PcmPreferringAudioSink.defaultHasPcmDecoder(app, stereo.buildUpon().setCodecs("mp4a.40.42").build()))
    }

    @Test
    fun mergedSidecarIdsSelectWithoutDuplicationAndPreserveManualAudioAcrossAttach() {
        val playback = PlaybackFixture()
        playback.load()

        // Primary unmerged audio tracks, including a container format ID that already contains a colon ("7:2").
        val enAudioFmt = Format.Builder()
            .setId("1")
            .setLanguage("en")
            .setSampleMimeType(MimeTypes.AUDIO_AC3)
            .setChannelCount(6)
            .build()
        val jaAudioFmt = Format.Builder()
            .setId("7:2")
            .setLanguage("ja")
            .setSampleMimeType(MimeTypes.AUDIO_AAC)
            .setChannelCount(2)
            .build()
        val unmergedEnAudio = TrackGroup("audio-en", enAudioFmt)
        val unmergedJaAudio = TrackGroup("audio-ja", jaAudioFmt)
        playback.deliverTracks(unmergedEnAudio, unmergedJaAudio)

        // Viewer manually picks Japanese audio ("7:2") before attaching external subtitles.
        assertNotNull(playback.controller.selectAudio("1:0"))
        assertEquals(listOf(0), playback.parameters.overrides[unmergedJaAudio]?.trackIndices)

        // Two external subtitles are available; viewer selects the second one ("ext:spanish").
        playback.controller.updateExternalSubtitles(
            tracks = listOf(
                externalTrack("english", "en", "English"),
                externalTrack("spanish", "es", "Spanish"),
            ),
            status = "loaded",
        )
        assertNotNull(playback.controller.selectSubtitle("ext:spanish"))

        // During prepare(), text stays disabled so Media3 1.6 lazy loading doesn't eagerly fetch #1.
        assertTrue(C.TRACK_TYPE_TEXT in playback.parameters.disabledTrackTypes)
        assertEquals(2, playback.prepares)

        // Media3's MergingMediaPeriod prefixes child track group and format IDs ("0:", "1:", "2:").
        val mergedEnAudio = TrackGroup("0:audio-en", enAudioFmt.buildUpon().setId("0:1").build())
        val mergedJaAudio = TrackGroup("0:audio-ja", jaAudioFmt.buildUpon().setId("0:7:2").build())
        val mergedExtEn = TrackGroup(
            "1:sub-en",
            Format.Builder()
                .setId("1:ext:english")
                .setLanguage("en")
                .setSampleMimeType(MimeTypes.APPLICATION_MEDIA3_CUES)
                .setCodecs(MimeTypes.APPLICATION_SUBRIP)
                .build(),
        )
        val mergedExtEs = TrackGroup(
            "2:sub-es",
            Format.Builder()
                .setId("2:ext:spanish")
                .setLanguage("es")
                .setSampleMimeType(MimeTypes.APPLICATION_MEDIA3_CUES)
                .setCodecs(MimeTypes.APPLICATION_SUBRIP)
                .build(),
        )
        // A text-only intermediate Tracks update must not drop the pending manual audio reapply.
        playback.deliverTracks(mergedExtEn, mergedExtEs)
        // Even if Media3 already marked mergedJaAudio selected, the explicit override must still be written.
        playback.deliverTracksWithSelected(
            mergedEnAudio to false,
            mergedJaAudio to true,
            mergedExtEn to false,
            mergedExtEs to true,
        )

        // Both the manual Japanese audio pick and the second external subtitle survive the merge.
        assertEquals(listOf(0), playback.parameters.overrides[mergedJaAudio]?.trackIndices)
        assertFalse(C.TRACK_TYPE_TEXT in playback.parameters.disabledTrackTypes)
        assertEquals(listOf(0), playback.parameters.overrides[mergedExtEs]?.trackIndices)

        // Catalog deduplicates both merged external tracks cleanly under their canonical ext: IDs.
        val catalog = playback.controller.currentTrackCatalog()
        assertEquals(2, catalog.subtitleTracks.size)
        assertTrue(catalog.subtitleTracks.all { it.external })
        assertEquals(setOf("ext:english", "ext:spanish"), catalog.subtitleTracks.map { it.id }.toSet())

        // Switching to the first attached external track selects in-place without re-preparing.
        assertNotNull(playback.controller.selectSubtitle("ext:english"))
        assertEquals(2, playback.prepares)
        assertEquals(listOf(0), playback.parameters.overrides[mergedExtEn]?.trackIndices)

        // Subsequent volume-leveling toggle preserves the installed manual audio override.
        playback.controller.updateTrackPreferences(volumeLeveling = true)
        playback.deliverTracksWithSelected(
            mergedEnAudio to false,
            mergedJaAudio to true,
            mergedExtEn to true,
            mergedExtEs to false,
        )
        assertEquals(listOf(0), playback.parameters.overrides[mergedJaAudio]?.trackIndices)
    }

    @Test
    fun externalSubtitleLoadErrorMatchesProgressiveUriAndAllowsRetry() {
        val playback = PlaybackFixture()
        playback.load()
        playback.controller.updateExternalSubtitles(
            tracks = listOf(
                externalTrack("english", "en", "English"),
                externalTrack("spanish", "es", "Spanish"),
            ),
            status = "loaded",
        )
        assertNotNull(playback.controller.selectSubtitle("ext:english"))
        val mergedExtEn = TrackGroup(
            "1:sub-en",
            Format.Builder()
                .setId("1:ext:english")
                .setLanguage("en")
                .setSampleMimeType(MimeTypes.APPLICATION_MEDIA3_CUES)
                .setCodecs(MimeTypes.APPLICATION_SUBRIP)
                .build(),
        )
        val mergedExtEs = TrackGroup(
            "2:sub-es",
            Format.Builder()
                .setId("2:ext:spanish")
                .setLanguage("es")
                .setSampleMimeType(MimeTypes.APPLICATION_MEDIA3_CUES)
                .setCodecs(MimeTypes.APPLICATION_SUBRIP)
                .build(),
        )
        playback.deliverTracks(mergedExtEn, mergedExtEs)
        assertEquals(2, playback.prepares)

        val eventTime = AnalyticsListener.EventTime(
            0L, Timeline.EMPTY, 0, null, 0L, Timeline.EMPTY, 0, null, 0L, 0L,
        )

        // Unrelated main-stream load error (non-sidecar URI) must NOT flip external subtitle status.
        val videoLoad = LoadEventInfo(1L, DataSpec(Uri.parse("$BRAIN_URL/feature.mkv")), 0L)
        val unknownMediaLoad = MediaLoadData(C.DATA_TYPE_MEDIA)
        playback.analytics.onLoadError(eventTime, videoLoad, unknownMediaLoad, IOException("transient"), true)
        assertEquals("loaded", playback.controller.currentTrackCatalog().externalStatus)

        // Retryable intermediate error (wasCanceled=false) must NOT surface failure; subsequent
        // onLoadCompleted keeps the track healthy without forcing a re-prepare.
        val englishLoad = LoadEventInfo(2L, DataSpec(Uri.parse("$BRAIN_URL/english.srt")), 0L)
        playback.analytics.onLoadError(eventTime, englishLoad, unknownMediaLoad, IOException("retryable"), false)
        assertEquals("loaded", playback.controller.currentTrackCatalog().externalStatus)
        playback.analytics.onLoadCompleted(eventTime, englishLoad, unknownMediaLoad)
        assertNotNull(playback.controller.selectSubtitle("ext:english"))
        assertEquals(2, playback.prepares)

        // Terminal Media3 1.6 ProgressiveMediaPeriod sidecar error: TRACK_TYPE_UNKNOWN, null format, wasCanceled=true.
        playback.analytics.onLoadError(eventTime, englishLoad, unknownMediaLoad, IOException("HTTP 404"), true)
        val failedCatalog = playback.controller.currentTrackCatalog()
        assertEquals("error", failedCatalog.externalStatus)
        assertTrue(failedCatalog.externalMessage.isNotBlank())

        // Switching to another sidecar clears the error and restores the underlying "loaded" status;
        // a late/stale error for the old sidecar is ignored.
        assertNotNull(playback.controller.selectSubtitle("ext:spanish"))
        assertEquals("loaded", playback.controller.currentTrackCatalog().externalStatus)
        playback.analytics.onLoadError(eventTime, englishLoad, unknownMediaLoad, IOException("stale"), true)
        assertEquals("loaded", playback.controller.currentTrackCatalog().externalStatus)

        // Re-selecting the previously failed track triggers a fresh prepare retry and keeps "loaded".
        assertNotNull(playback.controller.selectSubtitle("ext:english"))
        assertEquals(3, playback.prepares)
        assertEquals("loaded", playback.controller.currentTrackCatalog().externalStatus)
    }

    @Test
    fun controllerAttributesBufferWaitsAndSeekRecoveryToTheRenderedItem() {
        val playback = PlaybackFixture()
        playback.load()
        val controller = playback.controller
        fun sample() = checkNotNull(controller.currentBuffer())
        fun advance(ms: Long) = org.robolectric.shadows.ShadowSystemClock.advanceBy(java.time.Duration.ofMillis(ms))
        playback.events(Player.STATE_READY)
        playback.events(Player.STATE_BUFFERING)
        assertFalse(sample().started)
        playback.analytics.onRenderedFirstFrame(frameOf(playback.item!!.mediaId), Any(), SystemClock.elapsedRealtime())
        playback.positionMs = 12_000
        playback.bufferedPositionMs = 18_000
        playback.events(Player.STATE_READY)
        assertTrue(sample().started)
        assertEquals(6000L, sample().bufferedMs)
        assertFalse(sample().loading)
        playback.bufferedPositionMs = 12_000
        playback.events(Player.STATE_BUFFERING)
        advance(240)
        assertTrue(sample().loading)
        assertTrue(sample().rebuffering)
        assertEquals(240L, sample().rebufferMs)
        playback.playWhenReady = false
        playback.events(Player.STATE_BUFFERING)
        advance(100)
        playback.playWhenReady = true
        playback.events(Player.STATE_READY)
        val pos = Player.PositionInfo(null, 0, playback.item, null, 0, 12_000, 12_000, C.INDEX_UNSET, C.INDEX_UNSET)
        playback.callbacks.onPositionDiscontinuity(pos, pos, Player.DISCONTINUITY_REASON_SEEK)
        playback.events(Player.STATE_BUFFERING)
        advance(130)
        assertTrue(sample().seekRecovery)
        playback.events(Player.STATE_READY)
        assertEquals(130L, sample().seekRecoveryMs)
        assertEquals(1L, sample().rebufferCount)
        assertEquals(240L, sample().rebufferMs)
        playback.load("next")
        assertFalse(sample().started)
        assertEquals(0L, sample().rebufferCount)
        assertNull(sample().seekRecoveryMs)
    }

    @Test
    fun bufferAndOutcomeObserveTheSameItemButOnlyAdvancingPlaybackEarnsTime() {
        val playback = PlaybackFixture()
        playback.load()
        val controller = playback.controller
        val original = checkNotNull(controller.snapshot().session)
        fun tick(ms: Long = 0): Double? {
            org.robolectric.shadows.ShadowSystemClock.advanceBy(java.time.Duration.ofMillis(ms))
            return controller.watchedForOutcome(SystemClock.elapsedRealtime(), controller.snapshot().session)
        }
        playback.analytics.onRenderedFirstFrame(frameOf(playback.item!!.mediaId), Any(), SystemClock.elapsedRealtime())
        playback.events(Player.STATE_READY)
        assertEquals(0.0, tick())
        playback.callbacks.onIsPlayingChanged(false)
        playback.events(Player.STATE_BUFFERING)
        assertFalse(controller.snapshot().paused)
        assertNull(tick(120_000))
        assertTrue(checkNotNull(controller.currentBuffer()).rebuffering)
        playback.suppressed = true
        playback.events(Player.STATE_READY)
        assertNull(tick(100_000))
        assertFalse(controller.snapshot().paused)
        playback.suppressed = false
        assertEquals(0.0, tick(1_000))
        val pos = Player.PositionInfo(null, 0, playback.item, null, 0, 0, 0, C.INDEX_UNSET, C.INDEX_UNSET)
        playback.callbacks.onPositionDiscontinuity(pos, pos, Player.DISCONTINUITY_REASON_SEEK)
        playback.positionMs = 180_000L
        assertEquals(0.0, tick(1_000))
        repeat(89) {
            playback.positionMs += 1_000
            assertFalse(PlaybackOutcomePolicy.isSustainedOkPlay(checkNotNull(tick(1_000)), 1440.0))
        }
        playback.positionMs += 1_000
        assertEquals(90.0, tick(1_000))
        playback.load("next")
        playback.events(Player.STATE_READY)
        playback.analytics.onRenderedFirstFrame(frameOf(playback.item!!.mediaId), Any(), SystemClock.elapsedRealtime())
        assertNull(controller.watchedForOutcome(SystemClock.elapsedRealtime(), original))
        assertEquals(0.0, tick(1_000))
    }

    @Test
    fun onlyCurrentRenderedTimestampsCanPublishAnUnknownFrameRate() {
        val playback = PlaybackFixture()
        playback.load()
        val event = frameOf(playback.item!!.mediaId)
        val unknown = Format.Builder().setSampleMimeType(MimeTypes.VIDEO_VP9).build()
        fun render() {
            val probe = checkNotNull(playback.frameListener)
            repeat(25) { probe.onVideoFrameAboutToBeRendered(it * 40_000L, 0L, unknown, null) }
        }
        val controller = playback.controller
        playback.analytics.onVideoInputFormatChanged(event, unknown, null)
        val before = playback.changes
        render()
        val pos = Player.PositionInfo(null, 0, playback.item, null, 0, 0, 0, C.INDEX_UNSET, C.INDEX_UNSET)
        playback.callbacks.onPositionDiscontinuity(pos, pos, Player.DISCONTINUITY_REASON_SEEK)
        idle(0)
        assertEquals(0f, controller.mediaFrameRate, 0f)
        render()
        idle(0)
        assertEquals(25f, controller.mediaFrameRate, 0f)
        assertEquals(before + 1, playback.changes)

        playback.callbacks.onPositionDiscontinuity(pos, pos, Player.DISCONTINUITY_REASON_AUTO_TRANSITION)
        render()
        playback.analytics.onVideoInputFormatChanged(event, unknown.buildUpon().setFrameRate(24f).build(), null)
        idle(0)
        assertNull(playback.frameListener)
        assertEquals(24f, controller.mediaFrameRate, 0f)

        playback.analytics.onVideoInputFormatChanged(event, unknown, null)
        render()
        playback.load("next")
        playback.analytics.onVideoInputFormatChanged(event, unknown, null)
        idle(0)
        assertNull(playback.frameListener)
        assertEquals(0f, controller.mediaFrameRate, 0f)
    }

    private fun frameOf(mediaId: String?): AnalyticsListener.EventTime {
        val timeline = mediaId?.let {
            SinglePeriodTimeline(C.TIME_UNSET, false, false, false, null, MediaItem.Builder().setMediaId(it).build())
        } ?: Timeline.EMPTY
        return AnalyticsListener.EventTime(0L, timeline, 0, null, 0L, timeline, 0, null, 0L, 0L)
    }

    @Test
    fun aFirstFrameCountsOnlyForItsOwnItemAndOnlyAfterItBegan() {
        val playback = PlaybackFixture()
        playback.load("outgoing")
        val outgoingId = playback.item!!.mediaId
        playback.load("successor")
        val successorId = playback.item!!.mediaId
        assertTrue(outgoingId != successorId)
        val startedAt = SystemClock.elapsedRealtime()

        // The outgoing episode's frame, delivered after the player already reports the successor.
        playback.analytics.onRenderedFirstFrame(frameOf(outgoingId), Any(), startedAt + 5)
        assertFalse(playback.videoVisible)
        // A period no longer in the timeline (pruned predecessor).
        playback.analytics.onRenderedFirstFrame(frameOf(null), Any(), startedAt + 5)
        assertFalse(playback.videoVisible)
        // The successor's own item, but stamped before it began (queued across the switch).
        playback.analytics.onRenderedFirstFrame(frameOf(successorId), Any(), startedAt - 1)
        assertFalse(playback.videoVisible)
        // Its own frame, after it began.
        playback.analytics.onRenderedFirstFrame(frameOf(successorId), Any(), startedAt)
        assertTrue(playback.videoVisible)
    }

    private fun externalTrack(id: String, lang: String, name: String) = TrackCatalog.ExternalTrack(
        id = id,
        provider = "OpenSubtitles",
        language = lang,
        languageName = name,
        label = name,
        format = "srt",
        mimeType = MimeTypes.APPLICATION_SUBRIP,
        url = "$BRAIN_URL/$id.srt",
        hearingImpaired = false,
        forced = false,
    )

    private fun rendererError(rendererIndex: Int): ExoPlaybackException =
        ExoPlaybackException.createForRenderer(
            IllegalStateException("Decoder initialization failed"),
            "Renderer",
            rendererIndex,
            if (rendererIndex == 1) encodedAudio else Format.Builder().setSampleMimeType(MimeTypes.VIDEO_H264).build(),
            C.FORMAT_HANDLED,
            false,
            PlaybackException.ERROR_CODE_DECODER_INIT_FAILED,
        )

    private fun subtitleGroup(id: String = "embedded"): TrackGroup =
        TrackGroup(id, Format.Builder().setId(id).setLanguage("en").setSampleMimeType(MimeTypes.APPLICATION_SUBRIP).build())

    // Drive the controller and its real views without depending on a network source or Android codecs.
    @Test
    fun translateForeignOffClearsTheVisibleCompanionCueWhilePausedAndKeepsThePrimary() {
        val playback = PlaybackFixture()
        playback.load()
        playback.playWhenReady = false // paused: no further cue events will arrive
        // The full track only says "[speaking Japanese]"; the companion fills in the translation.
        val primary = Cue.Builder().setText("[speaking Japanese]").build()
        val companion = Cue.Builder().setText("I told you already.").build()
        playback.paint(DualCueSnapshot(listOf(primary), listOf(companion), null, null, 1_000_000L))
        assertEquals(listOf("I told you already."), playback.visibleCueTexts())

        playback.controller.setForcedOverlayEnabled(false)
        assertEquals(listOf("[speaking Japanese]"), playback.visibleCueTexts())
        assertFalse(playback.playWhenReady)

        playback.controller.setForcedOverlayEnabled(true)
        assertEquals(listOf("I told you already."), playback.visibleCueTexts())
    }

    @Test
    fun translateForeignToggleReattachesTheBrainSidecarAtTheSamePositionAndPlayState() {
        val playback = PlaybackFixture()
        playback.load()
        val brainSub = TrackCatalog.ExternalTrack(
            id = "os-1", provider = "opensubtitles", language = "en", languageName = "English",
            label = "English", format = "srt", mimeType = MimeTypes.APPLICATION_SUBRIP,
            url = "$BRAIN_URL/api/v1/subtitles/file/os-1", hearingImpaired = false, forced = false,
        )
        playback.setExternal(listOf(brainSub), activeId = "ext:os-1")
        playback.positionMs = 42_000L
        playback.playWhenReady = true
        val preparesBefore = playback.prepares

        playback.controller.setForcedOverlayEnabled(false)
        assertEquals(preparesBefore + 1, playback.prepares)
        assertEquals(42_000L, playback.positionMs)
        assertTrue(playback.playWhenReady)
        val offUri = playback.item!!.localConfiguration!!.subtitleConfigurations.single().uri.toString()
        assertFalse(offUri, "companion=auto" in offUri)

        playback.controller.setForcedOverlayEnabled(true)
        assertEquals(preparesBefore + 2, playback.prepares)
        val onUri = playback.item!!.localConfiguration!!.subtitleConfigurations.single().uri.toString()
        assertTrue(onUri, "companion=auto" in onUri)
    }

    @Test
    fun translateForeignToggleLeavesEveryTrackButASelectedBrainFileAlone() {
        val playback = PlaybackFixture()
        playback.load()
        fun track(id: String, url: String, forced: Boolean = false) = TrackCatalog.ExternalTrack(
            id = id, provider = "opensubtitles", language = "en", languageName = "English",
            label = "English", format = "srt", mimeType = MimeTypes.APPLICATION_SUBRIP,
            url = url, hearingImpaired = false, forced = forced,
        )
        val unselectedBrainFile = track("os-1", "$BRAIN_URL/api/v1/subtitles/file/os-1")
        val online = track("web-2", "https://subs.example/web-2.srt")
        val forcedBrainFile = track("os-3", "$BRAIN_URL/api/v1/subtitles/file/os-3", forced = true)
        val all = listOf(unselectedBrainFile, online, forcedBrainFile)
        val preparesBefore = playback.prepares

        // A plain online file is showing: an unselected Brain file is never a reason to rebuffer.
        playback.setExternal(all, activeId = "ext:web-2")
        playback.controller.setForcedOverlayEnabled(false)
        playback.controller.setForcedOverlayEnabled(true)
        // A forced Brain file never carries the merge.
        playback.setExternal(all, activeId = "ext:os-3")
        playback.controller.setForcedOverlayEnabled(false)
        playback.controller.setForcedOverlayEnabled(true)
        assertEquals("no re-prepare for tracks the switch can't change", preparesBefore, playback.prepares)
    }

    private fun timed(text: String) = SpeechCaptions.parse(
        "WEBVTT\nNOTE velvet from=0.000 until=600.000 complete=1\n\n00:00:01.000 --> 00:00:30.000\n$text\n\n" +
            "00:00:31.000 --> 00:00:40.000\nSecond line\n",
    )

    private fun idle(ms: Long) = org.robolectric.Shadows.shadowOf(android.os.Looper.getMainLooper())
        .idleFor(ms, java.util.concurrent.TimeUnit.MILLISECONDS)

    @Test
    fun timedCaptionsArePaintedOnlyWhenTheLineChanges() {
        val playback = PlaybackFixture()
        playback.load()
        playback.events(Player.STATE_READY)
        playback.playWhenReady = true
        playback.positionMs = 5_000
        playback.controller.useTimedCaptions({ _, done -> done(Result.success(timed("First line"))) }) {}
        idle(100)
        assertEquals(listOf("First line"), playback.visibleCueTexts())
        val history = playback.mergerHistory()

        // Anything painted from here on would replace this marker.
        playback.view.setCues(listOf(Cue.Builder().setText("untouched").build()))
        repeat(100) {
            playback.positionMs += 30
            idle(30)
        }
        assertEquals(listOf("untouched"), playback.visibleCueTexts())
        assertEquals(history, playback.mergerHistory())

        playback.seekToPosition(32_000)
        idle(100)
        assertEquals(listOf("Second line"), playback.visibleCueTexts())
        playback.seekToPosition(41_000)
        idle(100)
        assertEquals(emptyList<String>(), playback.visibleCueTexts())
        // A translation that arrives in the gap still shows.
        val sign = Cue.Builder().setText("Exit").build()
        playback.paint(DualCueSnapshot(emptyList(), listOf(sign), null, null, 41_000_000L))
        idle(100)
        assertEquals(listOf("Exit"), playback.visibleCueTexts())

        playback.controller.clearTimedCaptions()
        playback.positionMs = 5_000
        playback.controller.useTimedCaptions({ _, done -> done(Result.success(timed("First line"))) }) {}
        idle(100)
        assertEquals("a fresh start paints again", listOf("First line"), playback.visibleCueTexts())
    }

    @Test
    fun aFallbackOrStopEndsTheTimedCaptionsOfTheOldStream() {
        for (end in listOf<(VelvetPlaybackController) -> Unit>({ it.holdMediaForFallback() }, { it.stop() })) {
            val playback = PlaybackFixture()
            playback.load()
            playback.positionMs = 5_000
            var loads = 0
            val states = ArrayList<Boolean>()
            playback.controller.useTimedCaptions({ _, done -> loads++; done(Result.success(timed("Old stream"))) }) { states += it }
            idle(200)
            assertEquals(listOf("Old stream"), playback.visibleCueTexts())
            end(playback.controller)
            assertEquals(emptyList<String>(), playback.visibleCueTexts())
            playback.load("next")
            playback.positionMs = 5_000
            idle(1_000)
            assertEquals(emptyList<String>(), playback.visibleCueTexts())
            assertEquals(1, loads)
            assertEquals(listOf(true), states)
        }
    }

    @Test
    fun theRankedSubtitleStaysThroughTrackUpdatesUntilTheSoundtrackOrTheViewerChanges() {
        val playback = PlaybackFixture()
        playback.load()
        val audio = listOf("en", "fr").map {
            TrackGroup("a-$it", Format.Builder().setId("a-$it").setLanguage(it).setSampleMimeType(MimeTypes.AUDIO_AAC).build())
        }
        val first = subtitleGroup("ext:first")
        val ranked = subtitleGroup("ext:ranked")
        fun deliver(soundtrack: Int?, text: TrackGroup? = null) = playback.deliverTracksWithSelected(
            audio[0] to (soundtrack == 0), audio[1] to (soundtrack == 1), first to (text === first), ranked to (text === ranked),
        )
        fun chosen() = playback.parameters.overrides.keys.filter { it.type == C.TRACK_TYPE_TEXT }
        playback.setExternal(listOf(externalTrack("first", "en", "English"), externalTrack("ranked", "en", "English")), "ext:first")
        deliver(0)
        assertEquals(listOf(first), chosen())

        assertTrue(playback.controller.preferRankedSubtitle("ext:ranked"))
        assertEquals(listOf(ranked), chosen())
        deliver(0, ranked)
        assertEquals("the default never undoes it", listOf(ranked), chosen())
        // Tracks come back with nothing selected after a re-prepare.
        deliver(null)
        deliver(0, first)
        assertEquals(listOf(ranked), chosen())

        // It was ranked against the other soundtrack.
        deliver(1, ranked)
        assertEquals(listOf(first), chosen())
        deliver(0, first)
        assertEquals("and is not remembered past it", listOf(first), chosen())

        assertTrue(playback.controller.preferRankedSubtitle("ext:ranked"))
        playback.controller.selectSubtitle("ext:first")
        deliver(0, first)
        assertEquals(listOf(first), chosen())
        assertFalse("a choice by hand is final", playback.controller.preferRankedSubtitle("ext:ranked"))
    }

    internal class PlaybackFixture {
        var item: MediaItem? = null
        var positionMs = 0L
        var durationMs = C.TIME_UNSET
        var bufferedPositionMs = 0L
        var state = Player.STATE_BUFFERING
        var playWhenReady = false
        var suppressed = false
        var playbackParameters = PlaybackParameters.DEFAULT
        var parameters = TrackSelectionParameters.DEFAULT
        var positionReads = 0
        var prepares = 0
        var changes = 0
        var frameListener: VideoFrameMetadataListener? = null
        val errors = mutableListOf<String>()
        private var tracks = Tracks.EMPTY

        private val player = Proxy.newProxyInstance(ExoPlayer::class.java.classLoader, arrayOf(ExoPlayer::class.java)) { _, method, args ->
            when (method.name) {
                "getCurrentMediaItem" -> item
                "getCurrentPosition" -> {
                    positionReads++
                    positionMs
                }
                "getCurrentTracks" -> tracks
                "getDuration" -> durationMs
                "getPlaybackState" -> state
                "getBufferedPosition" -> bufferedPositionMs
                "isPlaying" -> state == Player.STATE_READY && playWhenReady && !suppressed
                "isLoading" -> state == Player.STATE_BUFFERING
                "isCurrentMediaItemSeekable" -> true
                "getPlaybackSuppressionReason" -> if (suppressed) Player.PLAYBACK_SUPPRESSION_REASON_TRANSIENT_AUDIO_FOCUS_LOSS
                    else Player.PLAYBACK_SUPPRESSION_REASON_NONE
                "getPlayWhenReady" -> playWhenReady
                "getPlaybackParameters" -> playbackParameters
                "getVideoDecoderCounters" -> null
                "getTrackSelectionParameters" -> parameters
                "getRendererCount" -> 2
                "getRendererType" -> if (args[0] == 0) C.TRACK_TYPE_VIDEO else C.TRACK_TYPE_AUDIO
                "setTrackSelectionParameters" -> { parameters = args[0] as TrackSelectionParameters }
                "setPlayWhenReady" -> { playWhenReady = args[0] as Boolean }
                "setVideoFrameMetadataListener" -> { frameListener = args[0] as VideoFrameMetadataListener }
                "clearVideoFrameMetadataListener" -> { if (args[0] === frameListener) frameListener = null }
                "setMediaItem" -> {
                    item = args[0] as MediaItem
                    positionMs = args[1] as Long
                    tracks = Tracks.EMPTY
                }
                "clearMediaItems" -> { item = null }
                "prepare" -> { prepares++ }
                "seekTo" -> { positionMs = args[0] as Long }
                "stop", "setAudioAttributes", "setVolume", "setSeekParameters",
                "release", "removeListener", "removeAnalyticsListener" -> Unit
                else -> error("Unexpected ExoPlayer call: ${method.name}")
            }
        } as ExoPlayer

        private val delegate = Proxy.newProxyInstance(AudioSink::class.java.classLoader, arrayOf(AudioSink::class.java)) { _, method, _ ->
            check(method.name == "supportsFormat")
            true
        } as AudioSink
        val sink = PcmPreferringAudioSink(delegate) { true }

        val controller = RuntimeEnvironment.getApplication().let { context ->
            VelvetPlaybackController(
                context,
                { BRAIN_URL },
                AudioOutput.OPTICAL_SPDIF,
                SurfaceView(context),
                AspectRatioFrameLayout(context),
                VelvetSubtitleView(context),
                object : VelvetPlaybackController.Listener {
                    override fun onPlaybackChanged() { changes++ }
                    override fun onMediaClosing(
                        session: VelvetPlaybackController.Session,
                        positionSecs: Double,
                        durationSecs: Double,
                        ended: Boolean,
                        firstFrameRendered: Boolean,
                        continuing: Boolean,
                    ) = Unit

                    override fun onPlaybackError(mode: VelvetPlaybackController.Mode, message: String) {
                        errors += message
                    }

                    override fun onTrailerFinished() = Unit
                },
            )
        }.also {
            field("player").set(it, player)
            field("audioSinkWrapper").set(it, sink)
        }

        val callbacks = field("playerListener").get(controller) as Player.Listener
        val analytics = field("analyticsListener").get(controller) as AnalyticsListener
        val processor = field("levelingProcessor").get(controller) as VolumeLevelingAudioProcessor

        fun events(newState: Int) {
            state = newState
            callbacks.onEvents(player, Player.Events(FlagSet.Builder().add(Player.EVENT_PLAYBACK_STATE_CHANGED).build()))
        }

        fun seekToPosition(newPositionMs: Long, reason: Int = Player.DISCONTINUITY_REASON_SEEK) {
            val oldPos = positionMs
            positionMs = newPositionMs
            val oldInfo = Player.PositionInfo(null, 0, item, null, 0, oldPos, oldPos, -1, -1)
            val newInfo = Player.PositionInfo(null, 0, item, null, 0, newPositionMs, newPositionMs, -1, -1)
            callbacks.onPositionDiscontinuity(oldInfo, newInfo, reason)
        }

        fun setPlaying(playing: Boolean) {
            playWhenReady = playing
            callbacks.onIsPlayingChanged(playing)
        }

        fun setSpeed(speed: Float) {
            playbackParameters = PlaybackParameters(speed)
            callbacks.onPlaybackParametersChanged(playbackParameters)
        }

        fun load(filename: String = "feature") {
            assertTrue(controller.playMedia(
                VelvetPlaybackController.Session("$BRAIN_URL/$filename.mkv", "Feature", "", context = null),
                startPositionSecs = 0.0,
            ))
        }

        fun deliverTracks(vararg groups: TrackGroup) {
            tracks = Tracks(groups.map { Tracks.Group(it, false, intArrayOf(C.FORMAT_HANDLED), booleanArrayOf(false)) })
            callbacks.onTracksChanged(tracks)
        }

        fun deliverTracksWithSelected(vararg entries: Pair<TrackGroup, Boolean>) {
            tracks = Tracks(
                entries.map { (group, selected) ->
                    Tracks.Group(group, false, intArrayOf(C.FORMAT_HANDLED), booleanArrayOf(selected))
                },
            )
            callbacks.onTracksChanged(tracks)
        }

        val videoVisible: Boolean get() = field("videoVisible").getBoolean(controller)

        /** Paints a cue snapshot the way the main-thread bridge callback does. */
        fun paint(snapshot: DualCueSnapshot) {
            VelvetPlaybackController::class.java.getDeclaredMethod("handleDualCueSnapshot", DualCueSnapshot::class.java)
                .apply { isAccessible = true }
                .invoke(controller, snapshot)
        }

        val view get() = field("subtitles").get(controller) as VelvetSubtitleView

        fun mergerHistory(): Int = ForcedOverlayMerger::class.java.getDeclaredField("recentPrimary")
            .apply { isAccessible = true }
            .get(field("overlayMerger").get(controller))
            .let { (it as Collection<*>).size }

        @Suppress("UNCHECKED_CAST")
        fun visibleCueTexts(): List<String> {
            val view = field("subtitles").get(controller) as VelvetSubtitleView
            val raw = VelvetSubtitleView::class.java.getDeclaredField("rawCues").apply { isAccessible = true }
                .get(view) as List<Cue>
            return raw.mapNotNull { it.text?.toString() }
        }

        fun setExternal(tracks: List<TrackCatalog.ExternalTrack>, activeId: String) {
            field("externalSubtitles").set(controller, tracks)
            field("activeExternalSubtitleId").set(controller, activeId)
        }

        private fun field(name: String) =
            VelvetPlaybackController::class.java.getDeclaredField(name).apply { isAccessible = true }
    }

    private companion object {
        const val BRAIN_URL = "http://127.0.0.1:7420"
        val encodedAudio = Format.Builder()
            .setSampleMimeType(MimeTypes.AUDIO_AC3)
            .setChannelCount(6)
            .setSampleRate(48_000)
            .build()
    }
}
