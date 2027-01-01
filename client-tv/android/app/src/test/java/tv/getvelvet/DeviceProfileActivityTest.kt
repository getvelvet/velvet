@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.content.Context
import android.content.Intent
import android.hardware.display.DisplayManager
import android.media.AudioDeviceInfo
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioProfile
import android.media.MediaCodecInfo
import android.media.MediaFormat
import android.os.Build
import android.os.Looper
import android.provider.Settings
import android.view.Display
import com.google.common.collect.ImmutableList
import org.json.JSONObject
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotSame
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
import org.robolectric.shadow.api.Shadow
import org.robolectric.shadows.AudioDeviceInfoBuilder
import org.robolectric.shadows.AudioProfileBuilder
import org.robolectric.shadows.MediaCodecInfoBuilder
import org.robolectric.shadows.ShadowAudioTrack
import org.robolectric.shadows.ShadowBuild
import org.robolectric.shadows.ShadowDisplayManager
import org.robolectric.shadows.ShadowMediaCodecList
import org.robolectric.util.ReflectionHelpers
import java.time.Duration

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28, 34, 35], qualifiers = "w960dp-h540dp-land-xhdpi")
class DeviceProfileActivityTest {
    private lateinit var savedAudioRouteProbe: (Context) -> AudioRouteCapabilities?
    private lateinit var savedDefaultBrainUrl: () -> String

    @Before
    fun captureHooks() {
        savedAudioRouteProbe = MainActivity.audioRouteProbe
        savedDefaultBrainUrl = MainActivity.defaultBrainUrl
    }

    @After
    fun restoreHooks() {
        MainActivity.audioRouteProbe = savedAudioRouteProbe
        MainActivity.defaultBrainUrl = savedDefaultBrainUrl
    }

    private fun recordingEngine(recordedSettings: MutableList<String>): EngineLink = object : EngineLink {
        override fun sendDpad(action: DpadAction) = Unit
        override fun setHomeJson(json: String) = Unit
        override fun setStreamsJson(json: String) = Unit
        override fun setFeedJson(json: String, append: Boolean, gen: Int) = Unit
        override fun setDiscoveryJson(json: String) = Unit
        override fun setSeriesJson(json: String) = Unit
        override fun setPairingJson(json: String) = Unit
        override fun setPlaybackState(state: VelvetEngineView.PlaybackState) = Unit
        override fun setSettingsJson(json: String) {
            recordedSettings += json
        }
        override fun notifyTrailerStopped() = Unit
        override fun uploadTexture(key: String, art: DecodedArt, priority: Boolean): List<String> = emptyList()
    }

    @Test
    @Config(sdk = [30])
    fun passiveSpeakerAndOpticalOnEarcTvStillRequireDirectLosslessSupport() {
        val tv = AudioRouteCapabilities(
            connectedSinks = listOf(
                AudioSinkCapabilities(AudioSinkKind.HDMI_EARC),
                AudioSinkCapabilities(AudioSinkKind.BUILTIN_SPEAKER),
                AudioSinkCapabilities(AudioSinkKind.OPTICAL_SPDIF, setOf(AudioPassthroughEncoding.AC3)),
            ),
            directEncodings = setOf(AudioPassthroughEncoding.DOLBY_TRUEHD),
        )
        assertEquals(AudioOutput.HDMI_EARC, DeviceProfiles.detectAutoAudioOutput(tv))
        val lossy = tv.copy(directEncodings = setOf(AudioPassthroughEncoding.AC3))
        assertEquals(AudioOutput.STEREO_PCM, DeviceProfiles.detectAutoAudioOutput(lossy))
        assertEquals(AudioOutput.STEREO_PCM, DeviceProfiles.detectAutoAudioOutput(tv.copy(routedSinks = tv.connectedSinks)))
    }

    private fun earcTrueHdCapabilities() = AudioRouteCapabilities(
        routedSinks = listOf(
            AudioSinkCapabilities(AudioSinkKind.HDMI_EARC, setOf(AudioPassthroughEncoding.DOLBY_TRUEHD)),
        ),
        directEncodings = setOf(AudioPassthroughEncoding.DOLBY_TRUEHD),
    )

    @Test
    fun startupProfileReportsSupported4kWhileTheDisplayRunsAt1080p() {
        val displayManager = RuntimeEnvironment.getApplication().getSystemService(DisplayManager::class.java)
        val display = displayManager.getDisplay(Display.DEFAULT_DISPLAY)
        val activeMode = display.mode
        assertEquals(1920, activeMode.physicalWidth)
        assertEquals(1080, activeMode.physicalHeight)

        // Android hides the constructor for Display.Mode, including on the two SDKs tested here.
        val uhdMode = Display.Mode::class.java.getConstructor(
            Integer.TYPE, Integer.TYPE, Integer.TYPE, java.lang.Float.TYPE,
        ).newInstance(activeMode.modeId + 1, 3840, 2160, activeMode.refreshRate)
        ShadowDisplayManager.setSupportedModes(display.displayId, activeMode, uhdMode)
        assertEquals(activeMode, display.mode)

        // onCreate builds the Brain's registration profile. No network connection is needed.
        val controller = Robolectric.buildActivity(MainActivity::class.java).create()
        try {
            val profile = controller.get().currentProfile.toJson()
            assertEquals(3840, profile.getInt("max_width"))
            assertEquals(2160, profile.getInt("max_height"))
            assertEquals(65, profile.getInt("max_bitrate_mbps"))
            assertEquals("stereo_pcm", profile.getString("audio_output"))
            val containers = profile.getJSONArray("containers")
            // Without an MPEG-4 decoder in ShadowMediaCodecList, generic boxes omit "avi".
            assertEquals(
                listOf("mkv", "mp4", "hls_fmp4", "webm"),
                (0 until containers.length()).map { containers.getString(it) },
            )
        } finally {
            controller.destroy()
        }
    }

    @Test
    fun startupProfileAdvertisesAviWhenMediaCodecListHasMpeg4Decoder() {
        ShadowMediaCodecList.reset()
        ShadowMediaCodecList.addCodec(
            MediaCodecInfoBuilder.newBuilder()
                .setName("c2.android.mpeg4.decoder")
                .setCapabilities(
                    MediaCodecInfoBuilder.CodecCapabilitiesBuilder.newBuilder()
                        .setMediaFormat(
                            MediaFormat().apply {
                                setString(MediaFormat.KEY_MIME, "video/mp4v-es")
                                setString("size-range", "64x64-1920x1080")
                            },
                        )
                        .setColorFormats(intArrayOf(MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible))
                        .setProfileLevels(emptyArray())
                        .build(),
                )
                .build(),
        )
        try {
            val controller = Robolectric.buildActivity(MainActivity::class.java).create()
            try {
                val containers = controller.get().currentProfile.toJson().getJSONArray("containers")
                assertEquals(
                    listOf("mkv", "mp4", "hls_fmp4", "webm", "avi"),
                    (0 until containers.length()).map { containers.getString(it) },
                )
            } finally {
                controller.destroy()
            }
        } finally {
            ShadowMediaCodecList.reset()
        }
    }

    @Test
    fun warmCodecCacheServesMpeg4WithoutReEnumeratingMediaCodecList() {
        ShadowMediaCodecList.reset()
        val app = RuntimeEnvironment.getApplication()
        val prefs = app.getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE)
        val warmMask = DeviceProfiles.encodeCodecSupport(
            CodecSupport(hevc = true, av1 = false, dolbyVision = false, hdr10 = false, mpeg4 = true),
        )
        prefs.edit()
            .putString("codec_cache_fingerprint", Build.FINGERPRINT)
            .putInt("codec_cache_mask", warmMask)
            .commit()

        // ShadowMediaCodecList has no video/mp4v-es codec, so advertising "avi" proves the
        // warm cache satisfied both probeDecoderSupport() and DeviceProfiles.resolve().
        val controller = Robolectric.buildActivity(MainActivity::class.java).create()
        try {
            val profile = controller.get().currentProfile
            assertTrue(profile.supportsHevc)
            assertEquals(listOf("mkv", "mp4", "hls_fmp4", "webm", "avi"), profile.containers)
            assertEquals(warmMask, prefs.getInt("codec_cache_mask", -1))
        } finally {
            controller.destroy()
        }
    }

    @Test
    fun legacyCodecCacheWithoutMpeg4BitReprobesOnceAndRewritesMask() {
        ShadowMediaCodecList.reset()
        ShadowMediaCodecList.addCodec(
            MediaCodecInfoBuilder.newBuilder()
                .setName("c2.android.mpeg4.decoder")
                .setCapabilities(
                    MediaCodecInfoBuilder.CodecCapabilitiesBuilder.newBuilder()
                        .setMediaFormat(
                            MediaFormat().apply {
                                setString(MediaFormat.KEY_MIME, "video/mp4v-es")
                                setString("size-range", "64x64-1920x1080")
                            },
                        )
                        .setColorFormats(intArrayOf(MediaCodecInfo.CodecCapabilities.COLOR_FormatYUV420Flexible))
                        .setProfileLevels(emptyArray())
                        .build(),
                )
                .build(),
        )
        val app = RuntimeEnvironment.getApplication()
        val prefs = app.getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE)
        // Legacy 5-bit mask (hevc=true, no MPEG4_KNOWN bit).
        prefs.edit()
            .putString("codec_cache_fingerprint", Build.FINGERPRINT)
            .putInt("codec_cache_mask", 1)
            .commit()
        try {
            val first = Robolectric.buildActivity(MainActivity::class.java).create()
            try {
                val profile = first.get().currentProfile
                assertTrue("legacy cached hevc bit must be preserved", profile.supportsHevc)
                assertEquals(listOf("mkv", "mp4", "hls_fmp4", "webm", "avi"), profile.containers)
                val rewritten = DeviceProfiles.decodeCodecSupport(prefs.getInt("codec_cache_mask", -1))
                assertEquals(true, rewritten.mpeg4)
                assertTrue(rewritten.hevc)
            } finally {
                first.destroy()
            }

            // Clearing ShadowMediaCodecList proves the next boot reads mpeg4=true from the rewritten cache.
            ShadowMediaCodecList.reset()
            val second = Robolectric.buildActivity(MainActivity::class.java).create()
            try {
                assertEquals(
                    listOf("mkv", "mp4", "hls_fmp4", "webm", "avi"),
                    second.get().currentProfile.containers,
                )
            } finally {
                second.destroy()
            }
        } finally {
            ShadowMediaCodecList.reset()
        }
    }

    @Test
    fun startupProbesHdr10LiveEvenWhenCodecCacheMatchesBuildFingerprint() {
        val app = RuntimeEnvironment.getApplication()
        val prefs = app.getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE)
        // Seed a stale cached mask with hdr10 = true under the current Build.FINGERPRINT.
        // Robolectric's default display has no HDR10 capability, so live probe must override it to false!
        val staleMask = DeviceProfiles.encodeCodecSupport(
            CodecSupport(hevc = true, av1 = false, dolbyVision = false, hdr10 = true),
        )
        prefs.edit()
            .putString("codec_cache_fingerprint", Build.FINGERPRINT)
            .putInt("codec_cache_mask", staleMask)
            .commit()

        val controller = Robolectric.buildActivity(MainActivity::class.java).create()
        try {
            val profile = controller.get().currentProfile
            assertTrue("cached static decoder flag (hevc) should still be used", profile.supportsHevc)
            assertFalse("hdr10 must be probed live instead of served stale from fingerprint cache", profile.supportsHdr10)
        } finally {
            controller.destroy()
        }
    }

    @Test
    @Config(sdk = [30])
    fun shieldChecksLiveDisplayEvenWithCachedDolbyVisionDecoder() {
        ShadowBuild.setDevice("mdarcy")
        val app = RuntimeEnvironment.getApplication()
        app.getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE).edit()
            .putString("codec_cache_fingerprint", Build.FINGERPRINT)
            .putInt("codec_cache_mask", DeviceProfiles.encodeCodecSupport(CodecSupport(true, false, true, true)))
            .commit()
        val display = app.getSystemService(DisplayManager::class.java).getDisplay(Display.DEFAULT_DISPLAY)
        val hdr10 = Display.HdrCapabilities.HDR_TYPE_HDR10
        val dv = Display.HdrCapabilities.HDR_TYPE_DOLBY_VISION
        for (types in listOf(intArrayOf(), intArrayOf(hdr10), intArrayOf(hdr10, dv))) {
            shadowOf(display).setDisplayHdrCapabilities(display.displayId, 1000f, 500f, 0f, *types)
            val controller = Robolectric.buildActivity(MainActivity::class.java).create()
            try {
                val profile = controller.get().currentProfile
                assertEquals("mdarcy", profile.model)
                assertEquals(hdr10 in types, profile.supportsHdr10)
                assertEquals(dv in types, profile.supportsDolbyVision)
            } finally {
                controller.destroy()
            }
        }
    }

    @Test
    fun genericDeviceChecksLiveDisplayForDolbyVisionEvenWithCachedDecoder() {
        ShadowBuild.setModel("Generic4K")
        ShadowBuild.setDevice("generic")
        val app = RuntimeEnvironment.getApplication()
        app.getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE).edit()
            .putString("codec_cache_fingerprint", Build.FINGERPRINT)
            .putInt("codec_cache_mask", DeviceProfiles.encodeCodecSupport(CodecSupport(true, false, true, true)))
            .commit()
        val display = app.getSystemService(DisplayManager::class.java).getDisplay(Display.DEFAULT_DISPLAY)
        val hdr10 = Display.HdrCapabilities.HDR_TYPE_HDR10
        val dv = Display.HdrCapabilities.HDR_TYPE_DOLBY_VISION
        for (types in listOf(intArrayOf(), intArrayOf(hdr10), intArrayOf(hdr10, dv))) {
            shadowOf(display).setDisplayHdrCapabilities(display.displayId, 1000f, 500f, 0f, *types)
            val controller = Robolectric.buildActivity(MainActivity::class.java).create()
            try {
                val profile = controller.get().currentProfile
                assertEquals(hdr10 in types, profile.supportsHdr10)
                assertEquals(dv in types, profile.supportsDolbyVision)
            } finally {
                controller.destroy()
            }
        }
    }

    @Test
    fun chromecastSabrinaChecksLiveDisplayForHdr10AndDolbyVision() {
        ShadowBuild.setModel("Chromecast")
        ShadowBuild.setDevice("sabrina")
        val app = RuntimeEnvironment.getApplication()
        val display = app.getSystemService(DisplayManager::class.java).getDisplay(Display.DEFAULT_DISPLAY)
        val hdr10 = Display.HdrCapabilities.HDR_TYPE_HDR10
        val dv = Display.HdrCapabilities.HDR_TYPE_DOLBY_VISION
        for (types in listOf(intArrayOf(), intArrayOf(hdr10), intArrayOf(hdr10, dv))) {
            shadowOf(display).setDisplayHdrCapabilities(display.displayId, 1000f, 500f, 0f, *types)
            val controller = Robolectric.buildActivity(MainActivity::class.java).create()
            try {
                val profile = controller.get().currentProfile
                assertEquals("sabrina", profile.model)
                assertEquals(hdr10 in types, profile.supportsHdr10)
                assertEquals(dv in types, profile.supportsDolbyVision)
            } finally {
                controller.destroy()
            }
        }
    }

    /**
     * Publishes a display on API 34+: a 1080p mode that is active and a 4K alternative, each with
     * its raw HDR types. [hdrAvailable] false makes `getHdrCapabilities()` return null.
     */
    private fun publishDisplay(
        activeTypes: IntArray,
        uhdTypes: IntArray,
        userDisabled: IntArray = intArrayOf(),
        hdrAvailable: Boolean = true,
    ) {
        val display = RuntimeEnvironment.getApplication()
            .getSystemService(DisplayManager::class.java).getDisplay(Display.DEFAULT_DISPLAY)
        val activeId = display.mode.modeId
        val newMode = Display.Mode::class.java.getConstructor(
            Integer.TYPE, Integer.TYPE, Integer.TYPE, java.lang.Float.TYPE,
            FloatArray::class.java, IntArray::class.java,
        )
        val modes = arrayOf(
            newMode.newInstance(activeId, 1920, 1080, 60f, floatArrayOf(), activeTypes),
            newMode.newInstance(activeId + 1, 3840, 2160, 60f, floatArrayOf(), uhdTypes),
        )
        // Robolectric's public setters cannot express user-disabled types or a null capability.
        val global = ReflectionHelpers.callStaticMethod<Any>(
            Class.forName("android.hardware.display.DisplayManagerGlobal"), "getInstance",
        )
        val int = Integer.TYPE
        val info = ReflectionHelpers.callInstanceMethod<Any>(
            global, "getDisplayInfo", ReflectionHelpers.ClassParameter.from(int, display.displayId),
        )
        ReflectionHelpers.setField(info, "supportedModes", modes)
        if (Build.VERSION.SDK_INT >= 35) ReflectionHelpers.setField(info, "appsSupportedModes", modes)
        ReflectionHelpers.setField(info, "userDisabledHdrTypes", userDisabled)
        val capabilities = if (hdrAvailable) {
            Display.HdrCapabilities::class.java
                .getConstructor(IntArray::class.java, java.lang.Float.TYPE, java.lang.Float.TYPE, java.lang.Float.TYPE)
                .newInstance(activeTypes, 1000f, 500f, 0f)
        } else {
            null
        }
        ReflectionHelpers.setField(info, "hdrCapabilities", capabilities)
        ReflectionHelpers.callInstanceMethod<Any?>(
            Shadow.extract<Any>(global), "changeDisplay",
            ReflectionHelpers.ClassParameter.from(int, display.displayId),
            ReflectionHelpers.ClassParameter(info.javaClass, info),
        )
        shadowOf(Looper.getMainLooper()).idle()
        // The probe reads these through Display, so prove the fixture reached it.
        assertEquals(activeId, display.mode.modeId)
        assertEquals(uhdTypes.toSet(), display.supportedModes.last().supportedHdrTypes.toSet())
        @Suppress("DEPRECATION")
        assertEquals(
            if (hdrAvailable) activeTypes.toSet() - userDisabled.toSet() else null,
            display.hdrCapabilities?.supportedHdrTypes?.toSet(),
        )
    }

    private fun assertHdrProfile(hdr10: Boolean, dolbyVision: Boolean) {
        val controller = Robolectric.buildActivity(MainActivity::class.java).create()
        try {
            val profile = controller.get().currentProfile
            assertEquals("${profile.model} HDR10", hdr10, profile.supportsHdr10)
            assertEquals("${profile.model} Dolby Vision", dolbyVision, profile.supportsDolbyVision)
        } finally {
            controller.destroy()
        }
    }

    private fun useGenericBoxWithDolbyVisionDecoder() {
        ShadowBuild.setModel("Generic4K")
        ShadowBuild.setDevice("generic")
        RuntimeEnvironment.getApplication().getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE).edit()
            .putString("codec_cache_fingerprint", Build.FINGERPRINT)
            .putInt("codec_cache_mask", DeviceProfiles.encodeCodecSupport(CodecSupport(true, false, true, false)))
            .commit()
    }

    private val hdr10Type = Display.HdrCapabilities.HDR_TYPE_HDR10
    private val dvType = Display.HdrCapabilities.HDR_TYPE_DOLBY_VISION

    @Test
    @Config(sdk = [34, 35])
    fun hdrOfA4kModeCountsWhileTheUiRunsIn1080pSdr() {
        useGenericBoxWithDolbyVisionDecoder()
        publishDisplay(activeTypes = intArrayOf(), uhdTypes = intArrayOf(hdr10Type, dvType))
        assertHdrProfile(hdr10 = true, dolbyVision = true)
    }

    @Test
    @Config(sdk = [34, 35])
    fun userDisabledDolbyVisionIsNotRestoredByAnotherMode() {
        useGenericBoxWithDolbyVisionDecoder()
        publishDisplay(
            activeTypes = intArrayOf(hdr10Type, dvType),
            uhdTypes = intArrayOf(hdr10Type, dvType),
            userDisabled = intArrayOf(dvType),
        )
        assertHdrProfile(hdr10 = true, dolbyVision = false)
    }

    @Test
    @Config(sdk = [34, 35])
    fun missingHdrCapabilitiesAreUnknownRatherThanFilledFromRawModes() {
        // Raw modes offer HDR10 only, so reading them would turn Dolby Vision off on sabrina.
        ShadowBuild.setModel("Chromecast")
        ShadowBuild.setDevice("sabrina")
        publishDisplay(activeTypes = intArrayOf(), uhdTypes = intArrayOf(hdr10Type), hdrAvailable = false)
        assertHdrProfile(hdr10 = true, dolbyVision = true)

        // Forced SDR looks the same, so a generic box must not get HDR back from raw modes.
        useGenericBoxWithDolbyVisionDecoder()
        publishDisplay(activeTypes = intArrayOf(), uhdTypes = intArrayOf(hdr10Type, dvType), hdrAvailable = false)
        assertHdrProfile(hdr10 = false, dolbyVision = false)
    }

    @Test
    fun audioRouteProbeDistinguishesLosslessAndAc3AndRejectsIec61937AndBluetooth() {
        val app = RuntimeEnvironment.getApplication()
        val audioManager = app.getSystemService(AudioManager::class.java)!!
        val shadowAudio = shadowOf(audioManager)
        val movieAttrs = VelvetPlaybackController.movieAudio.platformAudioAttributes

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            val trueHdProfile = AudioProfileBuilder.newBuilder()
                .setFormat(AudioFormat.ENCODING_DOLBY_TRUEHD)
                .setEncapsulationType(AudioProfile.AUDIO_ENCAPSULATION_TYPE_NONE)
                .build()
            val earcDevice = AudioDeviceInfoBuilder.newBuilder()
                .setType(AudioDeviceInfo.TYPE_HDMI_EARC)
                .setProfiles(listOf(trueHdProfile))
                .build()

            // Contradictory EDID vs direct profiles: routed eARC advertises TrueHD on device profiles,
            // but getDirectProfilesForAttributes() has NO lossless profile -> must stay STEREO_PCM.
            shadowAudio.setAudioDevicesForAttributes(movieAttrs, ImmutableList.of(earcDevice))
            assertEquals(
                AudioOutput.STEREO_PCM,
                DeviceProfiles.detectAutoAudioOutput(AudioRouteProbe.probe(app)),
            )

            // Once direct profiles also confirm TrueHD, promotes to HDMI_EARC.
            shadowAudio.addOutputDeviceWithDirectProfiles(earcDevice)
            assertEquals(
                AudioOutput.HDMI_EARC,
                DeviceProfiles.detectAutoAudioOutput(AudioRouteProbe.probe(app)),
            )

            // DTS-HD (encoding 8) over routed TYPE_HDMI also promotes when direct profiles confirm it.
            val dtsHdProfile = AudioProfileBuilder.newBuilder()
                .setFormat(AudioFormat.ENCODING_DTS_HD)
                .setEncapsulationType(AudioProfile.AUDIO_ENCAPSULATION_TYPE_NONE)
                .build()
            val hdmiDtsHd = AudioDeviceInfoBuilder.newBuilder()
                .setType(AudioDeviceInfo.TYPE_HDMI)
                .setProfiles(listOf(dtsHdProfile))
                .build()
            shadowAudio.removeOutputDeviceWithDirectProfiles(earcDevice)
            shadowAudio.setAudioDevicesForAttributes(movieAttrs, ImmutableList.of(hdmiDtsHd))
            shadowAudio.addOutputDeviceWithDirectProfiles(hdmiDtsHd)
            assertEquals(
                AudioOutput.HDMI_EARC,
                DeviceProfiles.detectAutoAudioOutput(AudioRouteProbe.probe(app)),
            )

            // ENCODING_DTS_HD_MA (29) alone is not supported by Media3 1.9.5 and stays STEREO_PCM.
            val dtsHdMaProfile = AudioProfileBuilder.newBuilder()
                .setFormat(AudioFormat.ENCODING_DTS_HD_MA)
                .setEncapsulationType(AudioProfile.AUDIO_ENCAPSULATION_TYPE_NONE)
                .build()
            val hdmiDtsMa = AudioDeviceInfoBuilder.newBuilder()
                .setType(AudioDeviceInfo.TYPE_HDMI)
                .setProfiles(listOf(dtsHdMaProfile))
                .build()
            shadowAudio.removeOutputDeviceWithDirectProfiles(hdmiDtsHd)
            shadowAudio.setAudioDevicesForAttributes(movieAttrs, ImmutableList.of(hdmiDtsMa))
            shadowAudio.addOutputDeviceWithDirectProfiles(hdmiDtsMa)
            assertEquals(
                AudioOutput.STEREO_PCM,
                DeviceProfiles.detectAutoAudioOutput(AudioRouteProbe.probe(app)),
            )

            // App-side IEC61937-only TrueHD profile is skipped by Media3 1.9.5 and must stay STEREO_PCM.
            val iecProfile = AudioProfileBuilder.newBuilder()
                .setFormat(AudioFormat.ENCODING_DOLBY_TRUEHD)
                .setEncapsulationType(AudioProfile.AUDIO_ENCAPSULATION_TYPE_IEC61937)
                .build()
            val iecOnlyHdmi = AudioDeviceInfoBuilder.newBuilder()
                .setType(AudioDeviceInfo.TYPE_HDMI)
                .setProfiles(listOf(iecProfile))
                .build()
            shadowAudio.removeOutputDeviceWithDirectProfiles(hdmiDtsMa)
            shadowAudio.setAudioDevicesForAttributes(movieAttrs, ImmutableList.of(iecOnlyHdmi))
            shadowAudio.addOutputDeviceWithDirectProfiles(iecOnlyHdmi)
            assertEquals(
                AudioOutput.STEREO_PCM,
                DeviceProfiles.detectAutoAudioOutput(AudioRouteProbe.probe(app)),
            )

            // Lossy DD+ Atmos (E_AC3_JOC) + AC3 over TYPE_HDMI stays stereo.
            val lossyHdmi = AudioDeviceInfoBuilder.newBuilder()
                .setType(AudioDeviceInfo.TYPE_HDMI)
                .setProfiles(
                    listOf(
                        AudioProfileBuilder.newBuilder()
                            .setFormat(AudioFormat.ENCODING_E_AC3_JOC)
                            .setEncapsulationType(AudioProfile.AUDIO_ENCAPSULATION_TYPE_NONE)
                            .build(),
                        AudioProfileBuilder.newBuilder()
                            .setFormat(AudioFormat.ENCODING_AC3)
                            .setEncapsulationType(AudioProfile.AUDIO_ENCAPSULATION_TYPE_NONE)
                            .build(),
                    ),
                )
                .build()
            shadowAudio.removeOutputDeviceWithDirectProfiles(iecOnlyHdmi)
            shadowAudio.setAudioDevicesForAttributes(movieAttrs, ImmutableList.of(lossyHdmi))
            shadowAudio.addOutputDeviceWithDirectProfiles(lossyHdmi)
            assertEquals(
                AudioOutput.STEREO_PCM,
                DeviceProfiles.detectAutoAudioOutput(AudioRouteProbe.probe(app)),
            )

            // Routed Bluetooth overrides even when HDMI eARC is still connected.
            val btDevice = AudioDeviceInfoBuilder.newBuilder()
                .setType(AudioDeviceInfo.TYPE_BLUETOOTH_A2DP)
                .build()
            shadowAudio.setOutputDevices(listOf(earcDevice, btDevice))
            shadowAudio.setAudioDevicesForAttributes(movieAttrs, ImmutableList.of(btDevice))
            shadowAudio.addOutputDeviceWithDirectProfiles(earcDevice)
            assertEquals(
                AudioOutput.STEREO_PCM,
                DeviceProfiles.detectAutoAudioOutput(AudioRouteProbe.probe(app)),
            )

            // Android TV Surround Sound != Auto (1=Never, 2=Always, 3=Manual) blocks auto-promotion.
            shadowAudio.setAudioDevicesForAttributes(movieAttrs, ImmutableList.of(earcDevice))
            try {
                for (mode in listOf(1, 2, 3)) {
                    Settings.Global.putInt(app.contentResolver, "encoded_surround_output", mode)
                    assertEquals(
                        "encoded_surround_output=$mode must fail closed",
                        AudioOutput.STEREO_PCM,
                        DeviceProfiles.detectAutoAudioOutput(AudioRouteProbe.probe(app)),
                    )
                }
            } finally {
                Settings.Global.putInt(app.contentResolver, "encoded_surround_output", 0)
            }
        } else {
            // API 28 path: HDMI dongle + sticky ACTION_HDMI_AUDIO_PLUG with TrueHD promotes via Media3.
            val hdmi = AudioDeviceInfoBuilder.newBuilder()
                .setType(AudioDeviceInfo.TYPE_HDMI)
                .build()
            shadowAudio.setOutputDevices(listOf(hdmi))
            @Suppress("DEPRECATION")
            app.sendStickyBroadcast(
                Intent(AudioManager.ACTION_HDMI_AUDIO_PLUG)
                    .putExtra(AudioManager.EXTRA_AUDIO_PLUG_STATE, 1)
                    .putExtra(AudioManager.EXTRA_ENCODINGS, intArrayOf(AudioFormat.ENCODING_DOLBY_TRUEHD)),
            )
            assertEquals(
                AudioOutput.HDMI_EARC,
                DeviceProfiles.detectAutoAudioOutput(AudioRouteProbe.probe(app)),
            )

            // Adding Bluetooth A2DP, Bluetooth SCO, or HDMI ARC on API 28 blocks promotion.
            for (competingType in listOf(
                AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
                AudioDeviceInfo.TYPE_BLUETOOTH_SCO,
                AudioDeviceInfo.TYPE_HDMI_ARC,
            )) {
                val competing = AudioDeviceInfoBuilder.newBuilder()
                    .setType(competingType)
                    .build()
                shadowAudio.setOutputDevices(listOf(hdmi, competing))
                assertEquals(
                    "API 28 competing type $competingType must stay STEREO_PCM",
                    AudioOutput.STEREO_PCM,
                    DeviceProfiles.detectAutoAudioOutput(AudioRouteProbe.probe(app)),
                )
            }

            // Sticky HDMI plug with only E-AC-3 JOC / AC-3 stays stereo.
            shadowAudio.setOutputDevices(listOf(hdmi))
            @Suppress("DEPRECATION")
            app.sendStickyBroadcast(
                Intent(AudioManager.ACTION_HDMI_AUDIO_PLUG)
                    .putExtra(AudioManager.EXTRA_AUDIO_PLUG_STATE, 1)
                    .putExtra(
                        AudioManager.EXTRA_ENCODINGS,
                        intArrayOf(AudioFormat.ENCODING_AC3, AudioFormat.ENCODING_E_AC3_JOC),
                    ),
            )
            assertEquals(
                AudioOutput.STEREO_PCM,
                DeviceProfiles.detectAutoAudioOutput(AudioRouteProbe.probe(app)),
            )
        }
    }

    private fun audioDevice(type: Int, encoding: Int): AudioDeviceInfo {
        val device = AudioDeviceInfoBuilder.newBuilder().setType(type).build()
        // Robolectric's builder only exposes profiles on API 31+. Set legacy port formats directly.
        if (Build.VERSION.SDK_INT < 31) {
            val port = ReflectionHelpers.getField<Any>(device, "mPort")
            ReflectionHelpers.setField(port, "mFormats", intArrayOf(encoding))
        }
        return device
    }

    @Test
    @Config(sdk = [25, 28])
    fun legacyOpticalNeedsMedia3AndSinkAgreement() {
        val app = RuntimeEnvironment.getApplication()
        val audio = shadowOf(app.getSystemService(AudioManager::class.java)!!)
        audio.setOutputDevices(listOf(audioDevice(AudioDeviceInfo.TYPE_LINE_DIGITAL, AudioFormat.ENCODING_AC3)))
        val standalone = checkNotNull(AudioRouteProbe.probe(app))
        assertTrue(AudioPassthroughEncoding.AC3 in standalone.connectedSinks.single().encodings)
        assertTrue(standalone.directEncodings.isEmpty())
        assertEquals(AudioOutput.STEREO_PCM, DeviceProfiles.detectAutoAudioOutput(standalone))

        Settings.Global.putInt(app.contentResolver, "use_external_surround_sound_flag", 1)
        Settings.Global.putInt(app.contentResolver, "external_surround_sound_enabled", 1)
        for (type in listOf(AudioDeviceInfo.TYPE_HDMI, AudioDeviceInfo.TYPE_LINE_DIGITAL)) {
            audio.setOutputDevices(listOf(audioDevice(type, AudioFormat.ENCODING_PCM_16BIT)))
            val forced = checkNotNull(AudioRouteProbe.probe(app))
            assertTrue(AudioPassthroughEncoding.AC3 in forced.directEncodings)
            assertEquals(setOf(AudioPassthroughEncoding.PCM), forced.connectedSinks.single().encodings)
            assertEquals(AudioOutput.STEREO_PCM, DeviceProfiles.detectAutoAudioOutput(forced))
        }
    }

    @Test
    @Config(sdk = [25, 28, 30, 33])
    fun moviePassthroughAcrossAndroidVersions() {
        val app = RuntimeEnvironment.getApplication()
        val audio = shadowOf(app.getSystemService(AudioManager::class.java)!!)
        val attrs = VelvetPlaybackController.movieAudio.platformAudioAttributes

        @Suppress("DEPRECATION")
        fun stickyHdmi(encoding: Int) {
            app.sendStickyBroadcast(
                Intent(AudioManager.ACTION_HDMI_AUDIO_PLUG)
                    .putExtra(AudioManager.EXTRA_AUDIO_PLUG_STATE, 1)
                    .putExtra(AudioManager.EXTRA_ENCODINGS, intArrayOf(encoding)),
            )
        }

        fun checkRoute(type: Int, encoding: Int, expected: AudioOutput, sinkEncoding: Int = encoding) {
            val sink = audioDevice(type, sinkEncoding)
            audio.setOutputDevices(listOf(sink))
            val route = when {
                Build.VERSION.SDK_INT >= 33 -> {
                    audio.setAudioDevicesForAttributes(attrs, ImmutableList.of(sink))
                    val profile = AudioProfileBuilder.newBuilder().setFormat(encoding)
                        .setEncapsulationType(AudioProfile.AUDIO_ENCAPSULATION_TYPE_NONE).build()
                    val direct = AudioDeviceInfoBuilder.newBuilder().setType(type).setProfiles(listOf(profile)).build()
                    audio.addOutputDeviceWithDirectProfiles(direct)
                    try {
                        AudioRouteProbe.probe(app)
                    } finally {
                        audio.removeOutputDeviceWithDirectProfiles(direct)
                    }
                }
                Build.VERSION.SDK_INT >= 29 -> {
                    // ShadowAudioTrack only registers encoded formats. PCM is the default.
                    if (encoding != AudioFormat.ENCODING_PCM_16BIT) {
                        val format = AudioFormat.Builder().setEncoding(encoding).setSampleRate(48_000)
                            .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO).build()
                        ShadowAudioTrack.addDirectPlaybackSupport(format, attrs)
                    }
                    try {
                        AudioRouteProbe.probe(app)
                    } finally {
                        ShadowAudioTrack.clearDirectPlaybackSupportedFormats()
                    }
                }
                else -> {
                    stickyHdmi(encoding)
                    AudioRouteProbe.probe(app)
                }
            }
            checkNotNull(route)
            val mapped = AudioRouteProbe.mapEncoding(encoding)
            val ignoredFormat = encoding == AudioFormat.ENCODING_PCM_16BIT ||
                encoding == AudioFormat.ENCODING_E_AC3 || encoding == AudioFormat.ENCODING_E_AC3_JOC
            val legacyBluetooth = Build.VERSION.SDK_INT < 29 && type == AudioDeviceInfo.TYPE_BLUETOOTH_A2DP
            if (legacyBluetooth || (Build.VERSION.SDK_INT < 33 && ignoredFormat)) {
                assertTrue(route.directEncodings.isEmpty())
            } else {
                assertEquals(setOf(mapped), route.directEncodings)
            }
            assertEquals("route=$type format=$encoding", expected, DeviceProfiles.detectAutoAudioOutput(route))
        }

        // A stale HDMI broadcast must not leak into direct playback queries on newer Android.
        if (Build.VERSION.SDK_INT >= 29) stickyHdmi(AudioFormat.ENCODING_DOLBY_TRUEHD)
        checkRoute(AudioDeviceInfo.TYPE_HDMI, AudioFormat.ENCODING_PCM_16BIT, AudioOutput.STEREO_PCM)
        checkRoute(AudioDeviceInfo.TYPE_HDMI, AudioFormat.ENCODING_DOLBY_TRUEHD, AudioOutput.HDMI_EARC)
        checkRoute(AudioDeviceInfo.TYPE_HDMI, AudioFormat.ENCODING_DTS_HD, AudioOutput.HDMI_EARC)
        for (type in listOf(AudioDeviceInfo.TYPE_LINE_DIGITAL, AudioDeviceInfo.TYPE_HDMI_ARC, AudioDeviceInfo.TYPE_HDMI)) {
            val expected = if (type == AudioDeviceInfo.TYPE_LINE_DIGITAL) AudioOutput.OPTICAL_SPDIF else AudioOutput.STEREO_PCM
            checkRoute(type, AudioFormat.ENCODING_AC3, expected)
            checkRoute(type, AudioFormat.ENCODING_DTS, expected)
            checkRoute(type, AudioFormat.ENCODING_E_AC3, AudioOutput.STEREO_PCM)
            if (Build.VERSION.SDK_INT >= 28) {
                checkRoute(type, AudioFormat.ENCODING_E_AC3_JOC, AudioOutput.STEREO_PCM)
            }
        }
        val optical = AudioDeviceInfo.TYPE_LINE_DIGITAL
        val expected = if (Build.VERSION.SDK_INT >= 33) AudioOutput.OPTICAL_SPDIF else AudioOutput.STEREO_PCM
        checkRoute(optical, AudioFormat.ENCODING_AC3, expected, sinkEncoding = AudioFormat.ENCODING_PCM_16BIT)
        checkRoute(optical, AudioFormat.ENCODING_AC3, expected, sinkEncoding = AudioFormat.ENCODING_DTS)
        for (type in listOf(
            AudioDeviceInfo.TYPE_BUILTIN_SPEAKER,
            AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
            AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
        )) {
            checkRoute(type, AudioFormat.ENCODING_AC3, AudioOutput.STEREO_PCM)
        }
        try {
            for (mode in 1..3) {
                Settings.Global.putInt(app.contentResolver, "encoded_surround_output", mode)
                checkRoute(AudioDeviceInfo.TYPE_LINE_DIGITAL, AudioFormat.ENCODING_DTS, AudioOutput.STEREO_PCM)
            }
        } finally {
            Settings.Global.putInt(app.contentResolver, "encoded_surround_output", 0)
        }
    }

    @Test
    fun mainActivityHotplugUpdatesProfileWithoutRecreatingAndOnNewIntentDoesNotRecreate() {
        val app = RuntimeEnvironment.getApplication()
        val audioManager = app.getSystemService(AudioManager::class.java)!!
        val shadowAudio = shadowOf(audioManager)
        val earcCaps = earcTrueHdCapabilities()
        var currentCaps: AudioRouteCapabilities? = AudioRouteCapabilities()
        var probeCalls = 0
        MainActivity.audioRouteProbe = {
            probeCalls++
            currentCaps
        }
        MainActivity.defaultBrainUrl = { "http://127.0.0.1:1" }

        val recordedSettings = mutableListOf<String>()
        val controller = Robolectric.buildActivity(MainActivity::class.java).create().start().resume()
        try {
            val activity = controller.get()
            assertEquals(AudioOutput.STEREO_PCM, activity.currentProfile.audioOutput)
            // Cold start probes once in onCreate, not a second time synchronously in first onStart.
            assertEquals(1, probeCalls)
            activity.engine = recordingEngine(recordedSettings)

            // Flip probe to eARC; bare onNewIntent with unchanged override must NOT recreate the activity.
            currentCaps = earcCaps
            controller.newIntent(Intent(app, MainActivity::class.java))
            assertSame("onNewIntent must not recreate on incidental audio route drift", activity, controller.get())

            // Simulate HDMI hotplug event; debounce window must elapse before applying.
            val hdmiDevice = AudioDeviceInfoBuilder.newBuilder()
                .setType(AudioDeviceInfo.TYPE_HDMI)
                .build()
            shadowAudio.addOutputDevice(hdmiDevice, /* notifyListeners = */ true)
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(MainActivity.AUDIO_ROUTE_DEBOUNCE_MS - 200))
            assertEquals(AudioOutput.STEREO_PCM, activity.currentProfile.audioOutput)

            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(400))
            assertSame("hotplug must update live without recreating", activity, controller.get())
            assertEquals(AudioOutput.HDMI_EARC, activity.currentProfile.audioOutput)
            val latestSettings = JSONObject(recordedSettings.last())
            assertEquals("auto", latestSettings.getString("audio_output"))
            assertEquals("hdmi_earc", latestSettings.getString("resolved_audio_output"))

            // ACTION_HDMI_AUDIO_PLUG broadcast also triggers a debounced refresh.
            currentCaps = AudioRouteCapabilities()
            app.sendBroadcast(Intent(AudioManager.ACTION_HDMI_AUDIO_PLUG).putExtra(AudioManager.EXTRA_AUDIO_PLUG_STATE, 0))
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(MainActivity.AUDIO_ROUTE_DEBOUNCE_MS + 200))
            assertEquals(AudioOutput.STEREO_PCM, activity.currentProfile.audioOutput)

            // Promote back via ACTION_HDMI_AUDIO_PLUG plug-in, then verify transient drop + restore emits zero churn.
            currentCaps = earcCaps
            app.sendBroadcast(Intent(AudioManager.ACTION_HDMI_AUDIO_PLUG).putExtra(AudioManager.EXTRA_AUDIO_PLUG_STATE, 1))
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(MainActivity.AUDIO_ROUTE_DEBOUNCE_MS + 200))
            assertEquals(AudioOutput.HDMI_EARC, activity.currentProfile.audioOutput)

            val settingsCountBeforeFlap = recordedSettings.size
            val probesBeforeFlap = probeCalls
            currentCaps = AudioRouteCapabilities()
            shadowAudio.removeOutputDevice(hdmiDevice, /* notifyListeners = */ true)
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(500))
            currentCaps = earcCaps
            shadowAudio.addOutputDevice(hdmiDevice, /* notifyListeners = */ true)
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(MainActivity.AUDIO_ROUTE_DEBOUNCE_MS + 300))
            assertEquals(AudioOutput.HDMI_EARC, activity.currentProfile.audioOutput)
            assertEquals("transient HDMI flap must collapse into a single debounced probe", probesBeforeFlap + 1, probeCalls)
            assertTrue(
                "transient HDMI flap must never emit a stereo_pcm dip",
                recordedSettings.drop(settingsCountBeforeFlap)
                    .all { JSONObject(it).getString("resolved_audio_output") == "hdmi_earc" },
            )

            // Route change while stopped is picked up on next onStart().
            controller.pause().stop()
            currentCaps = AudioRouteCapabilities()
            controller.start().resume()
            assertSame(activity, controller.get())
            assertEquals(AudioOutput.STEREO_PCM, activity.currentProfile.audioOutput)
        } finally {
            controller.pause().stop().destroy()
        }
    }

    @Test
    fun mainActivityExplicitOverrideIgnoresAutoHotplugAndSettingsSwitchReconcilesProbing() {
        val app = RuntimeEnvironment.getApplication()
        ShadowBuild.setDevice("mdarcy")
        ShadowBuild.setModel("SHIELD Android TV")
        ProvisioningReceiver().onReceive(
            app, Intent(ProvisioningReceiver.ACTION_PROVISION).putExtra("audio_output", "stereo_pcm"),
        )

        val audioManager = app.getSystemService(AudioManager::class.java)!!
        val shadowAudio = shadowOf(audioManager)
        var probeCalls = 0
        var currentCaps: AudioRouteCapabilities? = earcTrueHdCapabilities()
        MainActivity.audioRouteProbe = {
            probeCalls++
            currentCaps
        }
        MainActivity.defaultBrainUrl = { "http://127.0.0.1:1" }

        val recordedSettings = mutableListOf<String>()
        val controller = Robolectric.buildActivity(MainActivity::class.java).create().start().resume()
        try {
            val activity = controller.get()
            activity.engine = recordingEngine(recordedSettings)
            assertEquals("mdarcy", activity.currentProfile.model)
            assertEquals(AudioOutput.STEREO_PCM, activity.currentProfile.audioOutput)
            val hdmiDevice = AudioDeviceInfoBuilder.newBuilder()
                .setType(AudioDeviceInfo.TYPE_HDMI)
                .build()
            shadowAudio.addOutputDevice(hdmiDevice, /* notifyListeners = */ true)
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(MainActivity.AUDIO_ROUTE_DEBOUNCE_MS + 500))
            assertEquals(AudioOutput.STEREO_PCM, activity.currentProfile.audioOutput)
            assertEquals("explicit override must skip audio route probing", 0, probeCalls)

            // Switching to AUTO via Settings probes live immediately and enables hotplug tracking.
            activity.onEngineCommand("""{"cmd":"set_playback_settings","audio_output":"auto"}""")
            assertEquals(AudioOutput.HDMI_EARC, activity.currentProfile.audioOutput)
            assertEquals(1, probeCalls)

            // Hotplug drop now updates live under AUTO.
            currentCaps = AudioRouteCapabilities()
            shadowAudio.removeOutputDevice(hdmiDevice, /* notifyListeners = */ true)
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(MainActivity.AUDIO_ROUTE_DEBOUNCE_MS + 300))
            assertEquals(AudioOutput.STEREO_PCM, activity.currentProfile.audioOutput)

            // Switching back to explicit optical_spdif stops hotplug probing.
            val probesBeforeOverride = probeCalls
            activity.onEngineCommand("""{"cmd":"set_playback_settings","audio_output":"optical_spdif"}""")
            assertEquals(AudioOutput.OPTICAL_SPDIF, activity.currentProfile.audioOutput)
            currentCaps = earcTrueHdCapabilities()
            shadowAudio.addOutputDevice(hdmiDevice, /* notifyListeners = */ true)
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(MainActivity.AUDIO_ROUTE_DEBOUNCE_MS + 300))
            assertEquals(AudioOutput.OPTICAL_SPDIF, activity.currentProfile.audioOutput)
            assertEquals(probesBeforeOverride, probeCalls)
        } finally {
            controller.pause().stop().destroy()
        }
    }

    @Test
    fun mainActivityProvisioningStereoToAutoProbesAndReconcilesListeners() {
        val app = RuntimeEnvironment.getApplication()
        val prefs = app.getSharedPreferences(MainActivity.PREFS, Context.MODE_PRIVATE)
        prefs.edit().putString(MainActivity.PREF_AUDIO_OUTPUT, "stereo_pcm").commit()

        val audioManager = app.getSystemService(AudioManager::class.java)!!
        val shadowAudio = shadowOf(audioManager)
        var currentCaps: AudioRouteCapabilities? = AudioRouteCapabilities()
        MainActivity.audioRouteProbe = { currentCaps }
        MainActivity.defaultBrainUrl = { "http://127.0.0.1:1" }

        val recordedSettings = mutableListOf<String>()
        val controller = Robolectric.buildActivity(MainActivity::class.java).create().start().resume()
        try {
            val firstActivity = controller.get()
            firstActivity.engine = recordingEngine(recordedSettings)
            assertEquals(AudioOutput.STEREO_PCM, firstActivity.currentProfile.audioOutput)

            // Case 1: provision stereo_pcm -> auto on stereo hardware (same resolved output).
            // Must NOT recreate, MUST update Settings UI to "auto", and MUST register hotplug listener.
            val seq1 = prefs.getLong(MainActivity.PREF_PROVISION_SEQ, 0L) + 1L
            prefs.edit()
                .remove(MainActivity.PREF_AUDIO_OUTPUT)
                .putLong(MainActivity.PREF_PROVISION_SEQ, seq1)
                .commit()
            assertSame("equal resolved output should not recreate", firstActivity, controller.get())
            assertEquals("auto", JSONObject(recordedSettings.last()).getString("audio_output"))

            // Because hotplug listener was registered, plugging in eARC now promotes live!
            currentCaps = earcTrueHdCapabilities()
            val hdmi = AudioDeviceInfoBuilder.newBuilder().setType(AudioDeviceInfo.TYPE_HDMI).build()
            shadowAudio.addOutputDevice(hdmi, /* notifyListeners = */ true)
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(MainActivity.AUDIO_ROUTE_DEBOUNCE_MS + 300))
            assertEquals(AudioOutput.HDMI_EARC, firstActivity.currentProfile.audioOutput)

            // Case 2: provision stereo_pcm, then provision auto while eARC hardware is attached ->
            // must probe live and recreate to HDMI_EARC!
            val seq2 = seq1 + 1L
            prefs.edit()
                .putString(MainActivity.PREF_AUDIO_OUTPUT, "stereo_pcm")
                .putLong(MainActivity.PREF_PROVISION_SEQ, seq2)
                .commit()
            shadowOf(Looper.getMainLooper()).idle()
            val stereoActivity = controller.get()
            assertNotSame(firstActivity, stereoActivity)
            assertEquals(AudioOutput.STEREO_PCM, stereoActivity.currentProfile.audioOutput)

            val seq3 = seq2 + 1L
            prefs.edit()
                .remove(MainActivity.PREF_AUDIO_OUTPUT)
                .putLong(MainActivity.PREF_PROVISION_SEQ, seq3)
                .commit()
            shadowOf(Looper.getMainLooper()).idle()
            val earcActivity = controller.get()
            assertNotSame("stereo_pcm -> auto on eARC hardware must probe and rebuild to HDMI_EARC", stereoActivity, earcActivity)
            assertEquals(AudioOutput.HDMI_EARC, earcActivity.currentProfile.audioOutput)
        } finally {
            controller.pause().stop().destroy()
        }
    }

    @Test
    fun mainActivityHotplugDefersDuringActivePlaybackAndFlushesAfterIdleDebounce() {
        val app = RuntimeEnvironment.getApplication()
        val audioManager = app.getSystemService(AudioManager::class.java)!!
        val shadowAudio = shadowOf(audioManager)
        var currentCaps: AudioRouteCapabilities? = AudioRouteCapabilities()
        MainActivity.audioRouteProbe = { currentCaps }
        MainActivity.defaultBrainUrl = { "http://127.0.0.1:1" }

        val controller = Robolectric.buildActivity(MainActivity::class.java).create().start().resume()
        try {
            val activity = controller.get()
            assertEquals(AudioOutput.STEREO_PCM, activity.currentProfile.audioOutput)

            // Enter active MEDIA mode via real engine play_stream command (URL will stay in MEDIA until stop).
            activity.onEngineCommand(
                """{"cmd":"play_stream","url":"http://127.0.0.1:1/video.mkv","title":"Test","badge":"4K"}""",
            )
            assertEquals(VelvetPlaybackController.Mode.MEDIA, activity.playbackMode)

            // Trigger eARC hotplug during playback and elapse past the debounce window.
            currentCaps = earcTrueHdCapabilities()
            val hdmi = AudioDeviceInfoBuilder.newBuilder().setType(AudioDeviceInfo.TYPE_HDMI).build()
            shadowAudio.addOutputDevice(hdmi, /* notifyListeners = */ true)
            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(MainActivity.AUDIO_ROUTE_DEBOUNCE_MS + 500))
            assertEquals(
                "hotplug must stay deferred while playback is active",
                AudioOutput.STEREO_PCM,
                activity.currentProfile.audioOutput,
            )

            // Stop playback: deferred refresh schedules debounced re-probe and promotes once settled.
            activity.onEngineCommand("""{"cmd":"stop"}""")
            shadowOf(Looper.getMainLooper()).idle()
            assertEquals(VelvetPlaybackController.Mode.IDLE, activity.playbackMode)
            // Not synchronous on the stop tick (gives restoreDisplayMode() resync time to settle).
            assertEquals(AudioOutput.STEREO_PCM, activity.currentProfile.audioOutput)

            shadowOf(Looper.getMainLooper()).idleFor(Duration.ofMillis(MainActivity.AUDIO_ROUTE_DEBOUNCE_MS + 300))
            assertEquals(AudioOutput.HDMI_EARC, activity.currentProfile.audioOutput)
        } finally {
            controller.pause().stop().destroy()
        }
    }
}
