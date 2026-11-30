@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.text.Cue
import androidx.media3.common.util.Consumer
import androidx.media3.extractor.DefaultExtractorInput
import androidx.media3.extractor.ExtractorOutput
import androidx.media3.extractor.PositionHolder
import androidx.media3.extractor.SeekMap
import androidx.media3.extractor.TrackOutput
import androidx.media3.extractor.mkv.MatroskaExtractor
import androidx.media3.extractor.text.CueDecoder
import androidx.media3.extractor.text.CuesWithTiming
import androidx.media3.extractor.text.DefaultSubtitleParserFactory
import androidx.media3.extractor.text.SubtitleParser
import androidx.media3.common.util.ParsableByteArray
import androidx.media3.datasource.ByteArrayDataSource
import androidx.media3.datasource.DataSpec
import android.net.Uri
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertThrows
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.io.ByteArrayOutputStream
import java.nio.charset.StandardCharsets

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class VelvetSsaParserTest {

    private fun parseStandalone(ass: String): List<CuesWithTiming> {
        val factory = VelvetSubtitleParserFactory()
        val format = Format.Builder().setSampleMimeType(MimeTypes.TEXT_SSA).build()
        val parser = factory.create(format)
        val bytes = ass.toByteArray(StandardCharsets.UTF_8)
        val out = ArrayList<CuesWithTiming>()
        parser.parse(bytes, 0, bytes.size, SubtitleParser.OutputOptions.allCues()) { out += it }
        return out
    }

    private fun parseMkvSamples(header: String, samples: List<String>): List<CuesWithTiming> {
        val formatLine = "Format: Start, End, ReadOrder, Layer, Style, Name, MarginL, MarginR, MarginV, Effect, Text"
        val initData = listOf(
            formatLine.toByteArray(StandardCharsets.UTF_8),
            header.toByteArray(StandardCharsets.UTF_8),
        )
        val factory = VelvetSubtitleParserFactory()
        val format = Format.Builder()
            .setSampleMimeType(MimeTypes.TEXT_SSA)
            .setInitializationData(initData)
            .build()
        val parser = factory.create(format)
        val out = ArrayList<CuesWithTiming>()
        for (sample in samples) {
            val bytes = sample.toByteArray(StandardCharsets.UTF_8)
            parser.parse(bytes, 0, bytes.size, SubtitleParser.OutputOptions.allCues()) { out += it }
        }
        return out
    }

    @Test
    fun stripsAssVectorDrawingLinesWhileKeepingNormalDialogueAndSigns() {
        val ass = """
            [Script Info]
            ScriptType: v4.00+
            PlayResX: 1920
            PlayResY: 1080

            [V4+ Styles]
            Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
            Style: Default,Arial,60,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1
            Style: Sign,Arial,50,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,5,10,10,10,1

            [Events]
            Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
            Dialogue: 0,0:00:01.00,0:00:04.00,Sign,,0,0,0,,{\an7\pos(0,0)\p1\c&H000000&\bord0}m 0 0 l 1920 0 1920 1080 0 1080
            Dialogue: 0,0:00:01.00,0:00:04.00,Sign,,0,0,0,,{\pos(960,540)\p4\pbo-5\clip(m 0 0 l 100 0 100 100)}m -100 -50 b -80 -90 80 -90 100 -50 l 100 50{\p0}
            Dialogue: 1,0:00:01.00,0:00:04.00,Sign,,0,0,0,,{\an5\pos(960,540)\fsp2\pbo0}Tokyo Jujutsu High
            Dialogue: 0,0:00:05.00,0:00:07.00,Default,,0,0,0,,{\p0\i1}Let's go, Itadori!
            Dialogue: 0,0:00:08.00,0:00:10.00,Sign,,0,0,0,,{\p1}m 0 0 l 12 0 12 12 0 12{\p0} Chapter 1
        """.trimIndent()

        val groups = parseStandalone(ass)
        val allTexts = groups.flatMap { g -> g.cues.mapNotNull { it.text?.toString()?.trim() } }
        assertEquals(
            listOf("Tokyo Jujutsu High", "Let's go, Itadori!", "Chapter 1"),
            allTexts,
        )
    }

    @Test
    fun stripsVectorDrawingsInMkvEmbeddedSsaSamplesAndKeepsFastPathDialogue() {
        val header = """
            [Script Info]
            PlayResX: 1920
            PlayResY: 1080

            [V4+ Styles]
            Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
            Style: Default,Arial,60,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1
        """.trimIndent()

        val samples = listOf(
            // Pure vector mask box (typical anime sign redraw)
            "Dialogue: 0:00:00:00,0:00:03:00,1,0,Default,,0,0,0,,{\\an7\\pos(120,200)\\p1}m 0 0 l 400 0 400 80 0 80",
            // Complex bezier OP particle shape
            "Dialogue: 0:00:00:00,0:00:02:00,2,0,Default,,0,0,0,,{\\p2}m 0 0 b 10 20 30 40 50 60 l 70 80 90 100 c",
            // Fast-path plain dialogue with no `{...}` blocks
            "Dialogue: 0:00:00:00,0:00:03:00,3,0,Default,,0,0,0,,Domain Expansion: Malevolent Shrine.",
            // Positioned real sign (must not be tripped by `\pos`)
            "Dialogue: 0:00:00:00,0:00:03:00,4,1,Default,,0,0,0,,{\\an5\\pos(960,400)}Shibuya Station",
        )

        val groups = parseMkvSamples(header, samples)
        val texts = groups.flatMap { g -> g.cues.mapNotNull { it.text?.toString() } }
        assertEquals(
            listOf("Domain Expansion: Malevolent Shrine.", "Shibuya Station"),
            texts,
        )
    }

    @Test
    fun dropsStaticInvisibleAndFarOffScreenLinesButKeepsAnimatedFadesAndInFrameSigns() {
        val header = """
            [Script Info]
            PlayResX: 1920
            PlayResY: 1080
        """.trimIndent()

        val samples = listOf(
            // Statically fully transparent spacer
            "Dialogue: 0:00:00:00,0:00:02:00,1,0,Default,,0,0,0,,{\\alpha&HFF&}Invisible anchor",
            // Animated fade-in via \t(...) MUST be kept
            "Dialogue: 0:00:00:00,0:00:02:00,2,0,Default,,0,0,0,,{\\alpha&HFF&\\t(0,300,\\alpha&H00&)}Fades In",
            // Complex \fade(...) overrides \alpha MUST be kept
            "Dialogue: 0:00:00:00,0:00:02:00,3,0,Default,,0,0,0,,{\\alpha&HFF&\\fade(255,0,255,0,300,1700,2000)}Complex Fade",
            // Far off-screen staging cue (> 50% outside PlayRes) must be dropped
            "Dialogue: 0:00:00:00,0:00:02:00,4,0,Default,,0,0,0,,{\\pos(-1200,540)}Offscreen Left",
            "Dialogue: 0:00:00:00,0:00:02:00,5,0,Default,,0,0,0,,{\\pos(3200,540)}Offscreen Right",
            // Near-edge sign must be kept
            "Dialogue: 0:00:00:00,0:00:02:00,6,0,Default,,0,0,0,,{\\pos(60,540)}Edge Sign",
            // \move(...) starting off-screen must be kept
            "Dialogue: 0:00:00:00,0:00:02:00,7,0,Default,,0,0,0,,{\\move(-300,540,960,540)}Slides In",
            // Channel alpha restore, style reset, and bare \alpha reset must be kept
            "Dialogue: 0:00:00:00,0:00:02:00,8,0,Default,,0,0,0,,{\\alpha&HFF&\\1a&H00&}Restored Fill",
            "Dialogue: 0:00:00:00,0:00:02:00,9,0,Default,,0,0,0,,{\\alpha&HFF&\\r}Style Reset",
            "Dialogue: 0:00:00:00,0:00:02:00,10,0,Default,,0,0,0,,{\\alpha&HFF&}hidden{\\alpha}Bare Reset",
            // ASS honors first \pos: in-frame first \pos stays visible even if a second \pos is off-screen
            "Dialogue: 0:00:00:00,0:00:02:00,11,0,Default,,0,0,0,,{\\pos(960,540)\\pos(4000,540)}First Pos Wins",
            "Dialogue: 0:00:00:00,0:00:02:00,12,0,Default,,0,0,0,,{\\pos(4000,540)\\pos(960,540)}First Pos Offscreen",
        )

        val groups = parseMkvSamples(header, samples)
        val texts = groups.flatMap { g -> g.cues.mapNotNull { it.text?.toString() } }
        assertEquals(
            listOf(
                "Fades In",
                "Complex Fade",
                "Edge Sign",
                "Slides In",
                "Restored Fill",
                "Style Reset",
                "hiddenBare Reset",
                "First Pos Wins",
            ),
            texts,
        )
    }

    @Test
    fun handlesCrOnlyAssLineEndingsWhenStrippingDrawings() {
        val assCrOnly = listOf(
            "[Script Info]",
            "PlayResX: 1920",
            "PlayResY: 1080",
            "[Events]",
            "Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text",
            "Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,{\\p1}m 0 0 l 100 0 100 50 0 50",
            "Dialogue: 0,0:00:01.00,0:00:03.00,Default,,0,0,0,,Visible CR line",
        ).joinToString("\r")

        val groups = parseStandalone(assCrOnly)
        val texts = groups.flatMap { g -> g.cues.mapNotNull { it.text?.toString() } }
        assertEquals(listOf("Visible CR line"), texts)
    }

    @Test
    fun endToEndAnimeIntroSceneEliminatesNumbersDuplicatesAndScatteredKaraoke() {
        val ass = """
            [Script Info]
            PlayResX: 1920
            PlayResY: 1080

            [V4+ Styles]
            Format: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding
            Style: Default,Arial,60,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,2,10,10,10,1
            Style: Sign,Arial,54,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,5,10,10,10,1
            Style: OP,Arial,54,&H00FFFFFF,&H000000FF,&H00000000,&H00000000,0,0,0,0,100,100,0,0,1,2,0,8,10,10,10,1

            [Events]
            Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
            Dialogue: 0,0:00:10.00,0:00:14.00,Sign,,0,0,0,,{\an7\pos(600,480)\p1\c&H101010&}m 0 0 l 720 0 720 120 0 120
            Dialogue: 1,0:00:10.00,0:00:14.00,Sign,,0,0,0,,{\an5\pos(963,543)\blur3\c&H000000&}JUJUTSU KAISEN
            Dialogue: 2,0:00:10.00,0:00:14.00,Sign,,0,0,0,,{\an5\pos(960,540)\clip(0,500,1920,520)\c&HFF0000&}JUJUTSU KAISEN
            Dialogue: 2,0:00:10.00,0:00:14.00,Sign,,0,0,0,,{\an5\pos(960,540)\clip(0,520,1920,540)\c&HAA0000&}JUJUTSU KAISEN
            Dialogue: 2,0:00:10.00,0:00:14.00,Sign,,0,0,0,,{\an5\pos(960,540)\clip(0,540,1920,580)\c&H550000&}JUJUTSU KAISEN
            Dialogue: 0,0:00:10.00,0:00:14.00,OP,,0,0,0,,{\pos(660,90)}Kai
            Dialogue: 0,0:00:10.00,0:00:14.00,OP,,0,0,0,,{\pos(760,90)}kai${" "}
            Dialogue: 0,0:00:10.00,0:00:14.00,OP,,0,0,0,,{\pos(890,90)}Ki
            Dialogue: 0,0:00:10.00,0:00:14.00,OP,,0,0,0,,{\pos(980,90)}tan
            Dialogue: 0,0:00:10.00,0:00:14.00,Default,,0,0,0,,Episode 1: Ryomen Sukuna
        """.trimIndent()

        val groups = parseStandalone(ass)
        assertEquals(1, groups.size)
        val rawCues: List<Cue> = groups.single().cues
        // Vector drawing was already dropped before SsaParser!
        assertTrue(rawCues.none { it.text.toString().startsWith("m 0 0") })

        val normalizer = CaptionNormalizer().apply { setTrackIsSsa(true) }
        val regions = normalizer.normalize(rawCues, CaptionSettings())
        assertEquals(3, regions.size)
        assertEquals("JUJUTSU KAISEN", regions[0].text.toString())
        assertEquals(CaptionBand.POSITIONED, regions[0].band)
        assertEquals("Kaikai Kitan", regions[1].text.toString())
        assertEquals(CaptionBand.TOP, regions[1].band)
        assertEquals("Episode 1: Ryomen Sukuna", regions[2].text.toString())
        assertEquals(CaptionBand.BOTTOM, regions[2].band)
    }

    @Test
    fun dropsZeroAndNegativeDurationMkvAssSamplesIncludingPlainFastPathAndKeeps10msCues() {
        val header = """
            [Script Info]
            PlayResX: 1920
            PlayResY: 1080
        """.trimIndent()

        val samples = listOf(
            // Exact Demon Slayer S4E6 OP karaoke line as synthesized by MatroskaExtractor (duration < 10ms -> 0:00:00:00)
            "Dialogue: 0:00:00:00,0:00:00:00,1,4,OP - Romaji,,0,0,0,fx,{\\an5\\move(476,85,476,85)\\3a&HFF&\\1c&H03BCEB&\\1a&HDD&\\shad0\\fscx100\\fscy110\\blur6\\t(\\1a&HFF&)}Ya",
            // Plain-text zero-duration MKV sample with no `{` (hits the fast path)
            "Dialogue: 0:00:00:00,0:00:00:00,2,0,Default,,0,0,0,,Zero duration plain line",
            // Negative duration on fast path
            "Dialogue: 0:00:02:00,0:00:01:00,3,0,Default,,0,0,0,,Reversed timing",
            // Missing hour and overflowing digits
            "Dialogue: 00:01:00,00:02:00,4,0,Default,,0,0,0,,Missing hour",
            "Dialogue: 99999999999999999999:00:00:00,99999999999999999999:00:02:00,5,0,Default,,0,0,0,,Overflow",
            // Valid 10ms cue MUST still emit
            "Dialogue: 0:00:00:00,0:00:00:01,6,0,Default,,0,0,0,,Ten millisecond flash",
            // Valid normal cue with commas in text
            "Dialogue: 0:00:00:00,0:00:02:50,7,0,Default,,0,0,0,,Breath of Water, First Form",
        )

        val groups = parseMkvSamples(header, samples)
        assertEquals(
            listOf("Ten millisecond flash", "Breath of Water, First Form"),
            groups.flatMap { g -> g.cues.mapNotNull { it.text?.toString() } },
        )
        assertEquals(10_000L, groups[0].durationUs)
        assertEquals(2_500_000L, groups[1].durationUs)
    }

    @Test
    fun standaloneAssDropsBadTimingsAcrossReorderedFormatsCustomSectionsBomAndOffsets() {
        val ass = listOf(
            "[Script Info]",
            "PlayResX: 1920",
            "PlayResY: 1080",
            "[Events]",
            "Format: End, Start, Style, Text",
            // Zero duration, reversed, missing hour, and overflowing timecodes must all be dropped.
            "Dialogue: 0:00:01.00,0:00:01.00,Default,Zero standalone",
            "Dialogue: 0:00:01.00,0:00:02.00,Default,Reversed standalone",
            "Dialogue: 00:03.00,00:01.00,Default,Missing hour",
            "Dialogue: 99999999999999999999:00:02.00,0:00:01.00,Default,Overflow",
            "Dialogue: 0:00:04.00,0:00:02.00,Default,First valid, with comma",
            // Another section marker after [Events] still gets scanned by stock SsaParser:
            // VelvetSsaParser must keep filtering Dialogue lines after it too.
            "[CustomExtra]",
            "Format: Start, End, Text",
            "Dialogue: 0:00:05.00,0:00:05.00,Zero after custom section",
            "Dialogue: 0:00:06.00,0:00:08.00,Second valid line",
        ).joinToString("\r")

        // Encode as UTF-16LE with BOM and prepend padding bytes to test non-zero offset handling.
        val bodyBytes = ass.toByteArray(StandardCharsets.UTF_16LE)
        val padded = ByteArray(4 + 2 + bodyBytes.size + 3)
        padded[4] = 0xFF.toByte()
        padded[5] = 0xFE.toByte()
        System.arraycopy(bodyBytes, 0, padded, 6, bodyBytes.size)

        val parser = VelvetSubtitleParserFactory().create(
            Format.Builder().setSampleMimeType(MimeTypes.TEXT_SSA).build(),
        )
        val out = ArrayList<CuesWithTiming>()
        parser.parse(padded, 4, 2 + bodyBytes.size, SubtitleParser.OutputOptions.allCues()) { out += it }
        assertEquals(
            listOf("First valid, with comma", "Second valid line"),
            out.flatMap { g -> g.cues.mapNotNull { it.text?.toString() } },
        )

        // All-zero standalone file must emit zero cues and never throw.
        val allZero = """
            [Events]
            Format: Start, End, Text
            Dialogue: 0:00:00.98,0:00:00.98,Only zero
        """.trimIndent()
        assertTrue(parseStandalone(allZero).isEmpty())
    }

    @Test
    fun singleElementSsaInitDataConstructsCleanlyAndBadInitFallsBackToNoOp() {
        val formatLine = "Format: Start, End, ReadOrder, Layer, Style, Name, MarginL, MarginR, MarginV, Effect, Text"
        val factory = VelvetSubtitleParserFactory()

        // 1-element initData previously crashed SsaParser(initData) with IndexOutOfBoundsException.
        val oneElem = factory.create(
            Format.Builder()
                .setSampleMimeType(MimeTypes.TEXT_SSA)
                .setInitializationData(listOf(formatLine.toByteArray(StandardCharsets.UTF_8)))
                .build(),
        )
        val okBytes = "Dialogue: 0:00:00:00,0:00:02:00,1,0,Default,,0,0,0,,Works with 1 init array"
            .toByteArray(StandardCharsets.UTF_8)
        val emitted = ArrayList<CuesWithTiming>()
        oneElem.parse(okBytes, 0, okBytes.size, SubtitleParser.OutputOptions.allCues()) { emitted += it }
        assertEquals(listOf("Works with 1 init array"), emitted.flatMap { g -> g.cues.mapNotNull { it.text?.toString() } })

        // Completely malformed initData must be contained by factory.create() into a silent NoOp parser.
        val broken = factory.create(
            Format.Builder()
                .setSampleMimeType(MimeTypes.TEXT_SSA)
                .setInitializationData(listOf("NOT_A_FORMAT_LINE".toByteArray(StandardCharsets.UTF_8)))
                .build(),
        )
        val none = ArrayList<CuesWithTiming>()
        broken.parse(okBytes, 0, okBytes.size, SubtitleParser.OutputOptions.allCues()) { none += it }
        assertTrue(none.isEmpty())
    }

    @Test
    fun resilientWrapperDiscardsPartialOutputRecoversOnNextSamplePropagatesConsumerErrorsAndFiltersDurations() {
        var creations = 0
        val delegateFactory = object : SubtitleParser.Factory {
            override fun supportsFormat(format: Format): Boolean = true
            override fun getCueReplacementBehavior(format: Format): Int =
                if (format.sampleMimeType == MimeTypes.APPLICATION_PGS) {
                    Format.CUE_REPLACEMENT_BEHAVIOR_REPLACE
                } else {
                    Format.CUE_REPLACEMENT_BEHAVIOR_MERGE
                }

            override fun create(format: Format): SubtitleParser {
                creations++
                return object : SubtitleParser {
                    override fun getCueReplacementBehavior(): Int = getCueReplacementBehavior(format)
                    override fun parse(
                        data: ByteArray,
                        offset: Int,
                        length: Int,
                        outputOptions: SubtitleParser.OutputOptions,
                        output: Consumer<CuesWithTiming>,
                    ) {
                        val cmd = String(data, offset, length, StandardCharsets.UTF_8)
                        when (cmd) {
                            "throw_after_stage" -> {
                                output.accept(CuesWithTiming(listOf(Cue.Builder().setText("partial").build()), 0L, 1_000_000L))
                                throw IllegalStateException("mid-parse failure")
                            }
                            "bad_durations" -> {
                                // Unset duration on MERGE must be dropped; zero duration must be dropped; valid kept.
                                output.accept(CuesWithTiming(listOf(Cue.Builder().setText("unset").build()), 0L, C.TIME_UNSET))
                                output.accept(CuesWithTiming(listOf(Cue.Builder().setText("zero").build()), 0L, 0L))
                                output.accept(CuesWithTiming(listOf(Cue.Builder().setText("valid").build()), 0L, 500_000L))
                            }
                            "pgs_empty_clear" -> {
                                // Valid REPLACE empty cue group with TIME_UNSET duration MUST survive.
                                output.accept(CuesWithTiming(emptyList(), C.TIME_UNSET, C.TIME_UNSET))
                            }
                            else -> output.accept(CuesWithTiming(listOf(Cue.Builder().setText(cmd).build()), 0L, 1_000_000L))
                        }
                    }
                }
            }
        }

        val factory = VelvetSubtitleParserFactory(delegateFactory)
        val mergeParser = factory.create(Format.Builder().setSampleMimeType(MimeTypes.APPLICATION_SUBRIP).build())
        val emitted = ArrayList<CuesWithTiming>()

        // 1. Mid-parse throw discards staged "partial" cue and recreates delegate.
        val bad = "throw_after_stage".toByteArray(StandardCharsets.UTF_8)
        mergeParser.parse(bad, 0, bad.size, SubtitleParser.OutputOptions.allCues()) { emitted += it }
        assertTrue("partial cue must be discarded on throw", emitted.isEmpty())
        assertEquals("delegate should be recreated after parse failure", 2, creations)

        // 2. Subsequent valid sample succeeds cleanly.
        val good = "recovered".toByteArray(StandardCharsets.UTF_8)
        mergeParser.parse(good, 0, good.size, SubtitleParser.OutputOptions.allCues()) { emitted += it }
        assertEquals(listOf("recovered"), emitted.flatMap { g -> g.cues.mapNotNull { it.text?.toString() } })

        // 3. Unrenderable durations are filtered on MERGE tracks.
        emitted.clear()
        val durs = "bad_durations".toByteArray(StandardCharsets.UTF_8)
        mergeParser.parse(durs, 0, durs.size, SubtitleParser.OutputOptions.allCues()) { emitted += it }
        assertEquals(listOf("valid"), emitted.flatMap { g -> g.cues.mapNotNull { it.text?.toString() } })

        // 4. Consumer exceptions MUST propagate (not swallowed by parser wrapper).
        assertThrows(IllegalArgumentException::class.java) {
            mergeParser.parse(good, 0, good.size, SubtitleParser.OutputOptions.allCues()) {
                throw IllegalArgumentException("downstream consumer failure")
            }
        }

        // 5. Valid empty REPLACE cue group with TIME_UNSET duration (PGS clear) survives unchanged.
        val replaceParser = factory.create(Format.Builder().setSampleMimeType(MimeTypes.APPLICATION_PGS).build())
        emitted.clear()
        val clear = "pgs_empty_clear".toByteArray(StandardCharsets.UTF_8)
        replaceParser.parse(clear, 0, clear.size, SubtitleParser.OutputOptions.allCues()) { emitted += it }
        assertEquals(1, emitted.size)
        assertTrue(emitted.single().cues.isEmpty())
        assertEquals(C.TIME_UNSET, emitted.single().durationUs)
    }

    @Test
    fun webvttMalformedPayloadsAreContainedWithoutThrowing() {
        val factory = VelvetSubtitleParserFactory()
        val vtt = factory.create(Format.Builder().setSampleMimeType(MimeTypes.TEXT_VTT).build())
        val out = ArrayList<CuesWithTiming>()

        // Empty and headerless WebVTT payloads normally throw IllegalArgumentException in stock WebvttParser.
        val headerless = "NOT WEBVTT".toByteArray(StandardCharsets.UTF_8)
        vtt.parse(headerless, 0, headerless.size, SubtitleParser.OutputOptions.allCues()) { out += it }
        val lateStyle = "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nHi\n\nSTYLE\n::cue { color: red; }\n"
            .toByteArray(StandardCharsets.UTF_8)
        vtt.parse(lateStyle, 0, lateStyle.size, SubtitleParser.OutputOptions.allCues()) { out += it }
        assertTrue(out.isEmpty())

        // Valid WebVTT immediately afterward still parses cleanly.
        val valid = "WEBVTT\n\n00:00:01.000 --> 00:00:02.000\nStill works\n".toByteArray(StandardCharsets.UTF_8)
        vtt.parse(valid, 0, valid.size, SubtitleParser.OutputOptions.allCues()) { out += it }
        assertEquals(listOf("Still works"), out.flatMap { g -> g.cues.mapNotNull { it.text?.toString() } })
    }

    @Test
    fun matroskaExtractorWithVelvetFactorySurvivesZeroDurationAssBlockThatCrashesStockMedia3() {
        val mkv = buildMinimalMkvWithAssBlocks(
            codecPrivate = "[Script Info]\nPlayResX: 1920\nPlayResY: 1080\n",
            blocks = listOf(
                // BlockDuration = 0ms -> stock Media3 1.4.1 throws IllegalStateException in SsaParser.parse!
                Triple(980, 0, "1,4,OP - Romaji,,0,0,0,fx,{\\an5\\move(476,85,476,85)}Ya"),
                // BlockDuration = 5ms (< 10ms) -> also truncates to 0:00:00:00 in MatroskaExtractor!
                Triple(1000, 5, "2,0,Default,,0,0,0,,Sub-centisecond plain text"),
                // Normal 2000ms cue -> must survive extraction and decode cleanly.
                Triple(2000, 2000, "3,0,Default,,0,0,0,,Demon Slayer survived"),
            ),
        )

        // Confirm stock Media3 1.4.1 fails on this exact MKV fixture.
        assertThrows(IllegalStateException::class.java) {
            extractMkvSubtitles(mkv, DefaultSubtitleParserFactory())
        }

        // Confirm VelvetSubtitleParserFactory extracts cleanly and emits the valid cue.
        val extractedTexts = extractMkvSubtitles(mkv, VelvetSubtitleParserFactory())
        assertEquals(listOf("Demon Slayer survived"), extractedTexts)
    }

    private fun extractMkvSubtitles(mkv: ByteArray, factory: SubtitleParser.Factory): List<String> {
        val decodedTexts = ArrayList<String>()
        val cueDecoder = CueDecoder()
        val trackOutput = object : TrackOutput {
            private val buf = ByteArrayOutputStream()
            override fun format(format: Format) = Unit
            override fun sampleData(
                input: androidx.media3.common.DataReader,
                length: Int,
                allowEndOfInput: Boolean,
                sampleDataPart: Int,
            ): Int {
                val tmp = ByteArray(length)
                val read = input.read(tmp, 0, length)
                if (read > 0) buf.write(tmp, 0, read)
                return read
            }

            override fun sampleData(data: ParsableByteArray, length: Int, sampleDataPart: Int) {
                val tmp = ByteArray(length)
                data.readBytes(tmp, 0, length)
                buf.write(tmp)
            }

            override fun sampleMetadata(
                timeUs: Long,
                flags: Int,
                size: Int,
                offset: Int,
                cryptoData: TrackOutput.CryptoData?,
            ) {
                val all = buf.toByteArray()
                buf.reset()
                if (size > 0 && size <= all.size) {
                    val decoded = cueDecoder.decode(timeUs, all, all.size - size - offset, size)
                    decoded.cues.mapNotNullTo(decodedTexts) { it.text?.toString() }
                }
            }
        }
        val extractorOutput = object : ExtractorOutput {
            override fun track(id: Int, type: Int): TrackOutput = trackOutput
            override fun endTracks() = Unit
            override fun seekMap(seekMap: SeekMap) = Unit
        }

        val extractor = MatroskaExtractor(factory)
        extractor.init(extractorOutput)
        val ds = ByteArrayDataSource(mkv)
        ds.open(DataSpec(Uri.parse("memory://test.mkv")))
        val input = DefaultExtractorInput(ds, 0L, mkv.size.toLong())
        val pos = PositionHolder()
        while (extractor.read(input, pos) != androidx.media3.extractor.Extractor.RESULT_END_OF_INPUT) {
            // drain
        }
        return decodedTexts
    }

    /** Builds a minimal valid EBML/Matroska container with one `S_TEXT/ASS` track and `BlockGroup`s. */
    private fun buildMinimalMkvWithAssBlocks(
        codecPrivate: String,
        blocks: List<Triple<Int, Int, String>>,
    ): ByteArray {
        fun ebmlSize(n: Int): ByteArray = when {
            n < 0x7F -> byteArrayOf((0x80 or n).toByte())
            n < 0x3FFF -> byteArrayOf((0x40 or (n shr 8)).toByte(), (n and 0xFF).toByte())
            else -> byteArrayOf(
                (0x20 or (n shr 16)).toByte(),
                ((n shr 8) and 0xFF).toByte(),
                (n and 0xFF).toByte(),
            )
        }

        fun elem(id: ByteArray, body: ByteArray): ByteArray = id + ebmlSize(body.size) + body
        fun uintBytes(v: Int): ByteArray = when {
            v <= 0xFF -> byteArrayOf(v.toByte())
            v <= 0xFFFF -> byteArrayOf((v shr 8).toByte(), (v and 0xFF).toByte())
            else -> byteArrayOf((v shr 16).toByte(), ((v shr 8) and 0xFF).toByte(), (v and 0xFF).toByte())
        }

        val ebmlHeader = elem(
            byteArrayOf(0x1A, 0x45, 0xDF.toByte(), 0xA3.toByte()),
            elem(byteArrayOf(0x42, 0x82.toByte()), "matroska".toByteArray(StandardCharsets.US_ASCII)),
        )
        // Segment Info: TimecodeScale = 1_000_000 ns (1 ms)
        val info = elem(
            byteArrayOf(0x15, 0x49, 0xA9.toByte(), 0x66),
            elem(byteArrayOf(0x2A, 0xD7.toByte(), 0xB1.toByte()), uintBytes(1_000_000)),
        )
        // TrackEntry: TrackNumber=1, TrackType=17 (subtitle), CodecID=S_TEXT/ASS, CodecPrivate
        val trackEntry = elem(
            byteArrayOf(0xAE.toByte()),
            elem(byteArrayOf(0xD7.toByte()), uintBytes(1)) +
                elem(byteArrayOf(0x83.toByte()), uintBytes(17)) +
                elem(byteArrayOf(0x86.toByte()), "S_TEXT/ASS".toByteArray(StandardCharsets.US_ASCII)) +
                elem(byteArrayOf(0x63, 0xA2.toByte()), codecPrivate.toByteArray(StandardCharsets.UTF_8)),
        )
        val tracks = elem(byteArrayOf(0x16, 0x54, 0xAE.toByte(), 0x6B), trackEntry)

        val clusterBody = ByteArrayOutputStream()
        clusterBody.write(elem(byteArrayOf(0xE7.toByte()), uintBytes(0))) // Cluster Timecode = 0ms
        for ((relTimeMs, durationMs, payload) in blocks) {
            val payloadBytes = payload.toByteArray(StandardCharsets.UTF_8)
            // Block: track VINT (0x81 = track 1) + 2-byte BE relative timecode + flags (0x00) + payload
            val blockData = byteArrayOf(
                0x81.toByte(),
                ((relTimeMs shr 8) and 0xFF).toByte(),
                (relTimeMs and 0xFF).toByte(),
                0x00,
            ) + payloadBytes
            val blockGroup = elem(
                byteArrayOf(0xA0.toByte()),
                elem(byteArrayOf(0xA1.toByte()), blockData) +
                    elem(byteArrayOf(0x9B.toByte()), uintBytes(durationMs)),
            )
            clusterBody.write(blockGroup)
        }
        val cluster = elem(byteArrayOf(0x1F, 0x43, 0xB6.toByte(), 0x75), clusterBody.toByteArray())
        val segment = elem(byteArrayOf(0x18, 0x53, 0x80.toByte(), 0x67), info + tracks + cluster)
        return ebmlHeader + segment
    }
}
