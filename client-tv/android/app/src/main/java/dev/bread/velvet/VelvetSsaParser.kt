@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import android.util.Log
import androidx.media3.common.C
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
 * Wraps Media3's [DefaultSubtitleParserFactory] to:
 *
 * 1. Sanitize ASS/SSA (`text/x-ssa`) streams during extraction before stock [SsaParser] runs:
 *    - Drops zero/negative-duration or malformed-timing `Dialogue:` lines (preventing Media3
 *      1.4.1's `SsaParser.parse` `IllegalStateException` on `Start == End` / `< 10 ms` MKV
 *      samples and missing-hour / overflowing timecodes).
 *    - Strips ASS vector drawing payloads (`\p1`, `\p2`, `\p4`, ... until `\p0`), which stock
 *      [SsaParser] otherwise emits as raw coordinate strings (`m 0 0 l 1920 0 ...`) filling the screen.
 *    - Drops statically invisible lines (`\alpha&HFF&` with no channel override, style reset, or animation).
 *    - Drops far off-screen `\pos(x, y)` staging lines that would otherwise be clamped onto the viewport.
 * 2. Contain `RuntimeException`s from parser construction and sample parsing across every
 *    supported format (ASS, WebVTT, SubRip, PGS, external sidecars) so a malformed subtitle packet
 *    in any muxed or sidecar track can never abort video extraction or playback.
 */
class VelvetSubtitleParserFactory(
    private val delegate: SubtitleParser.Factory = DefaultSubtitleParserFactory(),
) : SubtitleParser.Factory {
    override fun supportsFormat(format: Format): Boolean = delegate.supportsFormat(format)

    override fun getCueReplacementBehavior(format: Format): Int =
        try {
            delegate.getCueReplacementBehavior(format)
        } catch (_: RuntimeException) {
            Format.CUE_REPLACEMENT_BEHAVIOR_REPLACE
        }

    override fun create(format: Format): SubtitleParser {
        val advertisedBehavior = getCueReplacementBehavior(format)
        val mime = format.sampleMimeType ?: "unknown"
        val creator: () -> SubtitleParser = if (format.sampleMimeType == MimeTypes.TEXT_SSA) {
            { VelvetSsaParser(format.initializationData) }
        } else {
            { delegate.create(format) }
        }
        val initial = try {
            creator()
        } catch (e: RuntimeException) {
            VelvetSubtitleDiagnostics.recordFailure(mime, phase = "create", error = e, count = 1)
            return NoOpSubtitleParser(advertisedBehavior)
        }
        return ResilientSubtitleParser(
            mimeType = mime,
            cueReplacementBehavior = initial.cueReplacementBehavior,
            initialDelegate = initial,
            recreateDelegate = creator,
        )
    }
}

internal object VelvetSubtitleDiagnostics {
    private const val TAG = "VelvetSubtitleParser"

    internal fun shouldLogCount(count: Int): Boolean =
        count == 1 || count == 2 || count == 5 || count == 10 || count == 50 || (count >= 100 && count % 100 == 0)

    internal fun recordFailure(mimeType: String, phase: String, error: RuntimeException, count: Int) {
        if (!shouldLogCount(count)) return
        val exc = error.javaClass.simpleName.ifEmpty { "RuntimeException" }
        Log.w(TAG, "Suppressed subtitle parser failure phase=$phase mime=$mimeType exception=$exc count=$count")
        VelvetStateLog.emit(
            "subtitle_parse_suppressed",
            "phase" to phase,
            "mime_type" to mimeType,
            "exception" to exc,
            "count" to count,
        )
    }
}

internal class NoOpSubtitleParser(
    private val replacementBehavior: Int,
) : SubtitleParser {
    override fun getCueReplacementBehavior(): Int = replacementBehavior

    override fun parse(
        data: ByteArray,
        offset: Int,
        length: Int,
        outputOptions: SubtitleParser.OutputOptions,
        output: Consumer<CuesWithTiming>,
    ) = Unit

    override fun reset() = Unit
}

/**
 * Isolates a per-track [SubtitleParser] from killing MKV/sidecar extraction on malformed samples:
 *
 * - Stages emitted [CuesWithTiming] inside `try`, discarding partial output on throw and
 *   forwarding to the real [Consumer] *outside* the `try` so downstream track-output failures
 *   are never swallowed.
 * - Drops unrenderable cue intervals (`durationUs <= 0`, or unset duration on `MERGE` tracks where
 *   Media3's `MergingCuesResolver` would throw on the playback thread).
 * - Resets/recreates the inner parser after a caught failure so corrupted internal state cannot
 *   poison subsequent samples.
 */
internal class ResilientSubtitleParser(
    private val mimeType: String,
    private val cueReplacementBehavior: Int,
    initialDelegate: SubtitleParser,
    private val recreateDelegate: () -> SubtitleParser,
) : SubtitleParser {
    private var inner: SubtitleParser? = initialDelegate
    private var failureCount = 0

    override fun getCueReplacementBehavior(): Int = cueReplacementBehavior

    override fun reset() {
        val current = inner ?: return
        try {
            current.reset()
        } catch (e: RuntimeException) {
            recoverAfterFailure("reset", e)
        }
    }

    override fun parse(
        data: ByteArray,
        offset: Int,
        length: Int,
        outputOptions: SubtitleParser.OutputOptions,
        output: Consumer<CuesWithTiming>,
    ) {
        if (length <= 0 || offset < 0 || length > data.size - offset) return
        val current = inner ?: return
        val staged = ArrayList<CuesWithTiming>(2)
        try {
            current.parse(data, offset, length, outputOptions) { cues ->
                if (isRenderableCueGroup(cues, cueReplacementBehavior)) {
                    staged.add(cues)
                }
            }
        } catch (e: RuntimeException) {
            recoverAfterFailure("parse", e)
            return
        }
        for (i in 0 until staged.size) {
            output.accept(staged[i])
        }
    }

    private fun recoverAfterFailure(phase: String, error: RuntimeException) {
        failureCount++
        VelvetSubtitleDiagnostics.recordFailure(mimeType, phase, error, failureCount)
        val current = inner
        val resetOk = if (current != null) {
            try {
                current.reset()
                true
            } catch (_: RuntimeException) {
                false
            }
        } else {
            false
        }
        inner = try {
            recreateDelegate()
        } catch (_: RuntimeException) {
            if (resetOk) current else null
        }
    }

    internal companion object {
        internal fun isRenderableCueGroup(cues: CuesWithTiming, replacementBehavior: Int): Boolean {
            val dur = cues.durationUs
            if (dur != C.TIME_UNSET && dur <= 0L) return false
            if (replacementBehavior == Format.CUE_REPLACEMENT_BEHAVIOR_MERGE && dur == C.TIME_UNSET) {
                return false
            }
            return true
        }
    }
}

class VelvetSsaParser(
    initializationData: List<ByteArray>? = null,
) : SubtitleParser {
    internal data class DialogueFormat(
        val startIndex: Int,
        val endIndex: Int,
        val textIndex: Int,
        val columnCount: Int,
    )

    private val delegate: SsaParser
    private val haveInitializationData: Boolean
    private val initFormat: DialogueFormat?
    private val initPlayResX: Float
    private val initPlayResY: Float

    init {
        val normalizedInit = normalizeInitializationData(initializationData)
        delegate = SsaParser(normalizedInit)
        if (!normalizedInit.isNullOrEmpty()) {
            haveInitializationData = true
            val formatLine = String(normalizedInit[0], StandardCharsets.UTF_8)
            initFormat = parseDialogueFormat(formatLine)
            val header = if (normalizedInit.size >= 2) {
                String(normalizedInit[1], StandardCharsets.UTF_8)
            } else {
                ""
            }
            val res = parsePlayRes(header)
            initPlayResX = res.first
            initPlayResY = res.second
        } else {
            haveInitializationData = false
            initFormat = null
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
        if (length <= 0 || offset < 0 || length > data.size - offset) return

        // Zero-allocation fast path for MKV-embedded single-line UTF-8 dialogue samples with no
        // `{...}` override blocks: validate Start/End directly on the byte slice first so
        // zero/negative-duration or malformed lines are dropped before touching stock SsaParser.
        val fmt = initFormat
        if (haveInitializationData && fmt != null && !containsByte(data, offset, length, '{'.code.toByte())) {
            when (classifyFastPathMkvDialogue(data, offset, length, fmt)) {
                FastPathResult.VALID_PASS_THROUGH -> {
                    delegate.parse(data, offset, length, outputOptions, output)
                    return
                }
                FastPathResult.DROP -> return
                FastPathResult.FALLBACK_TO_SCANNER -> Unit
            }
        }

        val (charset, bomBytes) = detectCharsetAndBom(data, offset, length)
        val raw = String(data, offset + bomBytes, length - bomBytes, charset)
        val sanitized = sanitizeAssPayload(
            raw = raw,
            initialFormat = initFormat,
            initialPlayResX = initPlayResX,
            initialPlayResY = initPlayResY,
            headerFromInitData = haveInitializationData,
        )

        if (sanitized == null) {
            delegate.parse(data, offset, length, outputOptions, output)
            return
        }
        if (haveInitializationData && sanitized.isBlank()) return
        val bytes = sanitized.toByteArray(StandardCharsets.UTF_8)
        delegate.parse(bytes, 0, bytes.size, outputOptions, output)
    }

    private enum class FastPathResult { VALID_PASS_THROUGH, DROP, FALLBACK_TO_SCANNER }

    internal companion object {
        private const val DIALOGUE_PREFIX = "Dialogue:"
        private const val FORMAT_PREFIX = "Format:"
        private val DIALOGUE_PREFIX_BYTES = DIALOGUE_PREFIX.toByteArray(StandardCharsets.US_ASCII)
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
         * Media3's `SsaParser(initializationData)` indexes `initializationData.get(1)` whenever
         * the list is non-empty. Pad a 1-element list with an empty header array so construction
         * succeeds cleanly when only the format line was supplied.
         */
        internal fun normalizeInitializationData(initializationData: List<ByteArray>?): List<ByteArray>? {
            if (initializationData == null || initializationData.isEmpty()) return initializationData
            return if (initializationData.size == 1) {
                listOf(initializationData[0], ByteArray(0))
            } else {
                initializationData
            }
        }

        /**
         * Validates a single-line UTF-8 MKV `Dialogue:` byte slice without allocating a String.
         * Falls back to the full scanner if BOMs, multi-line payloads, or non-`Dialogue:` lines appear.
         */
        private fun classifyFastPathMkvDialogue(
            data: ByteArray,
            offset: Int,
            length: Int,
            format: DialogueFormat,
        ): FastPathResult {
            val end = offset + length
            // Fall back on BOMs (UTF-8 / UTF-16) or multi-line payloads.
            if (length >= 2) {
                val b0 = data[offset]
                val b1 = data[offset + 1]
                if ((b0 == 0xFE.toByte() && b1 == 0xFF.toByte()) ||
                    (b0 == 0xFF.toByte() && b1 == 0xFE.toByte()) ||
                    (length >= 3 && b0 == 0xEF.toByte() && b1 == 0xBB.toByte() && data[offset + 2] == 0xBF.toByte())
                ) {
                    return FastPathResult.FALLBACK_TO_SCANNER
                }
            }
            for (i in offset until end) {
                val b = data[i]
                if (b == '\n'.code.toByte() || b == '\r'.code.toByte()) {
                    return FastPathResult.FALLBACK_TO_SCANNER
                }
            }
            if (length < DIALOGUE_PREFIX_BYTES.size) return FastPathResult.FALLBACK_TO_SCANNER
            for (i in DIALOGUE_PREFIX_BYTES.indices) {
                if (data[offset + i] != DIALOGUE_PREFIX_BYTES[i]) {
                    return FastPathResult.FALLBACK_TO_SCANNER
                }
            }

            // Locate start/end columns with the same bounded comma split as SsaParser (limit = columnCount).
            val bodyStart = offset + DIALOGUE_PREFIX_BYTES.size
            var col = 0
            var colStart = bodyStart
            var startColBegin = -1
            var startColEnd = -1
            var endColBegin = -1
            var endColEnd = -1

            var i = bodyStart
            while (i < end && col < format.columnCount - 1) {
                if (data[i] == ','.code.toByte()) {
                    if (col == format.startIndex) {
                        startColBegin = colStart
                        startColEnd = i
                    } else if (col == format.endIndex) {
                        endColBegin = colStart
                        endColEnd = i
                    }
                    col++
                    colStart = i + 1
                }
                i++
            }
            // Final column runs to `end`.
            if (col == format.startIndex) {
                startColBegin = colStart
                startColEnd = end
            } else if (col == format.endIndex) {
                endColBegin = colStart
                endColEnd = end
            }
            val totalCols = col + 1
            if (totalCols < format.columnCount || startColBegin < 0 || endColBegin < 0) {
                return FastPathResult.DROP
            }

            val startUs = parseAssTimecodeUsFromAsciiBytes(data, startColBegin, startColEnd)
                ?: return FastPathResult.DROP
            val endUs = parseAssTimecodeUsFromAsciiBytes(data, endColBegin, endColEnd)
                ?: return FastPathResult.DROP
            return if (endUs > startUs) FastPathResult.VALID_PASS_THROUGH else FastPathResult.DROP
        }

        /**
         * Returns a sanitized ASS payload if any `Dialogue:` line was modified or dropped,
         * or `null` if the payload is unchanged (allowing callers to reuse the original byte array).
         * Handles LF, CRLF, and standalone CR line endings (matching Media3's `ParsableByteArray.readLine`).
         */
        internal fun sanitizeAssPayload(
            raw: String,
            initialFormat: DialogueFormat? = null,
            initialPlayResX: Float = Float.NaN,
            initialPlayResY: Float = Float.NaN,
            headerFromInitData: Boolean = false,
        ): String? {
            var format = initialFormat
            var playResX = initialPlayResX
            var playResY = initialPlayResY
            var inScriptInfo = false
            // Match stock SsaParser: once `[Events]` is reached (or when init data provided it),
            // SsaParser scans every remaining line to EOF for `Format:` / `Dialogue:`, even if
            // another `[Section]` marker appears later.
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

                if (!inEvents && trimmed.startsWith('[') && trimmed.endsWith(']')) {
                    inScriptInfo = trimmed.equals("[Script Info]", ignoreCase = true)
                    if (trimmed.equals("[Events]", ignoreCase = true)) {
                        inEvents = true
                    }
                } else if (inScriptInfo && !inEvents && trimmed.contains(':')) {
                    val colon = trimmed.indexOf(':')
                    val key = trimmed.substring(0, colon).trim()
                    val value = trimmed.substring(colon + 1).trim()
                    if (key.equals("PlayResX", ignoreCase = true)) {
                        value.toFloatOrNull()?.takeIf { it > 0f }?.let { playResX = it }
                    } else if (key.equals("PlayResY", ignoreCase = true)) {
                        value.toFloatOrNull()?.takeIf { it > 0f }?.let { playResY = it }
                    }
                } else if (inEvents && line.startsWith(FORMAT_PREFIX)) {
                    format = parseDialogueFormat(line)
                } else if (inEvents && line.startsWith(DIALOGUE_PREFIX)) {
                    val currentFormat = format
                    if (currentFormat != null) {
                        val sanitized = sanitizeDialogueLine(line, currentFormat, playResX, playResY)
                        if (sanitized !== line) {
                            changed = true
                            emitLine = sanitized
                        }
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
            format: DialogueFormat,
            playResX: Float,
            playResY: Float,
        ): String? {
            val cols = line.substring(DIALOGUE_PREFIX.length).split(",", limit = format.columnCount)
            if (cols.size < format.columnCount) return null

            val startUs = parseAssTimecodeUs(cols[format.startIndex]) ?: return null
            val endUs = parseAssTimecodeUs(cols[format.endIndex]) ?: return null
            if (endUs <= startUs) return null

            val textStart = findColumnStart(line, DIALOGUE_PREFIX.length, format.textIndex)
            if (textStart < 0) return null
            val dialogueText = line.substring(textStart)
            if ('{' !in dialogueText) return line

            val sanitizedText = sanitizeAssDialogueText(dialogueText, playResX, playResY)
                ?: return null
            if (sanitizedText === dialogueText) return line
            return line.substring(0, textStart) + sanitizedText
        }

        /**
         * Parses an ASS timecode (`H:MM:SS:cc` or `H:MM:SS.cc`) using Media3's exact centisecond
         * scaling (`group4 * 10_000`) while guarding against Media3 1.4.1 crashes:
         * - Requires an explicit hours component (prevents `Long.parseLong(null)`).
         * - Uses overflow-checked arithmetic and rejects negative or [C.TIME_UNSET] results.
         * Returns `null` for any invalid or overflowing timecode.
         */
        internal fun parseAssTimecodeUs(raw: String): Long? {
            var start = 0
            var end = raw.length
            while (start < end && raw[start] <= ' ') start++
            while (end > start && raw[end - 1] <= ' ') end--
            return parseAssTimecodeUsRange(raw, start, end)
        }

        private fun parseAssTimecodeUsFromAsciiBytes(data: ByteArray, rawStart: Int, rawEnd: Int): Long? {
            var start = rawStart
            var end = rawEnd
            while (start < end && (data[start].toInt() and 0xFF) <= ' '.code) start++
            while (end > start && (data[end - 1].toInt() and 0xFF) <= ' '.code) end--
            if (start >= end) return null
            return parseAssTimecodeUsImpl(end - start) { idx -> (data[start + idx].toInt() and 0xFF).toChar() }
        }

        private fun parseAssTimecodeUsRange(s: String, start: Int, end: Int): Long? {
            if (start >= end) return null
            return parseAssTimecodeUsImpl(end - start) { idx -> s[start + idx] }
        }

        private inline fun parseAssTimecodeUsImpl(len: Int, charAt: (Int) -> Char): Long? {
            var i = 0
            // Group 1: hours (1..9 digits) followed by ':'
            val hStart = i
            var hours = 0L
            while (i < len && charAt(i) in '0'..'9') {
                if (i - hStart >= 9) return null
                hours = hours * 10L + (charAt(i) - '0')
                i++
            }
            if (i == hStart || i >= len || charAt(i) != ':') return null
            i++ // skip ':'

            // Group 2: minutes (exactly 2 digits, matching Media3's (\d\d)) followed by ':'
            if (i + 2 >= len) return null
            val m0 = charAt(i)
            val m1 = charAt(i + 1)
            if (m0 !in '0'..'9' || m1 !in '0'..'9' || charAt(i + 2) != ':') return null
            val minutes = (m0 - '0') * 10L + (m1 - '0')
            i += 3

            // Group 3: seconds (exactly 2 digits) followed by ':' or '.'
            if (i + 2 >= len) return null
            val s0 = charAt(i)
            val s1 = charAt(i + 1)
            val sep = charAt(i + 2)
            if (s0 !in '0'..'9' || s1 !in '0'..'9' || (sep != ':' && sep != '.')) return null
            val seconds = (s0 - '0') * 10L + (s1 - '0')
            i += 3

            // Group 4: centiseconds (1..9 digits, matching Media3's (\d+) * 10_000) to end
            val cStart = i
            var centis = 0L
            while (i < len && charAt(i) in '0'..'9') {
                if (i - cStart >= 9) return null
                centis = centis * 10L + (charAt(i) - '0')
                i++
            }
            if (i == cStart || i != len) return null

            return try {
                var us = Math.multiplyExact(hours, 3_600_000_000L)
                us = Math.addExact(us, Math.multiplyExact(minutes, 60_000_000L))
                us = Math.addExact(us, Math.multiplyExact(seconds, 1_000_000L))
                us = Math.addExact(us, Math.multiplyExact(centis, 10_000L))
                if (us < 0L || us == C.TIME_UNSET) null else us
            } catch (_: ArithmeticException) {
                null
            }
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
            if (text.indexOf("\\t(", start, ignoreCase = true).let { it == -1 || it >= end }) {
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

        internal fun parseDialogueFormat(formatLine: String): DialogueFormat? {
            if (!formatLine.startsWith(FORMAT_PREFIX)) return null
            val body = formatLine.substring(FORMAT_PREFIX.length)
            val cols = body.split(',')
            var startIdx = -1
            var endIdx = -1
            var textIdx = -1
            for (idx in cols.indices) {
                when (cols[idx].trim().lowercase()) {
                    "start" -> startIdx = idx
                    "end" -> endIdx = idx
                    "text" -> textIdx = idx
                }
            }
            if (startIdx < 0 || endIdx < 0 || textIdx < 0) return null
            return DialogueFormat(
                startIndex = startIdx,
                endIndex = endIdx,
                textIndex = textIdx,
                columnCount = cols.size,
            )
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
