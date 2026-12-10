@file:OptIn(UnstableApi::class)

package tv.getvelvet

import android.content.Context
import android.net.Uri
import android.os.Handler
import android.os.Looper
import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.MediaItem
import androidx.media3.common.MimeTypes
import androidx.media3.common.PlaybackException
import androidx.media3.common.Player
import androidx.media3.common.TrackSelectionOverride
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.DefaultRenderersFactory
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.Renderer
import androidx.media3.exoplayer.audio.AudioRendererEventListener
import androidx.media3.exoplayer.source.DefaultMediaSourceFactory
import androidx.media3.exoplayer.text.TextOutput
import androidx.media3.exoplayer.text.TextRenderer
import androidx.media3.exoplayer.video.VideoRendererEventListener
import androidx.media3.exoplayer.upstream.DefaultLoadErrorHandlingPolicy
import androidx.media3.test.utils.FakeAudioRenderer
import androidx.media3.test.utils.FakeClock
import androidx.media3.test.utils.FakeVideoRenderer
import androidx.media3.test.utils.robolectric.TestPlayerRunHelper
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Assume.assumeTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.annotation.Config
import java.io.IOException
import java.io.File

/**
 * Real Media3 1.6.1 [ExoPlayer] playback tests exercising [MediaPeriodHolder.selectTracks],
 * [ProgressiveMediaPeriod.selectTracks], [MergingMediaPeriod], [CompanionTrackSelector],
 * two real stock [TextRenderer]s, [DualTextCueBridge], and [ForcedOverlayMerger] against
 * real ffmpeg-muxed MKV fixtures and [MockWebServer] online sidecars.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class CompanionExoPlayerPlaybackTest {

    @get:Rule
    val tempFolder = TemporaryFolder()

    private class Harness(
        val player: ExoPlayer,
        val selector: CompanionTrackSelector,
        val merger: ForcedOverlayMerger,
        val snapshots: MutableList<DualCueSnapshot>,
        val mergedHistory: MutableList<List<String>>,
        val errors: MutableList<PlaybackException>,
    ) {
        fun release() {
            player.release()
        }
    }

    private fun buildHarness(
        isBrainMergedExternal: (String) -> Boolean = { false },
    ): Harness {
        val context = RuntimeEnvironment.getApplication()
        val clock = FakeClock(/* isAutoAdvancing = */ true)
        val mainHandler = Handler(Looper.getMainLooper())
        val merger = ForcedOverlayMerger()
        val snapshots = mutableListOf<DualCueSnapshot>()
        val mergedHistory = mutableListOf<List<String>>()
        val errors = mutableListOf<PlaybackException>()

        lateinit var bridge: DualTextCueBridge
        bridge = DualTextCueBridge(mainHandler) { snap ->
            snapshots += snap
            val nowMs = if (snap.presentationTimeUs != C.TIME_UNSET) {
                snap.presentationTimeUs / 1_000L
            } else {
                0L
            }
            val merged = merger.merge(snap.primaryCues, snap.companionCues, nowMs)
            val texts = merged.mapNotNull { it.text?.toString() }
            if (texts.isNotEmpty()) {
                mergedHistory += texts
            }
        }

        val selector = CompanionTrackSelector(context, isBrainMergedExternal)
        val renderersFactory = object : DefaultRenderersFactory(context) {
            override fun buildVideoRenderers(
                context: Context,
                extensionRendererMode: Int,
                mediaCodecSelector: androidx.media3.exoplayer.mediacodec.MediaCodecSelector,
                enableDecoderFallback: Boolean,
                eventHandler: Handler,
                eventListener: VideoRendererEventListener,
                allowedVideoJoiningTimeMs: Long,
                out: ArrayList<Renderer>,
            ) {
                out.add(FakeVideoRenderer(clock.createHandler(eventHandler.looper, null), eventListener))
            }

            override fun buildAudioRenderers(
                context: Context,
                extensionRendererMode: Int,
                mediaCodecSelector: androidx.media3.exoplayer.mediacodec.MediaCodecSelector,
                enableDecoderFallback: Boolean,
                audioSink: androidx.media3.exoplayer.audio.AudioSink,
                eventHandler: Handler,
                eventListener: AudioRendererEventListener,
                out: ArrayList<Renderer>,
            ) {
                out.add(FakeAudioRenderer(clock.createHandler(eventHandler.looper, null), eventListener))
            }

            override fun buildTextRenderers(
                context: Context,
                output: TextOutput,
                outputLooper: Looper,
                extensionRendererMode: Int,
                out: ArrayList<Renderer>,
            ) {
                val primary = TextRenderer(bridge.primaryOutput, null)
                val companion = TextRenderer(bridge.companionOutput, null)
                bridge.attachRenderers(primary, companion)
                out.add(primary)
                out.add(companion)
            }
        }

        val player = ExoPlayer.Builder(context, renderersFactory)
            .setClock(clock)
            .setTrackSelector(selector)
            .setMediaSourceFactory(
                DefaultMediaSourceFactory(context)
                    .setSubtitleParserFactory(VelvetSubtitleParserFactory())
                    .setLoadErrorHandlingPolicy(DefaultLoadErrorHandlingPolicy(/* minimumLoadableRetryCount = */ 0)),
            )
            .build()

        player.addListener(object : Player.Listener {
            override fun onPlayerError(error: PlaybackException) {
                errors += error
            }
        })

        return Harness(player, selector, merger, snapshots, mergedHistory, errors)
    }

    private fun runFfmpeg(vararg args: String) {
        val cmd = listOf("ffmpeg", "-hide_banner", "-loglevel", "error", "-y") + args
        val proc = try {
            ProcessBuilder(cmd).redirectErrorStream(true).start()
        } catch (e: IOException) {
            assumeTrue("ffmpeg unavailable: ${e.message}", false)
            return
        }
        val out = proc.inputStream.bufferedReader().readText()
        val code = proc.waitFor()
        assumeTrue("ffmpeg unavailable or failed: $out", code == 0)
    }

    /** Generates a 6 s real MKV with Dune's exact 4-track order: it:forced, en:forced, it:full, en:full. */
    private fun createDuneLayoutMkv(): File {
        val itForced = tempFolder.newFile("it_forced.srt").apply {
            writeText(
                """
                1
                00:00:01,500 --> 00:00:02,800
                Deserto libero
                """.trimIndent() + "\n",
            )
        }
        val enForced = tempFolder.newFile("en_forced.srt").apply {
            writeText(
                """
                1
                00:00:01,500 --> 00:00:02,800
                Lisan al Gaib!

                2
                00:00:03,200 --> 00:00:04,400
                Bring me the Baron.

                3
                00:00:04,800 --> 00:00:05,700
                Silence!
                """.trimIndent() + "\n",
            )
        }
        val itFull = tempFolder.newFile("it_full.srt").apply {
            writeText(
                """
                1
                00:00:00,200 --> 00:00:01,200
                Guarda il deserto.
                """.trimIndent() + "\n",
            )
        }
        val enFull = tempFolder.newFile("en_full.srt").apply {
            writeText(
                """
                1
                00:00:00,200 --> 00:00:01,200
                Look at the desert.

                2
                00:00:03,200 --> 00:00:04,400
                - [speaks Harkonnen]

                3
                00:00:04,700 --> 00:00:05,500
                Silence!
                """.trimIndent() + "\n",
            )
        }
        val out = File(tempFolder.root, "dune_4track.mkv")
        runFfmpeg(
            "-f", "lavfi", "-i", "color=c=black:s=160x90:r=10:d=6",
            "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo:d=6",
            "-i", itForced.absolutePath,
            "-i", enForced.absolutePath,
            "-i", itFull.absolutePath,
            "-i", enFull.absolutePath,
            "-map", "0:v", "-map", "1:a",
            "-map", "2:s", "-map", "3:s", "-map", "4:s", "-map", "5:s",
            "-c:v", "mpeg4", "-c:a", "aac", "-c:s", "srt",
            "-metadata:s:a:0", "language=ita",
            "-metadata:s:s:0", "language=ita", "-metadata:s:s:0", "title=Italian Forced", "-disposition:s:0", "forced",
            "-metadata:s:s:1", "language=eng", "-metadata:s:s:1", "title=English Forced", "-disposition:s:1", "forced",
            "-metadata:s:s:2", "language=ita", "-metadata:s:s:2", "title=Italian", "-disposition:s:2", "0",
            "-metadata:s:s:3", "language=eng", "-metadata:s:s:3", "title=English", "-disposition:s:3", "0",
            out.absolutePath,
        )
        return out
    }

    /** Generates a 3 s real MKV with ZERO subtitle tracks (the exact case that crashed Attempt 2). */
    private fun createNoSubsMkv(): File {
        val out = File(tempFolder.root, "no_subs.mkv")
        runFfmpeg(
            "-f", "lavfi", "-i", "color=c=black:s=160x90:r=10:d=3",
            "-f", "lavfi", "-i", "anullsrc=r=48000:cl=stereo:d=3",
            "-c:v", "mpeg4", "-c:a", "aac",
            out.absolutePath,
        )
        return out
    }

    @Test
    fun `real ExoPlayer plays no-subtitles MKV without MediaPeriodHolder crash`() {
        val mkv = createNoSubsMkv()
        val h = buildHarness()
        try {
            h.player.setMediaItem(MediaItem.fromUri(Uri.fromFile(mkv)))
            h.player.prepare()
            TestPlayerRunHelper.runUntilPlaybackState(h.player, Player.STATE_READY)
            h.player.play()
            TestPlayerRunHelper.runUntilPlaybackState(h.player, Player.STATE_ENDED)
            assertTrue("Expected zero playback errors, got ${h.errors}", h.errors.isEmpty())
        } finally {
            h.release()
        }
    }

    @Test
    fun `real ExoPlayer plays Dune 4-track MKV with Full and Forced overlay, primary-only Tracks, and zero doubles`() {
        val mkv = createDuneLayoutMkv()
        val h = buildHarness()
        try {
            h.player.setMediaItem(MediaItem.fromUri(Uri.fromFile(mkv)))
            h.player.prepare()
            TestPlayerRunHelper.runUntilPlaybackState(h.player, Player.STATE_READY)

            // Explicitly select English Full (same TrackSelectionOverride path as Velvet Rail!).
            val enFullGroup = h.player.currentTracks.groups.first { g ->
                g.type == C.TRACK_TYPE_TEXT &&
                    g.getTrackFormat(0).label == "English"
            }
            h.player.trackSelectionParameters = h.player.trackSelectionParameters.buildUpon()
                .clearOverridesOfType(C.TRACK_TYPE_TEXT)
                .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, false)
                .setOverrideForType(TrackSelectionOverride(enFullGroup.mediaTrackGroup, 0))
                .build()

            h.player.play()
            TestPlayerRunHelper.runUntilPlaybackState(h.player, Player.STATE_ENDED)

            assertTrue("Expected zero playback errors, got ${h.errors}", h.errors.isEmpty())

            // Verify currentTracks marks ONLY the primary Full track as selected (clean Rail!).
            val selectedTextLabels = h.player.currentTracks.groups
                .filter { it.type == C.TRACK_TYPE_TEXT && it.isTrackSelected(0) }
                .map { it.getTrackFormat(0).label }
            assertEquals(listOf("English"), selectedTextLabels)

            // Verify real dual-renderer stream binding happened.
            assertTrue(
                "Companion TextRenderer should have been bound to a distinct SampleStream",
                h.snapshots.any { it.companionStream != null && it.companionStream !== it.primaryStream },
            )

            // Verify Full dialogue, Forced gap translation, and yielded Harkonnen translation all appeared.
            val allMerged = h.mergedHistory.flatten()
            assertTrue("Full English cue missing: $allMerged", "Look at the desert." in allMerged)
            assertTrue("Forced Fremen gap cue missing: $allMerged", "Lisan al Gaib!" in allMerged)
            assertTrue("Yielded Harkonnen Forced cue missing: $allMerged", "Bring me the Baron." in allMerged)
            assertFalse("SDH placeholder should have yielded to Forced: $allMerged", "- [speaks Harkonnen]" in allMerged)
            assertTrue(
                "Never stack two cues simultaneously: ${h.mergedHistory}",
                h.mergedHistory.all { it.size == 1 },
            )
        } finally {
            h.release()
        }
    }

    @Test
    fun `real ExoPlayer survives text disabled, Forced-only, renderer2 disabled, and live switching`() {
        val mkv = createDuneLayoutMkv()
        val h = buildHarness()
        try {
            // 1. Cold prepare with TEXT disabled (OFF mode).
            h.player.trackSelectionParameters = h.player.trackSelectionParameters.buildUpon()
                .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, true)
                .build()
            h.player.setMediaItem(MediaItem.fromUri(Uri.fromFile(mkv)))
            h.player.prepare()
            TestPlayerRunHelper.runUntilPlaybackState(h.player, Player.STATE_READY)
            assertTrue(h.errors.isEmpty())

            val textGroups = h.player.currentTracks.groups.filter { it.type == C.TRACK_TYPE_TEXT }
            val enForced = textGroups.first { it.getTrackFormat(0).label == "English Forced" }
            val itFull = textGroups.first { it.getTrackFormat(0).label == "Italian" }
            val enFull = textGroups.first { it.getTrackFormat(0).label == "English" }

            // 2. Switch to Forced-only (no companion should bind).
            h.player.trackSelectionParameters = h.player.trackSelectionParameters.buildUpon()
                .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, false)
                .setOverrideForType(TrackSelectionOverride(enForced.mediaTrackGroup, 0))
                .build()
            TestPlayerRunHelper.playUntilPosition(h.player, /* mediaItemIndex = */ 0, /* positionMs = */ 1_800L)
            assertTrue(h.errors.isEmpty())

            // 3. Switch to Italian Full -> Italian Forced pairs cleanly.
            h.player.trackSelectionParameters = h.player.trackSelectionParameters.buildUpon()
                .setOverrideForType(TrackSelectionOverride(itFull.mediaTrackGroup, 0))
                .build()
            h.player.seekTo(0L)
            h.merger.reset()
            h.mergedHistory.clear()
            TestPlayerRunHelper.playUntilPosition(h.player, /* mediaItemIndex = */ 0, /* positionMs = */ 2_600L)
            assertTrue(h.errors.isEmpty())
            val itMerged = h.mergedHistory.flatten()
            assertTrue("Italian Full cue missing: $itMerged", "Guarda il deserto." in itMerged)
            assertTrue("Italian Forced companion missing: $itMerged", "Deserto libero" in itMerged)

            // 4. Explicitly disable the companion renderer index via DefaultTrackSelector.Parameters
            //    and select English Full -> MUST NOT crash MediaPeriodHolder!
            val companionRendererIdx = (0 until h.player.rendererCount)
                .filter { h.player.getRendererType(it) == C.TRACK_TYPE_TEXT }[1]
            h.selector.setParameters(
                h.selector.buildUponParameters()
                    .setRendererDisabled(companionRendererIdx, true)
                    .setOverrideForType(TrackSelectionOverride(enFull.mediaTrackGroup, 0))
                    .build(),
            )
            TestPlayerRunHelper.playUntilPosition(h.player, /* mediaItemIndex = */ 0, /* positionMs = */ 3_500L)
            assertTrue("Disabling companion renderer must not crash: ${h.errors}", h.errors.isEmpty())
        } finally {
            h.release()
        }
    }

    @Test
    fun `real ExoPlayer handles MergingMediaSource online sidecar with embedded Forced and survives 404`() {
        val mkv = createDuneLayoutMkv()
        val server = MockWebServer()
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse = when (request.path) {
                "/online_en.srt" -> MockResponse()
                    .setResponseCode(200)
                    .setBody(
                        """
                        1
                        00:00:00,200 --> 00:00:01,200
                        Online English dialogue.
                        """.trimIndent() + "\n",
                    )
                else -> MockResponse().setResponseCode(404)
            }
        }
        server.start()
        val h = buildHarness()
        try {
            val onlineEn = MediaItem.SubtitleConfiguration.Builder(Uri.parse(server.url("/online_en.srt").toString()))
                .setId("ext:online_en")
                .setMimeType(MimeTypes.APPLICATION_SUBRIP)
                .setLanguage("en")
                .setLabel("OpenSubtitles #1")
                .build()
            val missingSidecar = MediaItem.SubtitleConfiguration.Builder(Uri.parse(server.url("/missing.srt").toString()))
                .setId("ext:missing")
                .setMimeType(MimeTypes.APPLICATION_SUBRIP)
                .setLanguage("en")
                .setLabel("OpenSubtitles #2")
                .build()
            val item = MediaItem.Builder()
                .setUri(Uri.fromFile(mkv))
                .setSubtitleConfigurations(listOf(onlineEn, missingSidecar))
                .build()

            h.player.setMediaItem(item)
            h.player.prepare()
            TestPlayerRunHelper.runUntilPlaybackState(h.player, Player.STATE_READY)

            // 1. Select 200 OK unmerged online English Full -> embedded MKV Forced pairs cleanly (Case d)!
            val okGroup = h.player.currentTracks.groups.first { g ->
                g.type == C.TRACK_TYPE_TEXT &&
                    CompanionPolicy.extractExternalTrackId(g.getTrackFormat(0).id) == "ext:online_en"
            }
            h.player.trackSelectionParameters = h.player.trackSelectionParameters.buildUpon()
                .setTrackTypeDisabled(C.TRACK_TYPE_TEXT, false)
                .setOverrideForType(TrackSelectionOverride(okGroup.mediaTrackGroup, 0))
                .build()
            // The sidecar arrives on a real MockWebServer thread while the FakeClock auto-advances:
            // let the selection land and every source finish loading before the clock runs, so the
            // online cue never races the playhead (it did whenever the test JVM was busier).
            TestPlayerRunHelper.runUntilPendingCommandsAreFullyHandled(h.player)
            TestPlayerRunHelper.runUntilIsLoading(h.player, false)
            h.player.play()
            TestPlayerRunHelper.playUntilPosition(h.player, /* mediaItemIndex = */ 0, /* positionMs = */ 2_600L)
            val allMerged = h.mergedHistory.flatten()
            assertTrue("Online English cue missing: $allMerged", "Online English dialogue." in allMerged)
            assertTrue("Embedded Forced companion under unmerged online Full missing: $allMerged", "Lisan al Gaib!" in allMerged)
            assertTrue("Zero errors expected on valid sidecar, got ${h.errors}", h.errors.isEmpty())

            // 2. Select 404 online sidecar -> Media3 1.6.1 forgives TEXT stream errors; playback reaches ENDED!
            val missingGroup = h.player.currentTracks.groups.first { g ->
                g.type == C.TRACK_TYPE_TEXT &&
                    CompanionPolicy.extractExternalTrackId(g.getTrackFormat(0).id) == "ext:missing"
            }
            h.player.trackSelectionParameters = h.player.trackSelectionParameters.buildUpon()
                .setOverrideForType(TrackSelectionOverride(missingGroup.mediaTrackGroup, 0))
                .build()
            TestPlayerRunHelper.advance(h.player).ignoringNonFatalErrors().untilState(Player.STATE_ENDED)

            assertTrue("Sidecar 404 must not kill playback, got ${h.errors}", h.errors.isEmpty())
            assertNull(h.player.playerError)
        } finally {
            h.release()
            server.shutdown()
        }
    }

    @Test
    fun `DualTextCueBridge recovers when previous playback looper quits with pending flush`() {
        val mainHandler = Handler(Looper.getMainLooper())
        val delivered = mutableListOf<List<String>>()
        val bridge = DualTextCueBridge(mainHandler) { snap ->
            delivered.add(snap.primaryCues.mapNotNull { it.text?.toString() })
        }

        // Simulate ExoPlayer looper #1 quitting immediately after TextRenderer.onDisabled()
        // enqueues flushRunnable, leaving flushRunnable unexecuted on looper #1.
        val thread1 = android.os.HandlerThread("test-playback-1").apply { start() }
        try {
            val h1 = Handler(thread1.looper)
            val latched = java.util.concurrent.CountDownLatch(1)
            h1.post {
                bridge.primaryOutput.onCues(androidx.media3.common.text.CueGroup.EMPTY_TIME_ZERO)
                // Quit synchronously before flushRunnable can execute on thread1!
                thread1.looper.quit()
                latched.countDown()
            }
            assertTrue(latched.await(5, java.util.concurrent.TimeUnit.SECONDS))
            thread1.join(5_000)
        } finally {
            thread1.quit()
        }

        // Simulate rebuilt ExoPlayer on a brand-new playback looper #2.
        val thread2 = android.os.HandlerThread("test-playback-2").apply { start() }
        try {
            val h2 = Handler(thread2.looper)
            val flushed = java.util.concurrent.CountDownLatch(1)
            h2.post {
                val cue = androidx.media3.common.text.Cue.Builder().setText("Princess Mononoke").build()
                bridge.primaryOutput.onCues(androidx.media3.common.text.CueGroup(listOf(cue), 1_000_000L))
                // Wait for flushRunnable posted on thread2 to finish before signaling.
                h2.post { flushed.countDown() }
            }
            assertTrue(flushed.await(5, java.util.concurrent.TimeUnit.SECONDS))
            org.robolectric.shadows.ShadowLooper.shadowMainLooper().idle()
            assertTrue(
                "Expected cue delivery on rebuilt looper #2 after looper #1 quit, got $delivered",
                delivered.any { "Princess Mononoke" in it },
            )
        } finally {
            thread2.quitSafely()
            thread2.join(5_000)
        }

        // Disposing the bridge must silence any late callbacks.
        delivered.clear()
        bridge.dispose()
        bridge.primaryOutput.onCues(
            androidx.media3.common.text.CueGroup(
                listOf(androidx.media3.common.text.Cue.Builder().setText("Stale cue").build()),
                2_000_000L,
            ),
        )
        org.robolectric.shadows.ShadowLooper.shadowMainLooper().idle()
        assertTrue("Disposed bridge must not deliver late cues, got $delivered", delivered.isEmpty())
    }
}
