package dev.bread.velvet

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class PlaybackInfoPayloadsTest {
    private fun ch(start: Double, vararg titles: String, depth: Int = 0) =
        MkvChapterReader.Chapter(startSecs = start, titles = titles.toList(), depth = depth)

    @Test
    fun thePrintTakesTheBadgeOnlyWhilePausedAndNeverOverATrackNote() {
        val print = "4K · Dolby Vision P8 · TrueHD 7.1 · 62 Mbps · Remux"
        val route = "4K · AC-3 5.1 · Optical native"
        assertEquals(print, PlaybackInfoPayloads.osdBadge(print, media = true, paused = true, routeBadge = route, shown = route))
        // Playing: the route truth (what reaches the receiver) stays.
        assertEquals(route, PlaybackInfoPayloads.osdBadge(print, media = true, paused = false, routeBadge = route, shown = route))
        // A track note after cycling wins for its 3 s.
        assertEquals("English SDH", PlaybackInfoPayloads.osdBadge(print, media = true, paused = true, routeBadge = route, shown = "English SDH"))
        assertEquals(route, PlaybackInfoPayloads.osdBadge(null, media = true, paused = true, routeBadge = route, shown = route))
        assertEquals("TRAILER", PlaybackInfoPayloads.osdBadge(print, media = false, paused = true, routeBadge = "TRAILER", shown = "TRAILER"))
    }

    @Test
    fun resetIsEmptyChaptersNoPrintUnverified() {
        val o = JSONObject(PlaybackInfoPayloads.RESET_JSON)
        assertEquals(0, o.getJSONArray("chapters").length())
        assertTrue(o.isNull("print"))
        assertFalse(o.getBoolean("print_verified"))
    }

    @Test
    fun chaptersAreSortedAndTitledByTheFirstDisplayEntry() {
        val out = PlaybackInfoPayloads.chapters(
            listOf(ch(600.0, "Finale", "Finale (fr)"), ch(0.0, "Prologue"), ch(312.5)),
        )
        assertEquals(listOf(0.0, 312.5, 600.0), out.map { it.startSecs })
        assertEquals(listOf("Prologue", "", "Finale"), out.map { it.title })
    }

    @Test
    fun startsWithinHalfASecondOfThePreviousKeptStartAreDropped() {
        val out = PlaybackInfoPayloads.chapters(
            listOf(ch(0.0, "A"), ch(0.3, "dup"), ch(0.6, "B"), ch(10.0, "C"), ch(10.49, "dup"), ch(10.5, "D")),
        )
        // 0.6 is measured from the kept 0.0, not the dropped 0.3; exactly 0.5 apart is kept.
        assertEquals(listOf("A", "B", "C", "D"), out.map { it.title })
    }

    @Test
    fun nestedAtomAtTheSameStartKeepsTheParent() {
        val out = PlaybackInfoPayloads.chapters(listOf(ch(90.0, "Child", depth = 1), ch(90.0, "Parent", depth = 0)))
        assertEquals(listOf("Parent"), out.map { it.title })
    }

    @Test
    fun atMost128ChaptersAndNonFiniteStartsIgnored() {
        val raw = (0 until 300).map { ch(it * 2.0, "Chapter $it") } + ch(Double.NaN, "bad") + ch(-1.0, "neg")
        val out = PlaybackInfoPayloads.chapters(raw)
        assertEquals(PlaybackInfoPayloads.MAX_CHAPTERS, out.size)
        assertEquals("Chapter 0", out.first().title)
        assertEquals("Chapter 127", out.last().title)
    }

    @Test
    fun hostileTitlesAreBoundedWithoutSplittingASurrogatePair() {
        val long = "x".repeat(255) + "🎬" + "tail"
        val title = PlaybackInfoPayloads.chapters(listOf(ch(0.0, long))).single().title
        assertEquals(255, title.length)
    }

    @Test
    fun buildCarriesPrintAndVerifiedFromWhyBitZero() {
        val chapters = PlaybackInfoPayloads.chapters(listOf(ch(0.0, "Prologue"), ch(312.5)))
        val print = "4K · Dolby Vision P8 · TrueHD 7.1 · 62 Mbps · Remux"
        val o = JSONObject(PlaybackInfoPayloads.build(chapters, print, PlaybackInfoPayloads.printVerified(5L)))
        val list = o.getJSONArray("chapters")
        assertEquals(2, list.length())
        assertEquals(312.5, list.getJSONObject(1).getDouble("start"), 0.0)
        assertEquals("", list.getJSONObject(1).getString("title"))
        assertEquals(print, o.getString("print"))
        assertTrue(o.getBoolean("print_verified"))

        assertFalse(PlaybackInfoPayloads.printVerified(2L))
        assertFalse(PlaybackInfoPayloads.printVerified(null))
        // u32 values above Int.MAX_VALUE keep their low bit.
        assertTrue(PlaybackInfoPayloads.printVerified(0xFFFF_FFFFL))
    }

    @Test
    fun noPrintIsNullAndNeverVerified() {
        val o = JSONObject(PlaybackInfoPayloads.build(emptyList(), "   ", printVerified = true))
        assertTrue(o.isNull("print"))
        assertFalse(o.getBoolean("print_verified"))
    }

    @Test
    fun startsAreRoundedToMilliseconds() {
        val o = JSONObject(PlaybackInfoPayloads.build(listOf(PlaybackInfoPayloads.Chapter(1.23456789, "t")), null, false))
        assertEquals(1.235, o.getJSONArray("chapters").getJSONObject(0).getDouble("start"), 0.0)
    }
}
