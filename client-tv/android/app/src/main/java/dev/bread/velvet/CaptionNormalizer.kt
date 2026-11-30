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
    private var isSsaTrack = false

    fun setTrackIsSsa(isSsa: Boolean): Boolean {
        if (isSsaTrack == isSsa) return false
        isSsaTrack = isSsa
        if (isSsa) {
            speakerColorSlots.clear()
        }
        return true
    }

    fun resetTrack() {
        sampledCues = 0
        sawBackgroundInSample = false
        speakerColorSlots.clear()
        isSsaTrack = false
    }

    fun normalize(cues: List<Cue>, settings: CaptionSettings, sampleCues: Boolean = true): List<NormalizedRegion> {
        if (cues.isEmpty()) return emptyList()
        if (sampleCues && !isSsaTrack && settings.streamStyling == StreamStyling.VELVET && settings.speakerSfxStyling) {
            sampleSpeakerColors(cues)
        }

        val items = ArrayList<WorkingRegion>(cues.size)
        for (cue in cues) {
            val bitmap = cue.bitmap
            if (bitmap != null) {
                val band = resolveBand(cue)
                val reg = NormalizedRegion(
                    text = null,
                    bitmap = bitmap,
                    band = band,
                    anchorX = resolveAnchorX(cue, band),
                    positionedY = resolvePositionedY(cue, band),
                    leftAlignedBlock = false,
                    isPositionedSign = band == CaptionBand.POSITIONED,
                    bitmapCue = cue,
                )
                items += WorkingRegion(
                    region = reg,
                    canonicalText = "",
                    rawX = resolveRawX(cue),
                    rawY = resolveRawY(cue),
                    hadLeadingSpace = false,
                    hadTrailingSpace = false,
                )
                continue
            }

            val raw = cue.text ?: continue
            if (isAssVectorDrawing(raw)) continue
            val band = resolveBand(cue)
            val anchorX = resolveAnchorX(cue, band)
            val positionedY = resolvePositionedY(cue, band)
            val isSign = band == CaptionBand.POSITIONED
            val rawX = resolveRawX(cue)
            val rawY = resolveRawY(cue)
            val edgeSpaces = detectEdgeInlineSpaces(raw)

            if (settings.streamStyling == StreamStyling.AS_AUTHORED) {
                val canonical = collapseWhitespace(raw).cleaned
                if (canonical.isEmpty()) continue
                val hasBgSpan = (raw as? Spanned)
                    ?.getSpans(0, raw.length, BackgroundColorSpan::class.java)
                    ?.isNotEmpty() == true
                val hasWindow = cue.windowColorSet && Color.alpha(cue.windowColor) > 0
                val reg = NormalizedRegion(
                    text = raw,
                    bitmap = null,
                    band = band,
                    anchorX = anchorX,
                    positionedY = positionedY,
                    leftAlignedBlock = false,
                    isPositionedSign = isSign,
                    hasAuthoredBackground = hasBgSpan || hasWindow,
                )
                items += WorkingRegion(
                    region = reg,
                    canonicalText = canonical,
                    rawX = rawX,
                    rawY = rawY,
                    hadLeadingSpace = edgeSpaces.first,
                    hadTrailingSpace = edgeSpaces.second,
                )
                continue
            }

            val built = normalizeText(raw, settings.style, settings.color, settings.speakerSfxStyling) ?: continue
            val reg = NormalizedRegion(
                text = built.text,
                bitmap = null,
                band = band,
                anchorX = anchorX,
                positionedY = positionedY,
                leftAlignedBlock = built.leftAlignedBlock,
                isPositionedSign = isSign,
                hasSpeakerDash = built.hasSpeakerDash,
            )
            items += WorkingRegion(
                region = reg,
                canonicalText = built.text.toString(),
                rawX = rawX,
                rawY = rawY,
                hadLeadingSpace = edgeSpaces.first,
                hadTrailingSpace = edgeSpaces.second,
            )
        }

        val isAuthored = settings.streamStyling == StreamStyling.AS_AUTHORED
        val deduped = deduplicateRegions(items, isAuthored)
        val processed = if (isSsaTrack && !isAuthored) {
            val stitched = stitchHorizontalRuns(deduped)
            val noOverlays = suppressSubstringOverlays(stitched)
            deduplicateRegions(noOverlays, isAuthored = false)
        } else {
            deduped
        }
        return mergeRegions(processed.map { it.region })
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
            val cleanedLen = collapsed.cleaned.length
            for (span in rawSpanned.getSpans(0, rawSpanned.length, Any::class.java)) {
                val start = map[rawSpanned.getSpanStart(span).coerceIn(0, raw.length)]
                val end = map[rawSpanned.getSpanEnd(span).coerceIn(0, raw.length)]
                if (start >= end) continue
                // On ASS/SSA tracks, whole-cue BOLD comes from `[V4+ Styles]` (e.g. Crunchyroll Bold=-1),
                // not inline emphasis; strip it in Velvet mode so merged ASS cues never mix normal + bold
                // rows while preserving SRT/VTT whole-cue `<b>Run!</b>`.
                val stripAssWholeCueBold = isSsaTrack && start == 0 && end == cleanedLen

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
                            if (!stripAssWholeCueBold) {
                                builder.setSpan(StyleSpan(Typeface.BOLD), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                            }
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
                            if (!stripAssWholeCueBold) {
                                builder.setSpan(StyleSpan(Typeface.BOLD), start, end, Spanned.SPAN_EXCLUSIVE_EXCLUSIVE)
                            }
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
        var subsequentLineHasDash = false

        while (lineStart <= builder.length) {
            val nl = builder.indexOf('\n', lineStart)
            var lineEnd = if (nl == -1) builder.length else nl
            val lineIndex = lineCount
            lineCount++

            val lineStr = builder.substring(lineStart, lineEnd)
            val dashMatch = LEADING_DASH_RE.find(lineStr)
            val contentOffset: Int
            val updatedLine = if (dashMatch != null) {
                speakerDashCount++
                if (lineIndex >= 1) subsequentLineHasDash = true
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

        // Left-align only genuine multi-speaker exchanges (2+ dashed lines, or a second/later line
        // introducing a new speaker with a dash). A single leading dash on line 0 of a wrapped
        // 2-row sentence is one speaker and should stay centered.
        return LineSemanticsResult(
            leftAlignedBlock = lineCount >= 2 && (speakerDashCount >= 2 || subsequentLineHasDash),
            hasSpeakerDash = speakerDashCount >= 1,
        )
    }

    private data class WorkingRegion(
        val region: NormalizedRegion,
        val canonicalText: String,
        val rawX: Float,
        val rawY: Float,
        val hadLeadingSpace: Boolean,
        val hadTrailingSpace: Boolean,
    )

    /**
     * Collapses duplicate ASS sign/shadow/outline/gradient layers across ALL bands (including
     * [CaptionBand.POSITIONED] and non-adjacent interleaved layers) whenever two cues carry the
     * same text within a tight position tolerance. Keeps the original representative's coordinates
     * (preventing chain drift) while adopting the later layer's foreground spans.
     */
    private fun deduplicateRegions(items: List<WorkingRegion>, isAuthored: Boolean): List<WorkingRegion> {
        if (items.size <= 1) return items
        val kept = ArrayList<WorkingRegion>(items.size)
        for (item in items) {
            if (item.region.bitmap != null || item.canonicalText.isEmpty()) {
                kept += item
                continue
            }
            val posTolerance = when {
                item.canonicalText.length <= 2 -> DEDUP_SHORT_POS_TOLERANCE
                isAuthored || !isSsaTrack -> DEDUP_EXACT_POS_TOLERANCE
                else -> DEDUP_POS_TOLERANCE
            }
            var dupIdx = -1
            for (i in kept.indices) {
                val existing = kept[i]
                if (existing.region.bitmap != null) continue
                if (existing.canonicalText == item.canonicalText &&
                    kotlin.math.abs(existing.rawX - item.rawX) <= posTolerance &&
                    kotlin.math.abs(existing.rawY - item.rawY) <= posTolerance
                ) {
                    dupIdx = i
                    break
                }
            }
            if (dupIdx >= 0) {
                // Keep later layer's foreground text/spans while preserving the original anchor coords
                // so a chain of nearby cues cannot drift across the screen.
                val anchor = kept[dupIdx]
                kept[dupIdx] = item.copy(rawX = anchor.rawX, rawY = anchor.rawY)
            } else {
                kept += item
            }
        }
        return kept
    }

    /**
     * Suppresses redundant active-syllable karaoke highlight overlays on ASS tracks that sit on
     * the same horizontal row as the much longer lyric line they highlight. Never suppresses
     * alignment-default dialogue cues in any band.
     */
    private fun suppressSubstringOverlays(items: List<WorkingRegion>): List<WorkingRegion> {
        if (items.size <= 1) return items
        val out = ArrayList<WorkingRegion>(items.size)
        for (i in items.indices) {
            val cand = items[i]
            if (cand.region.bitmap != null ||
                cand.region.hasSpeakerDash ||
                cand.canonicalText.isEmpty() ||
                cand.canonicalText.length > HORIZ_MAX_FRAGMENT_LEN ||
                '\n' in cand.canonicalText ||
                isAlignmentDefaultPosition(cand.rawX, cand.rawY)
            ) {
                out += cand
                continue
            }
            val minContainingLen = kotlin.math.max(6, cand.canonicalText.length * 3)
            var isRedundantOverlay = false
            for (j in items.indices) {
                if (i == j) continue
                val other = items[j]
                if (other.region.bitmap != null) continue
                if (other.canonicalText.length < minContainingLen) continue
                if (kotlin.math.abs(cand.rawY - other.rawY) > SUBSTRING_ROW_Y_TOLERANCE) continue
                if (kotlin.math.abs(cand.rawX - other.rawX) > SUBSTRING_X_TOLERANCE) continue
                if (other.canonicalText.contains(cand.canonicalText)) {
                    isRedundantOverlay = true
                    break
                }
            }
            if (!isRedundantOverlay) out += cand
        }
        return out
    }

    private fun isAlignmentDefaultPosition(rawX: Float, rawY: Float): Boolean {
        val defaultX = kotlin.math.abs(rawX - 0.5f) < 0.01f ||
            kotlin.math.abs(rawX - 0.05f) < 0.01f ||
            kotlin.math.abs(rawX - 0.95f) < 0.01f
        val defaultY = kotlin.math.abs(rawY - 0.05f) < 0.01f ||
            kotlin.math.abs(rawY - 0.95f) < 0.01f
        return defaultX && defaultY
    }

    /**
     * Reassembles Aegisub per-character / per-syllable horizontal karaoke runs on ASS tracks by
     * clustering short same-row fragments (`<= 4` chars) by horizontal gap, so an unrelated sign
     * elsewhere on the same row stays separate and normal name cards are never fused.
     */
    private fun stitchHorizontalRuns(items: List<WorkingRegion>): List<WorkingRegion> {
        if (items.size <= 1) return items
        val processed = BooleanArray(items.size)
        val emittedByIndex = arrayOfNulls<WorkingRegion>(items.size)

        for (i in items.indices) {
            if (processed[i]) continue
            val seed = items[i]
            if (!isStitchableFragment(seed)) {
                processed[i] = true
                emittedByIndex[i] = seed
                continue
            }

            // Collect all unprocessed stitchable short fragments on the same horizontal row once,
            // sort once, and resolve every contiguous gap cluster on that row in a single pass.
            val rowEntries = ArrayList<Pair<Int, WorkingRegion>>(6)
            rowEntries += i to seed
            for (j in i + 1 until items.size) {
                if (processed[j]) continue
                val other = items[j]
                if (!isStitchableFragment(other)) continue
                if (kotlin.math.abs(other.rawY - seed.rawY) <= HORIZ_ROW_Y_TOLERANCE) {
                    rowEntries += j to other
                }
            }

            if (rowEntries.size < 2) {
                processed[i] = true
                emittedByIndex[i] = seed
                continue
            }

            rowEntries.sortBy { it.second.rawX }
            var cStart = 0
            while (cStart < rowEntries.size) {
                var cEnd = cStart + 1
                while (cEnd < rowEntries.size) {
                    val dx = rowEntries[cEnd].second.rawX - rowEntries[cEnd - 1].second.rawX
                    if (dx in HORIZ_MIN_DX..HORIZ_MAX_DX_MULTI) {
                        cEnd++
                    } else {
                        break
                    }
                }
                val cluster = rowEntries.subList(cStart, cEnd)
                val run = cluster.map { it.second }
                if (isHorizontalSplitCluster(run)) {
                    var earliestIdx = Int.MAX_VALUE
                    for ((idx, _) in cluster) {
                        processed[idx] = true
                        if (idx < earliestIdx) earliestIdx = idx
                    }
                    emittedByIndex[earliestIdx] = joinHorizontalRun(run)
                } else {
                    // Only commit the current seed as unmatched; leave other row entries available
                    // in case a later fragment with a slightly different Y pairs with them.
                    if (cluster.any { it.first == i }) {
                        processed[i] = true
                        emittedByIndex[i] = seed
                    }
                }
                cStart = cEnd
            }
            if (!processed[i]) {
                processed[i] = true
                emittedByIndex[i] = seed
            }
        }
        val out = ArrayList<WorkingRegion>(items.size)
        for (region in emittedByIndex) {
            if (region != null) out += region
        }
        return out
    }

    private fun isStitchableFragment(item: WorkingRegion): Boolean =
        item.region.bitmap == null &&
            !item.region.hasSpeakerDash &&
            item.canonicalText.isNotEmpty() &&
            item.canonicalText.length <= HORIZ_MAX_FRAGMENT_LEN &&
            '\n' !in item.canonicalText

    private fun isHorizontalSplitCluster(run: List<WorkingRegion>): Boolean {
        if (run.size < 2) return false
        val span = run.last().rawX - run.first().rawX
        if (span <= 0.01f) return false
        if (run.size >= 3) return true
        // Two fragments on the same row: stitch only if tightly spaced.
        val dx = run[1].rawX - run[0].rawX
        return dx <= HORIZ_MAX_DX_PAIR
    }

    private fun joinHorizontalRun(run: List<WorkingRegion>): WorkingRegion {
        val anyExplicitSpaces = run.any { it.hadLeadingSpace || it.hadTrailingSpace }
        val allSingleChar = run.all { it.canonicalText.length == 1 }
        val medianDx = if (allSingleChar && run.size >= 3) {
            val dxs = FloatArray(run.size - 1) { run[it + 1].rawX - run[it].rawX }
            dxs.sort()
            dxs[dxs.size / 2]
        } else {
            0f
        }
        val avgLen = run.sumOf { it.canonicalText.length }.toFloat() / run.size

        val combined = SpannableStringBuilder()
        val canonicalOut = StringBuilder()
        var anyAuthoredBg = false
        var sumY = 0f

        for (i in run.indices) {
            val part = run[i]
            sumY += part.rawY
            anyAuthoredBg = anyAuthoredBg || part.region.hasAuthoredBackground
            if (i > 0) {
                val prev = run[i - 1]
                val dx = part.rawX - prev.rawX
                if (needsSpaceBetween(prev, part, dx, anyExplicitSpaces, allSingleChar, medianDx, avgLen)) {
                    combined.append(' ')
                    canonicalOut.append(' ')
                }
            }
            val text = part.region.text ?: part.canonicalText
            combined.append(text)
            canonicalOut.append(part.canonicalText)
        }

        val first = run.first()
        val midX = (first.rawX + run.last().rawX) * 0.5f
        val avgY = sumY / run.size
        val band = first.region.band
        val anchorX = when (band) {
            CaptionBand.POSITIONED -> midX.coerceIn(0.08f, 0.92f)
            else -> when {
                midX < 0.35f -> 0.30f
                midX > 0.65f -> 0.70f
                else -> 0.5f
            }
        }
        val positionedY = if (band == CaptionBand.POSITIONED) avgY.coerceIn(0.08f, 0.92f) else null

        val stitchedReg = first.region.copy(
            text = combined,
            anchorX = anchorX,
            positionedY = positionedY,
            leftAlignedBlock = false,
            hasAuthoredBackground = anyAuthoredBg,
        )
        return WorkingRegion(
            region = stitchedReg,
            canonicalText = canonicalOut.toString(),
            rawX = midX,
            rawY = avgY,
            hadLeadingSpace = first.hadLeadingSpace,
            hadTrailingSpace = run.last().hadTrailingSpace,
        )
    }

    private fun needsSpaceBetween(
        prev: WorkingRegion,
        next: WorkingRegion,
        dx: Float,
        anyExplicitSpaces: Boolean,
        allSingleChar: Boolean,
        medianDx: Float,
        avgLen: Float,
    ): Boolean {
        if (prev.hadTrailingSpace || next.hadLeadingSpace) return true
        val prevLast = prev.canonicalText.lastOrNull() ?: return false
        val nextFirst = next.canonicalText.firstOrNull() ?: return false
        if (isCjkOrKana(prevLast) || isCjkOrKana(nextFirst)) return false
        if (nextFirst in ",.!?:;'’)]}") return false
        if (prevLast in "([{-–—") return false
        if (anyExplicitSpaces) return false
        if (allSingleChar) {
            return medianDx > 0f && dx > medianDx * 1.55f && dx > 0.014f
        }
        if (avgLen >= 3.0f) return true
        return dx > kotlin.math.max(0.025f, prev.canonicalText.length * 0.016f)
    }

    private fun isCjkOrKana(ch: Char): Boolean {
        val cp = ch.code
        return cp in 0x3040..0x30FF || // Hiragana & Katakana
            cp in 0x3400..0x9FFF ||    // CJK Unified Ideographs + Ext A
            cp in 0xF900..0xFAFF ||    // CJK Compatibility Ideographs
            cp in 0xFF00..0xFFEF       // Fullwidth forms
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
                val prevText = prev.text?.toString().orEmpty()
                val nextText = item.text?.toString().orEmpty()
                if (prevText == nextText) {
                    continue
                }
                val combined = SpannableStringBuilder(prev.text)
                    .append('\n')
                    .append(item.text)
                val anyDash = prev.hasSpeakerDash || item.hasSpeakerDash
                merged[merged.lastIndex] = prev.copy(
                    text = combined,
                    leftAlignedBlock = prev.leftAlignedBlock || item.leftAlignedBlock || item.hasSpeakerDash,
                    hasSpeakerDash = anyDash,
                    hasAuthoredBackground = prev.hasAuthoredBackground || item.hasAuthoredBackground,
                )
            } else {
                merged += item
            }
        }
        return merged
    }

    private fun resolveRawX(cue: Cue): Float =
        if (cue.position != Cue.DIMEN_UNSET && cue.position.isFinite()) cue.position else 0.5f

    private fun resolveRawY(cue: Cue): Float {
        val line = cue.line
        if (line == Cue.DIMEN_UNSET || !line.isFinite()) return 0.95f
        return when (cue.lineType) {
            Cue.LINE_TYPE_FRACTION -> line
            Cue.LINE_TYPE_NUMBER -> if (line >= 0f && line <= 5f) 0.05f else 0.95f
            else -> 0.95f
        }
    }

    private fun detectEdgeInlineSpaces(raw: CharSequence): Pair<Boolean, Boolean> {
        if (raw.isEmpty()) return false to false
        var start = 0
        var end = raw.length
        while (start < end && (raw[start] == '\r' || raw[start] == '\n')) start++
        while (end > start && (raw[end - 1] == '\r' || raw[end - 1] == '\n')) end--
        if (start >= end) return false to false
        return isInlineSpace(raw[start]) to isInlineSpace(raw[end - 1])
    }

    private fun resolveBand(cue: Cue): CaptionBand {
        val line = cue.line
        if (line == Cue.DIMEN_UNSET || !line.isFinite()) return CaptionBand.BOTTOM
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
        if (pos == Cue.DIMEN_UNSET || !pos.isFinite()) return 0.5f
        if (band == CaptionBand.POSITIONED) return pos.coerceIn(0.08f, 0.92f)
        return when {
            pos < 0.35f -> 0.30f
            pos > 0.65f -> 0.70f
            else -> 0.5f
        }
    }

    private fun resolvePositionedY(cue: Cue, band: CaptionBand): Float? =
        if (band == CaptionBand.POSITIONED && cue.line != Cue.DIMEN_UNSET && cue.line.isFinite()) {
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
        val chroma = maxOf(r, g, b) - minOf(r, g, b)
        return !nearWhite && !nearBlack && chroma >= 24
    }

    internal companion object {
        const val SPEAKER_SAMPLE_LIMIT = 40
        const val DEDUP_POS_TOLERANCE = 0.03f
        const val DEDUP_EXACT_POS_TOLERANCE = 0.005f
        const val DEDUP_SHORT_POS_TOLERANCE = 0.004f
        const val SUBSTRING_ROW_Y_TOLERANCE = 0.02f
        const val HORIZ_ROW_Y_TOLERANCE = 0.025f
        const val SUBSTRING_X_TOLERANCE = 0.25f
        const val HORIZ_MAX_FRAGMENT_LEN = 4
        const val HORIZ_MIN_DX = 0.004f
        const val HORIZ_MAX_DX_MULTI = 0.18f
        const val HORIZ_MAX_DX_PAIR = 0.10f

        // Match genuine speaker dashes (`- `, `– `, `— `, or `-Word`/`-[sfx]` starting with Unicode upper/opener),
        // without hijacking continuation em-dashes (`—wait`) or wrapped hyphenated suffixes (`-kun`).
        val LEADING_DASH_RE = Regex("^(?:[-–—]\\s+(?![-–—])|-(?=[\\p{Lu}\\[(\"'“‘¿¡«♪]))")
        val SPEAKER_LABEL_RE = Regex("^[A-Z][A-Z0-9 .'-]{1,24}:")

        /**
         * Defense-in-depth detector for raw ASS vector drawing payloads (`m 0 0 l 1920 0 ...`)
         * whose `{\p1}` tag was stripped upstream (e.g. by a naive ASS->SRT converter).
         * Linear-time scanner with zero regex backtracking so huge bezier paths finish in microseconds.
         */
        internal fun isAssVectorDrawing(raw: CharSequence): Boolean {
            val n = raw.length
            var i = 0
            while (i < n && raw[i].isWhitespace()) i++
            if (i >= n) return false

            var commands = 0
            var numbers = 0
            var firstToken = true

            while (i < n) {
                val start = i
                while (i < n && !raw[i].isWhitespace()) i++
                val tokenLen = i - start

                if (tokenLen == 1) {
                    val ch = raw[start]
                    if (ch == 'm' || ch == 'n' || ch == 'l' || ch == 'b' || ch == 's' || ch == 'p' || ch == 'c') {
                        if (firstToken && ch != 'm' && ch != 'n') return false
                        commands++
                        firstToken = false
                    } else if (ch in '0'..'9') {
                        if (firstToken) return false
                        numbers++
                    } else {
                        return false
                    }
                } else {
                    if (firstToken) return false
                    if (!isNumericToken(raw, start, i)) return false
                    numbers++
                }

                while (i < n && raw[i].isWhitespace()) i++
            }

            return numbers >= 4 && commands >= 2
        }

        private fun isNumericToken(s: CharSequence, start: Int, end: Int): Boolean {
            var p = start
            if (p < end && (s[p] == '-' || s[p] == '+')) p++
            var digits = 0
            var dots = 0
            while (p < end) {
                val ch = s[p]
                if (ch in '0'..'9') {
                    digits++
                } else if (ch == '.') {
                    dots++
                    if (dots > 1) return false
                } else {
                    return false
                }
                p++
            }
            return digits > 0
        }
    }
}
