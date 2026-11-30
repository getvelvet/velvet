@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Typeface
import android.text.SpannableString
import android.text.Spanned
import android.text.style.AbsoluteSizeSpan
import android.text.style.BackgroundColorSpan
import android.text.style.ForegroundColorSpan
import android.text.style.RelativeSizeSpan
import android.text.style.StyleSpan
import android.text.style.TypefaceSpan
import android.text.style.UnderlineSpan
import androidx.media3.common.text.Cue
import androidx.media3.common.text.RubySpan
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class CaptionNormalizerTest {
    private val defaultSettings = CaptionSettings()

    @Test
    fun stripsNeonColorsBackgroundsAndSizesWhileKeepingItalicsAndRuby() {
        val raw = SpannableString("Hello   World\n  Whispered   text\n東京")
        raw.setSpan(ForegroundColorSpan(Color.GREEN), 0, 13, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        raw.setSpan(BackgroundColorSpan(Color.BLACK), 0, 13, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        raw.setSpan(AbsoluteSizeSpan(72), 0, 13, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        raw.setSpan(TypefaceSpan("monospace"), 0, 13, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        raw.setSpan(StyleSpan(Typeface.ITALIC), 16, 32, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        raw.setSpan(UnderlineSpan(), 16, 25, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        val ruby = RubySpan("とうきょう", 1)
        raw.setSpan(ruby, 33, 35, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)

        val cue = Cue.Builder()
            .setText(raw)
            .setWindowColor(Color.BLACK)
            .build()

        val normalizer = CaptionNormalizer()
        val regions = normalizer.normalize(listOf(cue), defaultSettings)
        assertEquals(1, regions.size)

        val out = regions.single().text as Spanned
        assertEquals("Hello World\nWhispered text\n東京", out.toString())

        assertEquals(0, out.getSpans(0, out.length, BackgroundColorSpan::class.java).size)
        assertEquals(0, out.getSpans(0, out.length, AbsoluteSizeSpan::class.java).size)
        assertEquals(0, out.getSpans(0, out.length, TypefaceSpan::class.java).size)
        assertEquals(0, out.getSpans(0, out.length, ForegroundColorSpan::class.java).count { it.foregroundColor == Color.GREEN })

        val italics = out.getSpans(0, out.length, ItalicMarkerSpan::class.java)
        assertEquals(1, italics.size)
        assertEquals("Whispered text", out.subSequence(out.getSpanStart(italics[0]), out.getSpanEnd(italics[0])).toString())

        assertEquals(1, out.getSpans(0, out.length, UnderlineSpan::class.java).size)
        assertEquals(1, out.getSpans(0, out.length, RubySpan::class.java).size)
    }

    @Test
    fun normalizesDashesSfxAndSpeakerLabelsWithoutChangingCase() {
        val cues = listOf(
            Cue.Builder().setText("[DISTANT THUNDER RUMBLES]\n- DID YOU HEAR THAT?\n- HALE: Stay low.").build(),
        )
        val regions = CaptionNormalizer().normalize(cues, defaultSettings)
        assertEquals(1, regions.size)
        val reg = regions.single()
        assertTrue(reg.leftAlignedBlock)
        val text = reg.text.toString()
        assertEquals("[DISTANT THUNDER RUMBLES]\n– DID YOU HEAR THAT?\n– HALE: Stay low.", text)

        val spanned = reg.text as Spanned
        val fgSpans = spanned.getSpans(0, spanned.length, ForegroundColorSpan::class.java)
        assertTrue(fgSpans.any { it.foregroundColor == VelvetCaptionTokens.INK_SFX })
        val relSpans = spanned.getSpans(0, spanned.length, RelativeSizeSpan::class.java)
        assertTrue(relSpans.any { it.sizeChange == VelvetCaptionTokens.SFX_SCALE })
    }

    @Test
    fun classifiesStandaloneSpeakerPrefixInChampagneAccent() {
        val cue = Cue.Builder().setText("HALE: Check the horizon.").build()
        val reg = CaptionNormalizer().normalize(listOf(cue), defaultSettings).single()
        val spanned = reg.text as Spanned
        val fg = spanned.getSpans(0, 5, ForegroundColorSpan::class.java).single()
        assertEquals(VelvetCaptionTokens.INK_SPEAKER, fg.foregroundColor)
        val size = spanned.getSpans(0, 5, RelativeSizeSpan::class.java).single()
        assertEquals(VelvetCaptionTokens.SPEAKER_SCALE, size.sizeChange, 0.001f)
    }

    @Test
    fun resolvesTopBandBottomBandAndPositionedSigns() {
        val top = Cue.Builder().setText("Opening Credit").setLine(0.10f, Cue.LINE_TYPE_FRACTION).build()
        val bottom = Cue.Builder().setText("Dialogue").setLine(0.88f, Cue.LINE_TYPE_FRACTION).build()
        val top608 = Cue.Builder().setText("Top 608").setLine(1f, Cue.LINE_TYPE_NUMBER).build()
        val sign = Cue.Builder()
            .setText("EXIT")
            .setLine(0.45f, Cue.LINE_TYPE_FRACTION)
            .setPosition(0.18f)
            .build()

        val normalizer = CaptionNormalizer()
        val regs = normalizer.normalize(listOf(top, bottom, top608, sign), defaultSettings)
        assertEquals(CaptionBand.TOP, regs[0].band)
        assertEquals(CaptionBand.BOTTOM, regs[1].band)
        assertEquals(CaptionBand.TOP, regs[2].band)
        assertEquals(CaptionBand.POSITIONED, regs[3].band)
        assertTrue(regs[3].isPositionedSign)
    }

    @Test
    fun mapsBbcMultiSpeakerColorsToVelvetMutedPalette() {
        val s1 = SpannableString("First speaker").apply {
            setSpan(ForegroundColorSpan(Color.CYAN), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val s2 = SpannableString("Second speaker").apply {
            setSpan(ForegroundColorSpan(Color.YELLOW), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val regs = CaptionNormalizer().normalize(
            listOf(Cue.Builder().setText(s1).build(), Cue.Builder().setText(s2).build()),
            defaultSettings,
        )
        assertEquals(1, regs.size) // merged bottom band
        val spanned = regs.single().text as Spanned
        val colors = spanned.getSpans(0, spanned.length, ForegroundColorSpan::class.java)
            .map { it.foregroundColor }
            .distinct()
        assertEquals(
            listOf(VelvetCaptionTokens.SPEAKER_PALETTE[0], VelvetCaptionTokens.SPEAKER_PALETTE[1]),
            colors,
        )
    }

    @Test
    fun italicSfxAndSpeakerSpansFollowCinemaGold() {
        val raw = SpannableString("[THUNDER]\nHALE: Stay low.\nWhispered")
        val italicStart = raw.indexOf("Whispered")
        raw.setSpan(StyleSpan(Typeface.ITALIC), italicStart, raw.length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        val reg = CaptionNormalizer().normalize(
            listOf(Cue.Builder().setText(raw).build()),
            CaptionSettings(color = CaptionColor.GOLD),
        ).single()
        val out = reg.text as Spanned
        fun colorAt(substr: String): Int {
            val start = out.toString().indexOf(substr)
            return out.getSpans(start, start + substr.length, ForegroundColorSpan::class.java)
                .single { out.getSpanStart(it) <= start && out.getSpanEnd(it) >= start + substr.length }
                .foregroundColor
        }
        assertEquals(CaptionColor.GOLD.sfxInkColor, colorAt("[THUNDER]"))
        assertEquals(CaptionColor.GOLD.speakerInkColor, colorAt("HALE:"))
        assertEquals(CaptionColor.GOLD.italicInkColor, colorAt("Whispered"))
        val whiteTones = setOf(
            CaptionColor.WHITE.sfxInkColor,
            CaptionColor.WHITE.speakerInkColor,
            CaptionColor.WHITE.italicInkColor,
        )
        val all = out.getSpans(0, out.length, ForegroundColorSpan::class.java).map { it.foregroundColor }
        assertTrue("Gold captions must not fall back to Crisp White tones", all.none { it in whiteTones })
    }

    @Test
    fun asAuthoredPreservesOriginalForegroundAndBackgroundColors() {
        val raw = SpannableString("Authored").apply {
            setSpan(ForegroundColorSpan(Color.GREEN), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
            setSpan(BackgroundColorSpan(Color.BLUE), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val regs = CaptionNormalizer().normalize(
            listOf(Cue.Builder().setText(raw).build()),
            CaptionSettings(streamStyling = StreamStyling.AS_AUTHORED),
        )
        val out = regs.single().text as Spanned
        assertEquals(Color.GREEN, out.getSpans(0, out.length, ForegroundColorSpan::class.java).single().foregroundColor)
        assertEquals(Color.BLUE, out.getSpans(0, out.length, BackgroundColorSpan::class.java).single().backgroundColor)
    }

    @Test
    fun passesThroughBitmapCuesWithBandMetadata() {
        val bmp = Bitmap.createBitmap(100, 30, Bitmap.Config.ARGB_8888)
        val cue = Cue.Builder()
            .setBitmap(bmp)
            .setLine(0.85f, Cue.LINE_TYPE_FRACTION)
            .setPosition(0.5f)
            .setSize(0.4f)
            .setBitmapHeight(0.1f)
            .build()
        val reg = CaptionNormalizer().normalize(listOf(cue), defaultSettings).single()
        assertNotNull(reg.bitmap)
        assertEquals(CaptionBand.BOTTOM, reg.band)
        assertFalse(reg.isPositionedSign)
    }

    @Test
    fun disablingSpeakerSfxStylingRemovesSpeakerAndSfxSpansWhileKeepingCleanDashes() {
        val cue = Cue.Builder().setText("[RAIN]\n- MARA: Leave the lamp on.").build()
        val reg = CaptionNormalizer().normalize(
            listOf(cue),
            CaptionSettings(speakerSfxStyling = false),
        ).single()
        assertEquals("[RAIN]\n– MARA: Leave the lamp on.", reg.text.toString())
        val spanned = reg.text as Spanned
        assertEquals(0, spanned.getSpans(0, spanned.length, ForegroundColorSpan::class.java).size)
        assertEquals(0, spanned.getSpans(0, spanned.length, RelativeSizeSpan::class.java).size)
    }

    @Test
    fun speakerDashPlusSpeakerLabelAndSfxAreBothStyledAndMergedCuesLeftAlign() {
        val cue1 = Cue.Builder().setText("- HALE: Stay low.").build()
        val cue2 = Cue.Builder().setText("- [sighs]").build()
        val reg = CaptionNormalizer().normalize(listOf(cue1, cue2), CaptionSettings()).single()
        assertTrue("Merged two-speaker dialogue must left-align", reg.leftAlignedBlock)
        assertEquals("– HALE: Stay low.\n– [sighs]", reg.text.toString())
        val spanned = reg.text as Spanned
        val fgColors = spanned.getSpans(0, spanned.length, ForegroundColorSpan::class.java).map { it.foregroundColor }
        assertTrue("Speaker label after leading dash must receive champagne ink", VelvetCaptionTokens.INK_SPEAKER in fgColors)
        assertTrue("SFX after leading dash must receive muted ink", VelvetCaptionTokens.INK_SFX in fgColors)
    }

    @Test
    fun centeredMidScreenSignRemainsPositionedAndDuplicateLinesDedup() {
        val sign = Cue.Builder().setText("TOKYO, 2049").setLine(0.5f, Cue.LINE_TYPE_FRACTION).setPosition(0.5f).build()
        val reg = CaptionNormalizer().normalize(listOf(sign), CaptionSettings()).single()
        assertEquals(CaptionBand.POSITIONED, reg.band)
        assertTrue(reg.isPositionedSign)

        val dup1 = Cue.Builder().setText("Hello").build()
        val dup2 = Cue.Builder().setText("Hello").build()
        val merged = CaptionNormalizer().normalize(listOf(dup1, dup2), CaptionSettings()).single()
        assertEquals("Hello", merged.text.toString())
    }

    @Test
    fun dropsRawAssVectorDrawingStringsInBothVelvetAndAsAuthoredModes() {
        val boxMask = Cue.Builder().setText("m 0 0 l 1920 0 1920 1080 0 1080").build()
        val bezier = Cue.Builder().setText("m -12.5 34 b 1 2 3 4 5 6 l 0 0 c").build()
        val realDialogue = Cue.Builder().setText("m 10 20").build() // too short / not a drawing
        val singleOp = Cue.Builder().setText("m 1 2 3 4 5 6").build() // single opcode, not a multi-op drawing
        val realNumbers = Cue.Builder().setText("Room 402 — 12 34 56 78").build()

        val velvetRegs = CaptionNormalizer().normalize(listOf(boxMask, bezier, realDialogue, singleOp, realNumbers), defaultSettings)
        assertEquals(listOf("m 10 20\nm 1 2 3 4 5 6\nRoom 402 — 12 34 56 78"), velvetRegs.map { it.text.toString() })

        val authoredRegs = CaptionNormalizer().normalize(
            listOf(boxMask, bezier, realNumbers),
            CaptionSettings(streamStyling = StreamStyling.AS_AUTHORED),
        )
        assertEquals(listOf("Room 402 — 12 34 56 78"), authoredRegs.map { it.text.toString() })
    }

    @Test
    fun deduplicatesLayeredPositionedSignsGradientsAndInterleavedLayers() {
        val ssaNormalizer = CaptionNormalizer().apply { setTrackIsSsa(true) }
        // 1. Multi-layer positioned sign (shadow offset + \clip gradient slices) + interleaved dialogue
        val shadow = SpannableString("CURSED TECHNIQUE").apply {
            setSpan(ForegroundColorSpan(Color.BLACK), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val fill = SpannableString("CURSED TECHNIQUE").apply {
            setSpan(ForegroundColorSpan(Color.YELLOW), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val cues = listOf(
            Cue.Builder().setText(shadow).setLine(0.452f, Cue.LINE_TYPE_FRACTION).setPosition(0.503f).build(),
            Cue.Builder().setText("Watch out!").setLine(0.95f, Cue.LINE_TYPE_FRACTION).setPosition(0.5f).build(),
            Cue.Builder().setText(shadow).setLine(0.450f, Cue.LINE_TYPE_FRACTION).setPosition(0.500f).build(),
            Cue.Builder().setText(fill).setLine(0.450f, Cue.LINE_TYPE_FRACTION).setPosition(0.500f).build(),
        )
        val authored = ssaNormalizer.normalize(cues, CaptionSettings(streamStyling = StreamStyling.AS_AUTHORED))
        assertEquals(2, authored.size)
        assertEquals("CURSED TECHNIQUE", authored[0].text.toString())
        assertEquals("Watch out!", authored[1].text.toString())
        val outSpanned = authored[0].text as Spanned
        assertEquals(
            Color.YELLOW,
            outSpanned.getSpans(0, outSpanned.length, ForegroundColorSpan::class.java).single().foregroundColor,
        )

        // 2. Shadow straddling 0.25f TOP/POSITIONED boundary collapses to 1 cue
        val topLayer = Cue.Builder().setText("SHIBUYA").setLine(0.248f, Cue.LINE_TYPE_FRACTION).setPosition(0.5f).build()
        val posLayer = Cue.Builder().setText("SHIBUYA").setLine(0.252f, Cue.LINE_TYPE_FRACTION).setPosition(0.5f).build()
        val straddled = ssaNormalizer.normalize(listOf(topLayer, posLayer), defaultSettings)
        assertEquals(1, straddled.size)
        assertEquals("SHIBUYA", straddled.single().text.toString())

        // 3. Same word on opposite sides of the frame (two distinct doors) stays separate
        val leftExit = Cue.Builder().setText("EXIT").setLine(0.5f, Cue.LINE_TYPE_FRACTION).setPosition(0.15f).build()
        val rightExit = Cue.Builder().setText("EXIT").setLine(0.5f, Cue.LINE_TYPE_FRACTION).setPosition(0.85f).build()
        val distinct = ssaNormalizer.normalize(listOf(leftExit, rightExit), defaultSettings)
        assertEquals(2, distinct.size)
    }

    @Test
    fun suppressesActiveKaraokeHighlightOverlayWhilePreservingDialogueAndDistinctSigns() {
        val ssaNormalizer = CaptionNormalizer().apply { setTrackIsSsa(true) }
        val fullLyric = Cue.Builder().setText("Kaikai Kitan").setLine(0.08f, Cue.LINE_TYPE_FRACTION).setPosition(0.50f).build()
        val activeSyllable = Cue.Builder().setText("Kai").setLine(0.08f, Cue.LINE_TYPE_FRACTION).setPosition(0.38f).build()
        val regs = ssaNormalizer.normalize(listOf(fullLyric, activeSyllable), defaultSettings)
        assertEquals(1, regs.size)
        assertEquals("Kaikai Kitan", regs.single().text.toString())

        // Alignment-default dialogue in TOP (\an8) or bottom-left (\an1) must NOT suppress substrings
        val top1 = Cue.Builder().setText("No.").setLine(0.05f, Cue.LINE_TYPE_FRACTION).setPosition(0.50f).build()
        val top2 = Cue.Builder().setText("No. Not like this.").setLine(0.05f, Cue.LINE_TYPE_FRACTION).setPosition(0.50f).build()
        val topDialogue = ssaNormalizer.normalize(listOf(top1, top2), defaultSettings).single()
        assertEquals("No.\nNo. Not like this.", topDialogue.text.toString())

        // Distinct nearby signs ("3" + "13", "Exit" + "Emergency Exit") must stay intact
        val n1 = Cue.Builder().setText("3").setLine(0.50f, Cue.LINE_TYPE_FRACTION).setPosition(0.30f).build()
        val n2 = Cue.Builder().setText("13").setLine(0.50f, Cue.LINE_TYPE_FRACTION).setPosition(0.45f).build()
        assertEquals(2, ssaNormalizer.normalize(listOf(n1, n2), defaultSettings).size)

        val e1 = Cue.Builder().setText("Exit").setLine(0.50f, Cue.LINE_TYPE_FRACTION).setPosition(0.20f).build()
        val e2 = Cue.Builder().setText("Emergency Exit").setLine(0.50f, Cue.LINE_TYPE_FRACTION).setPosition(0.60f).build()
        assertEquals(2, ssaNormalizer.normalize(listOf(e1, e2), defaultSettings).size)
    }

    @Test
    fun stitchesPerCharacterAndPerSyllableKaraokeClustersWithoutBreakingUnrelatedSigns() {
        val ssaNormalizer = CaptionNormalizer().apply { setTrackIsSsa(true) }

        // 1. Per-character karaoke with word gap + sibling syllables stitched BEFORE substring suppression
        val chars = listOf(
            "K" to 0.350f, "a" to 0.364f, "i" to 0.377f, "k" to 0.390f, "a" to 0.404f, "i" to 0.417f,
            "K" to 0.455f, "i" to 0.469f, "t" to 0.482f, "a" to 0.495f, "n" to 0.509f,
        ).map { (ch, x) ->
            Cue.Builder().setText(ch).setLine(0.08f, Cue.LINE_TYPE_FRACTION).setPosition(x).build()
        }
        val stitched = ssaNormalizer.normalize(chars, defaultSettings)
        assertEquals(1, stitched.size)
        assertEquals("Kaikai Kitan", stitched.single().text.toString())
        assertEquals(CaptionBand.TOP, stitched.single().band)

        // 2. Sibling syllable `i` inside `ka·i·kai·ki·tan` is NOT eaten before stitching
        val syllables = listOf("ka" to 0.30f, "i" to 0.34f, "kai " to 0.37f, "ki" to 0.44f, "tan" to 0.48f).map { (t, x) ->
            Cue.Builder().setText(t).setLine(0.08f, Cue.LINE_TYPE_FRACTION).setPosition(x).build()
        }
        assertEquals("kaikai kitan", ssaNormalizer.normalize(syllables, defaultSettings).single().text.toString())

        // 3. Gap clustering: karaoke cluster `Sakura` stitches even when an unrelated sign shares the row
        val sakuraPlusSign = listOf("S" to 0.10f, "a" to 0.115f, "k" to 0.13f, "u" to 0.145f, "r" to 0.16f, "a" to 0.175f)
            .map { (ch, x) -> Cue.Builder().setText(ch).setLine(0.45f, Cue.LINE_TYPE_FRACTION).setPosition(x).build() } +
            Cue.Builder().setText("Station").setLine(0.45f, Cue.LINE_TYPE_FRACTION).setPosition(0.85f).build()
        val clustered = ssaNormalizer.normalize(sakuraPlusSign, defaultSettings)
        assertEquals(listOf("Sakura", "Station"), clustered.map { it.text.toString() })

        // 4. Three name cards or two signs ("EAST" / "WEST") must NOT fuse into one line
        val cards = listOf("Gojo" to 0.25f, "Itadori" to 0.45f, "Megumi" to 0.65f).map { (t, x) ->
            Cue.Builder().setText(t).setLine(0.50f, Cue.LINE_TYPE_FRACTION).setPosition(x).build()
        }
        assertEquals(3, ssaNormalizer.normalize(cards, defaultSettings).size)

        val eastWest = listOf(
            Cue.Builder().setText("EAST").setLine(0.50f, Cue.LINE_TYPE_FRACTION).setPosition(0.45f).build(),
            Cue.Builder().setText("WEST").setLine(0.50f, Cue.LINE_TYPE_FRACTION).setPosition(0.56f).build(),
        )
        assertEquals(2, ssaNormalizer.normalize(eastWest, defaultSettings).size)

        // 5. Small-size Latin per-character karaoke preserves word spaces ("to our way")
        val smallLatin = listOf(
            "t" to 0.400f, "o" to 0.410f,
            "o" to 0.430f, "u" to 0.440f, "r" to 0.450f,
            "w" to 0.470f, "a" to 0.480f, "y" to 0.490f,
        ).map { (ch, x) -> Cue.Builder().setText(ch).setLine(0.08f, Cue.LINE_TYPE_FRACTION).setPosition(x).build() }
        assertEquals("to our way", ssaNormalizer.normalize(smallLatin, defaultSettings).single().text.toString())

        // 6. Two-layer shadowed per-character CJK karaoke collapses shadow+fill and stitches cleanly without spaces
        val cjk = listOf("廻" to 0.42f, "廻" to 0.45f, "奇" to 0.48f, "譚" to 0.51f).flatMap { (ch, x) ->
            listOf(
                Cue.Builder().setText(ch).setLine(0.062f, Cue.LINE_TYPE_FRACTION).setPosition(x + 0.002f).build(),
                Cue.Builder().setText(ch).setLine(0.060f, Cue.LINE_TYPE_FRACTION).setPosition(x).build(),
            )
        }
        val cjkStitched = ssaNormalizer.normalize(cjk, defaultSettings)
        assertEquals(1, cjkStitched.size)
        assertEquals("廻廻奇譚", cjkStitched.single().text.toString())
    }

    @Test
    fun stripsWholeCueBoldOnlyOnAssTracksWhileKeepingSrtWholeCueBoldAndInlineBold() {
        val ssaNormalizer = CaptionNormalizer().apply { setTrackIsSsa(true) }
        val topNormal = Cue.Builder().setText("Top row from normal style").build()
        val bottomBold = SpannableString("Bottom row from Bold=-1 style").apply {
            setSpan(StyleSpan(Typeface.BOLD), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val merged = ssaNormalizer.normalize(
            listOf(topNormal, Cue.Builder().setText(bottomBold).build()),
            defaultSettings,
        ).single()
        val spanned = merged.text as Spanned
        assertEquals("Top row from normal style\nBottom row from Bold=-1 style", spanned.toString())
        assertEquals(0, spanned.getSpans(0, spanned.length, StyleSpan::class.java).size)

        // SRT (isSsaTrack = false) preserves legitimate whole-cue <b>Run!</b>
        val srtBold = SpannableString("Run!").apply {
            setSpan(StyleSpan(Typeface.BOLD), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val srtReg = CaptionNormalizer().normalize(
            listOf(Cue.Builder().setText(srtBold).build()),
            defaultSettings,
        ).single().text as Spanned
        assertEquals(1, srtReg.getSpans(0, srtReg.length, StyleSpan::class.java).size)

        // Whole-cue ASS BOLD_ITALIC strips BOLD but preserves semantic italic
        val wholeBoldItalic = SpannableString("Internal monologue").apply {
            setSpan(StyleSpan(Typeface.BOLD_ITALIC), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val italicReg = ssaNormalizer.normalize(
            listOf(Cue.Builder().setText(wholeBoldItalic).build()),
            defaultSettings,
        ).single().text as Spanned
        assertEquals(0, italicReg.getSpans(0, italicReg.length, StyleSpan::class.java).size)
        assertEquals(1, italicReg.getSpans(0, italicReg.length, ItalicMarkerSpan::class.java).size)

        // Inline partial-cue bold emphasis is preserved even on ASS
        val inlineBold = SpannableString("I said never do that.").apply {
            setSpan(StyleSpan(Typeface.BOLD), 7, 12, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val inlineReg = ssaNormalizer.normalize(
            listOf(Cue.Builder().setText(inlineBold).build()),
            defaultSettings,
        ).single().text as Spanned
        val boldSpan = inlineReg.getSpans(0, inlineReg.length, StyleSpan::class.java).single()
        assertEquals("never", inlineReg.subSequence(inlineReg.getSpanStart(boldSpan), inlineReg.getSpanEnd(boldSpan)).toString())

        // AS_AUTHORED preserves whole-cue bold unchanged
        val authored = ssaNormalizer.normalize(
            listOf(Cue.Builder().setText(bottomBold).build()),
            CaptionSettings(streamStyling = StreamStyling.AS_AUTHORED),
        ).single().text as Spanned
        assertEquals(1, authored.getSpans(0, authored.length, StyleSpan::class.java).size)
    }

    @Test
    fun singleSpeakerTwoRowSubtitlesStayCenteredWhileTrueMultiSpeakerAndUnicodeDashesWork() {
        val singleWrapped = Cue.Builder().setText("- I didn't think you'd\nactually show up here.").build()
        assertFalse(CaptionNormalizer().normalize(listOf(singleWrapped), defaultSettings).single().leftAlignedBlock)

        val emDashCont = Cue.Builder().setText("I thought he was dead\n—until right now.").build()
        val r2 = CaptionNormalizer().normalize(listOf(emDashCont), defaultSettings).single()
        assertFalse(r2.leftAlignedBlock)
        assertEquals("I thought he was dead\n—until right now.", r2.text.toString())

        val honorificWrap = Cue.Builder().setText("Itadori\n-kun, watch out!").build()
        val r3 = CaptionNormalizer().normalize(listOf(honorificWrap), defaultSettings).single()
        assertFalse(r3.leftAlignedBlock)
        assertEquals("Itadori\n-kun, watch out!", r3.text.toString())

        val m1 = CaptionNormalizer().normalize(
            listOf(Cue.Builder().setText("- Wait, what are you").build(), Cue.Builder().setText("talking about?").build()),
            defaultSettings,
        ).single()
        assertFalse(m1.leftAlignedBlock)

        val twoSpeakers = Cue.Builder().setText("Are you okay?\n- Yeah, I'm fine.").build()
        assertTrue(CaptionNormalizer().normalize(listOf(twoSpeakers), defaultSettings).single().leftAlignedBlock)

        val unicodeSpeakers = Cue.Builder().setText("-Élise!\n-¿Qué pasa?").build()
        val ru = CaptionNormalizer().normalize(listOf(unicodeSpeakers), defaultSettings).single()
        assertTrue("Unicode unspaced speaker dashes must left-align", ru.leftAlignedBlock)
        assertEquals("– Élise!\n– ¿Qué pasa?", ru.text.toString())
    }

    @Test
    fun assTracksAndNeutralGrayStylesDoNotTriggerBbcSpeakerColorMapping() {
        val c1 = SpannableString("Cyan ASS sign").apply {
            setSpan(ForegroundColorSpan(Color.CYAN), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val c2 = SpannableString("Yellow ASS sign").apply {
            setSpan(ForegroundColorSpan(Color.YELLOW), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val ssaNormalizer = CaptionNormalizer().apply { setTrackIsSsa(true) }
        val ssaReg = ssaNormalizer.normalize(
            listOf(Cue.Builder().setText(c1).build(), Cue.Builder().setText(c2).build()),
            defaultSettings,
        ).single().text as Spanned
        assertEquals(0, ssaReg.getSpans(0, ssaReg.length, ForegroundColorSpan::class.java).size)

        val g1 = SpannableString("First gray line").apply {
            setSpan(ForegroundColorSpan(0xFFCCCCCC.toInt()), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val g2 = SpannableString("Second gray line").apply {
            setSpan(ForegroundColorSpan(0xFFDCDCDC.toInt()), 0, length, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
        }
        val grayReg = CaptionNormalizer().normalize(
            listOf(Cue.Builder().setText(g1).build(), Cue.Builder().setText(g2).build()),
            defaultSettings,
        ).single().text as Spanned
        assertEquals(0, grayReg.getSpans(0, grayReg.length, ForegroundColorSpan::class.java).size)
    }
}
