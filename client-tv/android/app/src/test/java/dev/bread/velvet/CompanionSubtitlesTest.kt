@file:OptIn(UnstableApi::class)

package dev.bread.velvet

import android.graphics.Bitmap
import androidx.annotation.OptIn
import androidx.media3.common.C
import androidx.media3.common.Format
import androidx.media3.common.MediaLibraryInfo
import androidx.media3.common.MimeTypes
import androidx.media3.common.TrackGroup
import androidx.media3.common.text.Cue
import androidx.media3.common.util.UnstableApi
import androidx.media3.exoplayer.source.TrackGroupArray
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertSame
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [34])
class CompanionSubtitlesTest {

    private fun subFormat(
        id: String = "1",
        lang: String? = "en",
        label: String? = null,
        mime: String = MimeTypes.APPLICATION_MEDIA3_CUES,
        codecs: String? = MimeTypes.APPLICATION_SUBRIP,
        forced: Boolean = false,
        defaultFlag: Boolean = false,
        commentary: Boolean = false,
    ): Format = Format.Builder()
        .setId(id)
        .setLanguage(lang)
        .setLabel(label)
        .setSampleMimeType(mime)
        .setCodecs(codecs)
        .setSelectionFlags(
            (if (forced) C.SELECTION_FLAG_FORCED else 0) or
                (if (defaultFlag) C.SELECTION_FLAG_DEFAULT else 0),
        )
        .setRoleFlags(if (commentary) C.ROLE_FLAG_COMMENTARY else 0)
        .build()

    private fun cue(text: String): Cue = Cue.Builder().setText(text).build()

    @Test
    fun `Media3 version pin matches verified 1_6_1 DefaultTrackSelector ordering`() {
        // Council upgrade guard: CompanionTrackSelector relies on DefaultTrackSelector.selectTracks
        // invoking createTrackSelections after overrides/disabled-nulling and before configs[].
        assertEquals("1.6.1", MediaLibraryInfo.VERSION)
    }

    @Test
    fun `CompanionPolicy picks matching language embedded forced for Dune 4-track layout`() {
        val itForced = TrackGroup("0", subFormat(id = "0", lang = "ita", label = "Italian Forced", forced = true))
        val enForced = TrackGroup("1", subFormat(id = "1", lang = "eng", label = "English Forced", forced = true))
        val itFull = TrackGroup("2", subFormat(id = "2", lang = "ita", label = "Italian"))
        val enFull = TrackGroup("3", subFormat(id = "3", lang = "eng", label = "English"))
        val groups = TrackGroupArray(itForced, enForced, itFull, enFull)

        val enPick = CompanionPolicy.pickCompanion(
            primaryGroup = enFull,
            primaryFormat = enFull.getFormat(0),
            mappedGroups = groups,
            isGroupHandled = { true },
        )
        assertNotNull(enPick)
        assertSame(enForced, enPick!!.group)

        val itPick = CompanionPolicy.pickCompanion(
            primaryGroup = itFull,
            primaryFormat = itFull.getFormat(0),
            mappedGroups = groups,
            isGroupHandled = { true },
        )
        assertNotNull(itPick)
        assertSame(itForced, itPick!!.group)

        // Never overlays a companion onto a primary that is already Forced.
        assertNull(
            CompanionPolicy.pickCompanion(
                primaryGroup = enForced,
                primaryFormat = enForced.getFormat(0),
                mappedGroups = groups,
                isGroupHandled = { true },
            ),
        )
    }

    @Test
    fun `CompanionPolicy excludes ASS, Signs and Songs, commentary, and external sidecars`() {
        val enFull = TrackGroup("full", subFormat(id = "full", lang = "en", label = "English"))
        val signsSongs = TrackGroup("signs", subFormat(id = "signs", lang = "en", label = "Signs & Songs"))
        val assForced = TrackGroup(
            "ass",
            subFormat(id = "ass", lang = "en", label = "English Forced", codecs = MimeTypes.TEXT_SSA, forced = true),
        )
        val extForced = TrackGroup(
            "ext",
            subFormat(id = "1:ext:osv3-abc", lang = "en", label = "OpenSubtitles #3 · Forced", forced = true),
        )
        val commentaryForced = TrackGroup(
            "comm",
            subFormat(id = "comm", lang = "en", label = "Director Commentary Forced", forced = true, commentary = true),
        )
        val groups = TrackGroupArray(enFull, signsSongs, assForced, extForced, commentaryForced)

        assertNull(
            CompanionPolicy.pickCompanion(
                primaryGroup = enFull,
                primaryFormat = enFull.getFormat(0),
                mappedGroups = groups,
                isGroupHandled = { true },
            ),
        )

        // ASS primary also skips pairing even when an SRT forced track exists.
        val assFull = TrackGroup("assFull", subFormat(id = "assFull", lang = "en", codecs = MimeTypes.TEXT_SSA))
        val srtForced = TrackGroup("srtForced", subFormat(id = "srtForced", lang = "en", forced = true))
        assertNull(
            CompanionPolicy.pickCompanion(
                primaryGroup = assFull,
                primaryFormat = assFull.getFormat(0),
                mappedGroups = TrackGroupArray(assFull, srtForced),
                isGroupHandled = { true },
            ),
        )
    }

    @Test
    fun `CompanionPolicy prefers text forced over bitmap forced and rejects zh-Hans vs zh-Hant`() {
        val enFull = TrackGroup("full", subFormat(id = "full", lang = "en"))
        val pgsForced = TrackGroup("pgs", subFormat(id = "pgs", lang = "en", codecs = MimeTypes.APPLICATION_PGS, forced = true))
        val srtForced = TrackGroup("srt", subFormat(id = "srt", lang = "en", codecs = MimeTypes.APPLICATION_SUBRIP, forced = true))
        val pick = CompanionPolicy.pickCompanion(
            primaryGroup = enFull,
            primaryFormat = enFull.getFormat(0),
            mappedGroups = TrackGroupArray(enFull, pgsForced, srtForced),
            isGroupHandled = { true },
        )
        assertNotNull(pick)
        assertSame(srtForced, pick!!.group)

        assertFalse(CompanionPolicy.languagesCompatible("zh-Hans", "zh-Hant"))
        assertTrue(CompanionPolicy.languagesCompatible("zh-Hans", "zh-CN"))
        assertTrue(CompanionPolicy.languagesCompatible("es-419", "es-ES"))
    }

    @Test
    fun `CompanionPolicy skips embedded companion for Brain-merged online primary but allows unmerged online primary`() {
        val extPrimary = TrackGroup("ext", subFormat(id = "1:ext:osv3-full", lang = "en", label = "OpenSubtitles #1"))
        val embForced = TrackGroup("emb", subFormat(id = "0:1", lang = "en", label = "English Forced", forced = true))
        val groups = TrackGroupArray(extPrimary, embForced)

        // Brain already merged online Forced -> skip Renderer 2.
        assertNull(
            CompanionPolicy.pickCompanion(
                primaryGroup = extPrimary,
                primaryFormat = extPrimary.getFormat(0),
                mappedGroups = groups,
                isGroupHandled = { true },
                isBrainMergedExternal = { it == "ext:osv3-full" },
            ),
        )

        // Online Full with no online Forced -> embedded Forced fills gaps (Case d).
        val pick = CompanionPolicy.pickCompanion(
            primaryGroup = extPrimary,
            primaryFormat = extPrimary.getFormat(0),
            mappedGroups = groups,
            isGroupHandled = { true },
            isBrainMergedExternal = { false },
        )
        assertNotNull(pick)
        assertSame(embForced, pick!!.group)
    }

    @Test
    fun `ForcedOverlayMerger fills Fremen gap and yields SDH placeholder while never stacking dialogue`() {
        val merger = ForcedOverlayMerger()

        // 1. Gap in regular English Full -> Forced Fremen translation displays.
        val gap = merger.merge(emptyList(), listOf(cue("Lisan al Gaib!")), nowMs = 1_000L)
        assertEquals(listOf("Lisan al Gaib!"), gap.map { it.text.toString() })

        // 2. SDH placeholder on Full -> yields cleanly to Forced Harkonnen translation.
        val yielded = merger.merge(
            listOf(cue("- [speaks Harkonnen]")),
            listOf(cue("Bring me the Baron.")),
            nowMs = 3_000L,
        )
        assertEquals(listOf("Bring me the Baron."), yielded.map { it.text.toString() })

        // 3. Real English dialogue + distinct Forced line -> Team-Fable never-stack keeps primary only.
        val noStack = merger.merge(
            listOf(cue("Hold the ridge.")),
            listOf(cue("ARRAKEEN")),
            nowMs = 5_000L,
        )
        assertEquals(listOf("Hold the ridge."), noStack.map { it.text.toString() })

        // 4. Mixed SDH placeholder + real English dialogue -> keeps primary untouched (never stacks).
        val mixed = merger.merge(
            listOf(cue("- [speaks Harkonnen]\n- What did he say?")),
            listOf(cue("Kill them all.")),
            nowMs = 7_000L,
        )
        assertEquals(listOf("- [speaks Harkonnen]\n- What did he say?"), mixed.map { it.text.toString() })
    }

    @Test
    fun `ForcedOverlayMerger sticky-suppresses offset duplicate tails without blocking distinct short lines`() {
        val merger = ForcedOverlayMerger()

        // Primary shows "The sleeper must awaken." at t=10_000.
        val first = merger.merge(
            listOf(cue("The sleeper must awaken.")),
            emptyList(),
            nowMs = 10_000L,
        )
        assertEquals(listOf("The sleeper must awaken."), first.map { it.text.toString() })

        // 300ms later both overlap; companion gets sticky-suppressed.
        val overlap = merger.merge(
            listOf(cue("The sleeper must awaken.")),
            listOf(cue("The sleeper must awaken.")),
            nowMs = 10_300L,
        )
        assertEquals(listOf("The sleeper must awaken."), overlap.map { it.text.toString() })

        // At t=12_100 primary ends, companion still has 300ms tail -> MUST NOT flash!
        val tail = merger.merge(
            emptyList(),
            listOf(cue("The sleeper must awaken.")),
            nowMs = 12_100L,
        )
        assertTrue("Offset duplicate tail must stay suppressed", tail.isEmpty())

        // Companion ends, then a genuinely distinct short Fremen line arrives -> MUST display.
        merger.merge(emptyList(), emptyList(), nowMs = 12_500L)
        val distinct = merger.merge(
            emptyList(),
            listOf(cue("No.")),
            nowMs = 12_800L,
        )
        assertEquals(listOf("No."), distinct.map { it.text.toString() })
    }

    @Test
    fun `ForcedOverlayMerger resets history on backward seek`() {
        val merger = ForcedOverlayMerger()
        merger.merge(listOf(cue("Lisan al Gaib!")), emptyList(), nowMs = 20_000L)
        // Backward seek to t=5_000 clears recent history so cue at t=5_000 is not wrongly suppressed.
        val afterSeek = merger.merge(emptyList(), listOf(cue("Lisan al Gaib!")), nowMs = 5_000L)
        assertEquals(listOf("Lisan al Gaib!"), afterSeek.map { it.text.toString() })
    }

    @Test
    fun `ForcedOverlayMerger enforces strict gap-fill when any bitmap cue is involved`() {
        val merger = ForcedOverlayMerger()
        val bmp = Bitmap.createBitmap(4, 4, Bitmap.Config.ARGB_8888)
        val bmpCue = Cue.Builder()
            .setBitmap(bmp)
            .setPosition(0.5f)
            .setPositionAnchor(Cue.ANCHOR_TYPE_MIDDLE)
            .setLine(0.8f, Cue.LINE_TYPE_FRACTION)
            .setLineAnchor(Cue.ANCHOR_TYPE_END)
            .setSize(0.2f)
            .setBitmapHeight(0.1f)
            .build()

        // Primary has text (even bracketed) + companion is bitmap -> primary wins.
        val withPrimary = merger.merge(listOf(cue("Hello")), listOf(bmpCue), nowMs = 1_000L)
        assertEquals(1, withPrimary.size)
        assertEquals("Hello", withPrimary[0].text.toString())

        // Primary empty + companion is bitmap -> bitmap fills the gap.
        val gapFill = merger.merge(emptyList(), listOf(bmpCue), nowMs = 2_000L)
        assertEquals(1, gapFill.size)
        assertNotNull(gapFill[0].bitmap)
    }
}
