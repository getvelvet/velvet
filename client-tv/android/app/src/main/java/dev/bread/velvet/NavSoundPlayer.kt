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
    fun preload(sound: NavSound) = Unit

    fun play(sound: NavSound)

    fun release()
}

/**
 * Low-latency Android [SoundPool] player for Velvet's 10 living-room navigation sounds.
 *
 * Uses [AudioAttributes.USAGE_MEDIA] with [AudioAttributes.CONTENT_TYPE_SONIFICATION] so cues
 * scale naturally with the TV / soundbar volume and are never silently dropped by Fire OS
 * system-click settings, without ever requesting or ducking audio focus.
 *
 * Sounds are loaded lazily (one active cue via [preload], or on demand in [play] with immediate
 * playback once decoding finishes so Settings live-audition never drops the first cue).
 */
class SoundPoolNavSoundPlayer(
    context: Context,
    private val clock: () -> Long = SystemClock::elapsedRealtime,
) : NavSoundSink {
    private val appCtx: Context = context.applicationContext ?: context
    private val lock = Any()
    private var pool: SoundPool? = null
    private val soundIds = EnumMap<NavSound, Int>(NavSound::class.java)
    private val loaded = Collections.synchronizedSet(HashSet<Int>())
    @Volatile private var released = false
    @Volatile private var pendingSound: NavSound? = null
    @Volatile private var pendingSampleId: Int = 0
    private var stepIndex = 0
    private var lastSound: NavSound? = null
    private var lastPlayedAt = Long.MIN_VALUE / 2

    private fun ensurePoolLocked(): SoundPool? {
        if (released) return null
        pool?.let { return it }
        val attrs = AudioAttributes.Builder()
            .setUsage(AudioAttributes.USAGE_MEDIA)
            .setContentType(AudioAttributes.CONTENT_TYPE_SONIFICATION)
            .build()
        return SoundPool.Builder()
            .setMaxStreams(MAX_STREAMS)
            .setAudioAttributes(attrs)
            .build()
            .also { sp ->
                sp.setOnLoadCompleteListener { _, sampleId, status ->
                    if (status == 0) {
                        loaded.add(sampleId)
                        val pending = synchronized(lock) {
                            if (!released && pendingSampleId == sampleId) {
                                val s = pendingSound
                                pendingSound = null
                                pendingSampleId = 0
                                s
                            } else {
                                null
                            }
                        }
                        if (pending != null) {
                            playLoaded(sp, sampleId, pending)
                        }
                    } else {
                        Log.w(TAG, "Failed to load nav sound sampleId=$sampleId status=$status")
                    }
                }
                pool = sp
            }
    }

    override fun preload(sound: NavSound) {
        if (released || sound == NavSound.OFF) return
        val resId = rawResIdOf(sound) ?: return
        synchronized(lock) {
            if (released || soundIds.containsKey(sound)) return
            val sp = ensurePoolLocked() ?: return
            val sampleId = runCatching { sp.load(appCtx, resId, 1) }
                .onFailure { Log.w(TAG, "Could not load ${sound.wire}: ${it.message}") }
                .getOrDefault(0)
            if (sampleId != 0) soundIds[sound] = sampleId
        }
    }

    override fun play(sound: NavSound) {
        if (released || sound == NavSound.OFF) return
        val (sp, sampleId) = synchronized(lock) {
            if (released) return
            val existing = soundIds[sound]
            if (existing == null) {
                val resId = rawResIdOf(sound) ?: return
                val createdPool = ensurePoolLocked() ?: return
                val id = runCatching { createdPool.load(appCtx, resId, 1) }
                    .onFailure { Log.w(TAG, "Could not load ${sound.wire}: ${it.message}") }
                    .getOrDefault(0)
                if (id != 0) {
                    soundIds[sound] = id
                    pendingSound = sound
                    pendingSampleId = id
                }
                return
            }
            if (existing !in loaded) {
                pendingSound = sound
                pendingSampleId = existing
                return
            }
            pendingSound = null
            pendingSampleId = 0
            (pool ?: return) to existing
        }
        playLoaded(sp, sampleId, sound)
    }

    private fun playLoaded(sp: SoundPool, sampleId: Int, sound: NavSound) {
        if (released) return
        val now = clock()
        if (now - lastPlayedAt < MIN_INTERVAL_MS) return
        if (lastSound != sound) {
            stepIndex = 0
            lastSound = sound
        }
        val step = NavSoundPitchContour.stepFor(sound, stepIndex++)
        lastPlayedAt = now

        val volume = (MASTER_GAIN * step.gain).coerceIn(0f, 1f)
        sp.play(sampleId, volume, volume, 1, 0, step.rate)
    }

    override fun release() {
        val toRelease = synchronized(lock) {
            if (released) return
            released = true
            pendingSound = null
            pendingSampleId = 0
            loaded.clear()
            soundIds.clear()
            pool.also { pool = null }
        }
        if (toRelease != null) runCatching { toRelease.release() }
    }

    companion object {
        private const val TAG = "VelvetNavSound"
        private const val MAX_STREAMS = 4
        private const val MASTER_GAIN = 0.46f
        private const val MIN_INTERVAL_MS = 35L

        internal fun rawResIdOf(sound: NavSound): Int? = when (sound) {
            NavSound.OFF -> null
            NavSound.VELVET_FELT -> R.raw.nav_velvet_felt
            NavSound.PROJECTION_CLICK -> R.raw.nav_projection_click
            NavSound.SMOKED_GLASS -> R.raw.nav_smoked_glass
            NavSound.WARM_MARIMBA -> R.raw.nav_warm_marimba
            NavSound.LINEN_BRUSH -> R.raw.nav_linen_brush
            NavSound.OXBLOOD_KALIMBA -> R.raw.nav_oxblood_kalimba
            NavSound.SUEDE_TAP -> R.raw.nav_suede_tap
            NavSound.WALNUT_DETENT -> R.raw.nav_walnut_detent
            NavSound.FELT_PIANO -> R.raw.nav_felt_piano
            NavSound.AMBER_CHIME -> R.raw.nav_amber_chime
        }
    }
}
