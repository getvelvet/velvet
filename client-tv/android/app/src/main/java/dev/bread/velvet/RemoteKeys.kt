package dev.bread.velvet

import android.view.KeyEvent

/** Physical Fire TV / Chromecast remote keys, before playback context is applied. */
enum class RemoteKey {
    UP, DOWN, LEFT, RIGHT, SELECT, MENU, BACK, TRAILER,
    PLAY_PAUSE, PLAY, PAUSE, STOP, FAST_FORWARD, REWIND;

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
            else -> null
        }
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
