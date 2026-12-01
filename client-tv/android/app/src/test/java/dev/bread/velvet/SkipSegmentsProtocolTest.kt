package dev.bread.velvet

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** Wire contracts for Skip Intro / Skip Recap shared with the engine, the Brain and the web remote. */
class SkipSegmentsProtocolTest {
    @Test
    fun skipSegmentsModeParsesLeniently() {
        assertEquals(SkipSegmentsMode.ASK, SkipSegmentsMode.fromWire("ask"))
        assertEquals(SkipSegmentsMode.AUTO_INTROS, SkipSegmentsMode.fromWire(" Auto_Intros "))
        assertEquals(SkipSegmentsMode.AUTO_ALL, SkipSegmentsMode.fromWire("auto_all"))
        assertEquals(SkipSegmentsMode.OFF, SkipSegmentsMode.fromWire("OFF"))
        assertEquals(SkipSegmentsMode.ASK, SkipSegmentsMode.fromWire("sometimes"))
        assertEquals(SkipSegmentsMode.ASK, SkipSegmentsMode.fromWire(null))
        assertEquals(SkipSegmentsMode.ASK, PlaybackSettings().skipSegments)
    }

    @Test
    fun playbackSettingsAndOverlayStateCarrySkipFields() {
        val settings = EngineCommand.parse(
            """{"cmd":"set_playback_settings","audio_output":"auto","audio_lang":"en","seek_step_secs":15,"instant_trailer":false,"reduced_motion":false,"skip_segments":"auto_all"}""",
        ) as EngineCommand.SetPlaybackSettings
        assertEquals(SkipSegmentsMode.AUTO_ALL, settings.skipSegments)
        val legacy = EngineCommand.parse(
            """{"cmd":"set_playback_settings","audio_output":"auto","audio_lang":"en","seek_step_secs":15,"instant_trailer":false,"reduced_motion":false}""",
        ) as EngineCommand.SetPlaybackSettings
        assertEquals(SkipSegmentsMode.ASK, legacy.skipSegments)

        val overlay = EngineCommand.parse(
            """{"cmd":"playback_overlay_state","tray_open":false,"up_next_visible":false,"post_episode_active":false,"skip_visible":true,"skip_undo_kind":"Recap","skip_undo_seq":4,"skip_consumed_mask":2}""",
        ) as EngineCommand.PlaybackOverlayState
        assertTrue(overlay.skipVisible)
        assertEquals("recap", overlay.skipUndoKind)
        assertEquals(4, overlay.skipUndoSeq)
        assertEquals(2, overlay.skipConsumedMask)
        val credits = EngineCommand.parse(
            """{"cmd":"playback_overlay_state","tray_open":true,"up_next_visible":false,"post_episode_active":false,"skip_undo_kind":"credits","skip_undo_seq":5}""",
        ) as EngineCommand.PlaybackOverlayState
        assertFalse(credits.skipVisible)
        assertEquals("credits", credits.skipUndoKind)
        assertEquals(5, credits.skipUndoSeq)
        val preview = EngineCommand.parse(
            """{"cmd":"playback_overlay_state","tray_open":false,"up_next_visible":false,"post_episode_active":false,"skip_undo_kind":"preview","skip_undo_seq":6}""",
        ) as EngineCommand.PlaybackOverlayState
        assertEquals("preview", preview.skipUndoKind)
        val unknown = EngineCommand.parse(
            """{"cmd":"playback_overlay_state","tray_open":true,"up_next_visible":false,"post_episode_active":false,"skip_undo_kind":"bogus"}""",
        ) as EngineCommand.PlaybackOverlayState
        assertFalse(unknown.skipVisible)
        assertNull(unknown.skipUndoKind) // unknown kinds are dropped
        assertEquals(0, unknown.skipUndoSeq)
        assertEquals(0, unknown.skipConsumedMask)

        val boundSeek = EngineCommand.parse(
            """{"cmd":"seek","secs":180.25,"relative":false,"playback_id":"pb-77"}""",
        ) as EngineCommand.Seek
        assertEquals(180.25, boundSeek.secs, 0.001)
        assertFalse(boundSeek.relative)
        assertEquals("pb-77", boundSeek.playbackId)
    }

    @Test
    fun remoteSkipSegmentEventTargetsThisTvOnly() {
        assertEquals(
            RemoteCommand.SkipSegment("pb-1", "seg:intro:90000:180000"),
            RemoteCommand.parse(
                """{"type":"skip_segment","target_device_id":"tv-1","playback_id":"pb-1","offer_id":"seg:intro:90000:180000"}""",
                "tv-1",
            ),
        )
        assertNull(
            RemoteCommand.parse(
                """{"type":"skip_segment","target_device_id":"tv-2","playback_id":"pb-1","offer_id":"x"}""",
                "tv-1",
            ),
        )
        assertNull(RemoteCommand.parse("""{"type":"skip_segment","target_device_id":"tv-1","playback_id":"pb-1"}""", "tv-1"))
    }

    @Test
    fun nowPlayingSerializesSkipOfferOnlyWhenPresent() {
        val offer = SkipOffer("pb-1", "seg:intro:90000:180000", "intro", "Skip intro")
        val withOffer = DeviceStates.nowPlaying(
            "series:1", "Show", "S1 · E2", 95.0, 1440.0, false, "1080p",
            skipOffer = offer, playbackId = "pb-1",
        )
        assertEquals("pb-1", withOffer.getString("playback_id"))
        val json = withOffer.getJSONObject("skip_offer")
        assertEquals("pb-1", json.getString("playback_id"))
        assertEquals("seg:intro:90000:180000", json.getString("offer_id"))
        assertEquals("intro", json.getString("kind"))
        assertEquals("Skip intro", json.getString("label"))
        assertFalse(json.has("is_undo"))

        val undo = SkipOffer("pb-1", "undo:intro:3", "intro", "Watch intro", isUndo = true).toJson()
        assertTrue(undo.getBoolean("is_undo"))

        val without = DeviceStates.nowPlaying("series:1", "Show", null, 95.0, 1440.0, false, "1080p")
        assertFalse(without.has("skip_offer"))
        assertFalse(without.has("playback_id"))

        // A new or withdrawn offer (or new playback_id) goes out at once; no offer keeps the legacy key unchanged.
        val base = DeviceStates.changeKey("player", false, "Show", "1080p", 1440.0, null)
        assertEquals(base, DeviceStates.changeKey("player", false, "Show", "1080p", 1440.0, null, skipOffer = null))
        assertNotEquals(base, DeviceStates.changeKey("player", false, "Show", "1080p", 1440.0, null, skipOffer = offer))
        assertNotEquals(base, DeviceStates.changeKey("player", false, "Show", "1080p", 1440.0, null, playbackId = "pb-1"))
    }

    @Test
    fun brainEpisodeSegmentsParseLeniently() {
        val parsed = VelvetBrainClient.EpisodeSegments.parse(
            """
            {"segments":[
              {"kind":"recap","source":"intro_db","start_ms":0,"end_ms":34000},
              {"kind":"intro","source":"chapter","start_ms":34000,"end_ms":124500},
              {"kind":"credits","source":"intro_db","start_ms":1,"end_ms":2},
              {"kind":"intro","start_ms":5000,"end_ms":4000},
              {"kind":"intro","end_ms":4000}
            ],"outro_start_ms":1320000}
            """.trimIndent(),
        )
        assertEquals(2, parsed.segments.size)
        assertEquals(
            VelvetBrainClient.EpisodeSegment(MkvChapterReader.SegmentKind.RECAP, "intro_db", 0.0, 34.0),
            parsed.segments[0],
        )
        assertEquals(124.5, parsed.segments[1].endSecs, 0.0)
        assertEquals(1320.0, parsed.outroStartSecs!!, 0.0)

        assertEquals(VelvetBrainClient.EpisodeSegments.EMPTY, VelvetBrainClient.EpisodeSegments.parse("not json"))
        assertEquals(VelvetBrainClient.EpisodeSegments.EMPTY, VelvetBrainClient.EpisodeSegments.parse("{}"))
        assertNull(VelvetBrainClient.EpisodeSegments.parse("""{"segments":[],"outro_start_ms":null}""").outroStartSecs)
    }
}
