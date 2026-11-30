@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.util.Consumer
import androidx.media3.extractor.text.CuesWithTiming
import androidx.media3.extractor.text.DefaultSubtitleParserFactory
import androidx.media3.extractor.text.SubtitleParser
import androidx.media3.extractor.text.ssa.SsaParser
import java.nio.charset.Charset
import java.nio.charset.StandardCharsets

/**
 * Wraps Media3's [DefaultSubtitleParserFactory] to sanitize ASS/SSA (`text/x-ssa`) streams during
 * extraction before stock [SsaParser] strips override braces `{...}`:
 *
 * - Strips ASS vector drawing payloads (`\p1`, `\p2`, `\p4`, ... until `\p0`), which stock
 *   [SsaParser] otherwise emits as raw coordinate strings (`m 0 0 l 1920 0 ...`) filling the screen.
 * - Drops statically invisible lines (`\alpha&HFF&` with no channel override, style reset, or animation).
 * - Drops far off-screen `\pos(x, y)` staging lines that would otherwise be clamped onto the viewport.
 */
class VelvetSubtitleParserFactory(
    private val delegate: SubtitleParser.Factory = DefaultSubtitleParserFactory(),
) : SubtitleParser.Factory {
    override fun supportsFormat(format: Format): Boolean = delegate.supportsFormat(format)

    override fun getCueReplacementBehavior(format: Format): Int = delegate.getCueReplacementBehavior(format)

    override fun create(format: Format): SubtitleParser {
        if (format.sampleMimeType == MimeTypes.TEXT_SSA) {
            return VelvetSsaParser(format.initializationData)
        }
        return delegate.create(format)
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

        private fun detectCharsetAndBom(data: ByteArray, offset: Int, length: Int): Pair<Charset, Int> {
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
