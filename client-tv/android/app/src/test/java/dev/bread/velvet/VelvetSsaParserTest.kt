@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.text.Cue
import androidx.media3.extractor.text.CuesWithTiming
import androidx.media3.extractor.text.SubtitleParser
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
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
}
