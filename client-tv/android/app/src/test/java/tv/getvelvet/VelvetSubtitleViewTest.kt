@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package tv.getvelvet

import android.app.Activity
import android.graphics.Bitmap
import android.graphics.Canvas
import android.graphics.Color
import android.os.Looper
import android.text.SpannableString
import android.text.Spanned
import android.text.style.ForegroundColorSpan
import androidx.media3.common.text.Cue
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.Robolectric
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
import org.robolectric.Shadows.shadowOf
import org.robolectric.annotation.Config
import org.robolectric.annotation.GraphicsMode
import org.robolectric.shadows.ShadowChoreographer
import kotlin.math.abs

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
@GraphicsMode(GraphicsMode.Mode.NATIVE)
class VelvetSubtitleViewTest {
    @Test
    fun timedWindowUsesTitlePositionInBothDirections() {
        val window = SpeechCaptions.parse(
            "WEBVTT\nNOTE velvet from=4.000 until=20.000 complete=0\n\n" +
                "00:00:05.000 --> 00:00:07.000\nSpeech\n",
        )
        assertEquals(null, window.at(3999))
        assertEquals("Speech", window.at(5000)?.single()?.text.toString())
        assertTrue(window.at(7000)!!.isEmpty())
        assertEquals("Speech", window.at(6100)?.single()?.text.toString())
        assertEquals(null, window.at(20000))
    }

    private fun window(fromSec: Int, untilSec: Int, complete: Int = 0) = SpeechCaptions.parse(
        "WEBVTT\nNOTE velvet from=$fromSec.000 until=$untilSec.000 complete=$complete\n",
    )

    @Test
    fun aLatePrefetchNeverReplacesTheWindowAroundThePlayhead() {
        var now = 0L
        val asked = ArrayList<Pair<Long, (Result<SpeechCaptions>) -> Unit>>()
        val windows = TimedCaptionWindows({ now }) { from, done -> asked += from to done }
        windows.update(100_000, 0)
        windows.update(100_030, 0)
        assertEquals("one request at a time", listOf(97_000L), asked.map { it.first })
        asked[0].second(Result.success(window(97, 187)))
        now = 1_000
        windows.update(176_000, 0)
        assertEquals(173_000L, asked[1].first)

        // Back a minute while that is loading. Its answer was for somewhere else.
        windows.onSeek()
        windows.update(110_000, 0)
        assertTrue(windows.at(110_000) != null)
        asked[1].second(Result.success(window(173, 263)))
        assertTrue("the covering window stays", windows.at(110_000) != null)
        assertEquals("and needs no replacement", 2, asked.size)

        // Even within one seek, an answer that misses the playhead does not clobber one that covers it.
        windows.update(176_000, 0)
        windows.update(110_000, 0)
        asked[2].second(Result.success(window(173, 263)))
        assertTrue(windows.at(110_000) != null)

        // Out of the window: asked at once, and a failure keeps the old window and waits.
        windows.onSeek()
        windows.update(10_000, 0)
        asked[3].second(Result.failure(java.io.IOException("502")))
        windows.update(10_000, 0)
        assertEquals(4, asked.size)
        assertTrue(windows.at(110_000) != null)
        now += 5_000
        windows.update(10_000, 0)
        assertEquals(5, asked.size)
        // The last window has nothing after it, even when the player knows no duration.
        asked[4].second(Result.success(window(0, 60, complete = 1)))
        now += 5_000
        windows.update(59_000, 0)
        windows.update(61_000, 0)
        assertEquals(5, asked.size)
    }


    private fun render(
        style: CaptionStyle,
        safeRect: CaptionSafeRect = CaptionSafeRect.RESTING,
        cues: List<Cue> = listOf(Cue.Builder().setText("Test caption line").build()),
        color: CaptionColor = CaptionColor.WHITE,
        speakerSfxStyling: Boolean = true,
        backgroundColor: Int = Color.TRANSPARENT,
        streamStyling: StreamStyling = StreamStyling.VELVET,
    ): Bitmap {
        val ctx = RuntimeEnvironment.getApplication()
        val view = VelvetSubtitleView(ctx)
        view.layout(0, 0, 1920, 1080)
        view.setSettings(
            CaptionSettings(
                style = style,
                color = color,
                speakerSfxStyling = speakerSfxStyling,
                streamStyling = streamStyling,
                reducedMotion = true,
            ),
        )
        view.setSafeRect(safeRect, animate = false)
        view.setCues(cues)

        val out = Bitmap.createBitmap(1920, 1080, Bitmap.Config.ARGB_8888)
        out.eraseColor(backgroundColor)
        val canvas = Canvas(out)
        view.draw(canvas)
        return out
    }

    @Test
    fun glassAndHighContrastDrawPlatesAndScrimsWhileMinimalHasZeroBackground() {
        val glass = render(CaptionStyle.GLASS)
        val cinema = render(CaptionStyle.CINEMA)
        val highContrast = render(CaptionStyle.HIGH_CONTRAST)
        val minimal = render(CaptionStyle.MINIMAL)

        // Bottom edge outside caption area (x=100, y=1060): GLASS & CINEMA have scrim alpha > 0; MINIMAL has alpha == 0.
        assertTrue("GLASS should draw bottom scrim", Color.alpha(glass.getPixel(100, 1060)) > 0)
        assertTrue(
            "CINEMA scrim should be stronger than GLASS",
            Color.alpha(cinema.getPixel(100, 1060)) > Color.alpha(glass.getPixel(100, 1060)),
        )
        assertEquals("MINIMAL must draw zero scrim", 0, Color.alpha(minimal.getPixel(100, 1060)))

        // Just beside text at plate padding area (near center-bottom resting y=976):
        // GLASS & HIGH_CONTRAST draw a plate; MINIMAL has no plate at margin edge.
        assertTrue("GLASS plate has non-zero alpha", Color.alpha(glass.getPixel(960, 976)) > 0)
        assertTrue(
            "HIGH_CONTRAST plate should be denser than GLASS",
            Color.alpha(highContrast.getPixel(960, 976)) > Color.alpha(glass.getPixel(960, 976)),
        )
        assertEquals("MINIMAL must draw no plate outside text", 0, Color.alpha(minimal.getPixel(100, 945)))
    }

    @Test
    fun tightSteppedGlassHugsShortTopRowWithoutDeadSideSpaceAndMinimalDrawsDownLeftShadow() {
        val asymmetricCue = listOf(
            Cue.Builder().setText("No way.\nThat’s not what he told us.").build(),
        )
        val steppedGlass = render(CaptionStyle.GLASS, cues = asymmetricCue)
        val minimal = render(CaptionStyle.MINIMAL, cues = asymmetricCue)
        val goldMinimal = render(CaptionStyle.MINIMAL, cues = asymmetricCue, color = CaptionColor.GOLD)

        // Bottom row ("That's not what he told us.") is much wider than top row ("No way.").
        // Find top-row y (around y=875..905) and bottom-row y (around y=935..965).
        // At x=720 (well inside the wide bottom row, well outside the narrow top row "No way."):
        // The bottom row has smoked-glass plate alpha, while the top-row shoulder has ZERO plate!
        var bottomRowPlate = 0
        for (y in 930 until 970) {
            if (Color.alpha(steppedGlass.getPixel(740, y)) > 100) bottomRowPlate++
        }
        var topRowDeadShoulder = 0
        for (y in 870 until 900) {
            // Only scrim alpha (~0x24 = 36) is allowed outside the stepped silhouette; glass plate is > 120.
            if (Color.alpha(steppedGlass.getPixel(740, y)) > 90) topRowDeadShoulder++
        }
        assertTrue("Wide bottom row must be covered by glass plate at x=740", bottomRowPlate > 15)
        assertEquals("Short top row must have zero glass-plate dead space at x=740", 0, topRowDeadShoulder)

        // Minimal renders crisp ink + dark hairline + shadow with zero background scrim/plate,
        // and Gold ink shifts warm (R > B) vs Crisp White (R ≈ B).
        var whiteInkFound = false
        var goldInkFound = false
        for (y in 880 until 975 step 2) {
            for (x in 800 until 1120 step 2) {
                val wp = minimal.getPixel(x, y)
                if (Color.alpha(wp) > 230 && Color.red(wp) > 235 && Color.blue(wp) > 230) whiteInkFound = true
                val gp = goldMinimal.getPixel(x, y)
                if (Color.alpha(gp) > 230 && Color.red(gp) > 230 && Color.red(gp) - Color.blue(gp) > 80) goldInkFound = true
            }
        }
        assertTrue("MINIMAL default must render crisp white ink", whiteInkFound)
        assertTrue("MINIMAL with Cinema Gold must render warm gold ink", goldInkFound)

        // Optional visual evidence capture when requested via VELVET_DUMP_SUBTITLE_EVIDENCE=<dir>.
        val dumpDir = System.getenv("VELVET_DUMP_SUBTITLE_EVIDENCE")
        if (!dumpDir.isNullOrBlank()) {
            val dir = java.io.File(dumpDir).apply { mkdirs() }
            fun save(name: String, bmp: Bitmap) {
                java.io.FileOutputStream(java.io.File(dir, name)).use { out ->
                    bmp.compress(Bitmap.CompressFormat.PNG, 100, out)
                }
            }
            val sfxCue = listOf(Cue.Builder().setText("[distant rain]\nMARA: Leave the lamp burning tonight.").build())
            save("android-minimal-dark.png", render(CaptionStyle.MINIMAL, cues = sfxCue, backgroundColor = 0xFF14110F.toInt()))
            save("android-minimal-bright.png", render(CaptionStyle.MINIMAL, cues = asymmetricCue, backgroundColor = 0xFFE6EDF3.toInt()))
            save("android-stepped-glass-dark.png", render(CaptionStyle.GLASS, cues = asymmetricCue, backgroundColor = 0xFF14110F.toInt()))
            save("android-stepped-glass-bright.png", render(CaptionStyle.GLASS, cues = asymmetricCue, backgroundColor = 0xFFE6EDF3.toInt()))
            save("android-stepped-glass-sfx.png", render(CaptionStyle.GLASS, cues = sfxCue, backgroundColor = 0xFF14110F.toInt()))
        }
    }

    @Test
    fun minimalOutlineAlphaIsUniformAcrossPlainAndColoredSpans() {
        // Two identical lines; the second carries an explicit opaque span in the same ink color.
        // The SRC_IN outline must reach the same darkness on both: a plain-text paint alpha
        // multiplied into the filter alpha would make the plain line's contour visibly lighter.
        val line = "MMMM HHHH"
        val raw = SpannableString("$line\n$line")
        raw.setSpan(
            ForegroundColorSpan(CaptionColor.WHITE.inkColor),
            line.length + 1,
            raw.length,
            Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
        )
        val bmp = render(
            CaptionStyle.MINIMAL,
            cues = listOf(Cue.Builder().setText(raw).build()),
            backgroundColor = Color.WHITE,
            streamStyling = StreamStyling.AS_AUTHORED,
        )

        // White ink is invisible on the white background, so locate the rows by their dark contour.
        val rows = (700 until 1000).filter { y ->
            (600 until 1320 step 2).any { x -> Color.red(bmp.getPixel(x, y)) < 120 }
        }
        assertTrue("Expected Minimal contour pixels", rows.size > 20)
        val mid = (rows.first() + rows.last()) / 2
        fun darkest(yRange: IntRange): Int {
            var minRed = 255
            for (y in yRange) for (x in 600 until 1320) minRed = minOf(minRed, Color.red(bmp.getPixel(x, y)))
            return minRed
        }
        val plain = darkest(rows.first()..mid)
        val colored = darkest(mid + 1..rows.last())
        assertTrue("Outline should reach a dark contour (plain=$plain)", plain < 90)
        assertTrue(
            "Minimal outline alpha must match on plain vs colored text (plain=$plain colored=$colored)",
            abs(plain - colored) <= 6,
        )
    }

    @Test
    fun steppedPlateSnapSettlesWideningCascadesWithoutResidualSteps() {
        // Rights widen by 15px per row with a 20px threshold: a fixed 2-pass snap leaves a step.
        val lefts = floatArrayOf(60f, 45f, 30f, 15f, 0f)
        val rights = floatArrayOf(100f, 115f, 130f, 145f, 160f)
        snapPlateEdges(lefts, rights, 20f)
        for (i in 0 until lefts.size - 1) {
            val dl = abs(lefts[i] - lefts[i + 1])
            val dr = abs(rights[i] - rights[i + 1])
            assertTrue("Residual left step $dl at row $i", dl == 0f || dl >= 20f)
            assertTrue("Residual right step $dr at row $i", dr == 0f || dr >= 20f)
        }
        // Snapping only ever widens.
        assertTrue(lefts.first() <= 60f && rights.last() >= 160f)
    }

    @Test
    fun osdVisibleSuppressesBottomScrimAndHiddenDrawsNothing() {
        val osdOpen = render(CaptionStyle.GLASS, safeRect = CaptionSafeRect.OSD_OPEN)
        assertEquals("OSD open suppresses subtitle scrim", 0, Color.alpha(osdOpen.getPixel(100, 1060)))
        assertTrue("OSD open lifts cue above y=868", Color.alpha(osdOpen.getPixel(960, 845)) > 0)

        val hidden = render(
            CaptionStyle.GLASS,
            safeRect = CaptionSafeRect(0f, 196f, 1920f, 868f, osdVisible = true, hidden = true),
        )
        assertEquals("Hidden modal draws nothing", 0, Color.alpha(hidden.getPixel(960, 845)))
        assertEquals(0, Color.alpha(hidden.getPixel(100, 1060)))
    }

    @Test
    fun bitmapCueRendersAndRespectsSafeRectLift() {
        val subBmp = Bitmap.createBitmap(200, 40, Bitmap.Config.ARGB_8888).apply {
            eraseColor(Color.WHITE)
        }
        val cue = Cue.Builder()
            .setBitmap(subBmp)
            .setLine(0.90f, Cue.LINE_TYPE_FRACTION)
            .setLineAnchor(Cue.ANCHOR_TYPE_END)
            .setPosition(0.5f)
            .setPositionAnchor(Cue.ANCHOR_TYPE_MIDDLE)
            .setSize(0.2f)
            .setBitmapHeight(0.05f)
            .build()

        val lifted = render(CaptionStyle.GLASS, safeRect = CaptionSafeRect.OSD_OPEN, cues = listOf(cue))
        // At lifted OSD rect (bottom=868), cue shouldn't spill below y=868
        assertEquals(0, Color.alpha(lifted.getPixel(960, 960)))
        // Near lifted position (~y=830), warm-dimmed ivory pixel should be present (R > B, < 255)
        val px = lifted.getPixel(960, 830)
        assertTrue("Bitmap cue should render in lifted zone", Color.alpha(px) > 0)
        assertTrue("Warm ivory dimming keeps R >= B", Color.red(px) >= Color.blue(px))
    }

    @Test
    fun glassOpacityScalesPlateDensityAndPositionShiftsRestingBaseline() {
        fun renderWith(settings: CaptionSettings): Bitmap {
            val ctx = RuntimeEnvironment.getApplication()
            val view = VelvetSubtitleView(ctx)
            view.layout(0, 0, 1920, 1080)
            view.setSettings(settings.copy(reducedMotion = true))
            view.setCues(listOf(Cue.Builder().setText("Test caption line").build()))
            val out = Bitmap.createBitmap(1920, 1080, Bitmap.Config.ARGB_8888)
            out.eraseColor(Color.TRANSPARENT)
            view.draw(Canvas(out))
            return out
        }

        val subtle = renderWith(CaptionSettings(style = CaptionStyle.GLASS, opacity = CaptionOpacity.SUBTLE))
        val solid = renderWith(CaptionSettings(style = CaptionStyle.GLASS, opacity = CaptionOpacity.SOLID))
        assertTrue(
            "SOLID Glass plate should be denser than SUBTLE",
            Color.alpha(solid.getPixel(960, 976)) > Color.alpha(subtle.getPixel(960, 976)),
        )

        val raised = renderWith(CaptionSettings(style = CaptionStyle.GLASS, position = CaptionPosition.RAISED))
        assertTrue("RAISED caption sits above y=936", Color.alpha(raised.getPixel(960, 920)) > 0)
    }

    @Test
    fun safeAnimatorCleansUpAfterCompletionAndNonAnimatedCancel() {
        val controller = Robolectric.buildActivity(Activity::class.java).setup()
        try {
            val activity = controller.get()
            var invalidates = 0
            val view = object : VelvetSubtitleView(activity) {
                override fun invalidate() {
                    invalidates++
                    super.invalidate()
                }
            }
            activity.setContentView(view)
            view.layout(0, 0, 1920, 1080)
            shadowOf(Looper.getMainLooper()).idle()
            assertTrue("View must be attached to run safeRect animation", view.isAttachedToWindow)

            // 1. Trigger an animated safe-rect lift and let it finish; animator must be nulled on end.
            view.setSafeRect(CaptionSafeRect.OSD_OPEN, animate = true)
            assertTrue("Animator should be active while lifting", view.hasActiveSafeAnimator)
            shadowOf(Looper.getMainLooper()).idleFor(java.time.Duration.ofMillis(500))
            assertFalse("Animator must be cleared after completion", view.hasActiveSafeAnimator)
            assertEquals(CaptionSafeRect.OSD_OPEN, view.currentSafeRect)

            // Repeated identical setSafeRect calls must be no-ops (no 4 Hz invalidate storm).
            val before = invalidates
            repeat(10) { view.setSafeRect(CaptionSafeRect.OSD_OPEN, animate = false) }
            assertEquals("Identical safeRect must not re-invalidate once settled", before, invalidates)

            // 2. Start another animation and immediately override with animate=false; animator must be nulled.
            view.setSafeRect(CaptionSafeRect.RESTING, animate = true)
            assertTrue(view.hasActiveSafeAnimator)
            view.setSafeRect(CaptionSafeRect.RESTING, animate = false)
            assertFalse("Non-animated setSafeRect must cancel and null safeAnimator", view.hasActiveSafeAnimator)

            val afterReset = invalidates
            repeat(10) { view.setSafeRect(CaptionSafeRect.RESTING, animate = false) }
            assertEquals("Identical resting safeRect must not re-invalidate", afterReset, invalidates)
        } finally {
            runCatching { controller.pause().stop().destroy() }
        }
    }

    @Test
    fun projectionistRailSafeRectReflowsHorizontallyAndTopCueDoesNotTriggerBottomScrim() {
        val view = VelvetSubtitleView(RuntimeEnvironment.getApplication())
        view.layout(0, 0, 1920, 1080)

        // Top-band opening credit cue should NOT fade in the bottom scrim.
        view.setCues(listOf(Cue.Builder().setText("DIRECTED BY FRANCIS LAWRENCE").setLine(0.08f, Cue.LINE_TYPE_FRACTION).build()))
        assertEquals(0f, view.currentScrimAlpha, 0.001f)

        // Bottom dialogue cue with Projectionist Rail open [48..1280]: zero pixels may bleed into the right rail (x >= 1320).
        val railSafeRect = CaptionSafeRect(48f, 96f, 1280f, 980f, osdVisible = true, hidden = false)
        val bmp = render(
            CaptionStyle.GLASS,
            safeRect = railSafeRect,
            cues = listOf(Cue.Builder().setText("Plain text followed by a longer line for the Projectionist Rail left stage.").build()),
        )
        var leftInk = 0
        for (y in 800 until 980 step 2) {
            for (x in 48 until 1280 step 4) {
                if (Color.alpha(bmp.getPixel(x, y)) > 20) leftInk++
            }
        }
        var railOverlap = 0
        for (y in 0 until 1080 step 4) {
            for (x in 1320 until 1920 step 4) {
                if (Color.alpha(bmp.getPixel(x, y)) > 0) railOverlap++
            }
        }
        assertTrue("Expected rendered caption pixels inside left stage [48..1280]", leftInk > 50)
        assertEquals("Subtitles must never paint over the right Projectionist Rail (x >= 1320)", 0, railOverlap)
    }

    @Test
    fun sideBySidePositionedSignsShareRowWhileOverlappingSignsStackCleanly() {
        val leftSign = Cue.Builder()
            .setText("LEFT")
            .setLine(0.50f, Cue.LINE_TYPE_FRACTION)
            .setPosition(0.18f)
            .build()
        val rightSign = Cue.Builder()
            .setText("RIGHT")
            .setLine(0.50f, Cue.LINE_TYPE_FRACTION)
            .setPosition(0.82f)
            .build()
        val bmp = render(CaptionStyle.MINIMAL, cues = listOf(leftSign, rightSign))

        fun avgInkY(xRange: IntRange): Float {
            var sumY = 0L
            var count = 0L
            for (y in 400 until 750) {
                for (x in xRange step 2) {
                    if (Color.alpha(bmp.getPixel(x, y)) > 180) {
                        sumY += y
                        count++
                    }
                }
            }
            assertTrue("Expected ink pixels in xRange=$xRange", count > 20)
            return sumY.toFloat() / count
        }

        val leftY = avgInkY(200..500)
        val rightY = avgInkY(1400..1750)
        assertTrue(
            "Side-by-side positioned signs should stay on the same row (leftY=$leftY rightY=$rightY)",
            abs(leftY - rightY) < 8f,
        )

        // Two genuinely overlapping signs at the same (x, y) must still stack cleanly without colliding.
        val stackedA = Cue.Builder()
            .setText("FIRST SIGN")
            .setLine(0.50f, Cue.LINE_TYPE_FRACTION)
            .setPosition(0.50f)
            .build()
        val stackedB = Cue.Builder()
            .setText("SECOND SIGN")
            .setLine(0.50f, Cue.LINE_TYPE_FRACTION)
            .setPosition(0.50f)
            .build()
        val stackedBmp = render(CaptionStyle.MINIMAL, cues = listOf(stackedA, stackedB))
        val activeRows = (450 until 750).filter { y ->
            (750 until 1170 step 2).any { x -> Color.alpha(stackedBmp.getPixel(x, y)) > 180 }
        }
        assertTrue(
            "Two stacked signs should span taller than a single 58px row (span=${activeRows.last() - activeRows.first()})",
            activeRows.isNotEmpty() && (activeRows.last() - activeRows.first()) > 80,
        )
    }

    @Test
    fun minimalMultiLineItalicSubtitleDrawsUniformDarkOutlineOnBothRows() {
        val text = SpannableString("However, his maximum output is\nslightly inferior to Ishigori's.").apply {
            setSpan(android.text.style.StyleSpan(android.graphics.Typeface.ITALIC), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val bmp = render(
            CaptionStyle.MINIMAL,
            cues = listOf(Cue.Builder().setText(text).build()),
            backgroundColor = Color.WHITE,
        )
        val rows = (750 until 1000).filter { y ->
            (500 until 1420 step 2).any { x -> Color.red(bmp.getPixel(x, y)) < 120 }
        }
        assertTrue("Expected dark Minimal contour pixels on both italic rows", rows.size > 40)
        val mid = (rows.first() + rows.last()) / 2
        fun darkest(yRange: IntRange): Int {
            var minRed = 255
            for (y in yRange) for (x in 500 until 1420) minRed = minOf(minRed, Color.red(bmp.getPixel(x, y)))
            return minRed
        }
        val topRow = darkest(rows.first()..mid)
        val botRow = darkest(mid + 1..rows.last())
        assertTrue("Top italic row must have dark contour (topRow=$topRow)", topRow < 90)
        assertTrue("Bottom italic row must have dark contour (botRow=$botRow)", botRow < 90)
        assertTrue(
            "Both italic rows must have uniform outline darkness (topRow=$topRow botRow=$botRow)",
            abs(topRow - botRow) <= 6,
        )
    }

    @Test
    fun partialBoldInsideItalicOnlyBoldItalicsOverlappingSegmentAndBottomClampedSignPushesUp() {
        // 1. Italic sentence with one bold word: the bold weight must stay confined to that word,
        // verified by measuring stroke width / ink density of the non-bold italic segment vs bold segment.
        val sentence = SpannableString("MMMM MMMM").apply {
            setSpan(android.text.style.StyleSpan(android.graphics.Typeface.ITALIC), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
            setSpan(android.text.style.StyleSpan(android.graphics.Typeface.BOLD), 5, 9, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val bmp = render(
            CaptionStyle.MINIMAL,
            cues = listOf(Cue.Builder().setText(sentence).build()),
            backgroundColor = Color.BLACK,
        )
        // Left word ("MMMM", medium italic) should have fewer bright ink pixels than right word ("MMMM", bold italic).
        var leftBright = 0
        var rightBright = 0
        for (y in 880 until 985) {
            for (x in 760 until 960) if (Color.red(bmp.getPixel(x, y)) > 180) leftBright++
            for (x in 960 until 1160) if (Color.red(bmp.getPixel(x, y)) > 180) rightBright++
        }
        assertTrue("Expected bright ink on both halves (left=$leftBright right=$rightBright)", leftBright > 50 && rightBright > 50)
        assertTrue(
            "Bold word inside italic sentence must render heavier than medium-italic half (left=$leftBright right=$rightBright)",
            rightBright > leftBright * 1.12,
        )

        // 2. Two overlapping positioned signs near the bottom edge of the safe rect:
        // second sign cannot clear by pushing down into maxTopY, so it shifts upward cleanly.
        val tightSafe = CaptionSafeRect(0f, 96f, 1920f, 820f, osdVisible = false, hidden = false)
        val signA = Cue.Builder().setText("SIGN ONE").setLine(0.74f, Cue.LINE_TYPE_FRACTION).setPosition(0.50f).build()
        val signB = Cue.Builder().setText("SIGN TWO").setLine(0.74f, Cue.LINE_TYPE_FRACTION).setPosition(0.50f).build()
        val stackedBmp = render(CaptionStyle.MINIMAL, safeRect = tightSafe, cues = listOf(signA, signB))
        val activeRows = (600 until 825).filter { y ->
            (750 until 1170 step 2).any { x -> Color.alpha(stackedBmp.getPixel(x, y)) > 180 }
        }
        assertTrue(
            "Bottom-clamped overlapping signs should separate upward into two distinct rows (span=${activeRows.last() - activeRows.first()})",
            activeRows.isNotEmpty() && (activeRows.last() - activeRows.first()) > 80,
        )
    }

    private fun stepFrames(totalMs: Long, stepMs: Long = 16L) {
        var remaining = totalMs
        val looper = shadowOf(Looper.getMainLooper())
        while (remaining > 0L) {
            val dt = minOf(stepMs, remaining)
            looper.idleFor(java.time.Duration.ofMillis(dt))
            remaining -= dt
        }
    }

    @Test
    fun fullTrackScrimFadesInOnceAndStaysSteadyAcrossDialogueGapsUntilTrackReset() {
        val controller = Robolectric.buildActivity(Activity::class.java).setup()
        try {
            val activity = controller.get()
            val view = VelvetSubtitleView(activity)
            activity.setContentView(view)
            view.layout(0, 0, 1920, 1080)
            view.setSettings(CaptionSettings(style = CaptionStyle.CINEMA, reducedMotion = false))
            shadowOf(Looper.getMainLooper()).idle()
            assertTrue(view.isAttachedToWindow)

            // 1. First bottom cue starts an unhurried fade-in (550ms) rather than snapping to 1f.
            view.setCues(listOf(Cue.Builder().setText("Bright daylight dialogue.").build()))
            assertTrue("Expected scrim fade-in animator", view.hasActiveScrimAnimator)
            assertEquals(550L, view.currentScrimAnimatorDurationMs)
            assertTrue("Scrim must not snap to full opacity on frame 0", view.currentScrimAlpha < 0.25f)

            shadowOf(Looper.getMainLooper()).idleFor(java.time.Duration.ofMillis(600))
            assertFalse("Fade-in animator should clear on completion", view.hasActiveScrimAnimator)
            assertEquals(1f, view.currentScrimAlpha, 0.01f)

            // 2. On a full subtitle track, clearing cues leaves the scrim steadily in place across
            // long silent pauses so bright scenes never pump dark/bright between lines.
            view.setCues(emptyList())
            shadowOf(Looper.getMainLooper()).idleFor(java.time.Duration.ofMillis(12_000))
            assertFalse("Full track must not start a fade-out between cues", view.hasActiveScrimAnimator)
            assertEquals("Full-track scrim should stay steady across silent pauses", 1f, view.currentScrimAlpha, 0.01f)

            // 3. Turning subtitles off / switching track clears the scrim cleanly.
            view.resetTrack()
            assertFalse(view.hasActiveScrimAnimator)
            assertEquals(0f, view.currentScrimAlpha, 0.01f)
        } finally {
            runCatching { controller.pause().stop().destroy() }
        }
    }

    @Test
    fun forcedTrackScrimBridgesDialogueGapsAndFadesSmoothlyWithoutResettingOnDuplicateEmptyCues() {
        val controller = Robolectric.buildActivity(Activity::class.java).setup()
        try {
            val activity = controller.get()
            val view = VelvetSubtitleView(activity)
            activity.setContentView(view)
            view.layout(0, 0, 1920, 1080)
            view.setSettings(CaptionSettings(style = CaptionStyle.CINEMA, reducedMotion = false))
            view.setTrackIsForced(true)
            shadowOf(Looper.getMainLooper()).idle()
            assertTrue(view.isAttachedToWindow)
            ShadowChoreographer.setPaused(true)
            ShadowChoreographer.setFrameDelay(java.time.Duration.ofMillis(16))

            // 1. Forced foreign-dialogue cue fades in over 550ms.
            val cue = listOf(Cue.Builder().setText("Parlez-vous français ?").build())
            view.setCues(cue)
            assertTrue("Expected scrim fade-in animator", view.hasActiveScrimAnimator)
            assertEquals(550L, view.currentScrimAnimatorDurationMs)
            stepFrames(650L)
            assertEquals(1f, view.currentScrimAlpha, 0.01f)

            // 2. Clearing cues holds the scrim across normal dialogue pauses (4.5s).
            // A duplicate empty snapshot at 2s must not reset the hold deadline.
            view.setCues(emptyList())
            stepFrames(2_000L, stepMs = 100L)
            assertEquals("Scrim should hold steady at 2s", 1f, view.currentScrimAlpha, 0.01f)
            assertFalse(view.hasActiveScrimAnimator)

            view.setCues(emptyList())
            stepFrames(2_000L, stepMs = 100L)
            assertEquals("Scrim should still hold steady at 4s", 1f, view.currentScrimAlpha, 0.01f)
            assertFalse(view.hasActiveScrimAnimator)

            // 3. Past the 4.5s hold (total 4.6s), fade-out (1.1s) must be underway (duplicate empty did not push it to 6.5s).
            stepFrames(600L)
            assertTrue("Fade-out animator should start right after 4.5s hold", view.hasActiveScrimAnimator)
            assertEquals(1_100L, view.currentScrimAnimatorDurationMs)

            // Mid-fade-out (~550ms in): intermediate alpha, not snapped.
            stepFrames(450L)
            assertTrue(
                "Scrim should glide through mid-fade-out (alpha=${view.currentScrimAlpha})",
                view.currentScrimAlpha in 0.1f..0.9f,
            )

            // Settles cleanly to 0f after the 1.1s fade-out finishes.
            stepFrames(800L)
            assertFalse(view.hasActiveScrimAnimator)
            assertEquals(0f, view.currentScrimAlpha, 0.01f)
        } finally {
            runCatching { controller.pause().stop().destroy() }
            ShadowChoreographer.reset()
        }
    }

    @Test
    fun scrimFadeIsInterruptibleWithoutRedundantRestartAndReversesProportionally() {
        val controller = Robolectric.buildActivity(Activity::class.java).setup()
        try {
            val activity = controller.get()
            val view = VelvetSubtitleView(activity)
            activity.setContentView(view)
            view.layout(0, 0, 1920, 1080)
            view.setSettings(CaptionSettings(style = CaptionStyle.CINEMA, reducedMotion = false))
            view.setTrackIsForced(true)
            shadowOf(Looper.getMainLooper()).idle()
            assertTrue(view.isAttachedToWindow)
            ShadowChoreographer.setPaused(true)
            ShadowChoreographer.setFrameDelay(java.time.Duration.ofMillis(16))

            // Consecutive bottom cues arriving mid-fade-in must not restart the animator.
            view.setCues(listOf(Cue.Builder().setText("First line").build()))
            stepFrames(250L)
            val midInAlpha = view.currentScrimAlpha
            assertTrue("Expected in-progress fade-in (alpha=$midInAlpha)", midInAlpha in 0.1f..0.95f)

            view.setCues(listOf(Cue.Builder().setText("First line\nSecond speaker").build()))
            assertEquals(550L, view.currentScrimAnimatorDurationMs)
            stepFrames(400L)
            assertFalse("Original fade-in should finish on schedule without restart", view.hasActiveScrimAnimator)
            assertEquals(1f, view.currentScrimAlpha, 0.01f)

            // Reversing mid-fade-out scales the fade-in duration proportionally to the remaining delta.
            view.setCues(emptyList())
            stepFrames(4_500L, stepMs = 100L)
            stepFrames(550L)
            val midOutAlpha = view.currentScrimAlpha
            assertTrue("Expected mid-fade-out alpha (alpha=$midOutAlpha)", midOutAlpha in 0.15f..0.85f)

            view.setCues(listOf(Cue.Builder().setText("Back in dialogue").build()))
            val reverseDur = view.currentScrimAnimatorDurationMs ?: 0L
            assertTrue(
                "Mid-fade reversal should scale duration proportionally (dur=$reverseDur, from=$midOutAlpha)",
                reverseDur in 120L until 550L,
            )
            stepFrames(600L)
            assertEquals(1f, view.currentScrimAlpha, 0.01f)
        } finally {
            runCatching { controller.pause().stop().destroy() }
            ShadowChoreographer.reset()
        }
    }

    @Test
    fun scrimCrossFadesAcrossOsdTransitionsAndReducedMotionKeepsOpacityHold() {
        val controller = Robolectric.buildActivity(Activity::class.java).setup()
        try {
            val activity = controller.get()
            val view = VelvetSubtitleView(activity)
            activity.setContentView(view)
            view.layout(0, 0, 1920, 1080)
            view.setSettings(CaptionSettings(style = CaptionStyle.GLASS, reducedMotion = false))
            shadowOf(Looper.getMainLooper()).idle()

            val cue = listOf(Cue.Builder().setText("Line during OSD toggle").build())
            view.setCues(cue)
            shadowOf(Looper.getMainLooper()).idleFor(java.time.Duration.ofMillis(600))
            assertEquals(1f, view.currentScrimAlpha, 0.01f)

            // Opening OSD cross-fades the scrim out smoothly instead of snapping to 0 on frame 0.
            view.setSafeRect(CaptionSafeRect.OSD_OPEN, animate = true)
            assertTrue("Opening OSD should animate scrim out", view.hasActiveScrimAnimator)
            assertTrue("Scrim must not snap off immediately when OSD opens", view.currentScrimAlpha > 0.5f)
            shadowOf(Looper.getMainLooper()).idleFor(java.time.Duration.ofMillis(300))
            assertEquals(0f, view.currentScrimAlpha, 0.01f)

            // Closing OSD on an engaged full track (even during a pause between lines) fades the scrim back in smoothly.
            view.setCues(emptyList())
            view.setSafeRect(CaptionSafeRect.RESTING, animate = true)
            assertTrue("Closing OSD on an engaged full track should fade scrim in", view.hasActiveScrimAnimator)
            assertTrue("Scrim must not snap to 1f on frame 0 when OSD closes", view.currentScrimAlpha < 0.25f)
            shadowOf(Looper.getMainLooper()).idleFor(java.time.Duration.ofMillis(600))
            assertEquals(1f, view.currentScrimAlpha, 0.01f)

            // Reduced motion snaps spatial OSD lift immediately, while still holding forced-track
            // scrim opacity across brief pauses rather than hard-strobing on cue boundaries.
            view.setTrackIsForced(true)
            view.setCues(cue)
            view.setSettings(CaptionSettings(style = CaptionStyle.GLASS, reducedMotion = true))
            view.setSafeRect(CaptionSafeRect.OSD_OPEN, animate = true)
            assertFalse("Reduced motion must snap spatial safe-rect lift", view.hasActiveSafeAnimator)
            assertEquals(CaptionSafeRect.OSD_OPEN, view.currentSafeRect)
            shadowOf(Looper.getMainLooper()).idleFor(java.time.Duration.ofMillis(300))

            view.setSafeRect(CaptionSafeRect.RESTING, animate = true)
            shadowOf(Looper.getMainLooper()).idleFor(java.time.Duration.ofMillis(600))
            assertEquals(1f, view.currentScrimAlpha, 0.01f)

            view.setCues(emptyList())
            shadowOf(Looper.getMainLooper()).idleFor(java.time.Duration.ofMillis(2_000))
            assertEquals("Reduced motion should still hold forced scrim across brief pauses", 1f, view.currentScrimAlpha, 0.01f)
        } finally {
            runCatching { controller.pause().stop().destroy() }
        }
    }

    @Test
    fun easedScrimGradientFeathersTopEdgeSmoothlyIntoBrightScenes() {
        val cinema = render(CaptionStyle.CINEMA)
        val glass = render(CaptionStyle.GLASS)

        // Upper 20% of each scrim stays whisper-soft (no sharp horizon line on bright scenes).
        val cinemaUpper = Color.alpha(cinema.getPixel(100, 744)) // topY=660, +20% of 420
        val cinemaMid = Color.alpha(cinema.getPixel(100, 929))   // +64% of 420
        val cinemaBottom = Color.alpha(cinema.getPixel(100, 1070))
        assertTrue("Cinema upper scrim should feather softly (alpha=$cinemaUpper)", cinemaUpper in 1..10)
        assertTrue("Cinema scrim should increase monotonically ($cinemaUpper < $cinemaMid < $cinemaBottom)", cinemaUpper < cinemaMid && cinemaMid < cinemaBottom)
        assertTrue("Cinema bottom scrim should preserve full contrast (alpha=$cinemaBottom)", cinemaBottom >= 95)

        val glassUpper = Color.alpha(glass.getPixel(100, 776))   // topY=700, +20% of 380
        val glassMid = Color.alpha(glass.getPixel(100, 943))     // +64% of 380
        val glassBottom = Color.alpha(glass.getPixel(100, 1070))
        assertTrue("Glass upper scrim should feather softly (alpha=$glassUpper)", glassUpper in 1..8)
        assertTrue("Glass scrim should increase monotonically ($glassUpper < $glassMid < $glassBottom)", glassUpper < glassMid && glassMid < glassBottom)
        assertTrue("Glass bottom scrim should preserve contrast (alpha=$glassBottom)", glassBottom >= 60)
    }
}
