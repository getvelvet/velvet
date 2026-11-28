package dev.bread.velvet

import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.LinearGradient
import android.graphics.Paint
import android.graphics.RadialGradient
import android.graphics.RectF
import android.graphics.Shader
import android.graphics.Typeface
import android.text.TextPaint
import android.text.TextUtils
import android.view.View
import java.text.SimpleDateFormat
import java.util.Date
import java.util.Locale

/**
 * Shown when `libvelvet_engine.so` is missing or fails, so the APK still boots, pairs and
 * plays what the phone remote sends. Opaque while idle; transparent over playing video.
 * Laid out in the same 1920x1080 virtual space as the engine UI.
 */
@SuppressLint("ViewConstructor")
class VelvetFallbackView(context: Context, private val engineReason: String) : View(context) {

    data class State(
        val brainUrl: String = "",
        val status: VelvetBrainClient.Status? = null,
        val pairCode: String? = null,
        val remoteUrl: String? = null,
        val irohId: String? = null,
        val library: String? = null,
        val deviceLine: String = "",
        val lastInput: String? = null,
        val playback: VelvetPlaybackController.Snapshot? = null,
        val osdVisible: Boolean = false,
    )

    var state = State()
        set(value) {
            if (field == value) return
            field = value
            invalidate()
        }

    private val fill = Paint(Paint.ANTI_ALIAS_FLAG)
    private val text = TextPaint(Paint.ANTI_ALIAS_FLAG)
    private val rect = RectF()
    private val display = Typeface.create("sans-serif-medium", Typeface.NORMAL)
    private val body = Typeface.create("sans-serif", Typeface.NORMAL)
    private val mono = Typeface.MONOSPACE
    private val halo = RadialGradient(
        260f, 120f, 1100f,
        intArrayOf(Color.argb(46, 139, 124, 255), Color.argb(14, 139, 124, 255), Color.TRANSPARENT),
        floatArrayOf(0f, 0.45f, 1f),
        Shader.TileMode.CLAMP,
    )
    private val scrim = LinearGradient(
        0f, 640f, 0f, 1080f,
        Color.TRANSPARENT, Color.argb(235, 6, 5, 12), Shader.TileMode.CLAMP,
    )

    override fun onDraw(canvas: Canvas) {
        canvas.save()
        canvas.scale(width / 1920f, height / 1080f)
        when (state.playback?.mode) {
            VelvetPlaybackController.Mode.MEDIA -> if (state.osdVisible) drawOsd(canvas)
            VelvetPlaybackController.Mode.TRAILER -> drawTrailerPill(canvas)
            else -> drawStatus(canvas)
        }
        canvas.restore()
    }

    private fun drawStatus(canvas: Canvas) {
        canvas.drawColor(CANVAS)
        fill.shader = halo
        canvas.drawRect(0f, 0f, 1920f, 1080f, fill)
        fill.shader = null

        label(canvas, "VELVET", 120f, 170f, 76f, TEXT, display, tracking = 0.22f)
        label(canvas, "Standalone shell · waiting for the TV interface engine", 122f, 222f, 26f, MUTED)

        // Brain card
        card(canvas, 120f, 288f, 920f, 820f)
        label(canvas, "Brain", 168f, 356f, 30f, ACCENT_TEXT, display)
        label(canvas, state.brainUrl, 168f, 414f, 30f, TEXT, mono, maxWidth = 704f)
        val status = state.status
        statusRow(
            canvas, 482f, status?.reachable == true,
            if (status?.reachable == true) "API reachable" else "API unreachable, retrying",
        )
        statusRow(
            canvas, 538f, status?.socketOpen == true,
            if (status?.socketOpen == true) "Phone remote connected" else "Phone remote reconnecting",
        )
        label(canvas, state.library ?: "No library loaded yet", 168f, 612f, 26f, TEXT, maxWidth = 704f)
        status?.error?.let { label(canvas, it, 168f, 660f, 22f, MUTED, maxWidth = 704f) }
        label(canvas, "Press OK to reconnect", 168f, 776f, 24f, MUTED)

        // Pairing card
        card(canvas, 960f, 288f, 1800f, 820f)
        label(canvas, "Pair your phone", 1008f, 356f, 30f, ACCENT_TEXT, display)
        label(canvas, state.pairCode ?: "······", 1008f, 478f, 92f, TEXT, mono, tracking = 0.08f, maxWidth = 744f)
        label(canvas, "Open on your phone", 1008f, 556f, 22f, MUTED)
        label(canvas, state.remoteUrl ?: "Waiting for the brain", 1008f, 598f, 30f, TEXT, maxWidth = 744f)
        label(canvas, "Iroh endpoint", 1008f, 672f, 22f, MUTED)
        val iroh = state.irohId ?: "Not reported"
        iroh.chunked(40).take(3).forEachIndexed { line, chunk ->
            label(canvas, chunk, 1008f, 712f + line * 34f, 24f, TEXT, mono)
        }

        label(canvas, state.deviceLine, 120f, 892f, 26f, TEXT, maxWidth = 1680f)
        label(canvas, "Engine: $engineReason", 120f, 938f, 22f, MUTED, maxWidth = 1680f)
        label(
            canvas,
            "adb shell am start -n dev.bread.velvet/.MainActivity --es brain_url http://HOST:7420",
            120f, 988f, 21f, MUTED, mono, maxWidth = 1680f,
        )
        state.lastInput?.let { label(canvas, "Remote: $it", 1800f, 170f, 24f, MUTED, align = Paint.Align.RIGHT) }
    }

    private fun drawOsd(canvas: Canvas) {
        val playback = state.playback ?: return
        fill.shader = scrim
        canvas.drawRect(0f, 640f, 1920f, 1080f, fill)
        fill.shader = null

        label(canvas, playback.title, 120f, 856f, 44f, TEXT, display, maxWidth = 1680f)
        if (playback.badge.isNotEmpty()) label(canvas, playback.badge, 120f, 902f, 22f, ACCENT_TEXT, maxWidth = 1680f)

        val duration = playback.durationSecs
        val progress = if (duration > 0) (playback.positionSecs / duration).toFloat().coerceIn(0f, 1f) else 0f
        bar(canvas, 1f, CONTROL)
        bar(canvas, progress, ACCENT)
        fill.color = TEXT
        canvas.drawCircle(120f + 1680f * progress, 944f, 12f, fill)

        val times = "${clock(playback.positionSecs)} / ${clock(duration)}"
        label(canvas, if (playback.paused) "Paused · $times" else times, 120f, 1002f, 24f, TEXT)
        if (duration > 0) {
            val remainingMs = ((duration - playback.positionSecs) * 1000).toLong().coerceAtLeast(0)
            val endsAt = SimpleDateFormat("h:mm a", Locale.getDefault())
                .format(Date(System.currentTimeMillis() + remainingMs))
            label(canvas, "Ends at $endsAt", 1800f, 1002f, 24f, TEXT, align = Paint.Align.RIGHT)
        }
    }

    private fun drawTrailerPill(canvas: Canvas) {
        fill.color = Color.argb(214, 16, 14, 23)
        rect.set(1620f, 980f, 1800f, 1032f)
        canvas.drawRoundRect(rect, 26f, 26f, fill)
        label(canvas, "Trailer", 1710f, 1015f, 24f, TEXT, align = Paint.Align.CENTER)
    }

    private fun bar(canvas: Canvas, fraction: Float, color: Int) {
        if (fraction <= 0f) return
        fill.color = color
        rect.set(120f, 940f, 120f + 1680f * fraction, 948f)
        canvas.drawRoundRect(rect, 4f, 4f, fill)
    }

    private fun card(canvas: Canvas, left: Float, top: Float, right: Float, bottom: Float) {
        fill.color = SURFACE
        rect.set(left, top, right, bottom)
        canvas.drawRoundRect(rect, 28f, 28f, fill)
    }

    private fun statusRow(canvas: Canvas, baseline: Float, ok: Boolean, message: String) {
        fill.color = if (ok) ONLINE else CONTROL_BORDER
        canvas.drawCircle(178f, baseline - 9f, 9f, fill)
        label(canvas, message, 208f, baseline, 28f, TEXT)
    }

    private fun label(
        canvas: Canvas,
        value: String,
        x: Float,
        y: Float,
        size: Float,
        color: Int,
        face: Typeface = body,
        tracking: Float = 0f,
        maxWidth: Float = 0f,
        align: Paint.Align = Paint.Align.LEFT,
    ) {
        text.textSize = size
        text.color = color
        text.typeface = face
        text.letterSpacing = tracking
        text.textAlign = align
        val shown = if (maxWidth > 0f) {
            TextUtils.ellipsize(value, text, maxWidth, TextUtils.TruncateAt.END).toString()
        } else {
            value
        }
        canvas.drawText(shown, x, y, text)
    }

    private fun clock(secs: Double): String {
        val total = secs.toLong().coerceAtLeast(0)
        val h = total / 3600
        val m = total % 3600 / 60
        val s = total % 60
        return if (h > 0) "%d:%02d:%02d".format(h, m, s) else "%d:%02d".format(m, s)
    }

    private companion object {
        val CANVAS = Color.parseColor("#06050C")
        val SURFACE = Color.parseColor("#100E17")
        val CONTROL = Color.parseColor("#292732")
        val CONTROL_BORDER = Color.parseColor("#868492")
        val TEXT = Color.parseColor("#EBE9F5")
        val MUTED = Color.parseColor("#9E9DA7")
        val ACCENT = Color.parseColor("#8B7CFF")
        val ACCENT_TEXT = Color.parseColor("#9C95FF")
        val ONLINE = Color.parseColor("#72D6A1")
    }
}
