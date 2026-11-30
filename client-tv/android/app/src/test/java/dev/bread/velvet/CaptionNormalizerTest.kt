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
}
