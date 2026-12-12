package tv.getvelvet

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

            // A brain addon relay serving the same file gets no chapter requests at all.
            val relay = server.url("/api/v1/addons/media/0123456789abcdef?t=grant").toString()
            assertTrue(MkvChapterReader.fetchChapters(relay, client).isEmpty())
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

    // ---- Skip Intro / Skip Recap ------------------------------------------------------------

    private fun ns(secs: Double): ByteArray = uintBytes((secs * 1_000_000_000.0).toLong())

    private fun atom(
        start: Double,
        title: String? = null,
        end: Double? = null,
        hidden: Boolean = false,
        enabled: Boolean = true,
        segmentUid: Boolean = false,
        children: List<ByteArray> = emptyList(),
    ): ByteArray {
        val p = ByteArrayOutputStream()
        p.write(elem(0x91, ns(start)))
        if (end != null) p.write(elem(0x92, ns(end)))
        if (hidden) p.write(elem(0x98, byteArrayOf(1)))
        if (!enabled) p.write(elem(0x4598, byteArrayOf(0)))
        if (segmentUid) p.write(elem(0x6E67, ByteArray(16) { 7 }))
        if (title != null) p.write(elem(0x80, elem(0x85, title.toByteArray(StandardCharsets.UTF_8))))
        children.forEach { p.write(it) }
        return elem(0xB6, p.toByteArray())
    }

    private fun edition(
        atoms: List<ByteArray>,
        hidden: Boolean = false,
        default: Boolean = false,
        ordered: Boolean = false,
    ): ByteArray {
        val p = ByteArrayOutputStream()
        if (hidden) p.write(elem(0x45BD, byteArrayOf(1)))
        if (default) p.write(elem(0x45DB, byteArrayOf(1)))
        if (ordered) p.write(elem(0x45DD, byteArrayOf(1)))
        atoms.forEach { p.write(it) }
        return elem(0x45B9, p.toByteArray())
    }

    private fun chapters(vararg editions: ByteArray): List<MkvChapterReader.Chapter> {
        val payload = ByteArrayOutputStream().apply { editions.forEach { write(it) } }.toByteArray()
        return MkvChapterReader.parseChaptersElement(elem(0x1043A770, payload))
    }

    @Test
    fun picksDefaultUsableEditionAndSkipsHiddenOrderedAndForeignAtoms() {
        val parsed = chapters(
            edition(listOf(atom(0.0, "Ordered OP")), ordered = true, default = true),
            edition(listOf(atom(0.0, "Hidden OP")), hidden = true),
            edition(listOf(atom(0.0, "First usable"))),
            edition(
                listOf(
                    atom(0.0, "Recap"),
                    atom(10.0, "Hidden", hidden = true),
                    atom(12.0, "Disabled", enabled = false),
                    atom(14.0, "Linked", segmentUid = true),
                    atom(40.0, "OP", end = 130.0),
                    atom(130.0), // untitled, still bounds nothing here but is kept
                    atom(700.0, "Part B"),
                ),
                default = true,
            ),
        )
        assertEquals(listOf("Recap", "OP", "", "Part B"), parsed.map { it.titles.firstOrNull().orEmpty() })
        // Recap ends where the next usable sibling starts; skipped atoms never bound it.
        assertEquals(40.0, parsed[0].endSecs!!, 0.001)
        assertEquals(130.0, parsed[1].endSecs!!, 0.001)
        assertEquals(700.0, parsed[2].endSecs!!, 0.001)
        assertNull(parsed[3].endSecs) // never the file duration
    }

    @Test
    fun fallsBackToFirstUsableEditionAndResolvesNestedEndsFromParent() {
        val parsed = chapters(
            edition(listOf(atom(0.0, "Nope")), hidden = true, default = true),
            edition(
                listOf(
                    atom(
                        0.0,
                        "Part A",
                        end = 600.0,
                        children = listOf(atom(0.0, "Cold open"), atom(95.0, "Opening")),
                    ),
                    atom(600.0, "Part B"),
                    atom(600.0, "Part B"), // duplicate collapses
                ),
            ),
        )
        assertEquals(4, parsed.size)
        val opening = parsed.single { it.titles == listOf("Opening") }
        assertEquals(1, opening.depth)
        assertEquals(600.0, opening.endSecs!!, 0.001) // parent's end
        assertEquals(95.0, parsed.single { it.titles == listOf("Cold open") }.endSecs!!, 0.001)
    }

    @Test
    fun allOrderedOrHiddenEditionsYieldNoChapters() {
        assertTrue(chapters(edition(listOf(atom(0.0, "OP")), ordered = true)).isEmpty())
        assertTrue(chapters(edition(listOf(atom(0.0, "OP")), hidden = true)).isEmpty())
    }

    @Test
    fun segmentTitleClassifierMatchesIntrosRecapsAndRejectsLookalikes() {
        val intro = MkvChapterReader.SegmentKind.INTRO
        val recap = MkvChapterReader.SegmentKind.RECAP
        listOf(
            "OP", "op1", "OP 2", "Opening", "Opening Theme", "Opening Credits", "Main Titles",
            "Intro", "Title Sequence", "Theme Song", "02. Opening", "[OP]", "ＯＰ", "オープニング",
            "오프닝", "片头", "Vorspann", "Générique de début", "Apertura",
            "OP - Unravel", "Opening: Gurenge", "OP1 | Blue Bird", "Opening — Again",
        ).forEach { assertEquals(it, intro, MkvChapterReader.classifySegmentTitle(it)) }
        listOf(
            "Recap", "Previously", "Previously on...", "Previously on Breaking Bad", "Last Time",
            "Last time on Dragon Ball Z", "前回のあらすじ", "あらすじ", "Rückblick", "Zuvor bei Dark",
            "Résumé", "Anteriormente", "01 - Recap",
        ).forEach { assertEquals(it, recap, MkvChapterReader.classifySegmentTitle(it)) }
        listOf(
            "Opening Night", "Intro to Chemistry", "Operation", "Opus", "Previously Owned",
            "Recapture", "Prologue", "Avant", "Cold Open", "Teaser", "Preview", "Part A", "ED", "",
        ).forEach { assertNull(it, MkvChapterReader.classifySegmentTitle(it)) }
    }

    @Test
    fun findsEarliestValidSegmentsPerKindWithinBounds() {
        val dur = 1440.0
        val segs = MkvChapterReader.findSkipSegments(
            listOf(
                MkvChapterReader.Chapter(0.0, listOf("Recap")),
                MkvChapterReader.Chapter(45.0, listOf("Opening")),
                MkvChapterReader.Chapter(135.0, emptyList()), // untitled bounds the OP
                MkvChapterReader.Chapter(700.0, listOf("OP")), // later duplicate kind ignored
                MkvChapterReader.Chapter(790.0, listOf("Part B")),
                MkvChapterReader.Chapter(1300.0, listOf("ED")),
            ),
            dur,
        )
        assertEquals(2, segs.size)
        assertEquals(MkvChapterReader.SkipSegment(MkvChapterReader.SegmentKind.RECAP, 0.0, 45.0, true), segs[0])
        assertEquals(MkvChapterReader.SkipSegment(MkvChapterReader.SegmentKind.INTRO, 45.0, 135.0, true), segs[1])

        // Too short an episode, an over-long intro, a too-late intro, or no known end: nothing.
        assertTrue(MkvChapterReader.findSkipSegments(listOf(MkvChapterReader.Chapter(0.0, 90.0, listOf("OP"))), 299.0).isEmpty())
        assertTrue(MkvChapterReader.findSkipSegments(listOf(MkvChapterReader.Chapter(0.0, 200.0, listOf("OP"))), dur).isEmpty())
        assertTrue(MkvChapterReader.findSkipSegments(listOf(MkvChapterReader.Chapter(600.0, 690.0, listOf("OP"))), dur).isEmpty())
        assertTrue(MkvChapterReader.findSkipSegments(listOf(MkvChapterReader.Chapter(0.0, listOf("OP"))), dur).isEmpty())
        // Intro must end a minute before the end; a recap 15 s.
        assertTrue(MkvChapterReader.findSkipSegments(listOf(MkvChapterReader.Chapter(100.0, 245.0, listOf("OP"))), 300.0).isEmpty())
        assertEquals(
            1,
            MkvChapterReader.findSkipSegments(listOf(MkvChapterReader.Chapter(10.0, 40.0, listOf("Recap"))), 300.0).size,
        )
    }

    @Test
    fun overlappingRecapIsClippedToIntroOrDropped() {
        val intro = MkvChapterReader.SkipSegment(MkvChapterReader.SegmentKind.INTRO, 60.0, 150.0, true)
        val clipped = MkvChapterReader.combineRecapAndIntro(
            MkvChapterReader.SkipSegment(MkvChapterReader.SegmentKind.RECAP, 0.0, 90.0, true),
            intro,
        )
        assertEquals(60.0, clipped[0].endSecs, 0.001)
        assertEquals(intro, clipped[1])
        val dropped = MkvChapterReader.combineRecapAndIntro(
            MkvChapterReader.SkipSegment(MkvChapterReader.SegmentKind.RECAP, 57.0, 90.0, true),
            intro,
        )
        assertEquals(listOf(intro), dropped)
    }

    @Test
    fun zeroLengthMarkerNeverExpandsToNextSiblingAndTruncatedChaptersNeverInferEnds() {
        // Explicit zero-length bookmark (start == end == 10s) must stay zero-length rather than
        // borrowing the 90s sibling's start and becoming a false 80s auto-skip.
        val zeroParsed = chapters(
            edition(
                listOf(
                    atom(10.0, "Intro", end = 10.0),
                    atom(90.0, "Part A"),
                ),
            ),
        )
        assertEquals(2, zeroParsed.size)
        assertTrue(zeroParsed[0].hasExplicitEnd)
        assertEquals(10.0, zeroParsed[0].endSecs!!, 0.001)
        assertTrue(MkvChapterReader.findSkipSegments(zeroParsed, 1440.0).isEmpty())

        // Truncated Chapters element (declared size extends past the buffer) must not infer
        // sibling end times because an intervening atom may have been cut off.
        val fullPayload = edition(
            listOf(
                atom(0.0, "Opening"),
                atom(90.0, "Part A"),
                atom(700.0, "Part B"),
            ),
        )
        val fullElem = elem(0x1043A770, fullPayload)
        // Truncate inside Part B while keeping Opening + Part A intact.
        val truncatedElem = fullElem.copyOf(fullElem.size - 8)
        val truncParsed = MkvChapterReader.parseChaptersElement(truncatedElem)
        assertTrue(truncParsed.isNotEmpty())
        assertFalse(truncParsed[0].completeBoundary)
        assertNull(truncParsed[0].endSecs)
        assertTrue(MkvChapterReader.findSkipSegments(truncParsed, 1440.0).isEmpty())
    }

    // ---- English chapter names ---------------------------------------------------------------

    /** A `ChapterDisplay` with optional legacy `ChapLanguage` and IETF `ChapLanguageIETF` tags. */
    private fun display(title: String, langs: List<String> = emptyList(), ietf: List<String> = emptyList(), country: String? = null): ByteArray {
        val p = ByteArrayOutputStream()
        p.write(elem(0x85, title.toByteArray(StandardCharsets.UTF_8)))
        langs.forEach { p.write(elem(0x437C, it.toByteArray(StandardCharsets.US_ASCII))) }
        ietf.forEach { p.write(elem(0x437D, it.toByteArray(StandardCharsets.US_ASCII))) }
        if (country != null) p.write(elem(0x437E, country.toByteArray(StandardCharsets.US_ASCII)))
        return elem(0x80, p.toByteArray())
    }

    private fun multiAtom(start: Double, vararg displays: ByteArray): ByteArray {
        val p = ByteArrayOutputStream()
        p.write(elem(0x91, ns(start)))
        displays.forEach { p.write(it) }
        return elem(0xB6, p.toByteArray())
    }

    @Test
    fun englishDisplayTitleLeadsButEveryLanguageIsKept() {
        val parsed = chapters(
            edition(
                listOf(
                    multiAtom(0.0, display("Prologo", listOf("ita")), display("Prologue", listOf("eng"))),
                    multiAtom(300.0, display("Ouverture", listOf("fre")), display("Générique", listOf("fre")), display("Opening", ietf = listOf("en-US"))),
                    multiAtom(600.0, display("Kapitel 3", listOf("ger")), display("Night Drive")),
                ),
            ),
        )
        assertEquals(listOf("Prologue", "Prologo"), parsed[0].titles)
        assertEquals(listOf("Opening", "Ouverture", "Générique"), parsed[1].titles)
        // No language element means the spec's implied English, ahead of a labelled German one.
        assertEquals(listOf("Night Drive", "Kapitel 3"), parsed[2].titles)
    }

    @Test
    fun ietfOverridesTheLegacyCodeAndUndeterminedBeatsForeign() {
        val parsed = chapters(
            edition(
                listOf(
                    // Legacy says eng but the IETF tag (which wins) says Japanese.
                    multiAtom(0.0, display("オープニング", listOf("eng"), ietf = listOf("ja")), display("Ending", listOf("und"))),
                    multiAtom(300.0, display("Ending credits", listOf("zxx")), display("Abspann", listOf("deu"))),
                    multiAtom(600.0, display("Abspann", listOf("ger")), display("Générique", listOf("fre"))),
                    multiAtom(900.0, display("Credits", ietf = listOf("EN_gb"), country = "gb")),
                ),
            ),
        )
        assertEquals("Ending", parsed[0].titles.first())
        assertEquals(listOf("Ending credits", "Abspann"), parsed[1].titles)
        // Only foreign names: the file's own order stands.
        assertEquals(listOf("Abspann", "Générique"), parsed[2].titles)
        assertEquals(listOf("Credits"), parsed[3].titles)
    }

    @Test
    fun foreignCreditsTitleStillDetectedWhenEnglishLeads() {
        val parsed = chapters(
            edition(
                listOf(
                    multiAtom(0.0, display("Start", listOf("eng"))),
                    multiAtom(1300.0, display("Part 9", listOf("eng")), display("エンディング", listOf("jpn"))),
                ),
            ),
        )
        assertEquals("Part 9", parsed[1].titles.first())
        assertEquals(1300.0, MkvChapterReader.findCreditsStartSecs(parsed, 1420.0)!!, 0.001)
    }

    @Test
    fun displayLanguageRanks() {
        assertEquals(0, MkvChapterReader.displayLanguageRank(listOf("eng")))
        assertEquals(0, MkvChapterReader.displayLanguageRank(listOf("en")))
        assertEquals(0, MkvChapterReader.displayLanguageRank(listOf("en-GB")))
        assertEquals(0, MkvChapterReader.displayLanguageRank(listOf("fre", "eng")))
        assertEquals(1, MkvChapterReader.displayLanguageRank(emptyList()))
        assertEquals(2, MkvChapterReader.displayLanguageRank(listOf("und")))
        assertEquals(2, MkvChapterReader.displayLanguageRank(listOf("mul")))
        assertEquals(2, MkvChapterReader.displayLanguageRank(listOf("zxx")))
        assertEquals(3, MkvChapterReader.displayLanguageRank(listOf("ita")))
        // "enm" (Middle English) is not English for a chapter list.
        assertEquals(3, MkvChapterReader.displayLanguageRank(listOf("enm")))
    }

    // ---- Brain addon relays (docs/AIOSTREAMS.md, section 6) ------------------------------------

    @Test
    fun brainAddonMediaUrlsAreKnownByPathOnAnyHost() {
        for (url in listOf(
            "http://192.168.1.20:7420/api/v1/addons/media/abc123?t=grant",
            "https://brain.example.ts.net/api/v1/addons/media/abc123?t=grant",
            "http://[fd00::1]:7420/api/v1/addons/media/abc123",
            "HTTP://BRAIN.LAN:7420/api/v1/addons/media/abc123",
        )) {
            assertTrue(url, BrainUrls.isAddonMediaUrl(url))
        }
        for (url in listOf(
            null,
            "",
            "not a url",
            "/api/v1/addons/media/abc123",
            "http://192.168.1.20:7420/api/v1/streams/lan/abc123",
            "http://192.168.1.20:7420/api/v1/addons/media",
            "http://192.168.1.20:7420/api/v1/addons/mediax/abc123",
            "http://192.168.1.20:7420/x/api/v1/addons/media/abc123",
            "https://cdn.example/dl/movie.mkv?next=/api/v1/addons/media/abc123",
            "https://cdn.example/dl/movie.mkv#/api/v1/addons/media/abc123",
        )) {
            assertFalse(url.toString(), BrainUrls.isAddonMediaUrl(url))
        }
    }

    @Test
    fun chapterProbeSkipsAddonRelaysAndJudgesOtherUrlsAsBefore() {
        assertFalse(MkvChapterReader.isProbeEligibleUrl("http://brain.lan:7420/api/v1/addons/media/abc123?t=grant"))
        assertFalse(MkvChapterReader.isProbeEligibleUrl("http://brain.lan:7420/api/v1/addons/media/movie.mkv"))
        assertTrue(MkvChapterReader.isProbeEligibleUrl("http://brain.lan:7420/api/v1/streams/lan/abc123"))
        assertTrue(MkvChapterReader.isProbeEligibleUrl("https://cdn.example/dl/abc123?token=x"))
        assertTrue(MkvChapterReader.isProbeEligibleUrl("https://cdn.example/dl/movie.mkv"))
        assertFalse(MkvChapterReader.isProbeEligibleUrl("https://cdn.example/dl/movie.mp4"))
    }

    private fun armed(url: String, isLanUrl: Boolean = MkvIgnitionController.isLocalLanStreamUrl(url)) =
        MkvIgnitionController.ArmedSession(
            url = url,
            capsuleKey = null,
            isMkv = true,
            isLanUrl = isLanUrl,
            fastStartEnabled = false,
            cachedCapsule = null,
        )

    @Test
    fun mkvIgnitionNeitherDrainsNorPreopensAnAddonRelay() {
        val relay = armed("http://brain.lan:7420/api/v1/addons/media/abc123?t=grant")
        assertTrue(relay.isAddonRelay)
        assertFalse(relay.drainsBoundedRemainder)
        assertFalse(relay.mayPreopen)

        // Everything else is as before: a LAN brain stream skips only the drain, a CDN does both.
        val lan = armed("http://brain.lan:7420/api/v1/streams/lan/abc123")
        assertFalse(lan.isAddonRelay)
        assertFalse(lan.drainsBoundedRemainder)
        assertTrue(lan.mayPreopen)
        val cdn = armed("https://cdn.example/dl/movie.mkv")
        assertTrue(cdn.drainsBoundedRemainder)
        assertTrue(cdn.mayPreopen)
    }
}
