@file:androidx.annotation.OptIn(androidx.media3.common.util.UnstableApi::class)

package dev.bread.velvet

import android.graphics.Bitmap
import android.graphics.Canvas
import androidx.media3.common.Format
import androidx.media3.common.MimeTypes
import androidx.media3.common.text.Cue
import androidx.media3.extractor.text.CuesWithTiming
import androidx.media3.extractor.text.SubtitleParser
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.RuntimeEnvironment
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

    @Test
    fun subtitleParserFactoryDecodesRealVobSubPacketAndGuardsMalformedFormats() {
        val factory = VelvetSubtitleParserFactory()

        // Malformed container with empty initializationData must be refused cleanly.
        val missingInit = Format.Builder()
            .setSampleMimeType(MimeTypes.APPLICATION_VOBSUB)
            .build()
        assertFalse(factory.supportsFormat(missingInit))

        // Valid VobSub IDX + DVD SPU packet (box 180..539 x 384..431 on 720x480 plane).
        val spu = buildMinimalVobSubSpu(left = 180, right = 539, top = 384, bottom = 431)
        val idxHeader = """
            size: 720x480
            palette: 000000, ffffff, 808080, ff0000, 00ff00, 0000ff, ffff00, 00ffff, ff00ff, 800000, 008000, 000080, 808000, 008080, 800080, c0c0c0
        """.trimIndent().toByteArray(StandardCharsets.UTF_8)
        val vobSubFormat = Format.Builder()
            .setSampleMimeType(MimeTypes.APPLICATION_VOBSUB)
            .setInitializationData(listOf(idxHeader))
            .build()
        assertTrue(factory.supportsFormat(vobSubFormat))
        val parser = factory.create(vobSubFormat)
        assertEquals(factory.getCueReplacementBehavior(vobSubFormat), parser.cueReplacementBehavior)

        val decoded = ArrayList<CuesWithTiming>()
        parser.parse(spu, 0, spu.size, SubtitleParser.OutputOptions.allCues()) { decoded += it }
        assertEquals(1, decoded.size)
        val cue = decoded.single().cues.single()
        val bmp = cue.bitmap
        assertNotNull(bmp)
        assertEquals(360, bmp!!.width)
        assertEquals(48, bmp.height)
        assertEquals(0.25f, cue.position, 0.001f)
        assertEquals(0.80f, cue.line, 0.001f)
        assertEquals(0.50f, cue.size, 0.001f)
        assertEquals(0.10f, cue.bitmapHeight, 0.001f)

        // End-to-end normalization + VelvetSubtitleView draw on letterboxed video with OSD open.
        val regions = CaptionNormalizer().normalize(listOf(cue), CaptionSettings())
        assertEquals(1, regions.size)
        assertEquals(CaptionBand.BOTTOM, regions.single().band)
        val view = VelvetSubtitleView(RuntimeEnvironment.getApplication())
        view.layout(0, 0, 1920, 1080)
        view.setVideoAspectRatio(2.39f)
        view.setSafeRect(CaptionSafeRect.OSD_OPEN, animate = false)
        view.setCues(listOf(cue))
        val canvasBmp = Bitmap.createBitmap(1920, 1080, Bitmap.Config.ARGB_8888)
        view.draw(Canvas(canvasBmp))

        // Malformed zero-size IDX (even followed by an indented size line Media3 ignores) is rejected cleanly.
        val zeroIdx = "size: 0x0\n  size: 720x480\npalette: 000000, ffffff".toByteArray(StandardCharsets.UTF_8)
        val badFormat = Format.Builder()
            .setSampleMimeType(MimeTypes.APPLICATION_VOBSUB)
            .setInitializationData(listOf(zeroIdx))
            .build()
        val badDecoded = ArrayList<CuesWithTiming>()
        factory.create(badFormat).parse(spu, 0, spu.size, SubtitleParser.OutputOptions.allCues()) { badDecoded += it }
        assertTrue(badDecoded.flatMap { it.cues }.isEmpty())

        // Truncated SPU RLE packet (upstream VobsubParser infinite-loop hazard) returns empty cues cleanly.
        val truncatedSpu = buildTruncatedVobSubSpu(left = 180, right = 539, top = 384, bottom = 431)
        val truncDecoded = ArrayList<CuesWithTiming>()
        parser.parse(truncatedSpu, 0, truncatedSpu.size, SubtitleParser.OutputOptions.allCues()) { truncDecoded += it }
        assertTrue(truncDecoded.flatMap { it.cues }.isEmpty())

        // Defense-in-depth: direct non-finite bitmap Cue geometry never throws in VelvetSubtitleView.draw().
        val nanCue = Cue.Builder()
            .setBitmap(bmp)
            .setPosition(Float.NaN)
            .setPositionAnchor(Cue.ANCHOR_TYPE_START)
            .setLine(Float.POSITIVE_INFINITY, Cue.LINE_TYPE_FRACTION)
            .setLineAnchor(Cue.ANCHOR_TYPE_START)
            .setSize(Float.NaN)
            .setBitmapHeight(Float.NaN)
            .build()
        view.setCues(listOf(nanCue))
        view.draw(Canvas(canvasBmp))
        canvasBmp.recycle()
    }

    @Test
    fun srtAndWebVttParsersPreserveNonThreeDigitMillisecondTimestamps() {
        val factory = VelvetSubtitleParserFactory()

        // Standard 3-digit SRT (even with cue body lines containing timestamps + `-->`) takes fast path.
        val canonicalSrt = "1\n00:00:01,000 --> 00:00:03,000\nMeet at 12:30.5 --> café\n12:30.5 --> 12:31.5 local time\n"
        assertNull(TimestampNormalizingSubtitleParser.normalizeTimingLines(canonicalSrt, isWebVtt = false))

        // Non-conforming 1-digit seconds, 1/2/4-digit fractions, and dot separator decode while
        // preserving cue body lines containing `-->` verbatim.
        val messySrt = """
            1
            00:00:1,5 --> 00:00:02.50
            Meet at 12:30.5 --> café
            12:30.5 --> 12:31.5 local time

            2
            00:00:03,1234 --> 00:00:04,05
            Four digit cue with 1.50 in text
        """.trimIndent().toByteArray(StandardCharsets.UTF_8)
        val srtFormat = Format.Builder().setSampleMimeType(MimeTypes.APPLICATION_SUBRIP).build()
        val srtOut = ArrayList<CuesWithTiming>()
        factory.create(srtFormat).parse(messySrt, 0, messySrt.size, SubtitleParser.OutputOptions.allCues()) { srtOut += it }
        assertEquals(
            listOf("Meet at 12:30.5 --> café\n12:30.5 --> 12:31.5 local time", "Four digit cue with 1.50 in text"),
            srtOut.flatMap { g -> g.cues.mapNotNull { it.text?.toString() } },
        )
        // Decimal right-padding: `,5` -> 500 ms, `,05` -> 50 ms, `,1234` -> 123 ms.
        assertEquals(1_500_000L, srtOut[0].startTimeUs)
        assertEquals(1_000_000L, srtOut[0].durationUs)
        assertEquals(3_123_000L, srtOut[1].startTimeUs)
        assertEquals(927_000L, srtOut[1].durationUs)

        // Non-conforming WebVTT short MM:SS.f and comma-separator timings decode and keep cue settings.
        val messyVtt = """
            WEBVTT

            00:01.5 --> 00:02,50 align:start
            WebVTT short cue

            00:00:03.1234 --> 00:00:04.05
            WebVTT long cue
        """.trimIndent().toByteArray(StandardCharsets.UTF_8)
        val vttFormat = Format.Builder().setSampleMimeType(MimeTypes.TEXT_VTT).build()
        val vttOut = ArrayList<CuesWithTiming>()
        factory.create(vttFormat).parse(messyVtt, 0, messyVtt.size, SubtitleParser.OutputOptions.allCues()) { vttOut += it }
        assertEquals(
            listOf("WebVTT short cue", "WebVTT long cue"),
            vttOut.flatMap { g -> g.cues.mapNotNull { it.text?.toString() } },
        )

        // UTF-16LE BOM WebVTT with canonical 3-digit timestamps must transcode to UTF-8 consistently.
        val canonicalVttUtf16 = byteArrayOf(0xFF.toByte(), 0xFE.toByte()) +
            "WEBVTT\n\n00:00:01.000 --> 00:00:03.000\nUTF-16 WebVTT cue\n".toByteArray(StandardCharsets.UTF_16LE)
        val utf16Out = ArrayList<CuesWithTiming>()
        factory.create(vttFormat).parse(canonicalVttUtf16, 0, canonicalVttUtf16.size, SubtitleParser.OutputOptions.allCues()) {
            utf16Out += it
        }
        assertEquals(
            listOf("UTF-16 WebVTT cue"),
            utf16Out.flatMap { g -> g.cues.mapNotNull { it.text?.toString() } },
        )
    }

    /** Valid SPU header/control table whose RLE fields end after 1 row (48-row box) — hangs stock VobsubParser 1.6.1. */
    private fun buildTruncatedVobSubSpu(left: Int, right: Int, top: Int, bottom: Int): ByteArray {
        val controlOffset = 8
        val packetSize = 31
        return byteArrayOf(
            (packetSize shr 8).toByte(), (packetSize and 0xFF).toByte(),
            (controlOffset shr 8).toByte(), (controlOffset and 0xFF).toByte(),
            0x00, 0x01,
            0x00, 0x01,
            0x00, 0x00,
            (packetSize shr 8).toByte(), (packetSize and 0xFF).toByte(),
            0x03, 0x32, 0x10,
            0x04, 0xFF.toByte(), 0xF0.toByte(),
            0x05,
            ((left shr 4) and 0xFF).toByte(),
            (((left and 0x0F) shl 4) or ((right shr 8) and 0x0F)).toByte(),
            (right and 0xFF).toByte(),
            ((top shr 4) and 0xFF).toByte(),
            (((top and 0x0F) shl 4) or ((bottom shr 8) and 0x0F)).toByte(),
            (bottom and 0xFF).toByte(),
            0x06, 0x00, 0x04, 0x00, 0x06,
            0xFF.toByte(),
        )
    }

    private fun buildMinimalVobSubSpu(left: Int, right: Int, top: Int, bottom: Int): ByteArray {
        val height = bottom - top + 1
        val evenRows = (height + 1) / 2
        val oddRows = height / 2
        // Each 2-byte sequence `0x00 0x01` is the DVD SPU "fill remainder of row with color 1" RLE code.
        val dataOffset0 = 4
        val dataOffset1 = dataOffset0 + evenRows * 2
        val controlOffset = dataOffset1 + oddRows * 2
        val controlLen = 2 + 2 + 3 + 3 + 7 + 5 + 1
        val packetSize = controlOffset + controlLen
        val out = ByteArray(packetSize)
        var p = 0
        out[p++] = (packetSize shr 8).toByte()
        out[p++] = (packetSize and 0xFF).toByte()
        out[p++] = (controlOffset shr 8).toByte()
        out[p++] = (controlOffset and 0xFF).toByte()
        repeat(evenRows + oddRows) {
            out[p++] = 0x00
            out[p++] = 0x01
        }
        // Control header: delay=0, next/end=packetSize
        out[p++] = 0x00
        out[p++] = 0x00
        out[p++] = (packetSize shr 8).toByte()
        out[p++] = (packetSize and 0xFF).toByte()
        // CMD_COLORS (0x03): indices 3,2,1,0
        out[p++] = 0x03
        out[p++] = 0x32
        out[p++] = 0x10
        // CMD_ALPHA (0x04): opaque for 3,2,1; transparent for 0
        out[p++] = 0x04
        out[p++] = 0xFF.toByte()
        out[p++] = 0xF0.toByte()
        // CMD_AREA (0x05): 12-bit left, right, top, bottom
        out[p++] = 0x05
        out[p++] = ((left shr 4) and 0xFF).toByte()
        out[p++] = (((left and 0x0F) shl 4) or ((right shr 8) and 0x0F)).toByte()
        out[p++] = (right and 0xFF).toByte()
        out[p++] = ((top shr 4) and 0xFF).toByte()
        out[p++] = (((top and 0x0F) shl 4) or ((bottom shr 8) and 0x0F)).toByte()
        out[p++] = (bottom and 0xFF).toByte()
        // CMD_OFFSETS (0x06): even field + odd field offsets
        out[p++] = 0x06
        out[p++] = (dataOffset0 shr 8).toByte()
        out[p++] = (dataOffset0 and 0xFF).toByte()
        out[p++] = (dataOffset1 shr 8).toByte()
        out[p++] = (dataOffset1 and 0xFF).toByte()
        // CMD_END (0xFF)
        out[p] = 0xFF.toByte()
        return out
    }

    @Test
    fun zeroDurationAssCueIsSkippedWithoutThrowing() {
        val ass = """
            [Script Info]
            PlayResX: 1920
            PlayResY: 1080

            [Events]
            Format: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text
            Dialogue: 0,0:00:02.00,0:00:02.00,Default,,0,0,0,,Zero duration cue
            Dialogue: 0,0:00:03.00,0:00:05.00,Default,,0,0,0,,Valid cue
        """.trimIndent()

        val groups = parseStandalone(ass)
        val texts = groups.flatMap { g -> g.cues.mapNotNull { it.text?.toString() } }
        assertEquals(listOf("Valid cue"), texts)
    }
}
