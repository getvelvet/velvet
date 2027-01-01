@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.content.Context
import android.hardware.display.DisplayManager
import android.media.MediaCodecInfo.CodecCapabilities
import android.media.MediaCodecInfo.CodecProfileLevel
import android.media.MediaFormat
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.view.Display
import androidx.media3.common.C
import androidx.media3.common.ColorInfo
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.TrackGroup
import androidx.media3.common.Tracks
import androidx.media3.common.util.ParsableByteArray
import androidx.media3.exoplayer.DecoderReuseEvaluation
import androidx.media3.exoplayer.ExoPlayer
import androidx.media3.exoplayer.FormatHolder
import androidx.media3.exoplayer.RendererCapabilities
import androidx.media3.exoplayer.mediacodec.MediaCodecAdapter
import androidx.media3.exoplayer.mediacodec.MediaCodecInfo
import androidx.media3.exoplayer.mediacodec.MediaCodecSelector
import androidx.media3.exoplayer.mediacodec.MediaCodecUtil
import androidx.media3.exoplayer.video.MediaCodecVideoRenderer
import androidx.media3.exoplayer.video.VideoRendererEventListener
import androidx.media3.extractor.DefaultExtractorInput
import androidx.media3.extractor.Extractor
import androidx.media3.extractor.ExtractorOutput
import androidx.media3.extractor.PositionHolder
import androidx.media3.extractor.SeekMap
import androidx.media3.extractor.TrackOutput
import androidx.media3.extractor.text.SubtitleParser
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.android.controller.ActivityController
import org.robolectric.annotation.Config
import org.robolectric.shadows.MediaCodecInfoBuilder
import org.robolectric.shadows.ShadowBuild
import org.robolectric.shadows.ShadowMediaCodecList
import org.robolectric.util.ReflectionHelpers
import tv.getvelvet.DolbyVisionPolicy.Effective
import tv.getvelvet.DolbyVisionPolicy.Override
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
import java.time.Duration
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.atomic.AtomicInteger

/**
 * End-to-end verification for issue #131 (AFTMM / Fire OS 6 hybrid DV+HDR10 black-screen fallback)
 * at API 25: pure DV compatibility rules, synthetic Matroska `dvcC`/`dvvC` extraction, Media3
 * decoder selection and `KEY_PROFILE` sanitization, unsupported-video detection, and Brain -> TV
 * effective profile synchronization.
 */
@RunWith(RobolectricTestRunner::class)
@Config(sdk = [25])
class DolbyVisionFallbackTest {

    @Before
    @After
    fun resetCodecs() {
        ShadowMediaCodecList.reset()
        MediaCodecUtil.clearDecoderInfoCache()
    }

    private val context: Context
        get() = RuntimeEnvironment.getApplication()

    // ---- Pure Dolby Vision compatibility & rewrite rules ----------------------------------

    @Test
    fun doviRecordParserAndCompatibleBaseRules() {
        val p81 = doviRecord(profile = 8, level = 6, rpu = true, el = false, bl = true, compatId = 1)
        val p82 = doviRecord(profile = 8, level = 6, rpu = true, el = false, bl = true, compatId = 2)
        val p84 = doviRecord(profile = 8, level = 6, rpu = true, el = false, bl = true, compatId = 4)
        val p7 = doviRecord(profile = 7, level = 6, rpu = true, el = true, bl = true, compatId = 6)
        val p5 = doviRecord(profile = 5, level = 6, rpu = true, el = false, bl = true, compatId = 0)
        val noBl = doviRecord(profile = 8, level = 6, rpu = true, el = false, bl = false, compatId = 1)
        val emptyFlags = doviRecord(profile = 8, level = 6, rpu = false, el = false, bl = false, compatId = 1)

        assertTrue(DolbyVisionCompat.shouldSuppressMkvDolbyVision("V_MPEGH/ISO/HEVC", p81, allowDolbyVision = false))
        assertTrue(DolbyVisionCompat.shouldSuppressMkvDolbyVision("V_MPEGH/ISO/HEVC", p82, allowDolbyVision = false))
        assertTrue(DolbyVisionCompat.shouldSuppressMkvDolbyVision("V_MPEGH/ISO/HEVC", p84, allowDolbyVision = false))
        assertTrue(DolbyVisionCompat.shouldSuppressMkvDolbyVision("V_MPEGH/ISO/HEVC", p7, allowDolbyVision = false))

        assertFalse("DV allowed must never suppress", DolbyVisionCompat.shouldSuppressMkvDolbyVision("V_MPEGH/ISO/HEVC", p81, allowDolbyVision = true))
        assertFalse("Profile 5 has no HDR10 base", DolbyVisionCompat.shouldSuppressMkvDolbyVision("V_MPEGH/ISO/HEVC", p5, allowDolbyVision = false))
        assertFalse("Missing base layer cannot fall back", DolbyVisionCompat.shouldSuppressMkvDolbyVision("V_MPEGH/ISO/HEVC", noBl, allowDolbyVision = false))
        assertFalse("Non-HEVC track must not suppress", DolbyVisionCompat.shouldSuppressMkvDolbyVision("V_MPEG4/ISO/AVC", p81, allowDolbyVision = false))
        assertNull(DolbyVisionCompat.parseDoviConfig(emptyFlags))
        assertNull(DolbyVisionCompat.parseDoviConfig(byteArrayOf(1, 0, 16)))
    }

    @Test
    fun rendererFormatRewriteHandlesP7AndP8AndLeavesP5AndOthersUntouched() {
        val colorInfo = ColorInfo.Builder()
            .setColorSpace(C.COLOR_SPACE_BT2020)
            .setColorRange(C.COLOR_RANGE_LIMITED)
            .setColorTransfer(C.COLOR_TRANSFER_ST2084)
            .build()
        val csd = listOf(byteArrayOf(0, 0, 0, 1, 0x42, 0x01))

        val p8 = Format.Builder()
            .setSampleMimeType(MimeTypes.VIDEO_DOLBY_VISION)
            .setCodecs("dvhe.08.06")
            .setWidth(3840)
            .setHeight(2160)
            .setColorInfo(colorInfo)
            .setInitializationData(csd)
            .build()
        val p7 = p8.buildUpon().setCodecs("dvhe.07.06").build()
        val p5 = p8.buildUpon().setCodecs("dvhe.05.06").build()
        val p9 = p8.buildUpon().setCodecs("dvav.09.01").build()
        val p10 = p8.buildUpon().setCodecs("dav1.10.01").build()
        val plainHevc = p8.buildUpon().setSampleMimeType(MimeTypes.VIDEO_H265).setCodecs("hvc1.2.4.L153.B0").build()

        // DV allowed returns exact same instance.
        assertSame(p8, DolbyVisionCompat.rewriteFormatForBaseLayer(p8, allowDolbyVision = true))

        // DV disallowed rewrites P7 and P8 to HEVC, keeping CSD, size, and colorInfo.
        for (input in listOf(p8, p7)) {
            val rewritten = DolbyVisionCompat.rewriteFormatForBaseLayer(input, allowDolbyVision = false)
            assertEquals(MimeTypes.VIDEO_H265, rewritten.sampleMimeType)
            assertEquals(3840, rewritten.width)
            assertEquals(2160, rewritten.height)
            assertEquals(colorInfo, rewritten.colorInfo)
            assertEquals(csd, rewritten.initializationData)
        }

        // P5, P9, P10, and plain HEVC are unchanged.
        assertSame(p5, DolbyVisionCompat.rewriteFormatForBaseLayer(p5, allowDolbyVision = false))
        assertSame(p9, DolbyVisionCompat.rewriteFormatForBaseLayer(p9, allowDolbyVision = false))
        assertSame(p10, DolbyVisionCompat.rewriteFormatForBaseLayer(p10, allowDolbyVision = false))
        assertSame(plainHevc, DolbyVisionCompat.rewriteFormatForBaseLayer(plainHevc, allowDolbyVision = false))
    }

    // ---- Matroska extractor dvcC/dvvC suppression (standard & fast-start) -----------------

    @Test
    fun matroskaExtractorsKeepPlainHevcForCompatibleDvWhenDisallowed() {
        val p81Mkv = buildHevcMkv(doviRecord(profile = 8, level = 6, rpu = true, el = false, bl = true, compatId = 1))
        val p7Mkv = buildHevcMkv(doviRecord(profile = 7, level = 6, rpu = true, el = true, bl = true, compatId = 6))
        val p5Mkv = buildHevcMkv(doviRecord(profile = 5, level = 6, rpu = true, el = false, bl = true, compatId = 0))
        val plainMkv = buildHevcMkv(doviBytes = null)

        for (create in matroskaExtractors) {
            // DV off: P8.1 and P7 come out as native HEVC; P5 stays video/dolby-vision.
            val p81Off = extractVideoFormat(create(false), p81Mkv)
            assertEquals(MimeTypes.VIDEO_H265, p81Off.sampleMimeType)
            assertTrue("hvcC initializationData preserved", p81Off.initializationData.isNotEmpty())

            val p7Off = extractVideoFormat(create(false), p7Mkv)
            assertEquals(MimeTypes.VIDEO_H265, p7Off.sampleMimeType)
            assertTrue("hvcC initializationData preserved", p7Off.initializationData.isNotEmpty())

            val p5Off = extractVideoFormat(create(false), p5Mkv)
            assertEquals(MimeTypes.VIDEO_DOLBY_VISION, p5Off.sampleMimeType)

            val plainOff = extractVideoFormat(create(false), plainMkv)
            assertEquals(MimeTypes.VIDEO_H265, plainOff.sampleMimeType)

            // DV on: P8.1 stays video/dolby-vision (dvhe.08.06).
            val p81On = extractVideoFormat(create(true), p81Mkv)
            assertEquals(MimeTypes.VIDEO_DOLBY_VISION, p81On.sampleMimeType)
            assertEquals("dvhe.08.06", p81On.codecs)
        }
    }

    @Test
    fun truncatedDoviRecordNeverAbortsExtractionOrPassesAsHevc() {
        registerAftmmVideoDecoders()
        val renderer = TestableVelvetVideoRenderer(context) { false }
        val selector = VelvetVideoCodecSelector(MediaCodecSelector.DEFAULT) { false }

        for (create in matroskaExtractors) {
            for (mappingType in listOf(DVCC, DVVC)) {
                for (size in 0..3) {
                    val case = "type=${mappingType.toString(16)} size=$size"
                    val record = doviRecord(profile = 8, level = 6, rpu = true, el = false, bl = true, compatId = 1)
                    val mkv = buildHevcMkv(record.copyOf(size), mappingType, withAudio = true)
                    for (allowDv in listOf(false, true)) {
                        val formats = extractFormats(create(allowDv), mkv)
                        assertEquals(
                            case,
                            listOf(MimeTypes.VIDEO_DOLBY_VISION, MimeTypes.AUDIO_AC3),
                            formats.map { it.sampleMimeType },
                        )
                        assertTrue(case, formats[0].initializationData.isNotEmpty())
                    }
                    val video = extractVideoFormat(create(false), mkv)
                    assertEquals(
                        case,
                        C.FORMAT_UNSUPPORTED_SUBTYPE,
                        RendererCapabilities.getFormatSupport(renderer.checkSupportsFormat(selector, video)),
                    )
                }
            }
        }
    }

    // ---- Media3 API 25 decoder selection & KEY_PROFILE sanitization -----------------------

    @Test
    fun matroskaDvWithoutVerifiedBaseLayerIsUnsupportedNotRewrittenToHevc() {
        registerAftmmVideoDecoders()
        val renderer = TestableVelvetVideoRenderer(context) { false }
        val selector = VelvetVideoCodecSelector(MediaCodecSelector.DEFAULT) { false }
        fun support(format: Format) =
            RendererCapabilities.getFormatSupport(renderer.checkSupportsFormat(selector, format))

        val unverified = mapOf(
            "P8 without a base layer" to
                doviRecord(profile = 8, level = 6, rpu = true, el = false, bl = false, compatId = 1),
            "P8 with unknown compat 0" to
                doviRecord(profile = 8, level = 6, rpu = true, el = false, bl = true, compatId = 0),
            "P8 with unknown compat 3" to
                doviRecord(profile = 8, level = 6, rpu = true, el = false, bl = true, compatId = 3),
            "P7 without a base layer" to
                doviRecord(profile = 7, level = 6, rpu = true, el = true, bl = false, compatId = 6),
            "P7 with unknown compat 1" to
                doviRecord(profile = 7, level = 6, rpu = true, el = true, bl = true, compatId = 1),
        )
        for (create in matroskaExtractors) {
            for ((case, record) in unverified) {
                val mkv = extractVideoFormat(create(false), buildHevcMkv(record))
                assertEquals(case, MimeTypes.VIDEO_DOLBY_VISION, mkv.sampleMimeType)
                for (container in listOf(MimeTypes.VIDEO_MATROSKA, MimeTypes.VIDEO_WEBM)) {
                    val format = mkv.buildUpon().setContainerMimeType(container).build()
                    assertSame(case, format, DolbyVisionCompat.rewriteFormatForBaseLayer(format, allowDolbyVision = false))
                    assertEquals(case, C.FORMAT_UNSUPPORTED_SUBTYPE, support(format))
                    assertTrue(case, renderer.decodersFor(selector, format).isEmpty())
                }
                // Other containers have no extraction seam and still rely on the profile rewrite.
                val mp4 = mkv.buildUpon().setContainerMimeType(MimeTypes.VIDEO_MP4).build()
                assertEquals(case, C.FORMAT_HANDLED, support(mp4))
            }
            // A verified base layer leaves the extractor as HEVC and stays playable.
            val p81 = doviRecord(profile = 8, level = 6, rpu = true, el = false, bl = true, compatId = 1)
            assertEquals(C.FORMAT_HANDLED, support(extractVideoFormat(create(false), buildHevcMkv(p81))))
        }
    }

    @Test
    fun keyProfileIsStrippedForBaseLayerDecodersButKeptForVendorDvAliases() {
        val renderer = TestableVelvetVideoRenderer(context) { true }
        val p8 = Format.Builder()
            .setSampleMimeType(MimeTypes.VIDEO_DOLBY_VISION)
            .setCodecs("dvhe.08.06")
            .setWidth(3840)
            .setHeight(2160)
            .build()

        for (mime in listOf(MimeTypes.VIDEO_H265, MimeTypes.VIDEO_H264, MimeTypes.VIDEO_AV1)) {
            assertFalse(mime, renderer.buildMediaFormat(p8, mime).containsKey(MediaFormat.KEY_PROFILE))
        }
        for (mime in listOf(MimeTypes.VIDEO_DOLBY_VISION, "video/hevcdv", "video/dv_hevc")) {
            val mediaFormat = renderer.buildMediaFormat(p8, mime)
            assertEquals(mime, mediaFormat.getString(MediaFormat.KEY_MIME))
            assertEquals(
                mime,
                CodecProfileLevel.DolbyVisionProfileDvheSt,
                mediaFormat.getInteger(MediaFormat.KEY_PROFILE),
            )
        }
    }

    @Test
    fun api25RendererSelectsMtkHevcWithoutDvKeyProfileWhenDvDisallowed() {
        registerAftmmVideoDecoders()

        var allowDv = false
        val renderer = TestableVelvetVideoRenderer(context) { allowDv }
        val selector = VelvetVideoCodecSelector(MediaCodecSelector.DEFAULT) { allowDv }

        val p8 = Format.Builder()
            .setSampleMimeType(MimeTypes.VIDEO_DOLBY_VISION)
            .setCodecs("dvhe.08.06")
            .setWidth(3840)
            .setHeight(2160)
            .build()
        val p7 = p8.buildUpon().setCodecs("dvhe.07.06").build()
        val p5 = p8.buildUpon().setCodecs("dvhe.05.06").build()

        // DV disallowed: P8 and P7 are handled via OMX.MTK.VIDEO.DECODER.HEVC; P5 is unsupported.
        assertEquals(
            C.FORMAT_HANDLED,
            RendererCapabilities.getFormatSupport(renderer.checkSupportsFormat(selector, p8)),
        )
        assertEquals(
            C.FORMAT_HANDLED,
            RendererCapabilities.getFormatSupport(renderer.checkSupportsFormat(selector, p7)),
        )
        assertEquals(
            C.FORMAT_UNSUPPORTED_SUBTYPE,
            RendererCapabilities.getFormatSupport(renderer.checkSupportsFormat(selector, p5)),
        )

        val rewrittenP8 = DolbyVisionCompat.rewriteFormatForBaseLayer(p8, allowDolbyVision = false)
        val hevcDecoders = selector.getDecoderInfos(rewrittenP8.sampleMimeType!!, false, false)
        assertEquals(listOf("OMX.MTK.VIDEO.DECODER.HEVC"), hevcDecoders.map { it.name })

        // Even if an un-rewritten video/dolby-vision Format reaches getMediaFormat with an HEVC
        // fallback decoder (e.g. P4/P9/P10), KEY_PROFILE must never carry a DV profile constant.
        val fallbackMediaFormat = renderer.buildMediaFormat(p8, MimeTypes.VIDEO_H265)
        assertEquals(MimeTypes.VIDEO_H265, fallbackMediaFormat.getString(MediaFormat.KEY_MIME))
        assertFalse(
            "HEVC fallback MediaFormat must not leak DV KEY_PROFILE on API 25",
            fallbackMediaFormat.containsKey(MediaFormat.KEY_PROFILE),
        )

        // Flip DV on: P8 selects OMX.MTK.VIDEO.DECODER.DVHE.STH and preserves DV KEY_PROFILE.
        allowDv = true
        val dvDecoders = MediaCodecUtil.getDecoderInfosSortedByFormatSupport(
            context,
            MediaCodecUtil.getDecoderInfosSoftMatch(selector, p8, false, false),
            p8,
        )
        assertEquals("OMX.MTK.VIDEO.DECODER.DVHE.STH", dvDecoders.first().name)
        val nativeDvMediaFormat = renderer.buildMediaFormat(p8, MimeTypes.VIDEO_DOLBY_VISION)
        assertEquals(
            CodecProfileLevel.DolbyVisionProfileDvheSt,
            nativeDvMediaFormat.getInteger(MediaFormat.KEY_PROFILE),
        )

        // Flip DV back off: canReuseCodec refuses reusing the active DV codec.
        allowDv = false
        val eval = renderer.checkCanReuseCodec(dvDecoders.first(), p8, p8)
        assertEquals(DecoderReuseEvaluation.REUSE_RESULT_NO, eval.result)
    }

    // ---- Unsupported-video detection ------------------------------------------------------

    @Test
    fun unsupportedVideoDetectorFlagsOnlyAllUnsupportedUnselectedVideoGroups() {
        val dvP5 = Format.Builder()
            .setSampleMimeType(MimeTypes.VIDEO_DOLBY_VISION)
            .setCodecs("dvhe.05.06")
            .build()
        val ac3 = Format.Builder().setSampleMimeType(MimeTypes.AUDIO_AC3).build()

        val unsupportedVideoOnly = Tracks(
            listOf(
                Tracks.Group(TrackGroup(dvP5), false, intArrayOf(C.FORMAT_UNSUPPORTED_SUBTYPE), booleanArrayOf(false)),
                Tracks.Group(TrackGroup(ac3), false, intArrayOf(C.FORMAT_HANDLED), booleanArrayOf(true)),
            ),
        )
        assertTrue(VelvetPlaybackController.hasOnlyUnsupportedVideoTracks(unsupportedVideoOnly))

        val selectedVideo = Tracks(
            listOf(
                Tracks.Group(TrackGroup(dvP5), false, intArrayOf(C.FORMAT_HANDLED), booleanArrayOf(true)),
            ),
        )
        assertFalse(VelvetPlaybackController.hasOnlyUnsupportedVideoTracks(selectedVideo))

        val exceedsCapabilities = Tracks(
            listOf(
                Tracks.Group(TrackGroup(dvP5), false, intArrayOf(C.FORMAT_EXCEEDS_CAPABILITIES), booleanArrayOf(false)),
            ),
        )
        assertFalse(VelvetPlaybackController.hasOnlyUnsupportedVideoTracks(exceedsCapabilities))

        val audioOnly = Tracks(
            listOf(
                Tracks.Group(TrackGroup(ac3), false, intArrayOf(C.FORMAT_HANDLED), booleanArrayOf(true)),
            ),
        )
        assertFalse(VelvetPlaybackController.hasOnlyUnsupportedVideoTracks(audioOnly))

        // Media3 drops AVI video with an unknown FourCC, leaving sound over a black screen.
        assertTrue(VelvetPlaybackController.hasOnlyUnsupportedVideoTracks(audioOnly, isAvi = true))
        assertTrue(VelvetPlaybackController.hasOnlyUnsupportedVideoTracks(unsupportedVideoOnly, isAvi = true))
        assertFalse(VelvetPlaybackController.hasOnlyUnsupportedVideoTracks(selectedVideo, isAvi = true))
        assertFalse(VelvetPlaybackController.hasOnlyUnsupportedVideoTracks(Tracks.EMPTY, isAvi = true))
    }

    @Test
    fun aviIsRecognizedByMimeTypeReleaseNameOrUrl() {
        fun isAvi(mime: String? = null, filename: String? = null, url: String? = null) =
            VelvetPlaybackController.isAvi(mime, filename, url)
        assertTrue(isAvi(mime = MimeTypes.VIDEO_AVI))
        assertTrue(isAvi(filename = "Movie.1999.DVDRip.AVI", url = "https://cdn.example/opaque"))
        assertTrue(isAvi(url = "http://brain/movie.avi?token=x.mkv"))
        assertFalse(isAvi(filename = "Movie.avi.mkv", url = "https://cdn.example/a?name=b.avi"))
        assertFalse(isAvi())
    }

    // ---- Per-item policy snapshot ---------------------------------------------------------

    @Test
    fun preparedItemKeepsItsDolbyVisionPolicyUntilTheNextPrepare() {
        registerAftmmVideoDecoders()
        val controller = VelvetPlaybackController(
            context = context,
            brainUrl = { "http://127.0.0.1:1" },
            audioOutput = AudioOutput.STEREO_PCM,
            videoSurface = android.view.SurfaceView(context),
            videoFrame = androidx.media3.ui.AspectRatioFrameLayout(context),
            subtitles = VelvetSubtitleView(context),
            listener = object : VelvetPlaybackController.Listener {
                override fun onPlaybackChanged() = Unit
                override fun onMediaClosing(
                    session: VelvetPlaybackController.Session,
                    positionSecs: Double,
                    durationSecs: Double,
                    ended: Boolean,
                    firstFrameRendered: Boolean,
                    continuing: Boolean,
                ) = Unit
                override fun onPlaybackError(mode: VelvetPlaybackController.Mode, message: String) = Unit
                override fun onTrailerFinished() = Unit
            },
            supportsDolbyVision = true,
        )
        fun play() = assertTrue(
            controller.playMedia(
                VelvetPlaybackController.Session("http://127.0.0.1:1/film.mkv", "Film", "", context = null),
                startPositionSecs = 0.0,
            ),
        )
        val p5 = Format.Builder()
            .setContainerMimeType(MimeTypes.VIDEO_MATROSKA)
            .setSampleMimeType(MimeTypes.VIDEO_DOLBY_VISION)
            .setCodecs("dvhe.05.06")
            .setWidth(3840)
            .setHeight(2160)
            .build()

        /** Whether the live player's own video renderer takes a Profile 5 MKV track. */
        fun activeItemDecodesDolbyVision(): Boolean {
            val player = VelvetPlaybackController::class.java.getDeclaredField("player")
                .apply { isAccessible = true }
                .get(controller) as ExoPlayer
            val video = (0 until player.rendererCount)
                .first { player.getRendererType(it) == C.TRACK_TYPE_VIDEO }
                .let { player.getRenderer(it) }
            return RendererCapabilities.getFormatSupport(video.capabilities.supportsFormat(p5)) == C.FORMAT_HANDLED
        }

        try {
            play()
            assertTrue(activeItemDecodesDolbyVision())
            assertNotEquals(SeamlessBinge.Blocker.VIDEO_POLICY_CHANGED, controller.adoptionBlocker())

            controller.setSupportsDolbyVision(false)
            assertFalse(controller.currentAllowDolbyVision)
            assertTrue("A mid-playback flip must not reach the active item", activeItemDecodesDolbyVision())
            assertEquals(SeamlessBinge.Blocker.VIDEO_POLICY_CHANGED, controller.adoptionBlocker())

            play()
            assertFalse("The next prepare uses the new policy", activeItemDecodesDolbyVision())
            assertNotEquals(SeamlessBinge.Blocker.VIDEO_POLICY_CHANGED, controller.adoptionBlocker())
        } finally {
            controller.shutdown()
        }
    }

    // ---- Effective profile parsing & Brain -> TV sync -------------------------------------

    @Test
    fun effectiveDolbyVisionParsingHandlesLegacyEmptyWrongDeviceAndLiveList() {
        assertNull(DeviceProfiles.parseEffectiveDolbyVision(JSONObject("{}"), "tv-1"))
        assertNull(
            DeviceProfiles.parseEffectiveDolbyVision(
                JSONObject().put("device_id", "other").put("supports_dolby_vision", false),
                "tv-1",
            ),
        )
        assertEquals(
            false,
            DeviceProfiles.parseEffectiveDolbyVision(
                JSONObject().put("device_id", "tv-1").put("supports_dolby_vision", false),
                "tv-1",
            ),
        )

        // Legacy device_list with no audience field still yields effective supports_dolby_vision.
        val deviceList = JSONObject()
            .put("type", "device_list")
            .put(
                "devices",
                org.json.JSONArray().put(
                    JSONObject()
                        .put("device_id", "tv-1")
                        .put("profile", JSONObject().put("device_id", "tv-1").put("supports_dolby_vision", false)),
                ),
            )
            .toString()
        fun policy(json: String, deviceId: String) = RemoteCommand.parseOwnDeviceRow(json, deviceId)?.dolbyVision
        assertEquals(Effective(false), policy(deviceList, "tv-1"))
        assertNull(policy(deviceList, "tv-2"))

        // A Brain that names the override is taken at its word, and null means there is none.
        for ((wire, value) in listOf(JSONObject.NULL to null, false to false, true to true)) {
            for (dv in listOf(true, false)) {
                assertEquals(Override(value), policy(deviceList("tv-1", dv, roomRev = 1, override = wire), "tv-1"))
                val reply = JSONObject().put("device_id", "tv-1").put("supports_dolby_vision", dv)
                    .put("dolby_vision_override", wire)
                assertEquals(Override(value), DeviceProfiles.parseDolbyVisionPolicy(reply, reply, "tv-1"))
                assertNull(DeviceProfiles.parseDolbyVisionPolicy(reply, reply, "tv-2"))
            }
        }
    }

    @Test
    fun brainClientAppliesHttpNarrowingAndLiveDeviceListWithoutPoisoningBaseProfile() {
        val brain = FakeBrain(registerDvReply = false)
        val server = brain.server

        val observedDv = CopyOnWriteArrayList<DolbyVisionPolicy>()
        val wsOpen = AtomicInteger(0)
        // Generic non-AFTMM device starting with base supportsDolbyVision = true.
        val baseProfile = DeviceProfiles.resolve(
            model = "Generic4K",
            device = "generic",
            deviceId = "tv-sync",
            probe = { CodecSupport(hevc = true, av1 = false, dolbyVision = true, hdr10 = true) },
        )
        assertTrue(baseProfile.supportsDolbyVision)

        val client = VelvetBrainClient(
            context.cacheDir,
            context.filesDir,
            baseProfile,
            object : VelvetBrainClient.Listener {
                override fun onHome(json: String, home: JSONObject, cached: Boolean) = Unit
                override fun onStatus(status: VelvetBrainClient.Status) = Unit
                override fun onPairing(info: JSONObject) = Unit
                override fun onDolbyVisionPolicy(policy: DolbyVisionPolicy) {
                    observedDv += policy
                }
                override fun onRemoteCommand(command: RemoteCommand) = Unit
                override fun onRemoteConnected() {
                    wsOpen.incrementAndGet()
                }
            },
        )

        fun await(condition: () -> Boolean) {
            val deadline = System.currentTimeMillis() + 15_000
            while (!condition()) {
                check(System.currentTimeMillis() < deadline) {
                    "Timed out; observedDv=$observedDv wsOpen=${wsOpen.get()}"
                }
                shadowOf(Looper.getMainLooper()).idle()
                Thread.sleep(20)
            }
            shadowOf(Looper.getMainLooper()).idle()
        }

        try {
            // HTTP /devices/register returns supports_dolby_vision=false -> narrows to false.
            client.start(server.url("/").toString().trimEnd('/'))
            await { wsOpen.get() == 1 && observedDv.contains(Effective(false)) }
            assertEquals(listOf(Effective(false)), observedDv.toList())
            assertTrue("Base profile registered to Brain must stay hardware truth", brain.registerPayloads.first().getBoolean("supports_dolby_vision"))

            // Repeated device_list with supports_dolby_vision=false is deduplicated (no extra callback).
            val socket = brain.sockets.first()
            socket.send(deviceList("tv-sync", dv = false, roomRev = 4, online = false))
            socket.send(deviceRegistered("tv-sync", roomRev = 5))
            socket.send(deviceList("tv-sync", dv = false, roomRev = 5))
            repeat(5) {
                shadowOf(Looper.getMainLooper()).idle()
                Thread.sleep(15)
            }
            assertEquals(listOf(Effective(false)), observedDv.toList())

            // Live device_list widening back to true applies immediately (even with legacy viewer).
            socket.send(deviceList("tv-sync", dv = true, roomRev = 6, screen = "home"))
            await { observedDv.size == 2 }
            assertEquals(listOf(Effective(false), Effective(true)), observedDv.toList())

            // Switching to a different Brain resets effective DV back to null (local base).
            val second = MockWebServer().apply {
                dispatcher = server.dispatcher
                start()
            }
            try {
                brain.registerDvReply = true // HTTP register true must not emit spurious change when switching
                client.start(second.url("/").toString().trimEnd('/'))
                await { observedDv.size >= 3 }
                assertEquals(Override(null), observedDv[2])
            } finally {
                runCatching { second.shutdown() }
            }
        } finally {
            client.shutdown()
            brain.close()
        }
    }

    @Test
    fun staleDeviceListBeforeRegistrationCannotReenableDolbyVisionOnAftmm() =
        staleDeviceListCannotReenableDolbyVision(namesOverride = false)

    @Test
    fun staleDeviceListNamingAnOverrideCannotReenableDolbyVisionOnAftmm() =
        staleDeviceListCannotReenableDolbyVision(namesOverride = true)

    private fun staleDeviceListCannotReenableDolbyVision(namesOverride: Boolean) {
        val on = if (namesOverride) Override(true) else Effective(true)
        val notOn = if (namesOverride) Override(null) else Effective(false)
        val overrideOn: Any? = if (namesOverride) true else null
        val noOverride: Any? = if (namesOverride) JSONObject.NULL else null
        // Brain still holds the pre-upgrade profile (DV on) of a lingering old socket that never
        // reported a state.
        val brain = FakeBrain(registerDvReply = true, registerOverrideReply = overrideOn)
        brain.onSocketOpen = { it.send(deviceList("tv-aftmm", dv = true, roomRev = 7, override = overrideOn)) }
        val profile = DeviceProfiles.resolve(
            model = "AFTMM",
            device = "mantis",
            deviceId = "tv-aftmm",
            probe = { CodecSupport(hevc = true, av1 = false, dolbyVision = true, hdr10 = true) },
        )
        assertFalse(profile.supportsDolbyVision)

        val events = CopyOnWriteArrayList<Any?>()
        val client = VelvetBrainClient(
            context.cacheDir,
            context.filesDir,
            profile,
            object : VelvetBrainClient.Listener {
                override fun onHome(json: String, home: JSONObject, cached: Boolean) = Unit
                override fun onStatus(status: VelvetBrainClient.Status) = Unit
                override fun onPairing(info: JSONObject) = Unit
                override fun onDolbyVisionPolicy(policy: DolbyVisionPolicy) {
                    events += policy
                }
                override fun onRemoteCommand(command: RemoteCommand) {
                    if (command is RemoteCommand.WrestlingPrefs) events += command
                }
                override fun onRemoteConnected() = Unit
            },
        )

        fun awaitEvents(vararg expected: Any?) {
            val deadline = System.currentTimeMillis() + 15_000
            while (events.size < expected.size && System.currentTimeMillis() < deadline) {
                shadowOf(Looper.getMainLooper()).idle()
                Thread.sleep(20)
            }
            assertEquals(expected.toList(), events.toList())
        }

        try {
            client.start(brain.server.url("/").toString().trimEnd('/'))
            val deadline = System.currentTimeMillis() + 15_000
            while (brain.socketRegistrations.get() == 0 && System.currentTimeMillis() < deadline) {
                shadowOf(Looper.getMainLooper()).idle()
                Thread.sleep(20)
            }
            assertEquals(1, brain.socketRegistrations.get())
            val socket = brain.sockets.single()

            // Each wrestling frame marks the end of the lists sent before it.
            val expected = mutableListOf<Any?>()
            fun fence() {
                val rev = expected.size + 1L
                socket.send("""{"type":"wrestling_prefs","enabled":true,"rev":$rev}""")
                expected += RemoteCommand.WrestlingPrefs(enabled = true, rev = rev)
                awaitEvents(*expected.toTypedArray())
            }

            // Broadcasts Brain queued before it processed the registration: another TV's update,
            // then an audience change, which moves the old socket's still stateless row to a new
            // revision. Neither is this socket's registration.
            socket.send(deviceList("tv-aftmm", dv = true, roomRev = 7, override = overrideOn))
            socket.send(deviceList("tv-aftmm", dv = true, roomRev = 8, override = overrideOn))
            fence()

            // The registration, then a list built before it but delivered after.
            socket.send(deviceRegistered("tv-aftmm", roomRev = 9))
            socket.send(deviceList("tv-aftmm", dv = false, roomRev = 9, override = noOverride))
            expected += notOn
            socket.send(deviceList("tv-aftmm", dv = true, roomRev = 8, override = overrideOn))
            fence()

            // An explicit Brain override for this TV keeps the registration's revision.
            socket.send(deviceList("tv-aftmm", dv = true, roomRev = 9, override = overrideOn))
            expected += on
            fence()
        } finally {
            client.shutdown()
            brain.close()
        }
    }

    @Test
    fun registrationWatchTrustsRowsOnlyFromTheAcknowledgedRevision() {
        fun row(dv: Boolean, roomRev: Long) = OwnDeviceRow(Effective(dv), roomRev)

        RegistrationWatch().run {
            // Before the acknowledgement no revision turns Dolby Vision on, but any may turn it off.
            for (rev in 5L..7L) assertNull(dolbyVisionFrom(row(true, rev)))
            assertEquals(Effective(false), dolbyVisionFrom(row(false, 5)))

            // A named override works the same, and lifting one may turn Dolby Vision back on.
            for (value in listOf(true, null)) assertNull(dolbyVisionFrom(OwnDeviceRow(Override(value), 5)))
            assertEquals(Override(false), dolbyVisionFrom(OwnDeviceRow(Override(false), 5)))

            acknowledge(8)
            for (value in listOf(true, false, null)) {
                assertNull(dolbyVisionFrom(OwnDeviceRow(Override(value), 7)))
                assertEquals(Override(value), dolbyVisionFrom(OwnDeviceRow(Override(value), 8)))
            }
            for (dv in listOf(true, false)) {
                assertNull("An older list is stale either way", dolbyVisionFrom(row(dv, 7)))
                assertEquals(Effective(dv), dolbyVisionFrom(row(dv, 8)))
                assertEquals(Effective(dv), dolbyVisionFrom(row(dv, 9)))
            }
            assertNull("Not listed", dolbyVisionFrom(OwnDeviceRow()))

            // Registering again on the same socket moves the floor.
            acknowledge(10)
            assertNull(dolbyVisionFrom(row(true, 9)))
            assertEquals(Effective(true), dolbyVisionFrom(row(true, 10)))
        }

        val ack = deviceRegistered("tv", roomRev = 4)
        assertEquals(4L, RemoteCommand.parseRegisteredRoomRev(ack, "tv"))
        assertNull(RemoteCommand.parseRegisteredRoomRev(ack, "other"))
        assertNull(RemoteCommand.parseRegisteredRoomRev(deviceList("tv", dv = true, roomRev = 4), "tv"))
        assertNull(RemoteCommand.parseRegisteredRoomRev("""{"type":"device_registered","device_id":"tv"}""", "tv"))
        assertNull("Not a command", RemoteCommand.parse(ack, "tv"))
    }

    @Test
    fun mainActivityAppliesEffectiveDolbyVisionOverrideWithoutMutatingBaseProfile() {
        ShadowBuild.setModel("AFTMM")
        ShadowBuild.setDevice("mantis")
        val controller = Robolectric.buildActivity(MainActivity::class.java).create()
        try {
            val activity = controller.get()
            assertFalse(activity.currentProfile.supportsDolbyVision)
            assertFalse(activity.currentEffectiveDolbyVision)

            // Live Brain override turns DV on (escape hatch), base profile stays false.
            activity.onDolbyVisionPolicy(Effective(true))
            assertTrue(activity.currentEffectiveDolbyVision)
            assertFalse(activity.currentProfile.supportsDolbyVision)

            // Resetting back to null restores local base (false on AFTMM).
            activity.onDolbyVisionPolicy(Override(null))
            assertFalse(activity.currentEffectiveDolbyVision)
            assertFalse(activity.currentProfile.supportsDolbyVision)
        } finally {
            controller.destroy()
        }
    }

    // ---- Live display changes and the player's decoder gate -------------------------------

    private val hdr10 = Display.HdrCapabilities.HDR_TYPE_HDR10
    private val dv = Display.HdrCapabilities.HDR_TYPE_DOLBY_VISION

    private fun attachDisplay(vararg hdrTypes: Int) {
        val display = context.getSystemService(DisplayManager::class.java).getDisplay(Display.DEFAULT_DISPLAY)
        shadowOf(display).setDisplayHdrCapabilities(display.displayId, 1000f, 500f, 0f, *hdrTypes)
    }

    private fun useDevice(model: String, device: String) {
        ShadowBuild.setModel(model)
        ShadowBuild.setDevice(device)
        val decoders = CodecSupport(hevc = true, av1 = false, dolbyVision = true, hdr10 = false)
        context.getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE).edit()
            .putString("codec_cache_fingerprint", Build.FINGERPRINT)
            .putInt("codec_cache_mask", DeviceProfiles.encodeCodecSupport(decoders))
            .commit()
    }

    private fun settleHotplug() =
        shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(MainActivity.AUDIO_ROUTE_DEBOUNCE_MS + 300))

    /** Runs [test] on a started activity pointed at [brainUrl], unreachable by default. */
    private fun withStartedActivity(
        brainUrl: String = "http://127.0.0.1:1",
        test: (ActivityController<MainActivity>) -> Unit,
    ) {
        val savedBrainUrl = MainActivity.defaultBrainUrl
        MainActivity.defaultBrainUrl = { brainUrl }
        val controller = Robolectric.buildActivity(MainActivity::class.java).create().start().resume()
        try {
            test(controller)
        } finally {
            controller.pause().stop().destroy()
            MainActivity.defaultBrainUrl = savedBrainUrl
        }
    }

    private fun awaitMain(what: String, condition: () -> Boolean) {
        val deadline = System.currentTimeMillis() + 15_000
        while (!condition()) {
            check(System.currentTimeMillis() < deadline) { "Timed out waiting for $what" }
            shadowOf(Looper.getMainLooper()).idle()
            Thread.sleep(20)
        }
    }

    private fun assertDv(activity: MainActivity, registered: Boolean, player: Boolean) {
        assertEquals("registered", registered, activity.currentProfile.supportsDolbyVision)
        assertEquals("player", player, activity.currentPlayerDolbyVision)
    }

    @Test
    @Config(sdk = [25, 34])
    fun displayChangesReRegisterTheProfileLiveAndOnTheNextStart() {
        useDevice("Chromecast", "sabrina")
        attachDisplay()
        val brain = FakeBrain(registerDvReply = null)
        try {
            withStartedActivity(brain.server.url("/").toString().trimEnd('/')) { controller ->
                val activity = controller.get()
                val audioOutput = activity.currentProfile.audioOutput
                fun assertRegistered(hdr10: Boolean, dv: Boolean) {
                    awaitMain("registration hdr10=$hdr10 dv=$dv") {
                        brain.registerPayloads.lastOrNull()?.let {
                            it.getBoolean("supports_hdr10") == hdr10 && it.getBoolean("supports_dolby_vision") == dv
                        } == true
                    }
                    assertEquals(hdr10, activity.currentProfile.supportsHdr10)
                    assertEquals(dv, activity.currentProfile.supportsDolbyVision)
                    assertEquals(audioOutput, activity.currentProfile.audioOutput)
                }
                awaitMain("socket registration") { brain.socketRegistrations.get() == 1 }
                assertRegistered(hdr10 = false, dv = false)

                // The TV wakes after Velvet started. Nothing about audio changes.
                attachDisplay(hdr10, dv)
                settleHotplug()
                assertRegistered(hdr10 = true, dv = true)
                awaitMain("socket re-registration") { brain.socketRegistrations.get() == 2 }

                // A change that leaves the profile alone registers nothing.
                val registrations = brain.registerPayloads.size
                attachDisplay(dv, hdr10)
                settleHotplug()
                assertEquals(registrations, brain.registerPayloads.size)

                // Moved to an SDR TV while stopped: the first registration after it is right.
                controller.pause().stop()
                attachDisplay()
                settleHotplug()
                assertTrue("a stopped activity must not react", activity.currentProfile.supportsDolbyVision)
                controller.start().resume()
                assertFalse(activity.currentProfile.supportsDolbyVision)
                awaitMain("reconnect") { brain.registerPayloads.size > registrations }
                assertFalse(brain.registerPayloads[registrations].getBoolean("supports_dolby_vision"))
            }
        } finally {
            brain.close()
        }
    }

    @Test
    @Config(sdk = [25, 34])
    fun displayChangeWaitsForPlaybackToEnd() {
        useDevice("Chromecast", "sabrina")
        attachDisplay()
        withStartedActivity { controller ->
            val activity = controller.get()
            activity.onEngineCommand(
                """{"cmd":"play_stream","url":"http://127.0.0.1:1/video.mkv","title":"Test","badge":"4K"}""",
            )
            assertEquals(VelvetPlaybackController.Mode.MEDIA, activity.playbackMode)
            attachDisplay(hdr10, dv)
            settleHotplug()
            assertEquals(VelvetPlaybackController.Mode.MEDIA, activity.playbackMode)
            assertFalse("deferred while playing", activity.currentProfile.supportsDolbyVision)

            activity.onEngineCommand("""{"cmd":"stop"}""")
            shadowOf(Looper.getMainLooper()).idle()
            assertFalse("the display gets time to settle", activity.currentProfile.supportsDolbyVision)
            settleHotplug()
            assertTrue(activity.currentProfile.supportsHdr10)
            assertTrue(activity.currentProfile.supportsDolbyVision)
        }
    }

    @Test
    fun displayListenerLivesOnlyWhileStarted() {
        fun velvetListeners(): Int {
            val global = ReflectionHelpers.callStaticMethod<Any>(
                Class.forName("android.hardware.display.DisplayManagerGlobal"), "getInstance",
            )
            return ReflectionHelpers.getField<List<Any>>(global, "mDisplayListeners").count {
                ReflectionHelpers.getField<Any>(it, "mListener").javaClass.name.startsWith("tv.getvelvet.")
            }
        }
        val controller = Robolectric.buildActivity(MainActivity::class.java).create()
        assertEquals(0, velvetListeners())
        controller.start().resume()
        assertEquals(1, velvetListeners())
        controller.pause().stop()
        assertEquals(0, velvetListeners())
        controller.start().resume()
        assertEquals(1, velvetListeners())
        controller.pause().stop().destroy()
        assertEquals(0, velvetListeners())
    }

    @Test
    fun aftmmStaysDolbyVisionOffOnADolbyVisionDisplayUnlessBrainOverrides() {
        useDevice("AFTMM", "mantis")
        attachDisplay(hdr10, dv)
        withStartedActivity { controller ->
            val activity = controller.get()
            assertTrue(activity.currentProfile.supportsHdr10)
            assertDv(activity, registered = false, player = false)
            activity.onDolbyVisionPolicy(Effective(false)) // Brain echoing the base
            assertDv(activity, registered = false, player = false)
            activity.onDolbyVisionPolicy(Effective(true))
            assertDv(activity, registered = false, player = true)
            activity.onDolbyVisionPolicy(Effective(false))
            assertDv(activity, registered = false, player = false)
        }
    }

    @Test
    fun hdr10DisplayHidesDolbyVisionFromBrainButKeepsTheDecoderForManualProfile5() {
        for ((model, device) in listOf("Chromecast" to "sabrina", "Generic4K" to "generic")) {
            useDevice(model, device)
            attachDisplay(hdr10)
            withStartedActivity { controller ->
                val activity = controller.get()
                assertTrue(activity.currentProfile.supportsHdr10)
                assertDv(activity, registered = false, player = true)
                activity.onDolbyVisionPolicy(Effective(false)) // Brain echoing the base is no override
                assertDv(activity, registered = false, player = true)
                assertFalse(activity.currentEffectiveDolbyVision)

                attachDisplay(hdr10, dv)
                settleHotplug()
                assertDv(activity, registered = true, player = true)
                activity.onDolbyVisionPolicy(Effective(false))
                assertDv(activity, registered = true, player = false)
            }
        }
    }

    @Test
    fun profileRebuiltWithoutABrainReconcilesDolbyVisionAtOnce() {
        useDevice("Generic4K", "generic")
        attachDisplay(hdr10, dv)
        withStartedActivity { controller ->
            val activity = controller.get()
            fun rebuildFromSettings() =
                activity.onEngineCommand("""{"cmd":"set_playback_settings","audio_output":"stereo_pcm"}""")
            assertDv(activity, registered = true, player = true)

            // No override: ranking follows the display, the player keeps its decoder.
            attachDisplay(hdr10)
            rebuildFromSettings()
            assertFalse(activity.currentEffectiveDolbyVision)
            assertDv(activity, registered = false, player = true)
            attachDisplay(hdr10, dv)
            rebuildFromSettings()
            assertTrue(activity.currentEffectiveDolbyVision)
            assertDv(activity, registered = true, player = true)

            // An explicit override survives rebuilds, and the echo it turns into on an HDR10 display.
            activity.onDolbyVisionPolicy(Effective(false))
            attachDisplay(hdr10)
            rebuildFromSettings()
            assertDv(activity, registered = false, player = false)
            activity.onDolbyVisionPolicy(Effective(false))
            attachDisplay(hdr10, dv)
            rebuildFromSettings()
            assertFalse(activity.currentEffectiveDolbyVision)
            assertDv(activity, registered = true, player = false)

            // Lifting it on the Brain restores the decoder.
            activity.onDolbyVisionPolicy(Effective(true))
            assertTrue(activity.currentEffectiveDolbyVision)
            assertDv(activity, registered = true, player = true)
        }
    }

    @Test
    fun brainOverrideHiddenByAnHdr10DisplayAppliesOnceTheDisplayTakesDolbyVision() {
        useDevice("Generic4K", "generic")
        attachDisplay(hdr10)
        val brain = FakeBrain(registerDvReply = false)
        try {
            withStartedActivity(brain.server.url("/").toString().trimEnd('/')) { controller ->
                val activity = controller.get()
                val deviceId = activity.currentProfile.deviceId
                awaitMain("socket registration") { brain.socketRegistrations.get() == 1 }
                assertDv(activity, registered = false, player = true)

                // The Brain says "off" as before, but now that contradicts what this TV registered.
                attachDisplay(hdr10, dv)
                settleHotplug()
                awaitMain("re-registration") { brain.socketRegistrations.get() == 2 }
                val socket = brain.sockets.single()
                socket.send(deviceRegistered(deviceId, roomRev = 2))
                socket.send(deviceList(deviceId, dv = false, roomRev = 2))
                awaitMain("override") { !activity.currentPlayerDolbyVision }
                assertDv(activity, registered = true, player = false)
            }
        } finally {
            brain.close()
        }
    }

    @Test
    fun brainOverrideMatchingAnHdr10BaseStillClosesTheDecoder() {
        useDevice("Generic4K", "generic")
        attachDisplay(hdr10)
        // Cold launch: the override was saved on the Brain before this TV started.
        val brain = FakeBrain(registerDvReply = null, registerOverrideReply = false)
        try {
            withStartedActivity(brain.server.url("/").toString().trimEnd('/')) { controller ->
                val activity = controller.get()
                val deviceId = activity.currentProfile.deviceId
                awaitMain("override from /register") { !activity.currentPlayerDolbyVision }
                assertDv(activity, registered = false, player = false)
                awaitMain("socket registration") { brain.socketRegistrations.get() == 1 }
                val socket = brain.sockets.single()
                fun list(override: Any?) =
                    socket.send(deviceList(deviceId, dv = false, roomRev = 2, override = override))

                socket.send(deviceRegistered(deviceId, roomRev = 2))
                list(JSONObject.NULL)
                awaitMain("override cleared") { activity.currentPlayerDolbyVision }
                assertDv(activity, registered = false, player = true)

                list(false)
                awaitMain("override set live") { !activity.currentPlayerDolbyVision }
                assertDv(activity, registered = false, player = false)
            }
        } finally {
            brain.close()
        }
    }

    @Test
    fun resetSettingsRefreshesTheDecoderGateAndKeepsTheBrainOverride() {
        useDevice("Generic4K", "generic") // caches a Dolby Vision decoder this box does not have
        attachDisplay(hdr10)
        withStartedActivity { controller ->
            val activity = controller.get()
            fun reset() = activity.onEngineCommand("""{"cmd":"reset_settings"}""")
            assertDv(activity, registered = false, player = true)
            reset()
            assertDv(activity, registered = false, player = false)

            activity.onDolbyVisionPolicy(Override(true))
            reset()
            assertDv(activity, registered = false, player = true)

            // The other way round: the decoder appears while an override holds it closed.
            activity.onDolbyVisionPolicy(Override(false))
            resetCodecs() // the platform keeps the list it read first
            registerAftmmVideoDecoders()
            reset()
            assertDv(activity, registered = false, player = false)
            activity.onDolbyVisionPolicy(Override(null))
            assertDv(activity, registered = false, player = true)
        }
    }

    // ---- Helpers --------------------------------------------------------------------------

    /** The standard and fast-start Matroska extractors, each given a fixed DV policy. */
    private val matroskaExtractors: List<(allowDv: Boolean) -> Extractor> = listOf(
        { allowDv ->
            BoundedDtsMatroskaExtractor(
                SubtitleParser.Factory.UNSUPPORTED,
                allowDolbyVision = { allowDv },
            )
        },
        { allowDv ->
            FastStartMatroskaExtractor(
                SubtitleParser.Factory.UNSUPPORTED,
                allowDolbyVision = { allowDv },
            ) { durUs, firstClusterOff ->
                DeferredCuesSeekMap(durUs, firstClusterOff)
            }
        },
    )

    /**
     * A `device_list` frame as Brain serializes it: `now_playing` null, absent `screen` omitted.
     * [override] null leaves `dolby_vision_override` out, as older Brains do.
     */
    private fun deviceList(
        deviceId: String,
        dv: Boolean,
        roomRev: Long,
        online: Boolean = true,
        screen: String? = null,
        override: Any? = null,
    ): String {
        val row = JSONObject()
            .put("device_id", deviceId)
            .put("online", online)
            .put("now_playing", JSONObject.NULL)
            .put("room_rev", roomRev)
            .put("profile", JSONObject().put("device_id", deviceId).put("supports_dolby_vision", dv))
        if (screen != null) row.put("screen", screen)
        if (override != null) row.put("dolby_vision_override", override)
        return JSONObject().put("type", "device_list").put("devices", org.json.JSONArray().put(row)).toString()
    }

    /** Brain's acknowledgement of this socket's own `register_device`. */
    private fun deviceRegistered(deviceId: String, roomRev: Long): String =
        JSONObject().put("type", "device_registered").put("device_id", deviceId).put("room_rev", roomRev).toString()

    /** The endpoints a TV needs to reach `/ws/remote`; tests script the socket's frames. */
    private class FakeBrain(
        /** The effective Dolby Vision policy `/register` answers with; null echoes the TV's own. */
        @Volatile var registerDvReply: Boolean?,
        /** `/register`'s `dolby_vision_override`; null omits it, as older Brains do. */
        private val registerOverrideReply: Any? = null,
    ) {
        private val identity = TestBrainIdentity()
        val sockets = CopyOnWriteArrayList<WebSocket>()
        val registerPayloads = CopyOnWriteArrayList<JSONObject>()
        val socketRegistrations = AtomicInteger(0)

        @Volatile var onSocketOpen: (WebSocket) -> Unit = {}

        val server = MockWebServer().apply {
            dispatcher = object : Dispatcher() {
                override fun dispatch(request: RecordedRequest): MockResponse =
                    when (request.requestUrl?.encodedPath.orEmpty()) {
                        "/api/v1/identity/challenge" ->
                            identity.challenge(request.body.readUtf8(), requireAuth = false)
                        "/api/v1/devices/register" -> {
                            val raw = request.body.readUtf8()
                            registerPayloads += JSONObject(raw)
                            val reply = JSONObject(raw)
                            registerDvReply?.let { reply.put("supports_dolby_vision", it) }
                            registerOverrideReply?.let { reply.put("dolby_vision_override", it) }
                            MockResponse().setBody(reply.toString())
                        }
                        "/api/v1/home" -> MockResponse().setBody("""{"brain_name":"B","rails":[]}""")
                        "/api/v1/pairing" ->
                            MockResponse().setBody("""{"pair_code":"123456","remote_url":"http://x"}""")
                        "/ws/remote" -> MockResponse().withWebSocketUpgrade(socketListener)
                        else -> MockResponse().setResponseCode(404)
                    }
            }
        }

        private val socketListener = object : WebSocketListener() {
            override fun onOpen(webSocket: WebSocket, response: Response) {
                sockets += webSocket
                onSocketOpen(webSocket)
            }

            override fun onMessage(webSocket: WebSocket, text: String) {
                if (JSONObject(text).optString("type") == "register_device") socketRegistrations.incrementAndGet()
            }

            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                webSocket.close(1000, null)
            }
        }

        init {
            server.start()
        }

        fun close() {
            sockets.forEach { it.close(1000, null) }
            runCatching { server.shutdown() }
        }
    }

    private fun registerAftmmVideoDecoders() {
        fun addVideoDecoder(name: String, mime: String, profileLevels: List<CodecProfileLevel>) {
            val caps = MediaCodecInfoBuilder.CodecCapabilitiesBuilder.newBuilder()
                .setMediaFormat(
                    MediaFormat().apply {
                        setString(MediaFormat.KEY_MIME, mime)
                        setString("size-range", "64x64-3840x2160")
                    },
                )
                .setColorFormats(intArrayOf(CodecCapabilities.COLOR_FormatYUV420Flexible))
                .setProfileLevels(profileLevels.toTypedArray())
                .build()
            ShadowMediaCodecList.addCodec(
                MediaCodecInfoBuilder.newBuilder()
                    .setName(name)
                    .setCapabilities(caps)
                    .build(),
            )
        }

        fun pl(profile: Int, level: Int) = CodecProfileLevel().apply {
            this.profile = profile
            this.level = level
        }

        addVideoDecoder(
            "OMX.MTK.VIDEO.DECODER.DVHE.STN",
            MimeTypes.VIDEO_DOLBY_VISION,
            listOf(pl(CodecProfileLevel.DolbyVisionProfileDvheStn, CodecProfileLevel.DolbyVisionLevelUhd60)),
        )
        addVideoDecoder(
            "OMX.MTK.VIDEO.DECODER.DVHE.STH",
            MimeTypes.VIDEO_DOLBY_VISION,
            listOf(pl(CodecProfileLevel.DolbyVisionProfileDvheSt, CodecProfileLevel.DolbyVisionLevelUhd60)),
        )
        addVideoDecoder(
            "OMX.MTK.VIDEO.DECODER.HEVC",
            MimeTypes.VIDEO_H265,
            listOf(pl(CodecProfileLevel.HEVCProfileMain10, CodecProfileLevel.HEVCMainTierLevel51)),
        )
        MediaCodecUtil.clearDecoderInfoCache()
    }

    private class TestableVelvetVideoRenderer(
        context: Context,
        allowDolbyVision: () -> Boolean,
    ) : VelvetVideoRenderer(
        Builder(context)
            .setCodecAdapterFactory(MediaCodecAdapter.Factory.getDefault(context))
            .setMediaCodecSelector(VelvetVideoCodecSelector(MediaCodecSelector.DEFAULT, allowDolbyVision))
            .setAllowedJoiningTimeMs(5_000L)
            .setEnableDecoderFallback(true)
            .setEventHandler(Handler(Looper.getMainLooper()))
            .setEventListener(object : VideoRendererEventListener {}),
        allowDolbyVision,
    ) {
        fun checkSupportsFormat(selector: MediaCodecSelector, format: Format): Int =
            supportsFormat(selector, format)

        fun decodersFor(selector: MediaCodecSelector, format: Format): List<MediaCodecInfo> =
            getDecoderInfos(selector, format, /* requiresSecureDecoder = */ false)

        fun buildMediaFormat(format: Format, codecMimeType: String): MediaFormat =
            getMediaFormat(
                format,
                codecMimeType,
                CodecMaxValues(3840, 2160, 0),
                /* codecOperatingRate = */ -1f,
                /* deviceNeedsNoPostProcessWorkaround = */ false,
                /* tunnelingAudioSessionId = */ 0,
            )

        fun checkCanReuseCodec(
            codecInfo: MediaCodecInfo,
            oldFormat: Format,
            newFormat: Format,
        ): DecoderReuseEvaluation = canReuseCodec(codecInfo, oldFormat, newFormat)
    }

    private fun doviRecord(
        profile: Int,
        level: Int,
        rpu: Boolean,
        el: Boolean,
        bl: Boolean,
        compatId: Int,
    ): ByteArray {
        val out = ByteArray(24)
        out[0] = 1 // dv_version_major
        out[1] = 0 // dv_version_minor
        out[2] = (((profile and 0x7F) shl 1) or ((level ushr 5) and 0x01)).toByte()
        out[3] = (
            ((level and 0x1F) shl 3) or
                (if (rpu) 0x04 else 0) or
                (if (el) 0x02 else 0) or
                (if (bl) 0x01 else 0)
            ).toByte()
        out[4] = ((compatId and 0x0F) shl 4).toByte()
        return out
    }

    /**
     * Minimal valid Matroska segment with one HEVC video track, an optional `dvcC`/`dvvC` mapping
     * and, with [withAudio], a second AC-3 track.
     */
    private fun buildHevcMkv(
        doviBytes: ByteArray?,
        mappingType: Long = DVCC,
        withAudio: Boolean = false,
    ): ByteArray {
        val ebmlHeader = elem(
            byteArrayOf(0x1A, 0x45, 0xDF.toByte(), 0xA3.toByte()),
            elem(byteArrayOf(0x42, 0x82.toByte()), "matroska".toByteArray()),
        )
        val info = elem(
            byteArrayOf(0x15, 0x49, 0xA9.toByte(), 0x66),
            elem(byteArrayOf(0x2A, 0xD7.toByte(), 0xB1.toByte()), uintBytes(1_000_000L)) +
                elem(byteArrayOf(0x44, 0x89.toByte()), ByteBuffer.allocate(4).putFloat(1_000f).array()),
        )
        val video = elem(
            byteArrayOf(0xE0.toByte()),
            elem(byteArrayOf(0xB0.toByte()), uintBytes(3840)) +
                elem(byteArrayOf(0xBA.toByte()), uintBytes(2160)),
        )
        val blockAdditions = if (doviBytes != null) {
            elem(
                byteArrayOf(0x41, 0xE4.toByte()), // BlockAdditionMapping
                elem(byteArrayOf(0x41, 0xE7.toByte()), uintBytes(mappingType)) +
                    elem(byteArrayOf(0x41, 0xED.toByte()), doviBytes),
            )
        } else {
            ByteArray(0)
        }
        val trackEntry = elem(
            byteArrayOf(0xAE.toByte()),
            elem(byteArrayOf(0xD7.toByte()), uintBytes(1)) +
                elem(byteArrayOf(0x83.toByte()), uintBytes(1)) + // video
                elem(byteArrayOf(0x86.toByte()), "V_MPEGH/ISO/HEVC".toByteArray()) +
                elem(byteArrayOf(0x63, 0xA2.toByte()), minimalHvcc()) +
                video +
                blockAdditions,
        )
        val audioEntry = if (withAudio) {
            elem(
                byteArrayOf(0xAE.toByte()),
                elem(byteArrayOf(0xD7.toByte()), uintBytes(2)) +
                    elem(byteArrayOf(0x83.toByte()), uintBytes(2)) + // audio
                    elem(byteArrayOf(0x86.toByte()), "A_AC3".toByteArray()),
            )
        } else {
            ByteArray(0)
        }
        val tracks = elem(byteArrayOf(0x16, 0x54, 0xAE.toByte(), 0x6B), trackEntry + audioEntry)
        val simpleBlock = elem(
            byteArrayOf(0xA3.toByte()),
            byteArrayOf(0x81.toByte(), 0x00, 0x00, 0x80.toByte(), 0x00, 0x00, 0x00, 0x01, 0x26),
        )
        val cluster = elem(
            byteArrayOf(0x1F, 0x43, 0xB6.toByte(), 0x75),
            elem(byteArrayOf(0xE7.toByte()), uintBytes(0)) + simpleBlock,
        )
        val segment = elem(byteArrayOf(0x18, 0x53, 0x80.toByte(), 0x67), info + tracks + cluster)
        return ebmlHeader + segment
    }

    /** Minimal valid `hvcC` box with one PPS NALU array so `HevcConfig.parse` emits non-empty CSD. */
    private fun minimalHvcc(): ByteArray {
        val header = ByteArray(23).apply {
            this[0] = 1 // configurationVersion
            this[21] = 0xFF.toByte() // lengthSizeMinusOne = 3 (4-byte NAL lengths)
            this[22] = 1 // numOfArrays = 1
        }
        val ppsNalu = byteArrayOf(0x44, 0x01, 0xC1.toByte(), 0x72)
        val arrayEntry = byteArrayOf(
            0x22, // array_completeness=0, NAL_unit_type=34 (PPS)
            0x00, 0x01, // numNalus = 1
            0x00, ppsNalu.size.toByte(),
        ) + ppsNalu
        return header + arrayEntry
    }

    private fun extractVideoFormat(extractor: Extractor, mkvBytes: ByteArray): Format =
        extractFormats(extractor, mkvBytes).single { MimeTypes.isVideo(it.sampleMimeType) }

    /** Every track format, read until the extractor declares its tracks complete. */
    private fun extractFormats(extractor: Extractor, mkvBytes: ByteArray): List<Format> {
        val formats = LinkedHashMap<Int, Format>()
        var tracksEnded = false
        extractor.init(
            object : ExtractorOutput {
                override fun track(id: Int, type: Int): TrackOutput = object : TrackOutput {
                    override fun format(format: Format) {
                        formats[id] = format
                    }

                    override fun sampleData(
                        input: androidx.media3.common.DataReader,
                        length: Int,
                        allowEndOfInput: Boolean,
                        sampleDataPart: Int,
                    ): Int = input.read(ByteArray(length), 0, length)

                    override fun sampleData(data: ParsableByteArray, length: Int, sampleDataPart: Int) {
                        data.skipBytes(length)
                    }

                    override fun sampleMetadata(
                        timeUs: Long,
                        flags: Int,
                        size: Int,
                        offset: Int,
                        cryptoData: TrackOutput.CryptoData?,
                    ) = Unit
                }

                override fun endTracks() {
                    tracksEnded = true
                }

                override fun seekMap(seekMap: SeekMap) = Unit
            },
        )
        val byteReader = object : androidx.media3.common.DataReader {
            private var pos = 0
            override fun read(buffer: ByteArray, offset: Int, length: Int): Int {
                if (pos >= mkvBytes.size) return C.RESULT_END_OF_INPUT
                val n = minOf(length, mkvBytes.size - pos)
                mkvBytes.copyInto(buffer, offset, pos, pos + n)
                pos += n
                return n
            }
        }
        val realInput = DefaultExtractorInput(byteReader, 0L, mkvBytes.size.toLong())
        val posHolder = PositionHolder()
        var steps = 0
        while (!tracksEnded && steps++ < 64) {
            val res = extractor.read(realInput, posHolder)
            if (res == Extractor.RESULT_END_OF_INPUT) break
        }
        assertTrue("Extractor never declared its tracks", tracksEnded)
        return formats.values.toList()
    }

    private fun ebmlVintSize(len: Int): ByteArray = when {
        len < 0x7F -> byteArrayOf((0x80 or len).toByte())
        len < 0x3FFF -> byteArrayOf((0x40 or (len shr 8)).toByte(), (len and 0xFF).toByte())
        else -> ByteBuffer.allocate(4).putInt(0x10000000 or len).array()
    }

    private fun elem(id: ByteArray, body: ByteArray): ByteArray = id + ebmlVintSize(body.size) + body

    private fun uintBytes(v: Long): ByteArray {
        val out = ByteArrayOutputStream()
        var started = false
        for (shift in 56 downTo 0 step 8) {
            val b = ((v ushr shift) and 0xFFL).toInt()
            if (b != 0 || started || shift == 0) {
                out.write(b)
                started = true
            }
        }
        return out.toByteArray()
    }

    private companion object {
        const val DVCC = 0x64766343L
        const val DVVC = 0x64767643L
    }
}
