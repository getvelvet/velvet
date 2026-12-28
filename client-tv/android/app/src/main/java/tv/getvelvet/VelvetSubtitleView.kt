@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.animation.Animator
import android.animation.AnimatorListenerAdapter
import android.animation.TimeInterpolator
import android.animation.ValueAnimator
import android.annotation.SuppressLint
import android.content.Context
import android.graphics.Canvas
import android.graphics.Color
import android.graphics.ColorMatrix
import android.graphics.ColorMatrixColorFilter
import android.graphics.LinearGradient
import android.graphics.Matrix
import android.graphics.Paint
import android.graphics.Path
import android.graphics.Rect
import android.graphics.RectF
import android.graphics.Region
import android.graphics.Shader
import android.graphics.Typeface
import kotlin.math.abs
import kotlin.math.hypot
import android.os.Build
import android.os.Handler
import android.os.Looper
import android.text.Layout
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.StaticLayout
import android.text.TextPaint
import android.text.style.BackgroundColorSpan
import android.text.style.CharacterStyle
import android.text.style.ForegroundColorSpan
import android.text.style.MetricAffectingSpan
import android.text.style.RelativeSizeSpan
import android.text.style.StyleSpan
import android.text.style.UnderlineSpan
import android.util.AttributeSet
import android.view.View
import android.view.animation.AccelerateInterpolator
import android.view.animation.PathInterpolator
import androidx.media3.common.text.Cue
import kotlin.math.max
import kotlin.math.min
import kotlin.math.roundToInt
import kotlin.math.roundToLong

/**
 * Projection Glass subtitle renderer on native Android Canvas.
 *
 * Video plays on a zero-copy hardware `SurfaceView` below this view so 4K HDR & Dolby Vision
 * remain untouched; nothing above a `SurfaceView` can sample video pixels for real blur.
 * Instead, this view paints lightweight smoked-espresso glass gradients, a 1px top-lit hairline,
 * clipped outside-only shadows, HDR-safe warm ivory ink, and a dynamic bottom scrim.
 */
open class VelvetSubtitleView @JvmOverloads constructor(
    context: Context,
    attrs: AttributeSet? = null,
) : View(context, attrs) {

    private class VelvetTypefaceSpan(private val tf: Typeface) : MetricAffectingSpan() {
        override fun updateDrawState(tp: TextPaint) {
            tp.typeface = tf
        }

        override fun updateMeasureState(tp: TextPaint) {
            tp.typeface = tf
        }
    }

    /**
     * Fill-only foreground tint that ignores [Paint.Style.STROKE] passes and modulates its alpha
     * by the base paint's alpha (preserving smooth fade-outs).
     *
     * Avoids `Paint.setColorFilter` on a [StaticLayout] paint: AOSP `Paint.set(src)` copies
     * `mColorFilter` without copying `mNativeColorFilter`, so `TextLine`'s reused work paint
     * drops the native filter after the first run and paints later stroked runs in the light fill color.
     */
    private class VelvetInkColorSpan(private val argb: Int) : CharacterStyle() {
        override fun updateDrawState(tp: TextPaint) {
            if (tp.style != Paint.Style.FILL) return
            val paintAlpha = Color.alpha(tp.color)
            val spanAlpha = Color.alpha(argb)
            val combinedAlpha = (spanAlpha * paintAlpha + 127) / 255
            tp.color = (argb and 0x00FFFFFF) or (combinedAlpha shl 24)
        }
    }

    private data class CachedLayout(
        val layout: StaticLayout,
        val textWidth: Float,
        val layoutOffsetX: Float,
        val contourPath: Path,
    )

    private data class PreparedRegion(
        val region: NormalizedRegion,
        val layout: StaticLayout?,
        val textWidth: Float,
        val textHeight: Float,
        val layoutOffsetX: Float,
        val contourPath: Path?,
    )

    private val mainHandler = Handler(Looper.getMainLooper())
    private val normalizer = CaptionNormalizer()

    private var settings = CaptionSettings()
    private var rawCues: List<Cue> = emptyList()
    private var prepared: List<PreparedRegion> = emptyList()
    private var inkPaintDirty = true

    // Mutable scalars avoid allocating CaptionSafeRect on every animation frame.
    private var safeLeft = CaptionSafeRect.RESTING.left
    private var safeTop = CaptionSafeRect.RESTING.top
    private var safeRight = CaptionSafeRect.RESTING.right
    private var safeBottom = CaptionSafeRect.RESTING.bottom
    private var safeOsdVisible = CaptionSafeRect.RESTING.osdVisible
    private var safeHidden = CaptionSafeRect.RESTING.hidden

    private var targetSafeRect = CaptionSafeRect.RESTING
    private var scrimAlpha = 0f
    private var scrimTarget = 0f
    private var scrimEngaged = false
    private var trackIsForced = false
    private var scrimHoldScheduled = false
    private var contentAlpha = 1f
    private var videoAspectRatio = 0f

    /** Picture › Fill: the video is zoomed to cover the screen, so bitmap cues follow it. */
    private var videoFill = false

    // Reusable 2D rects for positioned-cue collision avoidance (zero steady-state onDraw allocs).
    private val positionedRects = ArrayList<RectF>(8)
    private var positionedRectCount = 0

    private var safeAnimator: ValueAnimator? = null
    private var scrimAnimator: ValueAnimator? = null
    private var contentAlphaAnimator: ValueAnimator? = null
    private val hideScrimTask = Runnable {
        scrimHoldScheduled = false
        animateScrim(0f, SCRIM_FADE_OUT_MS, SCRIM_FADE_OUT_INTERPOLATOR)
    }

    // Lazy-loaded on first subtitle cue so cold launch pays zero TTF parsing on the UI thread.
    private val mediumTypeface: Typeface by lazy { loadAssetFont("fonts/NotoSans-Medium.ttf", Typeface.DEFAULT) }
    private val mediumItalicTypeface: Typeface by lazy { loadAssetFont("fonts/NotoSans-MediumItalic.ttf", Typeface.DEFAULT) }
    private val boldTypeface: Typeface by lazy { loadAssetFont("fonts/NotoSans-Bold.ttf", Typeface.DEFAULT_BOLD) }
    private val boldItalicTypeface: Typeface by lazy { loadAssetFont("fonts/NotoSans-BoldItalic.ttf", Typeface.DEFAULT_BOLD) }

    private val inkPaint = TextPaint(Paint.ANTI_ALIAS_FLAG or Paint.SUBPIXEL_TEXT_FLAG)
    private val fillPaint = Paint(Paint.ANTI_ALIAS_FLAG)
    private val hairPaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { style = Paint.Style.STROKE }
    private val shadePaint = Paint(Paint.ANTI_ALIAS_FLAG).apply { color = Color.BLACK }
    private val scrimPaint = Paint()
    private val bitmapPaint = Paint(Paint.ANTI_ALIAS_FLAG or Paint.FILTER_BITMAP_FLAG)

    // Unit-height reusable shaders scaled per plate via [shaderMatrix] for zero-alloc onDraw().
    private val shaderMatrix = Matrix()
    // Rebuilt only when "Plate opacity" changes, so onDraw() stays allocation-free.
    private var glassPlateFillShader: LinearGradient? = null
    private var glassPlateFillOpacity = Float.NaN
    private val glassHairlineShader: LinearGradient by lazy {
        LinearGradient(
            0f,
            0f,
            0f,
            1f,
            VelvetCaptionTokens.PLATE_HAIRLINE_COLORS,
            null,
            Shader.TileMode.CLAMP,
        )
    }
    private val hcHairlineShader: LinearGradient by lazy {
        LinearGradient(
            0f,
            0f,
            0f,
            1f,
            VelvetCaptionTokens.HC_HAIRLINE_COLORS,
            null,
            Shader.TileMode.CLAMP,
        )
    }

    private val plateRect = RectF()
    private val platePath = Path()
    private val bitmapDst = Rect()

    private var lastScrimWidth = -1
    private var lastScrimHeight = -1
    private var lastScrimStyle: CaptionStyle? = null

    private val pgmIvoryFilter: ColorMatrixColorFilter by lazy {
        val sat = ColorMatrix().apply { setSaturation(0.4f) }
        val scale = ColorMatrix(
            floatArrayOf(
                0.92f, 0f, 0f, 0f, 0f,
                0f, 0.90f, 0f, 0f, 0f,
                0f, 0f, 0.86f, 0f, 0f,
                0f, 0f, 0f, 1f, 0f,
            ),
        )
        sat.postConcat(scale)
        ColorMatrixColorFilter(sat)
    }

    private val layoutCache = object : LinkedHashMap<String, CachedLayout>(32, 0.75f, true) {
        override fun removeEldestEntry(eldest: MutableMap.MutableEntry<String, CachedLayout>?): Boolean = size > 32
    }

    internal val currentSettings: CaptionSettings get() = settings
    internal val currentSafeRect: CaptionSafeRect
        get() = CaptionSafeRect(safeLeft, safeTop, safeRight, safeBottom, safeOsdVisible, safeHidden)
    internal val currentScrimAlpha: Float get() = scrimAlpha
    internal val hasActiveSafeAnimator: Boolean get() = safeAnimator != null
    internal val hasActiveScrimAnimator: Boolean get() = scrimAnimator != null
    internal val currentScrimAnimatorDurationMs: Long? get() = scrimAnimator?.duration

    init {
        isFocusable = false
        isClickable = false
    }

    /** Fit / Fill changed (always Fit while a trailer is boxed): bitmap cues re-place. */
    fun setVideoFill(fill: Boolean) {
        if (fill == videoFill) return
        videoFill = fill
        if (prepared.any { it.region.bitmap != null }) invalidate()
    }

    fun setVideoAspectRatio(ratio: Float) {
        val next = if (ratio.isFinite() && ratio > 0f) ratio else 0f
        if (kotlin.math.abs(next - videoAspectRatio) > 0.001f) {
            videoAspectRatio = next
            if (prepared.any { it.region.bitmap != null }) invalidate()
        }
    }

    fun setSettings(next: CaptionSettings) {
        if (next == settings) return
        val positionChanged = next.position != settings.position
        settings = next
        inkPaintDirty = true
        layoutCache.clear()
        rebuildScrimShader()
        if (positionChanged && !targetSafeRect.osdVisible && !targetSafeRect.hidden) {
            setSafeRect(CaptionSafeRect.restingFor(next.position), animate = false)
        }
        val scrimDesired = if (trackIsForced) hasBottomCue() else (scrimEngaged || hasBottomCue())
        if (!next.style.hasScrim) {
            cancelHideScrimTask()
            cancelScrimAnimator()
            scrimAlpha = 0f
            scrimTarget = 0f
        } else if (scrimDesired && !targetSafeRect.osdVisible && !targetSafeRect.hidden) {
            cancelHideScrimTask()
            if (isAttachedToWindow) {
                animateScrim(1f, SCRIM_FADE_IN_MS, SCRIM_FADE_IN_INTERPOLATOR)
            } else {
                cancelScrimAnimator()
                scrimAlpha = 1f
                scrimTarget = 1f
            }
        }
        if (rawCues.isNotEmpty()) {
            rebuildRegions(sampleCues = false)
            invalidate()
        } else if (scrimAlpha > 0f) {
            invalidate()
        }
    }

    fun setTrackIsSsa(isSsa: Boolean) {
        if (normalizer.setTrackIsSsa(isSsa) && rawCues.isNotEmpty()) {
            rebuildRegions(sampleCues = false)
            invalidate()
        }
    }

    /**
     * Marks whether the active subtitle track is a sparse forced/signs-only track.
     *
     * Full dialogue tracks keep the bottom scrim steadily in place once dialogue starts (avoiding
     * noticeable dimming/brightening transitions between lines on bright scenes), whereas forced
     * tracks gently hold and fade the scrim out after isolated foreign-dialogue cues end.
     */
    fun setTrackIsForced(isForced: Boolean) {
        if (trackIsForced == isForced) return
        trackIsForced = isForced
        if (!settings.style.hasScrim || targetSafeRect.osdVisible) return
        if (isForced && !hasBottomCue()) {
            scheduleScrimFadeOutIfVisible()
        } else if (!isForced && scrimEngaged) {
            cancelHideScrimTask()
            animateScrim(1f, SCRIM_FADE_IN_MS, SCRIM_FADE_IN_INTERPOLATOR)
        }
    }

    fun resetTrack() {
        normalizer.resetTrack()
        layoutCache.clear()
        rawCues = emptyList()
        prepared = emptyList()
        scrimEngaged = false
        trackIsForced = false
        cancelHideScrimTask()
        cancelScrimAnimator()
        scrimAlpha = 0f
        scrimTarget = 0f
        invalidate()
    }

    fun setCues(cues: List<Cue>) {
        rawCues = cues
        rebuildRegions(sampleCues = true)

        val hasBottomCue = hasBottomCue()
        if (hasBottomCue) {
            scrimEngaged = true
        }
        if (!settings.style.hasScrim) {
            cancelHideScrimTask()
            cancelScrimAnimator()
            scrimAlpha = 0f
            scrimTarget = 0f
        } else if (targetSafeRect.osdVisible) {
            // OSD chrome owns the lower third; keep the subtitle scrim suppressed until OSD closes.
            cancelHideScrimTask()
        } else if (hasBottomCue) {
            cancelHideScrimTask()
            animateScrim(1f, SCRIM_FADE_IN_MS, SCRIM_FADE_IN_INTERPOLATOR)
        } else if (trackIsForced) {
            // Forced-only tracks appear sporadically: bridge brief pauses, then fade out gently.
            scheduleScrimFadeOutIfVisible()
        }
        // On full dialogue tracks, once engaged the bottom scrim stays steadily in place across
        // cue gaps so bright scenes never pump dark/bright between lines; track switch, subtitles
        // off, OSD open, or Minimal style clear it cleanly.
        invalidate()
    }

    fun setSafeRect(next: CaptionSafeRect, animate: Boolean = true) {
        if (next == targetSafeRect && safeAnimator == null && contentAlphaAnimator == null && (animate || scrimAnimator == null)) return
        val oldTarget = targetSafeRect
        targetSafeRect = next

        val layoutWidthChanged = kotlin.math.abs((next.right - next.left) - (oldTarget.right - oldTarget.left)) > 1f
        if (layoutWidthChanged && rawCues.isNotEmpty()) {
            rebuildRegions(sampleCues = false)
        }

        if (next.osdVisible != oldTarget.osdVisible || (!animate && next.osdVisible)) {
            updateScrimForOsd(osdVisible = next.osdVisible, animate = animate)
        }

        val targetAlpha = if (next.hidden) 0f else 1f
        if (!animate || !isAttachedToWindow || settings.reducedMotion) {
            cancelSafeAnimator()
            cancelContentAlphaAnimator()
            applySafeRect(next)
            contentAlpha = targetAlpha
            invalidate()
            return
        }

        if (next.hidden != oldTarget.hidden || kotlin.math.abs(contentAlpha - targetAlpha) > 0.01f) {
            cancelContentAlphaAnimator()
            contentAlphaAnimator = ValueAnimator.ofFloat(contentAlpha, targetAlpha).apply {
                duration = HIDDEN_FADE_MS
                addUpdateListener {
                    contentAlpha = it.animatedValue as Float
                    invalidate()
                }
                addListener(object : AnimatorListenerAdapter() {
                    override fun onAnimationEnd(animation: Animator) {
                        if (contentAlphaAnimator === animation) {
                            contentAlphaAnimator = null
                            safeHidden = next.hidden
                        }
                    }

                    override fun onAnimationCancel(animation: Animator) {
                        if (contentAlphaAnimator === animation) contentAlphaAnimator = null
                    }
                })
                start()
            }
        }

        val liftingUp = next.bottom < safeBottom
        val startLeft = safeLeft
        val startTop = safeTop
        val startRight = safeRight
        val startBottom = safeBottom
        cancelSafeAnimator()
        safeAnimator = ValueAnimator.ofFloat(0f, 1f).apply {
            duration = if (liftingUp) LIFT_UP_MS else SETTLE_DOWN_MS
            interpolator = if (liftingUp) LIFT_INTERPOLATOR else SETTLE_INTERPOLATOR
            addUpdateListener { anim ->
                val t = anim.animatedValue as Float
                safeLeft = lerp(startLeft, next.left, t)
                safeTop = lerp(startTop, next.top, t)
                safeRight = lerp(startRight, next.right, t)
                safeBottom = lerp(startBottom, next.bottom, t)
                safeOsdVisible = next.osdVisible
                // Let contentAlpha carry smooth hidden fade instead of snapping scrim off on frame 1.
                if (!next.hidden) safeHidden = false
                invalidate()
            }
            addListener(object : AnimatorListenerAdapter() {
                override fun onAnimationEnd(animation: Animator) {
                    if (safeAnimator === animation) {
                        safeAnimator = null
                        safeHidden = next.hidden
                    }
                }

                override fun onAnimationCancel(animation: Animator) {
                    if (safeAnimator === animation) safeAnimator = null
                }
            })
            start()
        }
    }

    private fun applySafeRect(rect: CaptionSafeRect) {
        safeLeft = rect.left
        safeTop = rect.top
        safeRight = rect.right
        safeBottom = rect.bottom
        safeOsdVisible = rect.osdVisible
        safeHidden = rect.hidden
    }

    private fun hasBottomCue(): Boolean = prepared.any { it.region.band == CaptionBand.BOTTOM }

    private fun cancelHideScrimTask() {
        mainHandler.removeCallbacks(hideScrimTask)
        scrimHoldScheduled = false
    }

    private fun scheduleScrimFadeOutIfVisible() {
        // Already fading out or waiting on an active hold: don't reset the timer on duplicate empty cues.
        val fadingOut = scrimAnimator != null && scrimTarget <= 0.005f
        if (fadingOut || scrimHoldScheduled || (scrimAlpha <= 0.005f && scrimAnimator == null)) return
        if (scrimAnimator != null && scrimTarget > 0.005f) {
            // Stop climbing darker once the cue is already gone; hold at current alpha instead.
            cancelScrimAnimator()
            scrimTarget = scrimAlpha
        }
        if (isAttachedToWindow) {
            scrimHoldScheduled = true
            mainHandler.postDelayed(hideScrimTask, SCRIM_HOLD_MS)
        } else {
            cancelScrimAnimator()
            scrimAlpha = 0f
            scrimTarget = 0f
        }
    }

    private fun updateScrimForOsd(osdVisible: Boolean, animate: Boolean) {
        if (!settings.style.hasScrim) {
            cancelHideScrimTask()
            cancelScrimAnimator()
            scrimAlpha = 0f
            scrimTarget = 0f
            return
        }
        if (osdVisible) {
            cancelHideScrimTask()
            if (animate && isAttachedToWindow) {
                animateScrim(0f, SCRIM_OSD_FADE_MS, LIFT_INTERPOLATOR)
            } else {
                cancelScrimAnimator()
                scrimAlpha = 0f
                scrimTarget = 0f
            }
        } else if (if (trackIsForced) hasBottomCue() else (scrimEngaged || hasBottomCue())) {
            cancelHideScrimTask()
            if (animate && isAttachedToWindow) {
                animateScrim(1f, SCRIM_FADE_IN_MS, SCRIM_FADE_IN_INTERPOLATOR)
            } else {
                cancelScrimAnimator()
                scrimAlpha = 1f
                scrimTarget = 1f
            }
        }
    }

    private fun cancelSafeAnimator() {
        val anim = safeAnimator ?: return
        safeAnimator = null
        anim.cancel()
    }

    private fun cancelScrimAnimator() {
        val anim = scrimAnimator ?: return
        scrimAnimator = null
        anim.cancel()
    }

    private fun cancelContentAlphaAnimator() {
        val anim = contentAlphaAnimator ?: return
        contentAlphaAnimator = null
        anim.cancel()
    }

    override fun onSizeChanged(w: Int, h: Int, oldw: Int, oldh: Int) {
        super.onSizeChanged(w, h, oldw, oldh)
        if (w != oldw || h != oldh) {
            inkPaintDirty = true
            layoutCache.clear()
            rebuildScrimShader()
            if (rawCues.isNotEmpty()) rebuildRegions(sampleCues = false)
        }
    }

    override fun onDetachedFromWindow() {
        cancelHideScrimTask()
        cancelSafeAnimator()
        cancelScrimAnimator()
        cancelContentAlphaAnimator()
        super.onDetachedFromWindow()
    }

    override fun onDraw(canvas: Canvas) {
        if (width <= 0 || height <= 0 || contentAlpha <= 0.005f) return
        val s = scale()

        // 1. Dynamic atmospheric bottom scrim (suppressed in MINIMAL style, faded out while OSD is visible, or hidden modals)
        if (settings.style.hasScrim && scrimAlpha > 0.005f && !safeHidden) {
            val topY = if (settings.style == CaptionStyle.CINEMA) {
                VelvetCaptionTokens.SCRIM_TOP_CINEMA * s
            } else {
                VelvetCaptionTokens.SCRIM_TOP_GLASS * s
            }
            scrimPaint.alpha = (scrimAlpha * contentAlpha * 255f).roundToInt().coerceIn(0, 255)
            canvas.drawRect(0f, topY, width.toFloat(), height.toFloat(), scrimPaint)
        }

        if (prepared.isEmpty()) return
        ensureInkPaintSettings()

        var topCursor = safeTop * s
        var bottomCursor = safeBottom * s
        val minY = safeTop * s
        val maxY = safeBottom * s
        val stackGap = VelvetCaptionTokens.STACK_GAP * s
        positionedRectCount = 0

        // Draw bottom-band cues bottom-up so multi-cue stacks never collide; top-band top-down.
        for (item in prepared) {
            val reg = item.region
            if (reg.bitmap != null) {
                drawBitmapCue(canvas, reg, s)
                continue
            }
            val layout = item.layout ?: continue
            val drawPlate = settings.style.hasPlate && !reg.isPositionedSign &&
                !(settings.streamStyling == StreamStyling.AS_AUTHORED && reg.hasAuthoredBackground)

            val padH = if (drawPlate) VelvetCaptionTokens.PAD_H * s else 0f
            val padTop = if (drawPlate) VelvetCaptionTokens.PAD_TOP * s else 0f
            val padBot = if (drawPlate) VelvetCaptionTokens.PAD_BOTTOM * s else 0f

            val plateW = item.textWidth + padH * 2f
            val plateH = item.textHeight + padTop + padBot

            val curSafeLeft = safeLeft * s
            val curSafeRight = safeRight * s
            val safeSpan = (curSafeRight - curSafeLeft).coerceAtLeast(plateW)
            val centerX = curSafeLeft + safeSpan * reg.anchorX
            val minLeft = curSafeLeft + 24f * s
            val maxLeft = max(minLeft, curSafeRight - 24f * s - plateW)
            val left = (centerX - plateW * 0.5f).coerceIn(minLeft, maxLeft)

            val top = when (reg.band) {
                CaptionBand.TOP -> {
                    val y = topCursor.coerceIn(minY, max(minY, maxY - plateH))
                    topCursor = (y + plateH + stackGap).coerceAtMost(maxY)
                    y
                }
                CaptionBand.BOTTOM -> {
                    val y = (bottomCursor - plateH).coerceIn(minY, max(minY, maxY - plateH))
                    bottomCursor = (y - stackGap).coerceAtLeast(minY)
                    y
                }
                CaptionBand.POSITIONED -> {
                    val frac = reg.positionedY ?: 0.5f
                    val maxTopY = max(minY, maxY - plateH)
                    var y = (height * frac - plateH * 0.5f).coerceIn(minY, maxTopY)
                    val right = left + plateW
                    // Settle 2D collisions: side-by-side signs stay on the same row; genuinely
                    // overlapping signs push down, or above if clamped against the bottom safe edge.
                    for (pass in 0 until positionedRectCount.coerceAtMost(8)) {
                        var bumped = false
                        for (rIdx in 0 until positionedRectCount) {
                            val prev = positionedRects[rIdx]
                            val overlapX = left < prev.right + stackGap && right + stackGap > prev.left
                            val overlapY = y < prev.bottom + stackGap && y + plateH + stackGap > prev.top
                            if (overlapX && overlapY) {
                                val downY = (prev.bottom + stackGap).coerceAtMost(maxTopY)
                                val downClears = downY >= prev.bottom + stackGap - 0.5f
                                if (downClears && downY > y + 0.5f) {
                                    y = downY
                                    bumped = true
                                } else {
                                    val upY = prev.top - stackGap - plateH
                                    if (upY >= minY && upY < y - 0.5f) {
                                        y = upY
                                        bumped = true
                                    } else if (downY > y + 0.5f) {
                                        y = downY
                                        bumped = true
                                    }
                                }
                            }
                        }
                        if (!bumped) break
                    }
                    positionedRects[positionedRectCount].set(left, y, right, y + plateH)
                    positionedRectCount++
                    y
                }
            }

            plateRect.set(left, top, left + plateW, top + plateH)
            if (drawPlate) {
                drawPlateChrome(canvas, plateRect, item.contourPath, s)
            }
            drawCaptionText(
                canvas,
                layout,
                left + padH - item.layoutOffsetX,
                top + padTop,
                reg.isPositionedSign,
                reg.hasAuthoredBackground && settings.streamStyling == StreamStyling.AS_AUTHORED,
                s,
            )
        }
    }

    private fun drawPlateChrome(canvas: Canvas, rect: RectF, contourPath: Path?, s: Float) {
        if (contourPath != null && !contourPath.isEmpty) {
            platePath.set(contourPath)
            platePath.offset(rect.left, rect.top)
        } else {
            val radius = VelvetCaptionTokens.PLATE_RADIUS * s
            platePath.reset()
            platePath.addRoundRect(rect, radius, radius, Path.Direction.CW)
        }

        // Outside-only shadow so translucent espresso fill is never muddied
        canvas.save()
        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
            canvas.clipOutPath(platePath)
        } else {
            @Suppress("DEPRECATION")
            canvas.clipPath(platePath, Region.Op.DIFFERENCE)
        }
        shadePaint.alpha = (contentAlpha * 255f).roundToInt().coerceIn(0, 255)
        shadePaint.setShadowLayer(22f * s, 0f, 8f * s, scaleAlpha(VelvetCaptionTokens.PLATE_SHADOW_COLOR, contentAlpha))
        canvas.drawPath(platePath, shadePaint)
        canvas.restore()

        if (settings.style == CaptionStyle.HIGH_CONTRAST) {
            fillPaint.shader = null
            fillPaint.color = scaleAlpha(VelvetCaptionTokens.HC_PLATE_FILL, contentAlpha)
        } else {
            val fillH = (rect.bottom - rect.top).coerceAtLeast(1f)
            shaderMatrix.setScale(1f, fillH)
            shaderMatrix.postTranslate(0f, rect.top)
            val plateFill = plateFillShader()
            plateFill.setLocalMatrix(shaderMatrix)
            fillPaint.color = Color.WHITE
            fillPaint.alpha = (contentAlpha * 255f).roundToInt().coerceIn(0, 255)
            fillPaint.shader = plateFill
        }
        canvas.drawPath(platePath, fillPaint)

        // Exact 1px inner gradient hairline along all straight edges, outer corners, and concave step fillets.
        canvas.save()
        canvas.clipPath(platePath)
        hairPaint.strokeWidth = 2f * s
        hairPaint.strokeJoin = Paint.Join.ROUND
        hairPaint.alpha = (contentAlpha * 255f).roundToInt().coerceIn(0, 255)
        val hairH = (rect.bottom - rect.top).coerceAtLeast(1f)
        shaderMatrix.setScale(1f, hairH)
        shaderMatrix.postTranslate(0f, rect.top)
        val hairShader = if (settings.style == CaptionStyle.HIGH_CONTRAST) hcHairlineShader else glassHairlineShader
        hairShader.setLocalMatrix(shaderMatrix)
        hairPaint.shader = hairShader
        canvas.drawPath(platePath, hairPaint)
        canvas.restore()
    }

    private fun drawCaptionText(
        canvas: Canvas,
        layout: StaticLayout,
        x: Float,
        y: Float,
        isPositionedSign: Boolean,
        hasAuthoredBackground: Boolean,
        s: Float,
    ) {
        val baseInk = if (settings.style == CaptionStyle.HIGH_CONTRAST) {
            settings.color.highContrastInkColor
        } else {
            settings.color.inkColor
        }
        inkPaint.style = Paint.Style.FILL
        inkPaint.colorFilter = null
        inkPaint.color = scaleAlpha(baseInk, contentAlpha)

        canvas.save()
        canvas.translate(x, y)

        when {
            hasAuthoredBackground -> {
                // Single pass so authored BackgroundColorSpan never compounds 2-3x.
                inkPaint.clearShadowLayer()
                layout.draw(canvas)
            }
            settings.style == CaptionStyle.MINIMAL -> {
                // 1. Soft directional ambient shadow down-left
                inkPaint.setShadowLayer(
                    VelvetCaptionTokens.MINIMAL_AMBIENT_RADIUS * s,
                    VelvetCaptionTokens.MINIMAL_AMBIENT_DX * s,
                    VelvetCaptionTokens.MINIMAL_AMBIENT_DY * s,
                    scaleAlpha(VelvetCaptionTokens.MINIMAL_AMBIENT_COLOR, contentAlpha),
                )
                layout.draw(canvas)

                // 2. Subtle dark obsidian hairline contour + tight directional drop shadow down-left.
                // VelvetInkColorSpan is a no-op under Paint.Style.STROKE, avoiding Paint.setColorFilter
                // (whose native handle is dropped after run 0 by Android's Paint.set() bug).
                inkPaint.style = Paint.Style.STROKE
                inkPaint.strokeWidth = VelvetCaptionTokens.MINIMAL_OUTLINE_WIDTH * s
                inkPaint.strokeJoin = Paint.Join.ROUND
                inkPaint.strokeCap = Paint.Cap.ROUND
                inkPaint.color = scaleAlpha(VelvetCaptionTokens.MINIMAL_OUTLINE_COLOR, contentAlpha)
                inkPaint.setShadowLayer(
                    VelvetCaptionTokens.MINIMAL_SHADOW_RADIUS * s,
                    VelvetCaptionTokens.MINIMAL_SHADOW_DX * s,
                    VelvetCaptionTokens.MINIMAL_SHADOW_DY * s,
                    scaleAlpha(VelvetCaptionTokens.MINIMAL_SHADOW_COLOR, contentAlpha),
                )
                layout.draw(canvas)

                // 3. Crisp ink fill pass on top (VelvetInkColorSpan applies semantic/authored tints)
                inkPaint.style = Paint.Style.FILL
                inkPaint.clearShadowLayer()
                inkPaint.color = scaleAlpha(baseInk, contentAlpha)
                layout.draw(canvas)
            }
            settings.style == CaptionStyle.CINEMA || isPositionedSign -> {
                inkPaint.setShadowLayer(18f * s, 0f, 0f, scaleAlpha(0x73000000, contentAlpha))
                layout.draw(canvas)
                inkPaint.setShadowLayer(6f * s, 0f, 0f, scaleAlpha(0x8C000000.toInt(), contentAlpha))
                layout.draw(canvas)
                inkPaint.setShadowLayer(2f * s, 0f, 1f * s, scaleAlpha(0xBF000000.toInt(), contentAlpha))
                layout.draw(canvas)
            }
            settings.style == CaptionStyle.HIGH_CONTRAST -> {
                inkPaint.clearShadowLayer()
                layout.draw(canvas)
            }
            else -> { // GLASS (tight stepped plate)
                inkPaint.setShadowLayer(10f * s, 0f, 0f, scaleAlpha(0x52000000, contentAlpha))
                layout.draw(canvas)
                inkPaint.setShadowLayer(2f * s, 0f, 1f * s, scaleAlpha(0x8C000000.toInt(), contentAlpha))
                layout.draw(canvas)
            }
        }

        inkPaint.style = Paint.Style.FILL
        inkPaint.colorFilter = null
        inkPaint.clearShadowLayer()
        canvas.restore()
    }

    private fun drawBitmapCue(canvas: Canvas, reg: NormalizedRegion, s: Float) {
        val bmp = reg.bitmap ?: return
        val cue = reg.bitmapCue ?: return
        val parentW = width.toFloat()
        val parentH = height.toFloat()

        // Fit fractional bitmap coordinates inside the actual letterboxed/pillarboxed (Fit) or
        // zoomed (Fill) video rectangle.
        val vid = videoRectFor(parentW, parentH, videoAspectRatio, videoFill)
        val vidW = vid.width
        val vidH = vid.height
        val vidLeft = vid.left
        val vidTop = vid.top

        val curSafeLeft = safeLeft * s
        val curSafeRight = safeRight * s
        val safeW = (curSafeRight - curSafeLeft).coerceAtLeast(1f)

        val validSize = cue.size != Cue.DIMEN_UNSET && cue.size.isFinite() && cue.size > 0f
        val validBitmapHeight = cue.bitmapHeight != Cue.DIMEN_UNSET && cue.bitmapHeight.isFinite() && cue.bitmapHeight > 0f
        val rawW = if (validSize) vidW * cue.size else bmp.width * s
        val rawH = if (validBitmapHeight) {
            vidH * cue.bitmapHeight
        } else {
            rawW * (bmp.height.toFloat() / max(1, bmp.width))
        }
        if (!rawW.isFinite() || !rawH.isFinite() || rawW <= 0f || rawH <= 0f) return
        // Keep bitmap inside horizontal safe span (e.g. Projectionist Rail open).
        val fitScale = if (rawW > safeW) safeW / rawW else 1f
        val drawW = rawW * fitScale
        val drawH = rawH * fitScale

        val posX = if (cue.position != Cue.DIMEN_UNSET && cue.position.isFinite()) {
            if (safeOsdVisible) curSafeLeft + safeW * cue.position else vidLeft + vidW * cue.position
        } else {
            curSafeLeft + safeW * 0.5f
        }
        val left = when (cue.positionAnchor) {
            Cue.ANCHOR_TYPE_START -> posX
            Cue.ANCHOR_TYPE_END -> posX - drawW
            else -> posX - drawW * 0.5f
        }.coerceIn(curSafeLeft, max(curSafeLeft, curSafeRight - drawW))

        val hasFractionalLine = cue.line != Cue.DIMEN_UNSET && cue.line.isFinite() && cue.lineType == Cue.LINE_TYPE_FRACTION
        val baseTop = if (hasFractionalLine) {
            val anchorY = vidTop + vidH * cue.line
            when (cue.lineAnchor) {
                Cue.ANCHOR_TYPE_START -> anchorY
                Cue.ANCHOR_TYPE_END -> anchorY - drawH
                else -> anchorY - drawH * 0.5f
            }
        } else {
            safeBottom * s - drawH
        }

        // Only apply safeBottom delta when baseTop came from fractional cue.line (fixes double-shift bug).
        val minTop = safeTop * s
        val maxTop = max(minTop, safeBottom * s - drawH)
        val top = when (reg.band) {
            CaptionBand.BOTTOM -> {
                val shifted = if (hasFractionalLine) {
                    baseTop + (safeBottom - CaptionSafeRect.RESTING.bottom) * s
                } else {
                    baseTop
                }
                shifted.coerceIn(minTop, maxTop)
            }
            CaptionBand.TOP -> baseTop.coerceIn(minTop, maxTop)
            CaptionBand.POSITIONED -> if (safeOsdVisible) {
                baseTop.coerceIn(minTop, maxTop)
            } else {
                baseTop.coerceIn(0f, max(0f, parentH - drawH))
            }
        }

        if (!left.isFinite() || !top.isFinite() || !drawW.isFinite() || !drawH.isFinite()) return
        bitmapDst.set(left.roundToInt(), top.roundToInt(), (left + drawW).roundToInt(), (top + drawH).roundToInt())
        if (settings.streamStyling == StreamStyling.VELVET) {
            bitmapPaint.colorFilter = pgmIvoryFilter
            bitmapPaint.alpha = (0.94f * contentAlpha * 255f).roundToInt().coerceIn(0, 255)
        } else {
            bitmapPaint.colorFilter = null
            bitmapPaint.alpha = (contentAlpha * 255f).roundToInt().coerceIn(0, 255)
        }
        canvas.drawBitmap(bmp, null, bitmapDst, bitmapPaint)
    }

    private fun rebuildRegions(sampleCues: Boolean = false) {
        if (rawCues.isEmpty()) {
            prepared = emptyList()
            return
        }
        if (width <= 0 || height <= 0) {
            // Still normalize so unit/headless state reflects normalized regions before layout
            prepared = normalizer.normalize(rawCues, settings, sampleCues = sampleCues).map {
                PreparedRegion(it, null, 0f, 0f, 0f, null)
            }
            return
        }
        val s = scale()
        ensureInkPaintSettings()
        val normalized = normalizer.normalize(rawCues, settings, sampleCues = sampleCues)
        val availWidth = ((targetSafeRect.right - targetSafeRect.left) - VelvetCaptionTokens.PAD_H * 2f - 48f) * s
        val maxTextW = min(VelvetCaptionTokens.MAX_TEXT_WIDTH * s, availWidth).coerceAtLeast(120f * s)
        val maxWInt = maxTextW.roundToInt().coerceAtLeast(1)

        val result = ArrayList<PreparedRegion>(normalized.size)
        for (reg in normalized) {
            if (reg.bitmap != null || reg.text == null) {
                result += PreparedRegion(reg, null, 0f, 0f, 0f, null)
                continue
            }
            val spanSig = buildSpanSignature(reg.text)
            val cacheKey = "${reg.text}|$spanSig|${reg.leftAlignedBlock}|${settings.style.wire}|${settings.color.wire}|${settings.size.wire}|${settings.streamStyling.wire}|${settings.speakerSfxStyling}|$maxWInt|$height"
            val entry = layoutCache[cacheKey] ?: run {
                val styledText = attachVisualSpans(reg.text)
                val align = if (reg.leftAlignedBlock) Layout.Alignment.ALIGN_NORMAL else Layout.Alignment.ALIGN_CENTER
                // Single balanced layout pass: shift by minLineLeft during draw instead of rebuilding.
                val built = buildStaticLayout(styledText, maxWInt, align, s)
                var longestLine = 0f
                var minLeft = if (built.lineCount > 0) Float.MAX_VALUE else 0f
                for (i in 0 until built.lineCount) {
                    longestLine = max(longestLine, built.getLineWidth(i))
                    minLeft = min(minLeft, built.getLineLeft(i))
                }
                val textW = longestLine.coerceAtMost(built.width.toFloat())
                val contour = buildSteppedContourPath(
                    layout = built,
                    layoutOffsetX = minLeft,
                    textWidth = textW,
                    padH = VelvetCaptionTokens.PAD_H * s,
                    padTop = VelvetCaptionTokens.PAD_TOP * s,
                    padBot = VelvetCaptionTokens.PAD_BOTTOM * s,
                    radius = VelvetCaptionTokens.PLATE_RADIUS * s,
                    snapThreshold = VelvetCaptionTokens.PLATE_STEP_SNAP * s,
                )
                CachedLayout(
                    layout = built,
                    textWidth = textW,
                    layoutOffsetX = minLeft,
                    contourPath = contour,
                ).also { layoutCache[cacheKey] = it }
            }

            result += PreparedRegion(
                region = reg,
                layout = entry.layout,
                textWidth = entry.textWidth,
                textHeight = entry.layout.height.toFloat(),
                layoutOffsetX = entry.layoutOffsetX,
                contourPath = entry.contourPath,
            )
        }
        val positioned = result.count { it.region.band == CaptionBand.POSITIONED }
        while (positionedRects.size < positioned) positionedRects += RectF()
        prepared = result
    }

    /**
     * Builds a single closed tight-hugging stepped silhouette around each row of [layout]
     * in plate-local coordinates `(0..plateW, 0..plateH)`, with rounded outer corners and smooth
     * concave quadratic fillets where narrower and wider rows meet. Cached per [StaticLayout].
     */
    private fun buildSteppedContourPath(
        layout: StaticLayout,
        layoutOffsetX: Float,
        textWidth: Float,
        padH: Float,
        padTop: Float,
        padBot: Float,
        radius: Float,
        snapThreshold: Float,
    ): Path {
        val totalW = textWidth + padH * 2f
        val totalH = layout.height.toFloat() + padTop + padBot
        val lineCount = layout.lineCount
        if (lineCount <= 1) {
            return Path().apply {
                addRoundRect(RectF(0f, 0f, totalW, totalH), radius, radius, Path.Direction.CW)
            }
        }

        val lefts = FloatArray(lineCount)
        val rights = FloatArray(lineCount)
        val tops = FloatArray(lineCount)
        val bottoms = FloatArray(lineCount)

        for (i in 0 until lineCount) {
            val rawL = layout.getLineLeft(i)
            val rawR = layout.getLineRight(i)
            if (rawR > rawL) {
                lefts[i] = (rawL - layoutOffsetX).coerceIn(0f, totalW)
                rights[i] = ((rawR - layoutOffsetX) + padH * 2f).coerceIn(lefts[i] + 1f, totalW)
            } else {
                lefts[i] = 0f
                rights[i] = totalW
            }
            tops[i] = if (i == 0) 0f else padTop + layout.getLineTop(i).toFloat()
            bottoms[i] = if (i == lineCount - 1) totalH else padTop + layout.getLineBottom(i).toFloat()
        }

        snapPlateEdges(lefts, rights, snapThreshold)

        // Fuse adjacent row vertical boundaries so the union forms one continuous polygon.
        for (i in 0 until lineCount - 1) {
            val mid = (bottoms[i] + tops[i + 1]) * 0.5f
            bottoms[i] = mid
            tops[i + 1] = mid
        }

        // Build clockwise orthogonal polygon vertices.
        val xs = ArrayList<Float>(lineCount * 4 + 4)
        val ys = ArrayList<Float>(lineCount * 4 + 4)
        fun addPt(x: Float, y: Float) {
            if (xs.isNotEmpty() && abs(xs.last() - x) < 0.25f && abs(ys.last() - y) < 0.25f) return
            xs.add(x)
            ys.add(y)
        }

        addPt(lefts[0], tops[0])
        addPt(rights[0], tops[0])
        for (i in 0 until lineCount - 1) {
            if (abs(rights[i] - rights[i + 1]) > 0.5f) {
                addPt(rights[i], bottoms[i])
                addPt(rights[i + 1], bottoms[i])
            }
        }
        addPt(rights[lineCount - 1], bottoms[lineCount - 1])
        addPt(lefts[lineCount - 1], bottoms[lineCount - 1])
        for (i in lineCount - 1 downTo 1) {
            if (abs(lefts[i] - lefts[i - 1]) > 0.5f) {
                addPt(lefts[i], tops[i])
                addPt(lefts[i - 1], tops[i])
            }
        }

        // Remove closing duplicate if it matches vertex 0.
        if (xs.size > 2 && abs(xs.last() - xs[0]) < 0.25f && abs(ys.last() - ys[0]) < 0.25f) {
            xs.removeAt(xs.lastIndex)
            ys.removeAt(ys.lastIndex)
        }

        val path = Path()
        val m = xs.size
        if (m < 3) {
            path.addRoundRect(RectF(0f, 0f, totalW, totalH), radius, radius, Path.Direction.CW)
            return path
        }

        for (i in 0 until m) {
            val prev = (i - 1 + m) % m
            val next = (i + 1) % m
            val cx = xs[i]
            val cy = ys[i]
            val v1x = xs[prev] - cx
            val v1y = ys[prev] - cy
            val v2x = xs[next] - cx
            val v2y = ys[next] - cy
            val len1 = hypot(v1x.toDouble(), v1y.toDouble()).toFloat()
            val len2 = hypot(v2x.toDouble(), v2y.toDouble()).toFloat()
            val r = min(radius, min(len1, len2) * 0.45f)
            val p1x = cx + (v1x / max(1e-4f, len1)) * r
            val p1y = cy + (v1y / max(1e-4f, len1)) * r
            val p2x = cx + (v2x / max(1e-4f, len2)) * r
            val p2y = cy + (v2y / max(1e-4f, len2)) * r
            if (i == 0) path.moveTo(p1x, p1y) else path.lineTo(p1x, p1y)
            path.quadTo(cx, cy, p2x, p2y)
        }
        path.close()
        return path
    }

    private fun buildSpanSignature(source: CharSequence): String {
        val spanned = source as? Spanned ?: return ""
        val spans = spanned.getSpans(0, spanned.length, Any::class.java)
        if (spans.isEmpty()) return ""
        val sb = StringBuilder(spans.size * 12)
        for (span in spans) {
            val st = spanned.getSpanStart(span)
            val en = spanned.getSpanEnd(span)
            when (span) {
                is ItalicMarkerSpan -> sb.append("I").append(st).append(':').append(en).append(';')
                is StyleSpan -> sb.append("S").append(span.style).append('@').append(st).append(':').append(en).append(';')
                is ForegroundColorSpan -> sb.append("F").append(span.foregroundColor).append('@').append(st).append(':').append(en).append(';')
                is BackgroundColorSpan -> sb.append("B").append(span.backgroundColor).append('@').append(st).append(':').append(en).append(';')
                is RelativeSizeSpan -> sb.append("R").append((span.sizeChange * 100f).roundToInt()).append('@').append(st).append(':').append(en).append(';')
                is UnderlineSpan -> sb.append("U").append(st).append(':').append(en).append(';')
            }
        }
        return sb.toString()
    }

    // Layout.BREAK_STRATEGY_BALANCED (value 2, API 23+) matches LineBreaker.BREAK_STRATEGY_BALANCED
    // (API 29+); keeping Layout.* preserves Fire OS 7 (API 28) compatibility without extra branching.
    @SuppressLint("WrongConstant")
    private fun buildStaticLayout(
        text: CharSequence,
        widthPx: Int,
        align: Layout.Alignment,
        s: Float,
    ): StaticLayout {
        val fm = inkPaint.fontMetrics
        val naturalHeight = fm.descent - fm.ascent
        val targetLineHeight = settings.size.effectiveLineHeightPx(settings.style) * s
        val spacingAdd = (targetLineHeight - naturalHeight).coerceAtLeast(0f)

        return StaticLayout.Builder.obtain(text, 0, text.length, inkPaint, widthPx)
            .setAlignment(align)
            .setBreakStrategy(Layout.BREAK_STRATEGY_BALANCED)
            .setHyphenationFrequency(Layout.HYPHENATION_FREQUENCY_NONE)
            .setLineSpacing(spacingAdd, 1f)
            .setIncludePad(false)
            .build()
    }

    /**
     * Replaces [ItalicMarkerSpan] / [StyleSpan] with exact per-segment bundled NotoSans typefaces
     * (so a bold word inside an italic sentence only bold-italics that word) and wraps every
     * [ForegroundColorSpan] in fill-only [VelvetInkColorSpan].
     */
    private fun attachVisualSpans(source: CharSequence): CharSequence {
        val spanned = source as? Spanned ?: return source
        val markers = spanned.getSpans(0, spanned.length, ItalicMarkerSpan::class.java)
        val styleSpans = spanned.getSpans(0, spanned.length, StyleSpan::class.java)
        val fgSpans = spanned.getSpans(0, spanned.length, ForegroundColorSpan::class.java)
        if (markers.isEmpty() && styleSpans.isEmpty() && fgSpans.isEmpty()) return source

        val highContrast = settings.style == CaptionStyle.HIGH_CONTRAST
        val ssb = SpannableStringBuilder(spanned)

        if (markers.isNotEmpty() || styleSpans.isNotEmpty()) {
            val boldRanges = ArrayList<Pair<Int, Int>>()
            val italicRanges = ArrayList<Pair<Int, Int>>()
            val breaks = HashSet<Int>()

            for (marker in ssb.getSpans(0, ssb.length, ItalicMarkerSpan::class.java)) {
                val s = ssb.getSpanStart(marker)
                val e = ssb.getSpanEnd(marker)
                if (s in 0 until e) {
                    italicRanges += s to e
                    breaks += s
                    breaks += e
                }
                ssb.removeSpan(marker)
            }
            for (span in ssb.getSpans(0, ssb.length, StyleSpan::class.java)) {
                val s = ssb.getSpanStart(span)
                val e = ssb.getSpanEnd(span)
                if (s in 0 until e) {
                    when (span.style) {
                        Typeface.BOLD -> {
                            boldRanges += s to e
                            breaks += s
                            breaks += e
                            ssb.removeSpan(span)
                        }
                        Typeface.ITALIC -> {
                            italicRanges += s to e
                            breaks += s
                            breaks += e
                            ssb.removeSpan(span)
                        }
                        Typeface.BOLD_ITALIC -> {
                            boldRanges += s to e
                            italicRanges += s to e
                            breaks += s
                            breaks += e
                            ssb.removeSpan(span)
                        }
                    }
                }
            }

            if (breaks.size >= 2) {
                val pts = breaks.sorted()
                for (i in 0 until pts.size - 1) {
                    val segStart = pts[i]
                    val segEnd = pts[i + 1]
                    if (segStart >= segEnd) continue
                    val isBold = boldRanges.any { (bs, be) -> bs <= segStart && be >= segEnd }
                    val isItalic = italicRanges.any { (its, ite) -> its <= segStart && ite >= segEnd }
                    val tf = when {
                        isItalic && (isBold || highContrast) -> boldItalicTypeface
                        isItalic -> mediumItalicTypeface
                        isBold && !highContrast -> boldTypeface
                        else -> null
                    } ?: continue
                    ssb.setSpan(VelvetTypefaceSpan(tf), segStart, segEnd, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                }
            }
        }

        for (fg in ssb.getSpans(0, ssb.length, ForegroundColorSpan::class.java)) {
            val s = ssb.getSpanStart(fg)
            val e = ssb.getSpanEnd(fg)
            val color = fg.foregroundColor
            ssb.removeSpan(fg)
            if (s in 0 until e) {
                ssb.setSpan(VelvetInkColorSpan(color), s, e, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
            }
        }
        return ssb
    }

    private fun ensureInkPaintSettings() {
        if (!inkPaintDirty) return
        inkPaintDirty = false
        val s = scale()
        inkPaint.typeface = if (settings.style == CaptionStyle.HIGH_CONTRAST) boldTypeface else mediumTypeface
        inkPaint.textSize = settings.size.effectiveTextPx(settings.style) * s
        inkPaint.letterSpacing = VelvetCaptionTokens.TRACKING
        inkPaint.color = if (settings.style == CaptionStyle.HIGH_CONTRAST) {
            settings.color.highContrastInkColor
        } else {
            settings.color.inkColor
        }
    }

    private fun rebuildScrimShader() {
        if (width <= 0 || height <= 0 || !settings.style.hasScrim) {
            scrimPaint.shader = null
            lastScrimStyle = settings.style
            return
        }
        if (width == lastScrimWidth && height == lastScrimHeight && lastScrimStyle == settings.style) return
        val s = scale()
        val isCinema = settings.style == CaptionStyle.CINEMA
        val topY = (if (isCinema) VelvetCaptionTokens.SCRIM_TOP_CINEMA else VelvetCaptionTokens.SCRIM_TOP_GLASS) * s
        val colors = if (isCinema) VelvetCaptionTokens.SCRIM_CINEMA_COLORS else VelvetCaptionTokens.SCRIM_GLASS_COLORS
        val pos = if (isCinema) VelvetCaptionTokens.SCRIM_CINEMA_POSITIONS else VelvetCaptionTokens.SCRIM_GLASS_POSITIONS
        scrimPaint.shader = LinearGradient(0f, topY, 0f, height.toFloat(), colors, pos, Shader.TileMode.CLAMP)
        lastScrimWidth = width
        lastScrimHeight = height
        lastScrimStyle = settings.style
    }

    private fun animateScrim(
        target: Float,
        durationMs: Long,
        interpolator: TimeInterpolator,
    ) {
        if (!settings.style.hasScrim) {
            cancelScrimAnimator()
            scrimAlpha = 0f
            scrimTarget = 0f
            return
        }
        if (!isAttachedToWindow) {
            cancelScrimAnimator()
            scrimAlpha = target
            scrimTarget = target
            invalidate()
            return
        }
        // Already animating toward this target: let the in-flight transition complete smoothly.
        if (scrimAnimator != null && abs(scrimTarget - target) < 0.01f) return
        val delta = abs(scrimAlpha - target)
        if (delta < 0.01f) {
            cancelScrimAnimator()
            scrimAlpha = target
            scrimTarget = target
            invalidate()
            return
        }
        cancelScrimAnimator()
        scrimTarget = target
        val scaledDuration = (durationMs * delta).roundToLong().coerceAtLeast(MIN_SCRIM_ANIM_MS)
        scrimAnimator = ValueAnimator.ofFloat(scrimAlpha, target).apply {
            duration = scaledDuration
            this.interpolator = interpolator
            addUpdateListener {
                scrimAlpha = it.animatedValue as Float
                invalidate()
            }
            addListener(object : AnimatorListenerAdapter() {
                override fun onAnimationEnd(animation: Animator) {
                    if (scrimAnimator === animation) scrimAnimator = null
                }

                override fun onAnimationCancel(animation: Animator) {
                    if (scrimAnimator === animation) scrimAnimator = null
                }
            })
            start()
        }
    }

    private fun scale(): Float = if (height > 0) height / 1080f else 1f

    private fun scaleAlpha(argb: Int, factor: Float): Int {
        val baseAlpha = Color.alpha(argb)
        val nextAlpha = (baseAlpha * factor).roundToInt().coerceIn(0, 255)
        return (argb and 0x00FFFFFF) or (nextAlpha shl 24)
    }

    /** Unit-height plate fill at the current plate opacity; see [glassPlateFillShader]. */
    private fun plateFillShader(): LinearGradient {
        val opacityScale = settings.opacity.alphaScale
        glassPlateFillShader?.let { if (glassPlateFillOpacity == opacityScale) return it }
        val colors = IntArray(VelvetCaptionTokens.PLATE_FILL_COLORS.size) { idx ->
            scaleAlphaClamped(VelvetCaptionTokens.PLATE_FILL_COLORS[idx], opacityScale, 236)
        }
        return LinearGradient(
            0f,
            0f,
            0f,
            1f,
            colors,
            VelvetCaptionTokens.PLATE_FILL_POSITIONS,
            Shader.TileMode.CLAMP,
        ).also {
            glassPlateFillShader = it
            glassPlateFillOpacity = opacityScale
        }
    }

    private fun scaleAlphaClamped(argb: Int, factor: Float, maxAlpha: Int): Int {
        val baseAlpha = Color.alpha(argb)
        val nextAlpha = (baseAlpha * factor).roundToInt().coerceIn(0, maxAlpha)
        return (argb and 0x00FFFFFF) or (nextAlpha shl 24)
    }

    private fun lerp(a: Float, b: Float, t: Float): Float = a + (b - a) * t

    private fun loadAssetFont(assetPath: String, fallback: Typeface): Typeface =
        runCatching { Typeface.createFromAsset(context.assets, assetPath) }.getOrDefault(fallback)

    private companion object {
        const val LIFT_UP_MS = 240L
        const val SETTLE_DOWN_MS = 180L
        const val SCRIM_FADE_IN_MS = 550L
        const val SCRIM_FADE_OUT_MS = 1_100L
        const val SCRIM_OSD_FADE_MS = 240L
        const val SCRIM_HOLD_MS = 4_500L
        const val MIN_SCRIM_ANIM_MS = 120L
        const val HIDDEN_FADE_MS = 140L

        val LIFT_INTERPOLATOR = PathInterpolator(0.2f, 0f, 0f, 1f)
        val SETTLE_INTERPOLATOR = AccelerateInterpolator()
        val SCRIM_FADE_IN_INTERPOLATOR = PathInterpolator(0.35f, 0f, 0.25f, 1f)
        val SCRIM_FADE_OUT_INTERPOLATOR = PathInterpolator(0.4f, 0f, 0.6f, 1f)
    }
}

/**
 * Snaps nearly-matching adjacent row edges outward (in place) so stepped plates have no tiny
 * sub-character jaggies. Repeats until stable (capped at [MAX_SNAP_PASSES]) so a steadily
 * widening 4+ line cascade cannot leave a residual sub-threshold step.
 */
/** Where the picture sits inside the view: [left]/[top] go negative when Fill zooms past an edge. */
internal data class VideoRect(val left: Float, val top: Float, val width: Float, val height: Float)

/**
 * The video's rectangle inside a [parentW] x [parentH] view for a [aspect] picture: letterboxed
 * or pillarboxed under Fit, zoomed to cover (overhang centred off-screen) under [fill]. An
 * unknown aspect, or one within 2% of the view's, fills the view exactly.
 */
internal fun videoRectFor(parentW: Float, parentH: Float, aspect: Float, fill: Boolean): VideoRect {
    val viewRatio = parentW / max(1f, parentH)
    if (!(aspect > 0f) || kotlin.math.abs(aspect - viewRatio) <= 0.02f) return VideoRect(0f, 0f, parentW, parentH)
    // Fit matches the view's limiting edge; Fill matches the other one.
    val matchWidth = (aspect > viewRatio) != fill
    return if (matchWidth) {
        val h = parentW / aspect
        VideoRect(0f, (parentH - h) * 0.5f, parentW, h)
    } else {
        val w = parentH * aspect
        VideoRect((parentW - w) * 0.5f, 0f, w, parentH)
    }
}

internal fun snapPlateEdges(lefts: FloatArray, rights: FloatArray, snapThreshold: Float) {
    val n = minOf(lefts.size, rights.size)
    for (pass in 0 until MAX_SNAP_PASSES) {
        var changed = false
        for (i in 0 until n - 1) {
            if (lefts[i] != lefts[i + 1] && abs(lefts[i] - lefts[i + 1]) < snapThreshold) {
                val outer = min(lefts[i], lefts[i + 1])
                lefts[i] = outer
                lefts[i + 1] = outer
                changed = true
            }
            if (rights[i] != rights[i + 1] && abs(rights[i] - rights[i + 1]) < snapThreshold) {
                val outer = max(rights[i], rights[i + 1])
                rights[i] = outer
                rights[i + 1] = outer
                changed = true
            }
        }
        if (!changed) return
    }
}

private const val MAX_SNAP_PASSES = 8
