@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import android.graphics.Bitmap
import android.graphics.Color
import android.graphics.Typeface
import android.text.SpannableStringBuilder
import android.text.Spanned
import android.text.style.BackgroundColorSpan
import android.text.style.ForegroundColorSpan
import android.text.style.RelativeSizeSpan
import android.text.style.StyleSpan
import android.text.style.UnderlineSpan
import androidx.media3.common.text.Cue
import androidx.media3.common.text.LanguageFeatureSpan

/** Marker span applied during normalization; swapped for Velvet's real italic font in [VelvetSubtitleView]. */
class ItalicMarkerSpan

enum class CaptionBand { TOP, BOTTOM, POSITIONED }

data class NormalizedRegion(
    val text: CharSequence?,
    val bitmap: Bitmap?,
    val band: CaptionBand,
    val anchorX: Float,
    val positionedY: Float?,
    val leftAlignedBlock: Boolean,
    val isPositionedSign: Boolean,
    val bitmapCue: Cue? = null,
    val hasSpeakerDash: Boolean = false,
    val hasAuthoredBackground: Boolean = false,
)

/**
 * Strips gaudy embedded stream paint (neon CEA-608/708 colors, opaque per-line blocks,
 * monospace/size jumps) while preserving semantic structure: italics, speaker labels,
 * SFX cues, line breaks, CJK ruby, top/bottom band placement, and muted multi-speaker colors.
 */
class CaptionNormalizer {
    private var sampledCues = 0
    private var sawBackgroundInSample = false
    private val speakerColorSlots = LinkedHashMap<Int, Int>()

    fun resetTrack() {
        sampledCues = 0
        sawBackgroundInSample = false
        speakerColorSlots.clear()
    }

    fun normalize(cues: List<Cue>, settings: CaptionSettings, sampleCues: Boolean = true): List<NormalizedRegion> {
        if (cues.isEmpty()) return emptyList()
        if (sampleCues && settings.streamStyling == StreamStyling.VELVET && settings.speakerSfxStyling) {
            sampleSpeakerColors(cues)
        }

        val items = ArrayList<NormalizedRegion>(cues.size)
        for (cue in cues) {
            val bitmap = cue.bitmap
            if (bitmap != null) {
                val band = resolveBand(cue)
                items += NormalizedRegion(
                    text = null,
                    bitmap = bitmap,
                    band = band,
                    anchorX = resolveAnchorX(cue, band),
                    positionedY = resolvePositionedY(cue, band),
                    leftAlignedBlock = false,
                    isPositionedSign = band == CaptionBand.POSITIONED,
                    bitmapCue = cue,
                )
                continue
            }

            val raw = cue.text ?: continue
            val band = resolveBand(cue)
            val anchorX = resolveAnchorX(cue, band)
            val positionedY = resolvePositionedY(cue, band)
            val isSign = band == CaptionBand.POSITIONED

            if (settings.streamStyling == StreamStyling.AS_AUTHORED) {
                if (raw.isBlank()) continue
                val hasBgSpan = (raw as? Spanned)
                    ?.getSpans(0, raw.length, BackgroundColorSpan::class.java)
                    ?.isNotEmpty() == true
                val hasWindow = cue.windowColorSet && Color.alpha(cue.windowColor) > 0
                items += NormalizedRegion(
                    text = raw,
                    bitmap = null,
                    band = band,
                    anchorX = anchorX,
                    positionedY = positionedY,
                    leftAlignedBlock = false,
                    isPositionedSign = isSign,
                    hasAuthoredBackground = hasBgSpan || hasWindow,
                )
                continue
            }

            val built = normalizeText(raw, settings.style, settings.color, settings.speakerSfxStyling) ?: continue
            items += NormalizedRegion(
                text = built.text,
                bitmap = null,
                band = band,
                anchorX = anchorX,
                positionedY = positionedY,
                leftAlignedBlock = built.leftAlignedBlock,
                isPositionedSign = isSign,
                hasSpeakerDash = built.hasSpeakerDash,
            )
        }

        return mergeRegions(items)
    }

    private fun sampleSpeakerColors(cues: List<Cue>) {
        if (sampledCues >= SPEAKER_SAMPLE_LIMIT) return
        for (cue in cues) {
            if (sampledCues >= SPEAKER_SAMPLE_LIMIT) break
            if (cue.bitmap != null) continue
            val text = cue.text ?: continue
            if (text.isBlank()) continue
            sampledCues++

            if (cue.windowColorSet && Color.alpha(cue.windowColor) > 0) {
                sawBackgroundInSample = true
            }
            val spanned = text as? Spanned ?: continue
            if (spanned.getSpans(0, spanned.length, BackgroundColorSpan::class.java).isNotEmpty()) {
                sawBackgroundInSample = true
            }
            if (sawBackgroundInSample) continue

            for (span in spanned.getSpans(0, spanned.length, ForegroundColorSpan::class.java)) {
                val color = span.foregroundColor
                if (isDistinctSpeakerColor(color) && !speakerColorSlots.containsKey(color)) {
                    speakerColorSlots[color] = speakerColorSlots.size
                }
            }
        }
    }

    private fun useSpeakerColorMapping(): Boolean =
        !sawBackgroundInSample && speakerColorSlots.size >= 2

    private data class BuiltText(
        val text: CharSequence,
        val leftAlignedBlock: Boolean,
        val hasSpeakerDash: Boolean,
    )

    private data class LineSemanticsResult(
        val leftAlignedBlock: Boolean,
        val hasSpeakerDash: Boolean,
    )

    private fun normalizeText(
        raw: CharSequence,
        style: CaptionStyle,
        color: CaptionColor,
        speakerSfxStyling: Boolean,
    ): BuiltText? {
        val collapsed = collapseWhitespace(raw)
        if (collapsed.cleaned.isEmpty()) return null

        val builder = SpannableStringBuilder(collapsed.cleaned)
        val rawSpanned = raw as? Spanned
        val map = collapsed.rawToClean
        val highContrast = style == CaptionStyle.HIGH_CONTRAST
        val mapSpeakerColors = speakerSfxStyling && useSpeakerColorMapping() && !highContrast

        if (rawSpanned != null) {
            for (span in rawSpanned.getSpans(0, rawSpanned.length, Any::class.java)) {
                val start = map[rawSpanned.getSpanStart(span).coerceIn(0, raw.length)]
                val end = map[rawSpanned.getSpanEnd(span).coerceIn(0, raw.length)]
                if (start >= end) continue

                when (span) {
                    is StyleSpan -> when (span.style) {
                        Typeface.ITALIC -> {
                            builder.setSpan(ItalicMarkerSpan(), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                            if (!highContrast) {
                                builder.setSpan(
                                    ForegroundColorSpan(color.italicInkColor),
                                    start,
                                    end,
                                    Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
                                )
                            }
                        }
                        Typeface.BOLD_ITALIC -> {
                            builder.setSpan(StyleSpan(Typeface.BOLD), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                            builder.setSpan(ItalicMarkerSpan(), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                            if (!highContrast) {
                                builder.setSpan(
                                    ForegroundColorSpan(color.italicInkColor),
                                    start,
                                    end,
                                    Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
                                )
                            }
                        }
                        Typeface.BOLD -> {
                            builder.setSpan(StyleSpan(Typeface.BOLD), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                        }
                    }
                    is UnderlineSpan -> {
                        builder.setSpan(UnderlineSpan(), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                    }
                    is LanguageFeatureSpan -> {
                        builder.setSpan(span, start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                    }
                    is ForegroundColorSpan -> if (mapSpeakerColors) {
                        val slot = speakerColorSlots[span.foregroundColor]
                        if (slot != null) {
                            val speakerColor = when (slot % 3) {
                                0 -> color.inkColor
                                1 -> color.speakerInkColor
                                else -> VelvetCaptionTokens.SPEAKER_PALETTE[2]
                            }
                            builder.setSpan(
                                ForegroundColorSpan(speakerColor),
                                start,
                                end,
                                Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
                            )
                        }
                    }
                }
            }
        }

        val sem = applyLineSemantics(builder, style, color, speakerSfxStyling)
        return BuiltText(builder, sem.leftAlignedBlock, sem.hasSpeakerDash)
    }

    private fun applyLineSemantics(
        builder: SpannableStringBuilder,
        style: CaptionStyle,
        color: CaptionColor,
        speakerSfxStyling: Boolean,
    ): LineSemanticsResult {
        val highContrast = style == CaptionStyle.HIGH_CONTRAST
        var lineStart = 0
        var lineCount = 0
        var speakerDashCount = 0

        while (lineStart <= builder.length) {
            val nl = builder.indexOf('\n', lineStart)
            var lineEnd = if (nl == -1) builder.length else nl
            lineCount++

            val lineStr = builder.substring(lineStart, lineEnd)
            val dashMatch = LEADING_DASH_RE.find(lineStr)
            val contentOffset: Int
            val updatedLine = if (dashMatch != null) {
                speakerDashCount++
                val replaceEnd = lineStart + dashMatch.range.last + 1
                builder.replace(lineStart, replaceEnd, "– ")
                lineEnd = lineEnd - (replaceEnd - lineStart) + 2
                if (speakerSfxStyling && !highContrast) {
                    builder.setSpan(
                        ForegroundColorSpan(color.sfxInkColor),
                        lineStart,
                        lineStart + 1,
                        Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
                    )
                }
                contentOffset = 2
                builder.substring(lineStart, lineEnd)
            } else {
                contentOffset = 0
                lineStr
            }

            // Inspect content after any leading speaker dash (`– `) so `- HALE: Stay low.` and `- [sighs]` match.
            val contentStart = lineStart + contentOffset
            val contentStr = if (contentOffset < updatedLine.length) updatedLine.substring(contentOffset) else ""

            if (speakerSfxStyling && isSfxLine(contentStr)) {
                if (!highContrast) {
                    builder.setSpan(
                        ForegroundColorSpan(color.sfxInkColor),
                        contentStart,
                        lineEnd,
                        Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
                    )
                }
                builder.setSpan(
                    RelativeSizeSpan(VelvetCaptionTokens.SFX_SCALE),
                    contentStart,
                    lineEnd,
                    Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
                )
            } else if (speakerSfxStyling) {
                val speakerMatch = SPEAKER_LABEL_RE.find(contentStr)
                if (speakerMatch != null) {
                    val labelEnd = contentStart + speakerMatch.range.last + 1
                    if (!highContrast) {
                        builder.setSpan(
                            ForegroundColorSpan(color.speakerInkColor),
                            contentStart,
                            labelEnd,
                            Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
                        )
                    }
                    builder.setSpan(
                        RelativeSizeSpan(VelvetCaptionTokens.SPEAKER_SCALE),
                        contentStart,
                        labelEnd,
                        Spanned.SPAN_EXCLUSIVE_EXCLUSIVE,
                    )
                }
            }

            if (nl == -1) break
            lineStart = lineEnd + 1
        }

        return LineSemanticsResult(
            leftAlignedBlock = lineCount >= 2 && speakerDashCount >= 1,
            hasSpeakerDash = speakerDashCount >= 1,
        )
    }

    private fun mergeRegions(items: List<NormalizedRegion>): List<NormalizedRegion> {
        if (items.size <= 1) return items
        val merged = ArrayList<NormalizedRegion>(items.size)
        for (item in items) {
            val prev = merged.lastOrNull()
            if (prev != null &&
                prev.bitmap == null &&
                item.bitmap == null &&
                prev.band != CaptionBand.POSITIONED &&
                prev.band == item.band &&
                kotlin.math.abs(prev.anchorX - item.anchorX) < 0.01f
            ) {
                // Deduplicate identical layered ASS outline cues arriving in the same band.
                val prevText = prev.text?.toString().orEmpty()
                val nextText = item.text?.toString().orEmpty()
                if (prevText == nextText || prevText.endsWith("\n$nextText")) {
                    continue
                }
                val combined = SpannableStringBuilder(prev.text)
                    .append('\n')
                    .append(item.text)
                val anyDash = prev.hasSpeakerDash || item.hasSpeakerDash
                merged[merged.lastIndex] = prev.copy(
                    text = combined,
                    leftAlignedBlock = prev.leftAlignedBlock || item.leftAlignedBlock || anyDash,
                    hasSpeakerDash = anyDash,
                    hasAuthoredBackground = prev.hasAuthoredBackground || item.hasAuthoredBackground,
                )
            } else {
                merged += item
            }
        }
        return merged
    }

    private fun resolveBand(cue: Cue): CaptionBand {
        val line = cue.line
        if (line == Cue.DIMEN_UNSET) return CaptionBand.BOTTOM
        if (cue.lineType == Cue.LINE_TYPE_FRACTION && line in 0.25f..0.75f) {
            return CaptionBand.POSITIONED
        }
        val isTop = when (cue.lineType) {
            Cue.LINE_TYPE_FRACTION -> line < 0.4f
            Cue.LINE_TYPE_NUMBER -> line >= 0f && line <= 5f
            else -> false
        }
        return if (isTop) CaptionBand.TOP else CaptionBand.BOTTOM
    }

    private fun resolveAnchorX(cue: Cue, band: CaptionBand): Float {
        val pos = cue.position
        if (pos == Cue.DIMEN_UNSET) return 0.5f
        if (band == CaptionBand.POSITIONED) return pos.coerceIn(0.08f, 0.92f)
        return when {
            pos < 0.35f -> 0.30f
            pos > 0.65f -> 0.70f
            else -> 0.5f
        }
    }

    private fun resolvePositionedY(cue: Cue, band: CaptionBand): Float? =
        if (band == CaptionBand.POSITIONED && cue.line != Cue.DIMEN_UNSET) {
            cue.line.coerceIn(0.08f, 0.92f)
        } else {
            null
        }

    private data class CollapsedText(val cleaned: String, val rawToClean: IntArray)

    private fun collapseWhitespace(raw: CharSequence): CollapsedText {
        val n = raw.length
        val map = IntArray(n + 1)
        val out = StringBuilder(n)

        // Split lines on '\n' (ignoring '\r'), trim and collapse runs per line, drop blank leading/trailing lines.
        data class LineSlice(val start: Int, val end: Int)
        val rawLines = ArrayList<LineSlice>()
        var idx = 0
        while (idx <= n) {
            var end = idx
            while (end < n && raw[end] != '\n') end++
            rawLines += LineSlice(idx, end)
            idx = end + 1
            if (end == n) break
        }

        // Trim blank lines at top and bottom.
        var firstNonBlank = 0
        while (firstNonBlank < rawLines.size && isLineBlank(raw, rawLines[firstNonBlank].start, rawLines[firstNonBlank].end)) {
            firstNonBlank++
        }
        var lastNonBlank = rawLines.size - 1
        while (lastNonBlank >= firstNonBlank && isLineBlank(raw, rawLines[lastNonBlank].start, rawLines[lastNonBlank].end)) {
            lastNonBlank--
        }

        if (firstNonBlank > lastNonBlank) {
            return CollapsedText("", map)
        }

        for (i in 0 until rawLines[firstNonBlank].start) map[i] = 0

        for (li in firstNonBlank..lastNonBlank) {
            val slice = rawLines[li]
            if (li > firstNonBlank) {
                // Map the '\n' preceding this line.
                val nlIdx = slice.start - 1
                if (nlIdx >= 0) map[nlIdx] = out.length
                out.append('\n')
            }

            var s = slice.start
            var e = slice.end
            while (e > s && (raw[e - 1] == '\r' || isInlineSpace(raw[e - 1]))) e--
            while (s < e && isInlineSpace(raw[s])) {
                map[s] = out.length
                s++
            }

            var inSpace = false
            var k = s
            while (k < e) {
                val ch = raw[k]
                if (ch == '\r') {
                    map[k] = out.length
                } else if (isInlineSpace(ch)) {
                    map[k] = out.length
                    if (!inSpace) {
                        out.append(' ')
                        inSpace = true
                    }
                } else {
                    map[k] = out.length
                    out.append(ch)
                    inSpace = false
                }
                k++
            }
            for (tail in e..slice.end) {
                if (tail <= n) map[tail] = out.length
            }
        }

        val lastEnd = rawLines[lastNonBlank].end
        for (i in lastEnd..n) map[i] = out.length

        return CollapsedText(out.toString(), map)
    }

    private fun isLineBlank(raw: CharSequence, start: Int, end: Int): Boolean {
        for (i in start until end) {
            val ch = raw[i]
            if (ch != '\r' && !isInlineSpace(ch)) return false
        }
        return true
    }

    private fun isInlineSpace(ch: Char): Boolean = ch == ' ' || ch == '\t' || ch == '\u00A0'

    private fun isSfxLine(line: String): Boolean {
        val t = line.trim()
        if (t.isEmpty()) return false
        return (t.startsWith("[") && t.endsWith("]")) ||
            (t.startsWith("(") && t.endsWith(")")) ||
            t.startsWith("♪") ||
            t.endsWith("♪")
    }

    private fun isDistinctSpeakerColor(color: Int): Boolean {
        if (Color.alpha(color) == 0) return false
        val r = Color.red(color)
        val g = Color.green(color)
        val b = Color.blue(color)
        val nearWhite = r > 235 && g > 235 && b > 235
        val nearBlack = r < 20 && g < 20 && b < 20
        return !nearWhite && !nearBlack
    }

    private companion object {
        const val SPEAKER_SAMPLE_LIMIT = 40
        val LEADING_DASH_RE = Regex("^[-–—]\\s*(?![-–—])")
        val SPEAKER_LABEL_RE = Regex("^[A-Z][A-Z0-9 .'-]{1,24}:")
    }
}
