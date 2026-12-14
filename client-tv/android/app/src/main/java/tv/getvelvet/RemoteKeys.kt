package tv.getvelvet

import android.view.KeyEvent

/** Physical Fire TV / Chromecast remote keys, before playback context is applied. */
enum class RemoteKey {
    UP, DOWN, LEFT, RIGHT, SELECT, MENU, BACK, TRAILER,
    PLAY_PAUSE, PLAY, PAUSE, STOP, FAST_FORWARD, REWIND, NEXT, PREVIOUS,
    DIGIT_0, DIGIT_1, DIGIT_2, DIGIT_3, DIGIT_4, DIGIT_5, DIGIT_6, DIGIT_7, DIGIT_8, DIGIT_9;

    fun toDigitAction(): DpadAction? = when (this) {
        DIGIT_0 -> DpadAction.DIGIT_0
        DIGIT_1 -> DpadAction.DIGIT_1
        DIGIT_2 -> DpadAction.DIGIT_2
        DIGIT_3 -> DpadAction.DIGIT_3
        DIGIT_4 -> DpadAction.DIGIT_4
        DIGIT_5 -> DpadAction.DIGIT_5
        DIGIT_6 -> DpadAction.DIGIT_6
        DIGIT_7 -> DpadAction.DIGIT_7
        DIGIT_8 -> DpadAction.DIGIT_8
        DIGIT_9 -> DpadAction.DIGIT_9
        else -> null
    }

    companion object {
        fun fromKeyCode(keyCode: Int): RemoteKey? = when (keyCode) {
            KeyEvent.KEYCODE_DPAD_UP -> UP
            KeyEvent.KEYCODE_DPAD_DOWN -> DOWN
            KeyEvent.KEYCODE_DPAD_LEFT -> LEFT
            KeyEvent.KEYCODE_DPAD_RIGHT -> RIGHT
            KeyEvent.KEYCODE_DPAD_CENTER,
            KeyEvent.KEYCODE_ENTER,
            KeyEvent.KEYCODE_NUMPAD_ENTER,
            KeyEvent.KEYCODE_BUTTON_A,
            -> SELECT
            KeyEvent.KEYCODE_MENU -> MENU
            KeyEvent.KEYCODE_BACK,
            KeyEvent.KEYCODE_ESCAPE,
            KeyEvent.KEYCODE_BUTTON_B,
            -> BACK
            // Neither remote has a trailer button. INFO covers CEC and universal remotes,
            // T covers keyboards and `adb shell input keyevent KEYCODE_T`.
            KeyEvent.KEYCODE_INFO,
            KeyEvent.KEYCODE_BUTTON_Y,
            KeyEvent.KEYCODE_T,
            -> TRAILER
            KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE -> PLAY_PAUSE
            KeyEvent.KEYCODE_MEDIA_PLAY -> PLAY
            KeyEvent.KEYCODE_MEDIA_PAUSE -> PAUSE
            KeyEvent.KEYCODE_MEDIA_STOP -> STOP
            KeyEvent.KEYCODE_MEDIA_FAST_FORWARD -> FAST_FORWARD
            KeyEvent.KEYCODE_MEDIA_REWIND -> REWIND
            KeyEvent.KEYCODE_MEDIA_NEXT,
            KeyEvent.KEYCODE_MEDIA_SKIP_FORWARD,
            -> NEXT
            KeyEvent.KEYCODE_MEDIA_PREVIOUS,
            KeyEvent.KEYCODE_MEDIA_SKIP_BACKWARD,
            -> PREVIOUS
            KeyEvent.KEYCODE_0, KeyEvent.KEYCODE_NUMPAD_0 -> DIGIT_0
            KeyEvent.KEYCODE_1, KeyEvent.KEYCODE_NUMPAD_1 -> DIGIT_1
            KeyEvent.KEYCODE_2, KeyEvent.KEYCODE_NUMPAD_2 -> DIGIT_2
            KeyEvent.KEYCODE_3, KeyEvent.KEYCODE_NUMPAD_3 -> DIGIT_3
            KeyEvent.KEYCODE_4, KeyEvent.KEYCODE_NUMPAD_4 -> DIGIT_4
            KeyEvent.KEYCODE_5, KeyEvent.KEYCODE_NUMPAD_5 -> DIGIT_5
            KeyEvent.KEYCODE_6, KeyEvent.KEYCODE_NUMPAD_6 -> DIGIT_6
            KeyEvent.KEYCODE_7, KeyEvent.KEYCODE_NUMPAD_7 -> DIGIT_7
            KeyEvent.KEYCODE_8, KeyEvent.KEYCODE_NUMPAD_8 -> DIGIT_8
            KeyEvent.KEYCODE_9, KeyEvent.KEYCODE_NUMPAD_9 -> DIGIT_9
            else -> null
        }
    }
}

/**
 * Next / Previous (and Skip Forward / Skip Backward) media keys. During MEDIA playback with the
 * engine present, the first key-down becomes one chapter hop (`media_next` / `media_prev`) and
 * auto-repeats plus the matching key-up are consumed so a held key never machine-guns chapters.
 * Anywhere else the key is left to the platform exactly as before these keys were mapped.
 */
object MediaKeyRouting {
    enum class Route { FORWARD, SWALLOW, PASS_THROUGH }

    fun route(inMediaPlayback: Boolean, enginePresent: Boolean, down: Boolean, repeatCount: Int): Route = when {
        !inMediaPlayback || !enginePresent -> Route.PASS_THROUGH
        down && repeatCount == 0 -> Route.FORWARD
        else -> Route.SWALLOW
    }
}

/**
 * Splits the OK button into Select (released early) and LongSelect (held). LongSelect fires
 * while the key is still down, so the source picker opens without waiting for release.
 */
class SelectPressTracker(
    private val schedule: (Runnable, Long) -> Unit,
    private val cancel: (Runnable) -> Unit,
    private val onSelect: () -> Unit,
    private val onLongSelect: () -> Unit,
    private val longPressMs: Long = 500,
) {
    private var pressed = false
    private var longFired = false

    private val longPress = Runnable {
        if (pressed && !longFired) {
            longFired = true
            onLongSelect()
        }
    }

    fun down(repeatCount: Int) {
        if (repeatCount != 0 || pressed) return
        pressed = true
        longFired = false
        schedule(longPress, longPressMs)
    }

    fun up(canceled: Boolean = false) {
        // A release whose press we never saw (focus arrived mid-press) is not a click.
        val wasClick = pressed && !longFired && !canceled
        reset()
        if (wasClick) onSelect()
    }

    fun reset() {
        pressed = false
        cancel(longPress)
    }
}

/**
 * Kodi-style progressive tap-to-skip tracker (10s/15s/30s -> 30s -> 1m -> 3m -> 5m -> 10m -> 30m)
 * paired with continuous hold-to-scrub on key repeats. Mirrors `client-tv/engine/src/core/state.zig`
 * for fallback-canvas playback and legacy native libraries that lack `nativeOnSeekInput`.
 */
class ProgressiveSeekTracker(
    private val schedule: (Runnable, Long) -> Unit,
    private val cancel: (Runnable) -> Unit,
    private val baseStepSecs: () -> Int,
    private val positionAndDuration: () -> Pair<Double, Double>,
    private val onPreview: (targetSecs: Double, deltaLabel: String) -> Unit,
    private val onCommit: (targetSecs: Double) -> Unit,
    private val onCleared: () -> Unit = {},
    private val commitDelayMs: Long = COMMIT_DELAY_MS,
) {
    private var active = false
    private var anchorSecs = 0.0
    private var stepIdx = 0
    private var holdTargetSecs: Double? = null

    private val commitTask = Runnable { commit() }

    val isActive: Boolean get() = active

    fun tap(direction: Int) {
        if (direction == 0) return
        val dir = if (direction < 0) -1 else 1
        val base = baseStepSecs()
        val (pos, dur) = positionAndDuration()
        if (!active) {
            anchorSecs = holdTargetSecs ?: pos
            holdTargetSecs = null
            active = true
            stepIdx = dir
        } else {
            val curDelta = deltaSecsForStep(base, stepIdx).toDouble()
            val curRaw = anchorSecs + curDelta
            val atMin = dir < 0 && stepIdx <= 0 && curRaw <= 0.0
            val atMax = dir > 0 && stepIdx >= 0 && dur > 0.0 && curRaw >= dur
            if (!atMin && !atMax) stepIdx += dir
        }
        val delta = deltaSecsForStep(base, stepIdx)
        val target = clampPos(anchorSecs + delta, dur)
        cancel(commitTask)
        schedule(commitTask, commitDelayMs)
        onPreview(target, formatDelta(delta))
    }

    fun holdRepeat(direction: Int) {
        if (direction == 0) return
        val dir = if (direction < 0) -1 else 1
        val base = baseStepSecs().toDouble()
        val (pos, dur) = positionAndDuration()
        val basePos = if (active) {
            val delta = deltaSecsForStep(baseStepSecs(), stepIdx)
            cancel(commitTask)
            active = false
            stepIdx = 0
            clampPos(anchorSecs + delta, dur)
        } else {
            holdTargetSecs ?: pos
        }
        val target = clampPos(basePos + dir * base, dur)
        holdTargetSecs = target
        onCleared()
        onCommit(target)
    }

    fun commit() {
        if (!active) return
        cancel(commitTask)
        val delta = deltaSecsForStep(baseStepSecs(), stepIdx)
        val (_, dur) = positionAndDuration()
        val target = clampPos(anchorSecs + delta, dur)
        active = false
        stepIdx = 0
        holdTargetSecs = null
        onCleared()
        if (delta != 0) onCommit(target)
    }

    fun clearHoldAnchor() {
        holdTargetSecs = null
    }

    fun reset() {
        val wasActive = active
        cancel(commitTask)
        active = false
        stepIdx = 0
        holdTargetSecs = null
        if (wasActive) onCleared()
    }

    companion object {
        const val COMMIT_DELAY_MS = 750L

        private val RUNGS_10 = intArrayOf(10, 30, 60, 180, 300, 600, 1800)
        private val RUNGS_15 = intArrayOf(15, 30, 60, 180, 300, 600, 1800)
        private val RUNGS_30 = intArrayOf(30, 60, 180, 300, 600, 1800)

        fun deltaSecsForStep(baseSecs: Int, stepIdx: Int): Int {
            if (stepIdx == 0) return 0
            val sign = if (stepIdx < 0) -1 else 1
            val mag = kotlin.math.abs(stepIdx)
            val rungs = when (baseSecs) {
                10 -> RUNGS_10
                30 -> RUNGS_30
                else -> RUNGS_15
            }
            val absDelta = if (mag <= rungs.size) {
                rungs[mag - 1]
            } else {
                val extra = (mag - rungs.size + 1).toLong()
                (extra * rungs.last()).coerceAtMost(86_400L).toInt()
            }
            return sign * absDelta
        }

        fun formatDelta(deltaSecs: Int): String {
            if (deltaSecs == 0) return "0s"
            val sign = if (deltaSecs < 0) "-" else "+"
            val abs = kotlin.math.abs(deltaSecs)
            return when {
                abs < 60 -> "$sign${abs}s"
                abs < 3600 -> {
                    val m = abs / 60
                    val rem = abs % 60
                    if (rem == 0) "$sign${m}m" else "$sign${m}m ${rem}s"
                }
                else -> {
                    val h = abs / 3600
                    val m = (abs % 3600) / 60
                    if (m == 0) "$sign${h}h" else "$sign${h}h ${m}m"
                }
            }
        }

        private fun clampPos(secs: Double, durSecs: Double): Double {
            val nonNeg = secs.coerceAtLeast(0.0)
            return if (durSecs > 0.0) nonNeg.coerceAtMost(durSecs) else nonNeg
        }
    }
}
