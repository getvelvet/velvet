@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import android.media.MediaFormat
import android.view.SurfaceView
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.Timeline
import androidx.media3.common.TrackGroup
import androidx.media3.common.TrackSelectionParameters
import androidx.media3.common.Tracks
import androidx.media3.datasource.DataSpec
import androidx.media3.exoplayer.ExoPlaybackException
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.analytics.AnalyticsListener
import androidx.media3.exoplayer.audio.AudioSink
import androidx.media3.exoplayer.mediacodec.MediaCodecUtil
import androidx.media3.exoplayer.source.LoadEventInfo
import androidx.media3.exoplayer.source.MediaLoadData
import androidx.media3.exoplayer.source.SinglePeriodTimeline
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

        assertFalse(PcmPreferringAudioSink.defaultHasPcmDecoder(stereo.buildUpon().setChannelCount(64).build()))
        assertTrue(PcmPreferringAudioSink.defaultHasPcmDecoder(stereo))
        assertFalse(PcmPreferringAudioSink.defaultHasPcmDecoder(stereo.buildUpon().setSampleRate(384_000).build()))
        assertFalse(PcmPreferringAudioSink.defaultHasPcmDecoder(stereo.buildUpon().setCodecs("mp4a.40.42").build()))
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
    fun aFirstFrameCountsOnlyForItsOwnItemAndOnlyAfterItBegan() {
        val playback = PlaybackFixture()
        playback.load("outgoing")
        val outgoingId = playback.item!!.mediaId
        playback.load("successor")
        val successorId = playback.item!!.mediaId
        assertTrue(outgoingId != successorId)
        val startedAt = SystemClock.elapsedRealtime()
        fun frameOf(mediaId: String?): AnalyticsListener.EventTime {
            val timeline = mediaId?.let {
                SinglePeriodTimeline(C.TIME_UNSET, false, false, false, null, MediaItem.Builder().setMediaId(it).build())
            } ?: Timeline.EMPTY
            return AnalyticsListener.EventTime(0L, timeline, 0, null, 0L, timeline, 0, null, 0L, 0L)
        }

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
    private class PlaybackFixture {
        var item: MediaItem? = null
        var positionMs = 0L
        var playWhenReady = false
        var parameters = TrackSelectionParameters.DEFAULT
        var prepares = 0
        val errors = mutableListOf<String>()
        private var tracks = Tracks.EMPTY

        private val player = Proxy.newProxyInstance(ExoPlayer::class.java.classLoader, arrayOf(ExoPlayer::class.java)) { _, method, args ->
            when (method.name) {
                "getCurrentMediaItem" -> item
                "getCurrentPosition" -> positionMs
                "getCurrentTracks" -> tracks
                "getDuration" -> C.TIME_UNSET
                "getPlaybackState" -> Player.STATE_BUFFERING
                "getPlayWhenReady" -> playWhenReady
                "getTrackSelectionParameters" -> parameters
                "getRendererCount" -> 2
                "getRendererType" -> if (args[0] == 0) C.TRACK_TYPE_VIDEO else C.TRACK_TYPE_AUDIO
                "setTrackSelectionParameters" -> { parameters = args[0] as TrackSelectionParameters }
                "setPlayWhenReady" -> { playWhenReady = args[0] as Boolean }
                "setMediaItem" -> {
                    item = args[0] as MediaItem
                    positionMs = args[1] as Long
                    tracks = Tracks.EMPTY
                }
                "clearMediaItems" -> { item = null }
                "prepare" -> { prepares++ }
                "stop", "setAudioAttributes", "setVolume" -> Unit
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
                    override fun onPlaybackChanged() = Unit
                    override fun onMediaClosing(
                        session: VelvetPlaybackController.Session,
                        positionSecs: Double,
                        durationSecs: Double,
                        ended: Boolean,
                        firstFrameRendered: Boolean,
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
