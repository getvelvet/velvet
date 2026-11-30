@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.util.Consumer
import androidx.media3.common.util.ParsableBitArray
import androidx.media3.common.util.ParsableByteArray
import androidx.media3.common.util.Util
import androidx.media3.extractor.text.CuesWithTiming
import androidx.media3.extractor.text.DefaultSubtitleParserFactory
import androidx.media3.extractor.text.SubtitleParser
import androidx.media3.extractor.text.ssa.SsaParser
import java.nio.charset.Charset
import java.nio.charset.StandardCharsets
import java.util.zip.Inflater

/**
 * Wraps Media3's [DefaultSubtitleParserFactory] with Velvet's extraction-time subtitle safeguards:
 *
 * - For ASS/SSA (`text/x-ssa`): sanitizes before stock [SsaParser] strips override braces `{...}`
 *   (strips `\p1`/`\p2`/… vector drawings, static `\alpha&HFF&` lines, and far off-screen `\pos` cues).
 * - For SubRip (`application/x-subrip`) and WebVTT (`text/vtt`): normalizes non-3-digit fractional
 *   timestamps on `-->` cue timing lines so Media3 1.6's strict 3-digit parser (#1997) never drops
 *   real-world subtitles that 1.4.1 displayed.
 * - For VobSub (`application/vobsub`): refuses formats with empty `initializationData` so Media3's
 *   `VobsubParser` constructor cannot throw `IndexOutOfBoundsException` on malformed containers.
 */
class VelvetSubtitleParserFactory(
    private val delegate: SubtitleParser.Factory = DefaultSubtitleParserFactory(),
) : SubtitleParser.Factory {
    override fun supportsFormat(format: Format): Boolean {
        if (format.sampleMimeType == MimeTypes.APPLICATION_VOBSUB && format.initializationData.isEmpty()) {
            return false
        }
        return delegate.supportsFormat(format)
    }

    override fun getCueReplacementBehavior(format: Format): Int = delegate.getCueReplacementBehavior(format)

    override fun create(format: Format): SubtitleParser = when (format.sampleMimeType) {
        MimeTypes.TEXT_SSA -> VelvetSsaParser(format.initializationData)
        MimeTypes.APPLICATION_SUBRIP -> TimestampNormalizingSubtitleParser(delegate.create(format), isWebVtt = false)
        MimeTypes.TEXT_VTT -> TimestampNormalizingSubtitleParser(delegate.create(format), isWebVtt = true)
        MimeTypes.APPLICATION_VOBSUB -> VelvetVobsubParser(delegate.create(format), format.initializationData)
        else -> delegate.create(format)
    }
}

/**
 * Guards Media3 1.6.1's `VobsubParser` against two upstream hazards on malformed DVD/MKV streams:
 * 1. Zero/negative IDX plane dimensions (`size: 0x0`), which otherwise divide by zero and emit `NaN`
 *    cue geometry.
 * 2. Truncated or malformed DVD SPU RLE data, which causes upstream `VobsubParser.parseRleData` to
 *    spin indefinitely when `parseRun` returns `length = 0` at end-of-buffer.
 */
internal class VelvetVobsubParser(
    private val delegate: SubtitleParser,
    initializationData: List<ByteArray>,
) : SubtitleParser {
    private val hasValidIdxPlane: Boolean
    private val scratch = ParsableByteArray()
    private val inflated = ParsableByteArray()
    private val bitBuffer = ParsableBitArray()
    private var inflater: Inflater? = null

    init {
        hasValidIdxPlane = if (initializationData.isNotEmpty()) {
            parseHasValidIdx(String(initializationData[0], StandardCharsets.UTF_8))
        } else {
            false
        }
    }

    override fun getCueReplacementBehavior(): Int = delegate.cueReplacementBehavior

    override fun reset() {
        delegate.reset()
    }

    override fun parse(
        data: ByteArray,
        offset: Int,
        length: Int,
        outputOptions: SubtitleParser.OutputOptions,
        output: Consumer<CuesWithTiming>,
    ) {
        if (!hasValidIdxPlane || length < 2) {
            output.accept(CuesWithTiming(emptyList(), C.TIME_UNSET, DEFAULT_DURATION_US))
            return
        }
        if (!isSafeVobSubSpu(data, offset, length)) {
            output.accept(CuesWithTiming(emptyList(), C.TIME_UNSET, DEFAULT_DURATION_US))
            return
        }
        delegate.parse(data, offset, length, outputOptions, output)
    }

    private fun isSafeVobSubSpu(data: ByteArray, offset: Int, length: Int): Boolean {
        scratch.reset(data, offset + length)
        scratch.setPosition(offset)
        val inf = inflater ?: Inflater().also { inflater = it }
        if (Util.maybeInflate(scratch, inflated, inf)) {
            scratch.reset(inflated.data, inflated.limit())
        }
        val bytesLeft = scratch.bytesLeft()
        if (bytesLeft < 4) return false
        val packetSize = scratch.readUnsignedShort()
        if (packetSize != bytesLeft) return false

        val controlOffset = scratch.readUnsignedShort()
        // Mirrors VobsubParser.parseSpu: skipBytes(controlOffset - 2) then readUnsignedShort().
        val controlSkip = controlOffset - 2
        if (controlSkip < 0 || scratch.bytesLeft() < controlSkip + 2) return false
        scratch.skipBytes(controlSkip)
        val end = scratch.readUnsignedShort()
        if (end > scratch.limit()) return false

        var hasColors = false
        var width = -1
        var height = -1
        var dataOffset0 = -1
        var dataOffset1 = -1

        while (scratch.position < end && scratch.bytesLeft() > 0) {
            when (scratch.readUnsignedByte()) {
                3 -> { // CMD_COLORS
                    if (scratch.bytesLeft() < 2) break
                    scratch.skipBytes(2)
                    hasColors = true
                }
                4 -> { // CMD_ALPHA
                    if (scratch.bytesLeft() < 2 || !hasColors) break
                    scratch.skipBytes(2)
                }
                5 -> { // CMD_AREA
                    if (scratch.bytesLeft() < 6) break
                    val b0 = scratch.readUnsignedByte()
                    val b1 = scratch.readUnsignedByte()
                    val b2 = scratch.readUnsignedByte()
                    val left = (b0 shl 4) or (b1 ushr 4)
                    val right = ((b1 and 0x0F) shl 8) or b2
                    val b3 = scratch.readUnsignedByte()
                    val b4 = scratch.readUnsignedByte()
                    val b5 = scratch.readUnsignedByte()
                    val top = (b3 shl 4) or (b4 ushr 4)
                    val bottom = ((b4 and 0x0F) shl 8) or b5
                    width = right - left + 1
                    height = bottom - top + 1
                }
                6 -> { // CMD_OFFSETS
                    if (scratch.bytesLeft() < 4) break
                    dataOffset0 = scratch.readUnsignedShort()
                    dataOffset1 = scratch.readUnsignedShort()
                }
                0, 1, 2 -> Unit
                else -> break
            }
        }

        if (!hasColors || width < 2 || height < 2 || dataOffset0 < 0 || dataOffset1 < 0) {
            return true // Upstream VobsubParser returns null safely before touching parseRleData.
        }
        if (dataOffset0 >= scratch.limit() || dataOffset1 >= scratch.limit()) return false
        return validateRleField(dataOffset0, evenInterlace = true, width = width, height = height) &&
            validateRleField(dataOffset1, evenInterlace = false, width = width, height = height)
    }

    private fun validateRleField(startOffset: Int, evenInterlace: Boolean, width: Int, height: Int): Boolean {
        scratch.setPosition(startOffset)
        bitBuffer.reset(scratch)
        var x = 0
        var y = if (evenInterlace) 0 else 1
        while (y < height) {
            var value = 0
            var test = 1
            while (value < test && test <= 0x40) {
                if (bitBuffer.bitsLeft() < 4) return false
                value = (value shl 4) or bitBuffer.readBits(4)
                test = test shl 2
            }
            val runLen = if (value < 4) width else (value ushr 2)
            val advance = minOf(runLen, width - x)
            if (advance <= 0) return false
            x += advance
            if (x >= width) {
                y += 2
                x = 0
                bitBuffer.byteAlign()
            }
        }
        return true
    }

    private companion object {
        private const val DEFAULT_DURATION_US = 5_000_000L

        private fun parseHasValidIdx(idx: String): Boolean {
            var hasPalette = false
            var width = 0
            var height = 0
            // Match upstream VobsubParser.CueBuilder.parseIdx exactly: trim whole IDX only, not per line.
            for (line in idx.trim().lineSequence()) {
                if (line.startsWith("palette: ")) {
                    hasPalette = true
                } else if (line.startsWith("size: ")) {
                    val parts = line.substring("size: ".length).trim().split('x')
                    if (parts.size == 2) {
                        width = parts[0].toIntOrNull() ?: 0
                        height = parts[1].toIntOrNull() ?: 0
                    }
                }
            }
            return hasPalette && width > 0 && height > 0
        }
    }
}

/**
 * Normalizes non-3-digit fractional timestamps (and `.`/`,` decimal separator drift) on SRT/WebVTT
 * `-->` cue header lines so Media3 1.6+'s strict 3-digit millisecond parser (#1997) never drops
 * cues. Caption body text containing `-->` is untouched; standard 3-digit UTF-8 payloads take the
 * zero-rewrite fast path.
 */
internal class TimestampNormalizingSubtitleParser(
    private val delegate: SubtitleParser,
    private val isWebVtt: Boolean,
) : SubtitleParser {
    override fun getCueReplacementBehavior(): Int = delegate.cueReplacementBehavior

    override fun reset() {
        delegate.reset()
    }

    override fun parse(
        data: ByteArray,
        offset: Int,
        length: Int,
        outputOptions: SubtitleParser.OutputOptions,
        output: Consumer<CuesWithTiming>,
    ) {
        if (length <= 0) {
            delegate.parse(data, offset, length, outputOptions, output)
            return
        }
        val (charset, bomBytes) = VelvetSsaParser.detectCharsetAndBom(data, offset, length)
        val raw = String(data, offset + bomBytes, length - bomBytes, charset)
        val normalized = normalizeTimingLines(raw, isWebVtt)
        val needsUtf16Transcode = isWebVtt && bomBytes > 0 && charset != StandardCharsets.UTF_8
        if (normalized == null && !needsUtf16Transcode) {
            delegate.parse(data, offset, length, outputOptions, output)
            return
        }
        val bytes = (normalized ?: raw).toByteArray(StandardCharsets.UTF_8)
        delegate.parse(bytes, 0, bytes.size, outputOptions, output)
    }

    internal companion object {
        // Anchored full-token cue timestamp: H:MM:SS[.,]frac or MM:SS[.,]frac (accepts 1-digit S/M).
        private val FULL_TIMESTAMP_RE = Regex("""^(\d{1,2}:\d{1,2}(?::\d{1,2})?)(?:([.,])(\d+))?$""")

        /**
         * Returns a rewritten SRT/WebVTT payload if any genuine cue timing header line had a
         * non-3-digit fractional millisecond field or mismatched decimal separator, or `null` if
         * unchanged. Short fractions are right-padded as decimal milliseconds (`,5` -> `,500`).
         */
        internal fun normalizeTimingLines(raw: String, isWebVtt: Boolean): String? {
            if ("-->" !in raw) return null
            val targetSep = if (isWebVtt) '.' else ','
            var changed = false
            var inCueBody = false
            val out = StringBuilder(raw.length + 16)

            var lineStart = 0
            val len = raw.length
            while (lineStart <= len) {
                var lineEnd = lineStart
                while (lineEnd < len && raw[lineEnd] != '\n' && raw[lineEnd] != '\r') lineEnd++
                val hasLineBreak = lineEnd < len
                val nextLineStart = when {
                    !hasLineBreak -> len + 1
                    raw[lineEnd] == '\r' && lineEnd + 1 < len && raw[lineEnd + 1] == '\n' -> lineEnd + 2
                    else -> lineEnd + 1
                }

                val line = raw.substring(lineStart, lineEnd)
                if (line.isBlank()) {
                    inCueBody = false
                    out.append(line)
                } else if (!inCueBody) {
                    val arrowIdx = line.indexOf("-->")
                    val headerCheck = if (arrowIdx >= 0) {
                        inspectTimingHeaderLine(line, arrowIdx, targetSep)
                    } else {
                        null
                    }
                    if (headerCheck != null) {
                        inCueBody = true
                        if (headerCheck.rewritten != null) {
                            changed = true
                            out.append(headerCheck.rewritten)
                        } else {
                            out.append(line)
                        }
                    } else {
                        out.append(line)
                    }
                } else {
                    out.append(line)
                }
                if (hasLineBreak) {
                    out.append(raw, lineEnd, nextLineStart)
                }
                if (!hasLineBreak) break
                lineStart = nextLineStart
            }
            return if (changed) out.toString() else null
        }

        private class HeaderCheck(val rewritten: String?)

        private fun inspectTimingHeaderLine(line: String, arrowIdx: Int, targetSep: Char): HeaderCheck? {
            // Require a pure timestamp token before `-->` and as the first token after `-->`.
            val before = line.substring(0, arrowIdx)
            val startTrimStart = before.indexOfFirst { it != ' ' && it != '\t' }.takeIf { it >= 0 } ?: return null
            val startTrimEnd = before.indexOfLast { it != ' ' && it != '\t' } + 1
            val startToken = before.substring(startTrimStart, startTrimEnd)

            val after = line.substring(arrowIdx + 3)
            var endStart = 0
            while (endStart < after.length && (after[endStart] == ' ' || after[endStart] == '\t')) endStart++
            var endStop = endStart
            while (endStop < after.length && after[endStop] != ' ' && after[endStop] != '\t') endStop++
            if (endStop == endStart) return null
            val endToken = after.substring(endStart, endStop)

            val startMatch = FULL_TIMESTAMP_RE.matchEntire(startToken) ?: return null
            val endMatch = FULL_TIMESTAMP_RE.matchEntire(endToken) ?: return null

            val newStart = formatNormalizedTimestamp(startMatch, targetSep)
            val newEnd = formatNormalizedTimestamp(endMatch, targetSep)
            if (newStart == null && newEnd == null) return HeaderCheck(null)

            val rebuilt = buildString(line.length + 4) {
                append(before, 0, startTrimStart)
                append(newStart ?: startToken)
                append(before, startTrimEnd, before.length)
                append("-->")
                append(after, 0, endStart)
                append(newEnd ?: endToken)
                append(after, endStop, after.length)
            }
            return HeaderCheck(rebuilt)
        }

        private fun formatNormalizedTimestamp(match: MatchResult, targetSep: Char): String? {
            val sepStr = match.groupValues[2]
            val frac = match.groupValues[3]
            if (sepStr.isEmpty() || frac.isEmpty()) return null
            val sep = sepStr[0]
            val fixedFrac = when {
                frac.length == 3 -> frac
                frac.length < 3 -> frac.padEnd(3, '0')
                else -> frac.substring(0, 3)
            }
            if (sep == targetSep && fixedFrac == frac) return null
            return "${match.groupValues[1]}$targetSep$fixedFrac"
        }
    }
}

class VelvetSsaParser(
    initializationData: List<ByteArray>? = null,
) : SubtitleParser {
    private val delegate = SsaParser(initializationData)
    private val haveInitializationData: Boolean
    private val initTextColumnIndex: Int
    private val initPlayResX: Float
    private val initPlayResY: Float

    init {
        if (!initializationData.isNullOrEmpty()) {
            haveInitializationData = true
            val formatLine = String(initializationData[0], StandardCharsets.UTF_8)
            initTextColumnIndex = parseTextColumnIndex(formatLine)
            val header = if (initializationData.size >= 2) {
                String(initializationData[1], StandardCharsets.UTF_8)
            } else {
                ""
            }
            val res = parsePlayRes(header)
            initPlayResX = res.first
            initPlayResY = res.second
        } else {
            haveInitializationData = false
            initTextColumnIndex = -1
            initPlayResX = Float.NaN
            initPlayResY = Float.NaN
        }
    }

    override fun getCueReplacementBehavior(): Int = delegate.cueReplacementBehavior

    override fun reset() {
        delegate.reset()
    }

    override fun parse(
        data: ByteArray,
        offset: Int,
        length: Int,
        outputOptions: SubtitleParser.OutputOptions,
        output: Consumer<CuesWithTiming>,
    ) {
        if (length <= 0) {
            delegate.parse(data, offset, length, outputOptions, output)
            return
        }

        // Zero-allocation fast path for MKV-embedded dialogue lines with no `{...}` override blocks.
        if (haveInitializationData && !containsByte(data, offset, length, '{'.code.toByte())) {
            delegate.parse(data, offset, length, outputOptions, output)
            return
        }

        val (charset, bomBytes) = detectCharsetAndBom(data, offset, length)
        val raw = String(data, offset + bomBytes, length - bomBytes, charset)
        val sanitized = sanitizeAssPayload(
            raw = raw,
            initialTextColumnIndex = initTextColumnIndex,
            initialPlayResX = initPlayResX,
            initialPlayResY = initPlayResY,
            headerFromInitData = haveInitializationData,
        )

        if (sanitized == null) {
            delegate.parse(data, offset, length, outputOptions, output)
            return
        }
        val bytes = sanitized.toByteArray(StandardCharsets.UTF_8)
        delegate.parse(bytes, 0, bytes.size, outputOptions, output)
    }

    internal companion object {
        private const val DIALOGUE_PREFIX = "Dialogue:"
        private const val FORMAT_PREFIX = "Format:"
        // Generous margin so wide edge-anchored banners never drop while far off-screen staging cues do.
        private const val OFF_SCREEN_MARGIN_FRACTION = 0.5f

        private val POS_RE = Regex(
            """\\pos\(\s*(-?\d+(?:\.\d+)?)\s*,\s*(-?\d+(?:\.\d+)?)\s*\)""",
            RegexOption.IGNORE_CASE,
        )
        private val MOVE_RE = Regex("""\\move\(""", RegexOption.IGNORE_CASE)
        private val TRANSFORM_RE = Regex("""\\t\(""", RegexOption.IGNORE_CASE)
        private val FADE_COMPLEX_RE = Regex("""\\fade\(""", RegexOption.IGNORE_CASE)
        private val CHANNEL_ALPHA_OR_RESET_RE = Regex("""\\(?:1a|r(?![a-z]))""", RegexOption.IGNORE_CASE)

        /**
         * Returns a sanitized ASS payload if any `Dialogue:` line was modified or dropped,
         * or `null` if the payload is unchanged (allowing callers to reuse the original byte array).
         * Handles LF, CRLF, and standalone CR line endings (matching Media3's `ParsableByteArray.readLine`).
         */
        internal fun sanitizeAssPayload(
            raw: String,
            initialTextColumnIndex: Int = -1,
            initialPlayResX: Float = Float.NaN,
            initialPlayResY: Float = Float.NaN,
            headerFromInitData: Boolean = false,
        ): String? {
            var textColIdx = initialTextColumnIndex
            var playResX = initialPlayResX
            var playResY = initialPlayResY
            var inScriptInfo = false
            var inEvents = headerFromInitData
            var changed = false

            val out = StringBuilder(raw.length)
            var lineStart = 0
            val len = raw.length

            while (lineStart <= len) {
                var lineEnd = lineStart
                while (lineEnd < len && raw[lineEnd] != '\n' && raw[lineEnd] != '\r') lineEnd++
                val hasLineBreak = lineEnd < len
                val nextLineStart = when {
                    !hasLineBreak -> len + 1
                    raw[lineEnd] == '\r' && lineEnd + 1 < len && raw[lineEnd + 1] == '\n' -> lineEnd + 2
                    else -> lineEnd + 1
                }

                val line = raw.substring(lineStart, lineEnd)
                val trimmed = line.trim()

                var emitLine: String? = line

                if (!headerFromInitData && trimmed.startsWith('[') && trimmed.endsWith(']')) {
                    inScriptInfo = trimmed.equals("[Script Info]", ignoreCase = true)
                    inEvents = trimmed.equals("[Events]", ignoreCase = true)
                } else if (inScriptInfo && trimmed.contains(':')) {
                    val colon = trimmed.indexOf(':')
                    val key = trimmed.substring(0, colon).trim()
                    val value = trimmed.substring(colon + 1).trim()
                    if (key.equals("PlayResX", ignoreCase = true)) {
                        value.toFloatOrNull()?.takeIf { it > 0f }?.let { playResX = it }
                    } else if (key.equals("PlayResY", ignoreCase = true)) {
                        value.toFloatOrNull()?.takeIf { it > 0f }?.let { playResY = it }
                    }
                } else if (inEvents && line.startsWith(FORMAT_PREFIX)) {
                    textColIdx = parseTextColumnIndex(line)
                } else if (line.startsWith(DIALOGUE_PREFIX) && textColIdx >= 0) {
                    val sanitized = sanitizeDialogueLine(line, textColIdx, playResX, playResY)
                    if (sanitized !== line) {
                        changed = true
                        emitLine = sanitized
                    }
                }

                if (emitLine != null) {
                    out.append(emitLine)
                    if (hasLineBreak) out.append('\n')
                }

                if (!hasLineBreak) break
                lineStart = nextLineStart
            }

            return if (changed) out.toString() else null
        }

        internal fun sanitizeDialogueLine(
            line: String,
            textColumnIndex: Int,
            playResX: Float,
            playResY: Float,
        ): String? {
            val textStart = findColumnStart(line, DIALOGUE_PREFIX.length, textColumnIndex)
            if (textStart < 0) return line
            val dialogueText = line.substring(textStart)
            if ('{' !in dialogueText) return line

            val sanitizedText = sanitizeAssDialogueText(dialogueText, playResX, playResY)
                ?: return null
            if (sanitizedText === dialogueText) return line
            return line.substring(0, textStart) + sanitizedText
        }

        /**
         * Strips ASS vector-drawing runs (`\p1`, `\p2`, `\p4`, ... until `\p0`) and drops
         * lines that are statically transparent (`\alpha&HFF&` without channel/style reset or
         * animation), placed far off-screen, or empty of visible text once overrides and drawings
         * are removed.
         */
        internal fun sanitizeAssDialogueText(
            text: String,
            playResX: Float = Float.NaN,
            playResY: Float = Float.NaN,
        ): String? {
            if (isStaticallyTransparent(text)) return null
            if (isFarOffScreen(text, playResX, playResY)) return null

            var drawingScale = 0
            var strippedDrawing = false
            var hasVisibleText = false
            val rebuilt = StringBuilder(text.length)

            var i = 0
            val n = text.length
            while (i < n) {
                val open = text.indexOf('{', i)
                if (open == -1) {
                    if (drawingScale == 0) {
                        rebuilt.append(text, i, n)
                        if (!hasVisibleText && containsVisibleAssText(text, i, n)) {
                            hasVisibleText = true
                        }
                    } else if (i < n) {
                        strippedDrawing = true
                    }
                    break
                }

                if (open > i) {
                    if (drawingScale == 0) {
                        rebuilt.append(text, i, open)
                        if (!hasVisibleText && containsVisibleAssText(text, i, open)) {
                            hasVisibleText = true
                        }
                    } else {
                        strippedDrawing = true
                    }
                }

                val close = text.indexOf('}', open + 1)
                if (close == -1) {
                    if (drawingScale == 0) {
                        rebuilt.append(text, open, n)
                        if (!hasVisibleText && containsVisibleAssText(text, open, n)) {
                            hasVisibleText = true
                        }
                    } else {
                        strippedDrawing = true
                    }
                    break
                }

                val newScale = parseDrawingScaleOverride(text, open + 1, close)
                if (newScale != null) {
                    drawingScale = newScale
                }
                rebuilt.append(text, open, close + 1)
                i = close + 1
            }

            if (!hasVisibleText) return null
            return if (strippedDrawing) rebuilt.toString() else text
        }

        /**
         * Scans top-level ASS tags inside `{start..end}` (skipping anything inside `(...)` such as
         * `\t(...)` or `\clip(...)`) and returns the last `\p<digits>` scale value seen, or `null`.
         */
        private fun parseDrawingScaleOverride(text: String, start: Int, end: Int): Int? {
            var depth = 0
            var result: Int? = null
            var i = start
            while (i < end) {
                val ch = text[i]
                when (ch) {
                    '(' -> {
                        depth++
                        i++
                    }
                    ')' -> {
                        if (depth > 0) depth--
                        i++
                    }
                    '\\' -> {
                        if (depth == 0 && i + 2 < end && (text[i + 1] == 'p' || text[i + 1] == 'P')) {
                            val dStart = i + 2
                            if (text[dStart] in '0'..'9') {
                                var dEnd = dStart
                                while (dEnd < end && text[dEnd] in '0'..'9') dEnd++
                                if (dEnd == end || !text[dEnd].isLetter()) {
                                    result = text.substring(dStart, dEnd).toIntOrNull() ?: 0
                                    i = dEnd
                                    continue
                                }
                            }
                        }
                        i++
                    }
                    else -> i++
                }
            }
            return result
        }

        private fun isStaticallyTransparent(text: String): Boolean {
            if (!text.contains("\\alpha", ignoreCase = true)) return false
            if (TRANSFORM_RE.containsMatchIn(text) ||
                FADE_COMPLEX_RE.containsMatchIn(text) ||
                CHANNEL_ALPHA_OR_RESET_RE.containsMatchIn(text)
            ) {
                return false
            }

            var allVisibleRunsTransparent = true
            var sawAnyAlphaFF = false
            var currentAlphaTransparent = false

            var i = 0
            val n = text.length
            while (i < n) {
                val open = text.indexOf('{', i)
                val segEnd = if (open == -1) n else open
                if (segEnd > i && containsVisibleAssText(text, i, segEnd)) {
                    if (!currentAlphaTransparent) {
                        allVisibleRunsTransparent = false
                    }
                }
                if (open == -1) break
                val close = text.indexOf('}', open + 1)
                if (close == -1) break

                val alphaState = parseLastAlphaTransparent(text, open + 1, close)
                if (alphaState != null) {
                    currentAlphaTransparent = alphaState
                    if (alphaState) sawAnyAlphaFF = true
                }
                i = close + 1
            }

            return sawAnyAlphaFF && allVisibleRunsTransparent
        }

        /**
         * Returns `true` if the last top-level `\alpha` tag sets `0xFF` (fully transparent),
         * `false` if it sets a visible value OR is a bare `\alpha` style-default reset, or `null`
         * if no `\alpha` tag appears in this override block.
         */
        private fun parseLastAlphaTransparent(text: String, start: Int, end: Int): Boolean? {
            var depth = 0
            var result: Boolean? = null
            var i = start
            while (i < end) {
                val ch = text[i]
                when (ch) {
                    '(' -> {
                        depth++
                        i++
                    }
                    ')' -> {
                        if (depth > 0) depth--
                        i++
                    }
                    '\\' -> {
                        if (depth == 0 && text.regionMatches(i + 1, "alpha", 0, 5, ignoreCase = true)) {
                            var p = i + 6
                            while (p < end && text[p] == ' ') p++
                            if (p < end && text[p] == '&') p++
                            if (p < end && (text[p] == 'H' || text[p] == 'h')) p++
                            val hexStart = p
                            while (p < end && isHexDigit(text[p])) p++
                            if (p > hexStart) {
                                val alphaVal = text.substring(hexStart, p).toIntOrNull(16)
                                if (alphaVal != null) {
                                    result = (alphaVal and 0xFF) == 0xFF
                                }
                                i = p
                                continue
                            } else {
                                // Bare `\alpha` resets alpha to the style default (visible).
                                result = false
                                i = i + 6
                                continue
                            }
                        }
                        i++
                    }
                    else -> i++
                }
            }
            return result
        }

        private fun isFarOffScreen(text: String, playResX: Float, playResY: Float): Boolean {
            if (!playResX.isFinite() || !playResY.isFinite() || playResX <= 0f || playResY <= 0f) return false
            if (MOVE_RE.containsMatchIn(text)) return false

            // ASS honors the first `\pos(x, y)` on a line; scan top-level tags outside `(...)`.
            var firstX = Float.NaN
            var firstY = Float.NaN
            var i = 0
            val n = text.length
            while (i < n && !firstX.isFinite()) {
                val open = text.indexOf('{', i)
                if (open == -1) break
                val close = text.indexOf('}', open + 1)
                if (close == -1) break
                val topLevel = stripParenthesizedTopLevelArgs(text, open + 1, close)
                val m = POS_RE.find(topLevel)
                if (m != null) {
                    val x = m.groupValues[1].toFloatOrNull()
                    val y = m.groupValues[2].toFloatOrNull()
                    if (x != null && y != null) {
                        firstX = x
                        firstY = y
                    }
                }
                i = close + 1
            }
            if (!firstX.isFinite() || !firstY.isFinite()) return false

            val normX = firstX / playResX
            val normY = firstY / playResY
            return normX < -OFF_SCREEN_MARGIN_FRACTION ||
                normX > 1f + OFF_SCREEN_MARGIN_FRACTION ||
                normY < -OFF_SCREEN_MARGIN_FRACTION ||
                normY > 1f + OFF_SCREEN_MARGIN_FRACTION
        }

        /** Keeps `\pos(...)` intact while blanking nested tag blocks inside `\t(...)` so nested tags don't match. */
        private fun stripParenthesizedTopLevelArgs(text: String, start: Int, end: Int): String {
            if (!text.regionMatches(start, "", 0, 0) && text.indexOf("\\t(", start, ignoreCase = true).let { it == -1 || it >= end }) {
                return text.substring(start, end)
            }
            val sb = StringBuilder(end - start)
            var i = start
            while (i < end) {
                if (text.regionMatches(i, "\\t(", 0, 3, ignoreCase = true)) {
                    var depth = 1
                    i += 3
                    while (i < end && depth > 0) {
                        if (text[i] == '(') depth++ else if (text[i] == ')') depth--
                        i++
                    }
                } else {
                    sb.append(text[i])
                    i++
                }
            }
            return sb.toString()
        }

        private fun containsVisibleAssText(text: String, start: Int, end: Int): Boolean {
            var i = start
            while (i < end) {
                val ch = text[i]
                if (ch == '\\' && i + 1 < end) {
                    val next = text[i + 1]
                    if (next == 'N' || next == 'n' || next == 'h') {
                        i += 2
                        continue
                    }
                }
                if (ch != ' ' && ch != '\t' && ch != '\u00A0' && ch != '\r' && ch != '\n') {
                    return true
                }
                i++
            }
            return false
        }

        private fun isHexDigit(ch: Char): Boolean =
            ch in '0'..'9' || ch in 'a'..'f' || ch in 'A'..'F'

        private fun parseTextColumnIndex(formatLine: String): Int {
            if (!formatLine.startsWith(FORMAT_PREFIX)) return -1
            val body = formatLine.substring(FORMAT_PREFIX.length)
            val cols = body.split(',')
            for (idx in cols.indices) {
                if (cols[idx].trim().equals("Text", ignoreCase = true)) {
                    return idx
                }
            }
            return -1
        }

        private fun parsePlayRes(header: String): Pair<Float, Float> {
            var x = Float.NaN
            var y = Float.NaN
            var inScriptInfo = false
            for (rawLine in header.lineSequence()) {
                val trimmed = rawLine.trim()
                if (trimmed.startsWith('[') && trimmed.endsWith(']')) {
                    inScriptInfo = trimmed.equals("[Script Info]", ignoreCase = true)
                    continue
                }
                if (!inScriptInfo) continue
                val colon = trimmed.indexOf(':')
                if (colon <= 0) continue
                val key = trimmed.substring(0, colon).trim()
                val value = trimmed.substring(colon + 1).trim()
                if (key.equals("PlayResX", ignoreCase = true)) {
                    value.toFloatOrNull()?.takeIf { it > 0f }?.let { x = it }
                } else if (key.equals("PlayResY", ignoreCase = true)) {
                    value.toFloatOrNull()?.takeIf { it > 0f }?.let { y = it }
                }
            }
            return x to y
        }

        private fun findColumnStart(line: String, startOffset: Int, targetColumn: Int): Int {
            if (targetColumn == 0) return startOffset
            var commas = 0
            for (i in startOffset until line.length) {
                if (line[i] == ',') {
                    commas++
                    if (commas == targetColumn) return i + 1
                }
            }
            return -1
        }

        private fun containsByte(data: ByteArray, offset: Int, length: Int, target: Byte): Boolean {
            val end = offset + length
            for (i in offset until end) {
                if (data[i] == target) return true
            }
            return false
        }

        internal fun detectCharsetAndBom(data: ByteArray, offset: Int, length: Int): Pair<Charset, Int> {
            if (length >= 3 &&
                data[offset] == 0xEF.toByte() &&
                data[offset + 1] == 0xBB.toByte() &&
                data[offset + 2] == 0xBF.toByte()
            ) {
                return StandardCharsets.UTF_8 to 3
            }
            if (length >= 2) {
                val b0 = data[offset]
                val b1 = data[offset + 1]
                if (b0 == 0xFE.toByte() && b1 == 0xFF.toByte()) {
                    return StandardCharsets.UTF_16BE to 2
                }
                if (b0 == 0xFF.toByte() && b1 == 0xFE.toByte()) {
                    return StandardCharsets.UTF_16LE to 2
                }
            }
            return StandardCharsets.UTF_8 to 0
        }
    }
}
