@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.annotation.TargetApi
import android.content.BroadcastReceiver
import android.content.Context
import android.content.Intent
import android.content.IntentFilter
import android.database.ContentObserver
import android.media.AudioAttributes
import android.media.AudioDeviceCallback
import android.media.AudioDeviceInfo
import android.media.AudioFormat
import android.media.AudioManager
import android.media.AudioProfile
import android.media.AudioTrack
import android.os.Build
import android.os.Handler
import android.provider.Settings
import androidx.media3.common.C
import androidx.media3.exoplayer.audio.AudioCapabilities

/**
 * Thin Android SDK / Media3 adapter that collects raw audio route and bitstream capability facts
 * into a pure [AudioRouteCapabilities] snapshot for [DeviceProfiles.detectAutoAudioOutput].
 *
 * Newer device types, encodings and routing calls are gated by `Build.VERSION.SDK_INT`.
 */
object AudioRouteProbe {
    private const val SETTING_ENCODED_SURROUND_OUTPUT = "encoded_surround_output"
    private const val ENCODED_SURROUND_OUTPUT_AUTO = 0
    private const val PROBE_SAMPLE_RATE_HZ = 48_000

    /** Live handle for active audio route / HDMI plug / surround setting callbacks. Safe to call [unregister] repeatedly. */
    class HotplugHandle(
        private val unregisterAction: () -> Unit,
    ) {
        private var active = true

        fun unregister() {
            if (!active) return
            active = false
            runCatching { unregisterAction() }
        }
    }

    /**
     * Probes the current audio routing and passthrough capabilities for movie playback.
     * Returns `null` if [AudioManager] is unavailable or probing fails unexpectedly.
     */
    fun probe(context: Context): AudioRouteCapabilities? = runCatching {
        val audioManager = context.getSystemService(AudioManager::class.java) ?: return null
        val media3Attrs = VelvetPlaybackController.movieAudio
        val platformAttrs = media3Attrs.audioAttributesV21.audioAttributes

        val surroundSettingUntrusted = readSurroundSettingUntrusted(context)
        val connectedDevices = runCatching {
            audioManager.getDevices(AudioManager.GET_DEVICES_OUTPUTS).orEmpty().toList()
        }.getOrDefault(emptyList())
        val connectedSinks = connectedDevices.map(::toSinkCapabilities)

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            val routedDevices = Api33.getRoutedDevices(audioManager, platformAttrs)
            // Fail closed on API 33+ when the authoritative routed-device query fails or is empty.
            val routedSinks = routedDevices?.map(::toSinkCapabilities) ?: emptyList()
            val directEncodings = Api33.getDirectEncodings(audioManager, platformAttrs)
            val directLossless = directEncodings.any(::isLosslessEncoding)
            return AudioRouteCapabilities(
                routedSinks = routedSinks,
                connectedSinks = connectedSinks,
                directEncodings = directEncodings,
                hasDirectPlaybackProbe = true,
                directPlaybackLosslessConfirmed = directLossless,
                surroundSettingUntrusted = surroundSettingUntrusted,
            )
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            // API 29–32: match Media3 1.6.1's direct-playback oracle (`AudioTrack.isDirectPlaybackSupported`)
            // and do not merge raw `ACTION_HDMI_AUDIO_PLUG` extras (which lack IEC61937 encapsulation
            // metadata and ignore Surround Sound = Never/Manual).
            val directLossless = Api29.isDirectLosslessSupported(platformAttrs)
            return AudioRouteCapabilities(
                routedSinks = null,
                connectedSinks = connectedSinks,
                directEncodings = emptySet(),
                hasDirectPlaybackProbe = true,
                directPlaybackLosslessConfirmed = directLossless,
                surroundSettingUntrusted = surroundSettingUntrusted,
            )
        }

        // API 25–28: delegate passthrough encoding discovery to Media3 `AudioCapabilities`, which
        // reads sticky `ACTION_HDMI_AUDIO_PLUG` while respecting Bluetooth and Amazon/Xiaomi
        // `use_external_surround_sound_flag`.
        val directEncodings = readMedia3LosslessEncodings(context, media3Attrs)
        AudioRouteCapabilities(
            routedSinks = null,
            connectedSinks = connectedSinks,
            directEncodings = directEncodings,
            hasDirectPlaybackProbe = false,
            directPlaybackLosslessConfirmed = false,
            surroundSettingUntrusted = surroundSettingUntrusted,
        )
    }.getOrNull()

    /**
     * Registers audio output device, HDMI audio plug, and global surround-sound setting callbacks
     * on [handler]. Callers should debounce [onChanged] because Android delivers initial device
     * lists on registration and HDMI mode switches can transiently flap audio devices.
     */
    fun registerHotplugListener(
        context: Context,
        handler: Handler,
        onChanged: () -> Unit,
    ): HotplugHandle? {
        val audioManager = context.getSystemService(AudioManager::class.java) ?: return null
        val deviceCallback = object : AudioDeviceCallback() {
            override fun onAudioDevicesAdded(addedDevices: Array<out AudioDeviceInfo>?) {
                onChanged()
            }

            override fun onAudioDevicesRemoved(removedDevices: Array<out AudioDeviceInfo>?) {
                onChanged()
            }
        }
        val deviceCallbackRegistered = runCatching {
            audioManager.registerAudioDeviceCallback(deviceCallback, handler)
            true
        }.getOrDefault(false)

        val plugReceiver = object : BroadcastReceiver() {
            override fun onReceive(ctx: Context?, intent: Intent?) {
                if (intent?.action == AudioManager.ACTION_HDMI_AUDIO_PLUG) {
                    onChanged()
                }
            }
        }
        val plugFilter = IntentFilter(AudioManager.ACTION_HDMI_AUDIO_PLUG)
        val plugRegistered = runCatching {
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
                Api33.registerHdmiPlugReceiver(context, plugReceiver, plugFilter)
            } else {
                @Suppress("UnspecifiedRegisterReceiverFlag")
                context.registerReceiver(plugReceiver, plugFilter)
            }
            true
        }.getOrDefault(false)

        val surroundObserver = object : ContentObserver(handler) {
            override fun onChange(selfChange: Boolean) {
                onChanged()
            }
        }
        val surroundObserverRegistered = runCatching {
            val uri = Settings.Global.getUriFor(SETTING_ENCODED_SURROUND_OUTPUT) ?: return@runCatching false
            context.contentResolver.registerContentObserver(uri, false, surroundObserver)
            true
        }.getOrDefault(false)

        if (!deviceCallbackRegistered && !plugRegistered && !surroundObserverRegistered) return null

        return HotplugHandle {
            if (deviceCallbackRegistered) {
                runCatching { audioManager.unregisterAudioDeviceCallback(deviceCallback) }
            }
            if (plugRegistered) {
                runCatching { context.unregisterReceiver(plugReceiver) }
            }
            if (surroundObserverRegistered) {
                runCatching { context.contentResolver.unregisterContentObserver(surroundObserver) }
            }
        }
    }

    private fun readSurroundSettingUntrusted(context: Context): Boolean = runCatching {
        Settings.Global.getInt(
            context.contentResolver,
            SETTING_ENCODED_SURROUND_OUTPUT,
            ENCODED_SURROUND_OUTPUT_AUTO,
        ) != ENCODED_SURROUND_OUTPUT_AUTO
    }.getOrDefault(true)

    private fun readMedia3LosslessEncodings(
        context: Context,
        attrs: androidx.media3.common.AudioAttributes,
    ): Set<AudioPassthroughEncoding> = runCatching {
        val caps = AudioCapabilities.getCapabilities(context, attrs, null)
        buildSet {
            if (caps.supportsEncoding(C.ENCODING_DOLBY_TRUEHD)) {
                add(AudioPassthroughEncoding.DOLBY_TRUEHD)
            }
            if (caps.supportsEncoding(C.ENCODING_DTS_HD)) {
                add(AudioPassthroughEncoding.DTS_HD)
            }
        }
    }.getOrDefault(emptySet())

    private fun toSinkCapabilities(device: AudioDeviceInfo): AudioSinkCapabilities {
        val kind = mapDeviceType(device.type)
        val encodings = extractDeviceEncodings(device)
        return AudioSinkCapabilities(kind = kind, encodings = encodings)
    }

    private fun extractDeviceEncodings(device: AudioDeviceInfo): Set<AudioPassthroughEncoding> = runCatching {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            val fromProfiles = Api31.extractUsableProfileEncodings(device)
            if (fromProfiles != null) return fromProfiles
        }
        device.encodings.map(::mapEncoding).toSet()
    }.getOrDefault(emptySet())

    internal fun mapDeviceType(type: Int): AudioSinkKind {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            Api34.mapDeviceType(type)?.let { return it }
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.TIRAMISU) {
            Api33.mapDeviceType(type)?.let { return it }
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) {
            Api31.mapDeviceType(type)?.let { return it }
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.R) {
            Api30.mapDeviceType(type)?.let { return it }
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P && type == AudioDeviceInfo.TYPE_HEARING_AID) {
            return AudioSinkKind.BLUETOOTH
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O && type == AudioDeviceInfo.TYPE_USB_HEADSET) {
            return AudioSinkKind.USB_OR_WIRED
        }
        return when (type) {
            AudioDeviceInfo.TYPE_HDMI -> AudioSinkKind.HDMI
            AudioDeviceInfo.TYPE_HDMI_ARC -> AudioSinkKind.HDMI_ARC
            AudioDeviceInfo.TYPE_LINE_DIGITAL -> AudioSinkKind.OPTICAL_SPDIF
            AudioDeviceInfo.TYPE_BUILTIN_SPEAKER -> AudioSinkKind.BUILTIN_SPEAKER
            AudioDeviceInfo.TYPE_BLUETOOTH_A2DP,
            AudioDeviceInfo.TYPE_BLUETOOTH_SCO,
            -> AudioSinkKind.BLUETOOTH
            AudioDeviceInfo.TYPE_USB_ACCESSORY,
            AudioDeviceInfo.TYPE_USB_DEVICE,
            AudioDeviceInfo.TYPE_WIRED_HEADSET,
            AudioDeviceInfo.TYPE_WIRED_HEADPHONES,
            AudioDeviceInfo.TYPE_LINE_ANALOG,
            AudioDeviceInfo.TYPE_AUX_LINE,
            AudioDeviceInfo.TYPE_DOCK,
            -> AudioSinkKind.USB_OR_WIRED
            else -> AudioSinkKind.OTHER
        }
    }

    internal fun mapEncoding(encoding: Int): AudioPassthroughEncoding {
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.UPSIDE_DOWN_CAKE) {
            Api34.mapEncoding(encoding)?.let { return it }
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            Api29.mapEncoding(encoding)?.let { return it }
        }
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P && encoding == AudioFormat.ENCODING_E_AC3_JOC) {
            return AudioPassthroughEncoding.EAC3_JOC
        }
        return when (encoding) {
            AudioFormat.ENCODING_DOLBY_TRUEHD -> AudioPassthroughEncoding.DOLBY_TRUEHD
            AudioFormat.ENCODING_DTS_HD -> AudioPassthroughEncoding.DTS_HD
            AudioFormat.ENCODING_E_AC3 -> AudioPassthroughEncoding.EAC3
            AudioFormat.ENCODING_AC3 -> AudioPassthroughEncoding.AC3
            AudioFormat.ENCODING_DTS -> AudioPassthroughEncoding.DTS
            AudioFormat.ENCODING_PCM_16BIT,
            AudioFormat.ENCODING_PCM_8BIT,
            AudioFormat.ENCODING_PCM_FLOAT,
            -> AudioPassthroughEncoding.PCM
            else -> AudioPassthroughEncoding.OTHER
        }
    }

    private fun isLosslessEncoding(encoding: AudioPassthroughEncoding): Boolean =
        encoding == AudioPassthroughEncoding.DOLBY_TRUEHD ||
            encoding == AudioPassthroughEncoding.DTS_HD

    @TargetApi(Build.VERSION_CODES.Q)
    private object Api29 {
        fun mapEncoding(encoding: Int): AudioPassthroughEncoding? = when (encoding) {
            AudioFormat.ENCODING_DOLBY_MAT -> AudioPassthroughEncoding.DOLBY_MAT
            else -> null
        }

        @Suppress("DEPRECATION")
        fun isDirectLosslessSupported(attrs: AudioAttributes): Boolean {
            val candidates = intArrayOf(
                AudioFormat.ENCODING_DOLBY_TRUEHD,
                AudioFormat.ENCODING_DTS_HD,
            )
            return candidates.any { encoding ->
                runCatching {
                    val format = AudioFormat.Builder()
                        .setEncoding(encoding)
                        .setSampleRate(PROBE_SAMPLE_RATE_HZ)
                        .setChannelMask(AudioFormat.CHANNEL_OUT_STEREO)
                        .build()
                    AudioTrack.isDirectPlaybackSupported(format, attrs)
                }.getOrDefault(false)
            }
        }
    }

    @TargetApi(Build.VERSION_CODES.R)
    private object Api30 {
        fun mapDeviceType(type: Int): AudioSinkKind? = when (type) {
            AudioDeviceInfo.TYPE_BUILTIN_SPEAKER_SAFE -> AudioSinkKind.BUILTIN_SPEAKER
            else -> null
        }
    }

    @TargetApi(Build.VERSION_CODES.S)
    private object Api31 {
        fun mapDeviceType(type: Int): AudioSinkKind? = when (type) {
            AudioDeviceInfo.TYPE_HDMI_EARC -> AudioSinkKind.HDMI_EARC
            AudioDeviceInfo.TYPE_BLE_HEADSET,
            AudioDeviceInfo.TYPE_BLE_SPEAKER,
            -> AudioSinkKind.BLUETOOTH
            else -> null
        }

        /**
         * Returns mapped encodings from [AudioDeviceInfo.getAudioProfiles] skipping app-side
         * IEC61937 profiles (which Media3 1.6.1 cannot use). Returns `null` when the device
         * reports no [AudioProfile] entries at all so the caller can fall back to `getEncodings()`.
         */
        fun extractUsableProfileEncodings(device: AudioDeviceInfo): Set<AudioPassthroughEncoding>? {
            val profiles = device.audioProfiles
            if (profiles.isEmpty()) return null
            return profiles
                .asSequence()
                .filter { it.encapsulationType != AudioProfile.AUDIO_ENCAPSULATION_TYPE_IEC61937 }
                .map { mapEncoding(it.format) }
                .toSet()
        }
    }

    @TargetApi(Build.VERSION_CODES.TIRAMISU)
    private object Api33 {
        fun mapDeviceType(type: Int): AudioSinkKind? = when (type) {
            AudioDeviceInfo.TYPE_BLE_BROADCAST -> AudioSinkKind.BLUETOOTH
            else -> null
        }

        fun getRoutedDevices(
            audioManager: AudioManager,
            attrs: AudioAttributes,
        ): List<AudioDeviceInfo>? = runCatching {
            audioManager.getAudioDevicesForAttributes(attrs)
        }.getOrNull()

        fun getDirectEncodings(
            audioManager: AudioManager,
            attrs: AudioAttributes,
        ): Set<AudioPassthroughEncoding> = runCatching {
            audioManager.getDirectProfilesForAttributes(attrs)
                .asSequence()
                .filter { it.encapsulationType != AudioProfile.AUDIO_ENCAPSULATION_TYPE_IEC61937 }
                .map { mapEncoding(it.format) }
                .toSet()
        }.getOrDefault(emptySet())

        fun registerHdmiPlugReceiver(
            context: Context,
            receiver: BroadcastReceiver,
            filter: IntentFilter,
        ) {
            context.registerReceiver(receiver, filter, Context.RECEIVER_NOT_EXPORTED)
        }
    }

    @TargetApi(Build.VERSION_CODES.UPSIDE_DOWN_CAKE)
    private object Api34 {
        fun mapDeviceType(type: Int): AudioSinkKind? = when (type) {
            AudioDeviceInfo.TYPE_DOCK_ANALOG -> AudioSinkKind.USB_OR_WIRED
            else -> null
        }

        fun mapEncoding(encoding: Int): AudioPassthroughEncoding? = when (encoding) {
            AudioFormat.ENCODING_DTS_HD_MA -> AudioPassthroughEncoding.DTS_HD_MA
            else -> null
        }
    }
}
