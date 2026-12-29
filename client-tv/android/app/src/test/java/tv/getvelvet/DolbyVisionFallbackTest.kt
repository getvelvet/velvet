@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.content.Context
import android.media.MediaCodecInfo.CodecCapabilities
import android.media.MediaCodecInfo.CodecProfileLevel
import android.media.MediaFormat
import android.os.Handler
import android.os.Looper
import androidx.media3.common.C
import androidx.media3.common.ColorInfo
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.TrackGroup
import androidx.media3.common.Tracks
import androidx.media3.common.util.ParsableByteArray
import androidx.media3.exoplayer.DecoderReuseEvaluation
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
import org.junit.Assert.assertNotNull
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
import org.robolectric.annotation.Config
import org.robolectric.shadows.MediaCodecInfoBuilder
import org.robolectric.shadows.ShadowBuild
import org.robolectric.shadows.ShadowMediaCodecList
import java.io.ByteArrayOutputStream
import java.nio.ByteBuffer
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

        val factories: List<(allowDv: Boolean) -> Extractor> = listOf(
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

        for (create in factories) {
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

    // ---- Media3 API 25 decoder selection & KEY_PROFILE sanitization -----------------------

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
        assertEquals(false, RemoteCommand.parseEffectiveDolbyVision(deviceList, "tv-1"))
        assertNull(RemoteCommand.parseEffectiveDolbyVision(deviceList, "tv-2"))
    }

    @Test
    fun brainClientAppliesHttpNarrowingAndLiveDeviceListWithoutPoisoningBaseProfile() {
        val identity = TestBrainIdentity()
        val sockets = CopyOnWriteArrayList<WebSocket>()
        val registerPayloads = CopyOnWriteArrayList<JSONObject>()
        var registerDvReply = false
        val server = MockWebServer()
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val path = request.requestUrl?.encodedPath.orEmpty()
                return when {
                    path == "/api/v1/identity/challenge" ->
                        identity.challenge(request.body.readUtf8(), requireAuth = false)
                    path == "/api/v1/devices/register" -> {
                        val raw = request.body.readUtf8()
                        registerPayloads += JSONObject(raw)
                        MockResponse().setBody(
                            JSONObject(raw).put("supports_dolby_vision", registerDvReply).toString(),
                        )
                    }
                    path == "/api/v1/profiles" ->
                        MockResponse().setResponseCode(404)
                    path == "/api/v1/home" ->
                        MockResponse().setBody("""{"brain_name":"B","rails":[]}""")
                    path == "/api/v1/pairing" ->
                        MockResponse().setBody("""{"pair_code":"123456","remote_url":"http://x"}""")
                    path == "/ws/remote" -> MockResponse().withWebSocketUpgrade(
                        object : WebSocketListener() {
                            override fun onOpen(webSocket: WebSocket, response: Response) {
                                sockets += webSocket
                            }

                            override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                                webSocket.close(1000, null)
                            }
                        },
                    )
                    else -> MockResponse().setResponseCode(404)
                }
            }
        }
        server.start()

        val observedDv = CopyOnWriteArrayList<Boolean?>()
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
                override fun onEffectiveDolbyVision(supported: Boolean?) {
                    observedDv += supported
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
            await { wsOpen.get() == 1 && observedDv.contains(false) }
            assertEquals(listOf<Boolean?>(false), observedDv.toList())
            assertTrue("Base profile registered to Brain must stay hardware truth", registerPayloads.first().getBoolean("supports_dolby_vision"))

            // Repeated device_list with supports_dolby_vision=false is deduplicated (no extra callback).
            fun deviceListJson(dv: Boolean): String = JSONObject()
                .put("type", "device_list")
                .put(
                    "devices",
                    org.json.JSONArray().put(
                        JSONObject()
                            .put("device_id", "tv-sync")
                            .put("profile", JSONObject().put("device_id", "tv-sync").put("supports_dolby_vision", dv)),
                    ),
                )
                .toString()

            sockets.first().send(deviceListJson(false))
            repeat(5) {
                shadowOf(Looper.getMainLooper()).idle()
                Thread.sleep(15)
            }
            assertEquals(listOf<Boolean?>(false), observedDv.toList())

            // Live device_list widening back to true applies immediately (even with legacy viewer).
            sockets.first().send(deviceListJson(true))
            await { observedDv.size == 2 }
            assertEquals(listOf<Boolean?>(false, true), observedDv.toList())

            // Switching to a different Brain resets effective DV back to null (local base).
            val second = MockWebServer().apply {
                dispatcher = server.dispatcher
                start()
            }
            try {
                registerDvReply = true // HTTP register true must not emit spurious change when switching
                client.start(second.url("/").toString().trimEnd('/'))
                await { observedDv.size >= 3 && observedDv[2] == null }
                assertEquals(null, observedDv[2])
            } finally {
                runCatching { second.shutdown() }
            }
        } finally {
            client.shutdown()
            sockets.forEach { it.close(1000, null) }
            runCatching { server.shutdown() }
        }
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
            activity.onEffectiveDolbyVision(true)
            assertTrue(activity.currentEffectiveDolbyVision)
            assertFalse(activity.currentProfile.supportsDolbyVision)

            // Resetting back to null restores local base (false on AFTMM).
            activity.onEffectiveDolbyVision(null)
            assertFalse(activity.currentEffectiveDolbyVision)
            assertFalse(activity.currentProfile.supportsDolbyVision)
        } finally {
            controller.destroy()
        }
    }

    // ---- Helpers --------------------------------------------------------------------------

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

    /** Minimal valid Matroska segment with one HEVC video track and optional `dvcC` mapping. */
    private fun buildHevcMkv(doviBytes: ByteArray?): ByteArray {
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
                elem(byteArrayOf(0x41, 0xE7.toByte()), uintBytes(0x64766343L)) + // dvcC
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
        val tracks = elem(byteArrayOf(0x16, 0x54, 0xAE.toByte(), 0x6B), trackEntry)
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

    private fun extractVideoFormat(extractor: Extractor, mkvBytes: ByteArray): Format {
        var captured: Format? = null
        extractor.init(
            object : ExtractorOutput {
                override fun track(id: Int, type: Int): TrackOutput = object : TrackOutput {
                    override fun format(format: Format) {
                        if (type == C.TRACK_TYPE_VIDEO) captured = format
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

                override fun endTracks() = Unit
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
        while (captured == null && steps++ < 64) {
            val res = extractor.read(realInput, posHolder)
            if (res == Extractor.RESULT_END_OF_INPUT) break
        }
        assertNotNull("Expected extracted video format", captured)
        return captured!!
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
}
