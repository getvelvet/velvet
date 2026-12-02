package dev.bread.velvet

import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

class SubtitleSyncTest {
    private val timed = SubtitleSync.State.TIMED

    @Test
    fun offsetCopyUsesOneDecimalAndAnEnDashForNegatives() {
        assertEquals("Timed to this file · +1.4s", SubtitleSync.timingCopy(SubtitleSync.Status(timed, 1400), false))
        assertEquals("Timed to this file · –0.8s", SubtitleSync.timingCopy(SubtitleSync.Status(timed, -800), false))
        assertEquals("Timed to this file · –1.8s", SubtitleSync.timingCopy(SubtitleSync.Status(timed, -1800), false))
        assertEquals("+0.1s", SubtitleSync.formatOffset(50))
        assertEquals("+1.5s", SubtitleSync.formatOffset(1450))
        assertEquals("+1.4s", SubtitleSync.formatOffset(1449))
        assertEquals("+12.0s", SubtitleSync.formatOffset(12_000))
    }

    @Test
    fun aSidecarThatLoadsAfterThePollGaveUpEarnsOneMoreCycle() {
        val pending = SubtitleSync.Status(SubtitleSync.State.PENDING)
        fun reasks(
            loaded: String? = "a",
            active: String? = "a",
            polling: String? = null,
            finished: Boolean = true,
            status: SubtitleSync.Status? = pending,
            original: Boolean = false,
        ) = SubtitleSync.reasksAfterLoad(loaded, active, polling, finished, status, original)
        assertTrue(reasks())
        assertTrue(reasks(status = null))
        assertFalse("a running poll is only expedited", reasks(polling = "a"))
        assertFalse(reasks(finished = false))
        assertFalse("not the active synced track any more", reasks(active = "b"))
        assertFalse(reasks(loaded = null))
        assertFalse(reasks(original = true))
        assertFalse("already decided", reasks(status = SubtitleSync.Status(timed, 1400)))
    }

    @Test
    fun underFiftyMillisecondsCarriesNoNumber() {
        assertEquals("Timed to this file", SubtitleSync.timingCopy(SubtitleSync.Status(timed, 40), false))
        assertEquals("Timed to this file", SubtitleSync.timingCopy(SubtitleSync.Status(timed, -49), false))
        assertEquals("Timed to this file", SubtitleSync.timingCopy(SubtitleSync.Status(timed, null), false))
        assertEquals("Timed to this file · –0.1s", SubtitleSync.timingCopy(SubtitleSync.Status(timed, -50), false))
    }

    @Test
    fun frameRateConversionNamesTheSourceRate() {
        assertEquals("23.976", SubtitleSync.formatFps(23976))
        assertEquals("24", SubtitleSync.formatFps(24000))
        assertEquals("25", SubtitleSync.formatFps(25000))
        assertEquals("29.97", SubtitleSync.formatFps(29970))
        assertEquals("23.5", SubtitleSync.formatFps(23500))
        assertEquals(
            "Timed to this file · from 25 fps",
            SubtitleSync.timingCopy(SubtitleSync.Status(timed, offsetMs = -1800, fromFpsMilli = 25000), false),
        )
    }

    @Test
    fun onlyTimedOrOriginalChangesTheDetail() {
        assertNull(SubtitleSync.timingCopy(null, false))
        assertNull(SubtitleSync.timingCopy(SubtitleSync.Status(SubtitleSync.State.PENDING), false))
        assertNull(SubtitleSync.timingCopy(SubtitleSync.Status(SubtitleSync.State.UNCHANGED), false))
        assertNull(SubtitleSync.timingCopy(SubtitleSync.Status(SubtitleSync.State.UNAVAILABLE), false))
        assertEquals("Original timing", SubtitleSync.timingCopy(SubtitleSync.Status(timed, 1400), true))
        assertEquals("Original timing", SubtitleSync.timingCopy(null, true))
    }

    @Test
    fun statusParsesOffsetAndFpsOnlyWhenTimed() {
        assertEquals(
            SubtitleSync.Status(timed, -1800, 25000),
            SubtitleSync.parseStatus(JSONObject("""{"state":"timed","source":"mkv_cues","offset_ms":-1800,"from_fps_milli":25000}""")),
        )
        assertEquals(
            SubtitleSync.Status(SubtitleSync.State.UNAVAILABLE),
            SubtitleSync.parseStatus(JSONObject("""{"state":"unavailable","offset_ms":5,"reason":"no cues"}""")),
        )
        assertEquals(SubtitleSync.Status(SubtitleSync.State.PENDING), SubtitleSync.parseStatus(JSONObject("""{"state":"pending"}""")))
        assertNull(SubtitleSync.parseStatus(JSONObject("""{"state":"weird"}""")))
    }

    @Test
    fun sidecarCarriesTheLeaseUnlessOriginalTimingWasChosen() {
        val base = "http://192.168.1.10:7420/api/v1/subtitles/file/abc.srt"
        val id = "0123456789abcdef0123456789abcdef"
        assertEquals("$base?sync=$id", SubtitleSync.sidecarUrl(base, id, originalTiming = false))
        assertEquals(base, SubtitleSync.sidecarUrl(base, id, originalTiming = true))
        assertEquals(base, SubtitleSync.sidecarUrl(base, null, originalTiming = false))
    }

    @Test
    fun syncIdsAreValidatedBeforeTheyReachAUrl() {
        assertTrue(SubtitleSync.isValidSyncId("0123456789abcdef0123456789abcdef"))
        assertFalse(SubtitleSync.isValidSyncId(null))
        assertFalse(SubtitleSync.isValidSyncId("short"))
        assertFalse(SubtitleSync.isValidSyncId("0123456789abcdef&x=1"))
        assertFalse(SubtitleSync.isValidSyncId("a".repeat(129)))
    }

    @Test
    fun fileKeyPrefersTheReleaseThenFilenameThenThePath() {
        assertEquals("h:abcd:2", SubtitleSync.fileKey(" ABCD ", 2, "x.mkv", "http://cdn/a.mkv?token=1"))
        assertEquals("h:abcd:-1", SubtitleSync.fileKey("abcd", null, null, "http://cdn/a.mkv"))
        assertEquals("f:Show.S01E01.mkv", SubtitleSync.fileKey(null, null, "Show.S01E01.mkv", "http://cdn/a.mkv"))
        assertEquals("u:http://cdn/a.mkv", SubtitleSync.fileKey(null, null, "  ", "http://cdn/a.mkv?token=secret"))
    }

    private fun item(id: String, selected: Boolean, external: Boolean, detail: String) = TrackCatalog.SubtitleItem(
        id = id, label = id, detail = detail, format = "SRT", lang = "en", langName = "English",
        preferred = true, selected = selected, forced = false, sdh = false, commentary = false,
        external = external, isBitmap = false,
    )

    private fun catalog(vararg items: TrackCatalog.SubtitleItem) = TrackCatalog.BuiltCatalog(
        audioLabel = "English", subtitleLabel = "English", textDisabled = false, activeIsBitmap = false,
        unsupportedSubCount = 0, hasPreferredSub = true, preferredLangLabel = "English",
        externalStatus = "loaded", externalMessage = "", subtitleTracks = items.toList(), audioTracks = emptyList(),
    )

    @Test
    fun decorateRewritesOnlyTheActiveExternalTrackAndOffersTheEscape() {
        val base = catalog(
            item("0:0", selected = false, external = false, detail = "Full dialogue · Track 1"),
            item("ext:os1", selected = true, external = true, detail = "OpenSubtitles · Release"),
        )
        val timedCat = SubtitleSync.decorate(base, "ext:os1", hasLease = true, SubtitleSync.Status(timed, 1400), false)
        assertEquals("Timed to this file · +1.4s", timedCat.subtitleTracks[1].detail)
        assertEquals("Full dialogue · Track 1", timedCat.subtitleTracks[0].detail)
        assertEquals(SubtitleSync.Timing(available = true, original = false), timedCat.syncTiming)
        val json = JSONObject(timedCat.toJson())
        assertTrue(json.getJSONObject("sync_timing").getBoolean("available"))
        assertFalse(json.getJSONObject("sync_timing").getBoolean("original"))
        assertEquals("Timed to this file · +1.4s", json.getJSONArray("subtitle_tracks").getJSONObject(1).getString("detail"))

        val originalCat = SubtitleSync.decorate(base, "ext:os1", hasLease = true, SubtitleSync.Status(timed, 1400), true)
        assertEquals("Original timing", originalCat.subtitleTracks[1].detail)
        assertEquals(SubtitleSync.Timing(available = true, original = true), originalCat.syncTiming)
    }

    @Test
    fun noLeasePendingOrInactiveLeavesDetailsAndHidesTheEscape() {
        val base = catalog(item("ext:os1", selected = true, external = true, detail = "OpenSubtitles · Release"))
        for (decorated in listOf(
            SubtitleSync.decorate(base, "ext:os1", hasLease = true, SubtitleSync.Status(SubtitleSync.State.PENDING), false),
            SubtitleSync.decorate(base, "ext:os1", hasLease = true, SubtitleSync.Status(SubtitleSync.State.UNCHANGED), false),
            // Original timing was chosen for the file, but this track has no lease to switch to.
            SubtitleSync.decorate(base, "ext:os1", hasLease = false, null, true),
            SubtitleSync.decorate(base, null, hasLease = false, SubtitleSync.Status(timed, 1400), true),
        )) {
            assertEquals("OpenSubtitles · Release", decorated.subtitleTracks.single().detail)
            assertEquals(SubtitleSync.Timing.NONE, decorated.syncTiming)
        }
        val json = JSONObject(base.toJson()).getJSONObject("sync_timing")
        assertFalse(json.getBoolean("available"))
        assertFalse(json.getBoolean("original"))
    }
}
