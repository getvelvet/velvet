package dev.bread.velvet

import android.content.Context
import android.media.AudioAttributes
import android.media.SoundPool
import android.os.SystemClock
import android.util.Log
import java.util.Collections
import java.util.EnumMap

/** Playback sink for UI tile-navigation sounds. Tests replace it to verify playback cues. */
interface NavSoundSink {
    fun play(sound: NavSound)

    fun release()
}

/**
 * Low-latency Android [SoundPool] player for Velvet's 6 living-room navigation sounds.
 *
 * Uses [AudioAttributes.USAGE_MEDIA] with [AudioAttributes.CONTENT_TYPE_SONIFICATION] so cues
 * scale naturally with the TV / soundbar volume and are never silently dropped by Fire OS
 * system-click settings, without ever requesting or ducking audio focus.
 */
class SoundPoolNavSoundPlayer(
    context: Context,
    private val clock: () -> Long = SystemClock::elapsedRealtime,
) : NavSoundSink {
    private val pool: SoundPool
    private val soundIds = EnumMap<NavSound, Int>(NavSound::class.java)
    private val loaded = Collections.synchronizedSet(HashSet<Int>())
    @Volatile private var released = false
    private var stepIndex = 0
    private var lastSound: NavSound? = null
    private var lastPlayedAt = Long.MIN_VALUE / 2

    init {
        val attrs = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
            .build()
        pool = SoundPool.Builder()
            .setMaxStreams(MAX_STREAMS)
            .setAudioAttributes(attrs)
            .build()
        pool.setOnLoadCompleteListener { _, sampleId, status ->
            if (status == 0) {
                loaded.add(sampleId)
            } else {
                Log.w(TAG, "Failed to load nav sound sampleId=$sampleId status=$status")
            }
        }
        val appCtx = context.applicationContext ?: context
        for (sound in NavSound.entries) {
            val resId = rawResIdOf(sound) ?: continue
            val sampleId = runCatching { pool.load(appCtx, resId, 1) }
                .onFailure { Log.w(TAG, "Could not load ${sound.wire}: ${it.message}") }
                .getOrDefault(0)
            if (sampleId != 0) soundIds[sound] = sampleId
        }
    }

    override fun play(sound: NavSound) {
        if (released || sound == NavSound.OFF) return
        val sampleId = soundIds[sound] ?: return
        if (sampleId !in loaded) return

        val now = clock()
        if (now - lastPlayedAt < MIN_INTERVAL_MS) return
        if (lastSound != sound) {
            stepIndex = 0
            lastSound = sound
        }
        val step = NavSoundPitchContour.stepFor(sound, stepIndex++)
        lastPlayedAt = now

        val volume = (MASTER_GAIN * step.gain).coerceIn(0f, 1f)
        pool.play(sampleId, volume, volume, 1, 0, step.rate)
    }

    override fun release() {
        if (released) return
        released = true
        loaded.clear()
        soundIds.clear()
        runCatching { pool.release() }
    }

    companion object {
        private const val TAG = "VelvetNavSound"
        private const val MAX_STREAMS = 4
        private const val MASTER_GAIN = 0.58f
        private const val MIN_INTERVAL_MS = 35L

        internal fun rawResIdOf(sound: NavSound): Int? = when (sound) {
            NavSound.OFF -> null
            NavSound.VELVET_FELT -> R.raw.nav_velvet_felt
            NavSound.PROJECTION_CLICK -> R.raw.nav_projection_click
            NavSound.SMOKED_GLASS -> R.raw.nav_smoked_glass
            NavSound.WARM_MARIMBA -> R.raw.nav_warm_marimba
            NavSound.CURTAIN_WHISPER -> R.raw.nav_curtain_whisper
            NavSound.CHAMPAGNE_PLUCK -> R.raw.nav_champagne_pluck
        }
    }
}
