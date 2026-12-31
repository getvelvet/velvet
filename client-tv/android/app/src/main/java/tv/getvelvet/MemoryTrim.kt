package tv.getvelvet

import android.content.ComponentCallbacks2

/**
 * What an `onTrimMemory` level asks Velvet to give back.
 *
 * The levels are not one scale: the on-screen `RUNNING_*` pressure levels (5, 10, 15) sit below
 * `UI_HIDDEN` (20), which only says the UI went away. So `RUNNING_CRITICAL` is more urgent than
 * `UI_HIDDEN`, and a single `level >=` threshold gets one of them wrong. Android 14+ delivers
 * only `UI_HIDDEN` and `BACKGROUND`.
 */
@Suppress("DEPRECATION") // RUNNING_CRITICAL is deprecated from API 34 but still sent below it.
internal enum class MemoryTrim {
    NONE,

    /** Copies that are cheap to rebuild. GPU textures and the prewarmed player stay. */
    STAGING,

    /** [STAGING], plus the idle player and, while nothing is on screen, the GPU textures. */
    RELEASE,
    ;

    companion object {
        fun of(level: Int): MemoryTrim = when {
            level >= ComponentCallbacks2.TRIM_MEMORY_BACKGROUND -> RELEASE
            level >= ComponentCallbacks2.TRIM_MEMORY_UI_HIDDEN -> STAGING
            level >= ComponentCallbacks2.TRIM_MEMORY_RUNNING_CRITICAL -> RELEASE
            else -> NONE
        }
    }
}
