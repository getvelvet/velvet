package dev.bread.velvet

import okhttp3.OkHttpClient
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okio.Buffer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.io.ByteArrayOutputStream
import java.nio.charset.StandardCharsets

class MkvChapterReaderTest {
    private fun idBytes(id: Int): ByteArray = when {
        id <= 0xFF -> byteArrayOf(id.toByte())
        id <= 0xFFFF -> byteArrayOf((id shr 8).toByte(), id.toByte())
        id <= 0xFFFFFF -> byteArrayOf((id shr 16).toByte(), (id shr 8).toByte(), id.toByte())
        else -> byteArrayOf((id shr 24).toByte(), (id shr 16).toByte(), (id shr 8).toByte(), id.toByte())
    }

    private fun vintSize(size: Int): ByteArray = when {
        size < 0x7F -> byteArrayOf((0x80 or size).toByte())
        size < 0x3FFF -> byteArrayOf((0x40 or (size shr 8)).toByte(), (size and 0xFF).toByte())
        else -> byteArrayOf(
            (0x20 or (size shr 16)).toByte(),
            ((size shr 8) and 0xFF).toByte(),
            (size and 0xFF).toByte(),
        )
    }

    private fun elem(id: Int, payload: ByteArray): ByteArray {
        val out = ByteArrayOutputStream()
        out.write(idBytes(id))
        out.write(vintSize(payload.size))
        out.write(payload)
        return out.toByteArray()
    }

    private fun uintBytes(v: Long): ByteArray {
        val buf = ByteArrayOutputStream()
        var shift = 56
        var started = false
        while (shift >= 0) {
            val b = ((v ushr shift) and 0xFF).toInt()
            if (b != 0 || started || shift == 0) {
                buf.write(b)
                started = true
            }
            shift -= 8
        }
        return buf.toByteArray()
    }

    private fun buildChaptersElement(entries: List<Pair<Double, String>>): ByteArray {
        val atoms = ByteArrayOutputStream()
        for ((secs, title) in entries) {
            val atomPayload = ByteArrayOutputStream()
            atomPayload.write(elem(0x91, uintBytes((secs * 1_000_000_000.0).toLong())))
            val disp = elem(0x85, title.toByteArray(StandardCharsets.UTF_8))
            atomPayload.write(elem(0x80, disp))
            atoms.write(elem(0xB6, atomPayload.toByteArray()))
        }
        val edition = elem(0x45B9, atoms.toByteArray())
        return elem(0x1043A770, edition)
    }

    private fun buildMkvInline(entries: List<Pair<Double, String>>): ByteArray {
        val out = ByteArrayOutputStream()
        out.write(elem(0x1A45DFA3, byteArrayOf(0x42, 0x86.toByte(), 0x81.toByte(), 0x01))) // minimal EBML header
        val chapters = buildChaptersElement(entries)
        out.write(elem(0x18538067, chapters)) // Segment with inline Chapters
        return out.toByteArray()
    }

    @Test
    fun parsesInlineMkvChaptersAndDetectsEndingThemeStart() {
        val bytes = buildMkvInline(
            listOf(
                0.0 to "OP",
                90.0 to "Part A",
                720.0 to "Part B",
                1295.0 to "ED",
                1385.0 to "Preview",
            ),
        )
        val scan = MkvChapterReader.parseHeader(bytes)
        assertEquals(5, scan.chapters.size)
        val credits = MkvChapterReader.findCreditsStartSecs(scan.chapters, 1440.0)
        assertNotNull(credits)
        assertEquals(1295.0, credits!!, 0.01)
    }

    @Test
    fun followsSeekHeadPointerOverHttpRangeRequests() {
        val chaptersElem = buildChaptersElement(
            listOf(
                0.0 to "Opening",
                1310.0 to "Ending Theme",
                1400.0 to "Next Episode",
            ),
        )
        val paddingSize = 80_000 // beyond the 64 KiB initial header probe
        // Build SeekHead pointing to Chapters after SeekHead + Void padding
        val placeholderSeek = elem(0x114D9B74, elem(0x4DBB, elem(0x53AB, idBytes(0x1043A770)) + elem(0x53AC, uintBytes(90_000L))))
        val voidElem = elem(0xEC, ByteArray(paddingSize))
        val relOffset = (placeholderSeek.size + voidElem.size).toLong()
        val realSeek = elem(0x114D9B74, elem(0x4DBB, elem(0x53AB, idBytes(0x1043A770)) + elem(0x53AC, uintBytes(relOffset))))
        assertEquals(placeholderSeek.size, realSeek.size)

        val segPayload = ByteArrayOutputStream().apply {
            write(realSeek)
            write(voidElem)
            write(chaptersElem)
        }.toByteArray()

        val fullFile = ByteArrayOutputStream().apply {
            write(elem(0x1A45DFA3, byteArrayOf(0x42, 0x86.toByte(), 0x81.toByte(), 0x01)))
            // Segment with unknown size (0x01FFFFFFFFFFFFFF) like real mkvmerge output
            write(idBytes(0x18538067))
            write(byteArrayOf(0x01, 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte(), 0xFF.toByte()))
            write(segPayload)
        }.toByteArray()

        val server = MockWebServer()
        var rangeCalls = 0
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                rangeCalls++
                val range = request.getHeader("Range").orEmpty()
                val m = Regex("bytes=(\\d+)-(\\d+)").find(range)
                    ?: return MockResponse().setResponseCode(400)
                val from = m.groupValues[1].toInt().coerceIn(0, fullFile.size)
                val to = m.groupValues[2].toInt().coerceAtMost(fullFile.size - 1)
                val slice = fullFile.copyOfRange(from, to + 1)
                return MockResponse()
                    .setResponseCode(206)
                    .setHeader("Content-Range", "bytes $from-$to/${fullFile.size}")
                    .setBody(Buffer().write(slice))
            }
        }
        server.start()
        try {
            val client = OkHttpClient()
            val chapters = MkvChapterReader.fetchChapters(server.url("/anime.mkv").toString(), client)
            assertEquals(2, rangeCalls)
            assertEquals(3, chapters.size)
            assertEquals(1310.0, MkvChapterReader.findCreditsStartSecs(chapters, 1440.0)!!, 0.01)

            // Non-MKV extensions bail out with zero HTTP calls
            val before = rangeCalls
            assertTrue(MkvChapterReader.fetchChapters(server.url("/movie.mp4").toString(), client).isEmpty())
            assertEquals(before, rangeCalls)
        } finally {
            server.shutdown()
        }
    }

    @Test
    fun chapterTitleClassifierMatchesCreditsAndRejectsFalsePositives() {
        assertTrue(MkvChapterReader.isCreditsTitle("ED"))
        assertTrue(MkvChapterReader.isCreditsTitle("05. ED"))
        assertTrue(MkvChapterReader.isCreditsTitle("Ending"))
        assertTrue(MkvChapterReader.isCreditsTitle("Ending Credits"))
        assertTrue(MkvChapterReader.isCreditsTitle("End Credits"))
        assertTrue(MkvChapterReader.isCreditsTitle("Outro"))
        assertTrue(MkvChapterReader.isCreditsTitle("Closing Theme"))
        assertTrue(MkvChapterReader.isCreditsTitle("Staff Roll"))
        assertTrue(MkvChapterReader.isCreditsTitle("エンディング"))

        assertFalse(MkvChapterReader.isCreditsTitle("OP"))
        assertFalse(MkvChapterReader.isCreditsTitle("Opening"))
        assertFalse(MkvChapterReader.isCreditsTitle("Edited Scene"))
        assertFalse(MkvChapterReader.isCreditsTitle("Edge of Tomorrow"))
        assertFalse(MkvChapterReader.isCreditsTitle("Part B"))
        assertFalse(MkvChapterReader.isCreditsTitle("Chapter 04"))

        // Early chapter titled "Credits" (e.g., opening credits) is ignored
        val earlyOnly = listOf(MkvChapterReader.Chapter(60.0, listOf("Credits")))
        assertNull(MkvChapterReader.findCreditsStartSecs(earlyOnly, 1440.0))
    }
}
