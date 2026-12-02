package dev.bread.velvet

import android.view.KeyEvent
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Test

/** Wave 2A wire pieces: media keys, `subtitle_timing`, and the subtitle search identity. */
class CinemaCraftProtocolTest {
    @Test
    fun nextAndPreviousKeysIncludingSkipKeysMapToRemoteKeys() {
        assertEquals(RemoteKey.NEXT, RemoteKey.fromKeyCode(KeyEvent.KEYCODE_MEDIA_NEXT))
        assertEquals(RemoteKey.NEXT, RemoteKey.fromKeyCode(KeyEvent.KEYCODE_MEDIA_SKIP_FORWARD))
        assertEquals(RemoteKey.PREVIOUS, RemoteKey.fromKeyCode(KeyEvent.KEYCODE_MEDIA_PREVIOUS))
        assertEquals(RemoteKey.PREVIOUS, RemoteKey.fromKeyCode(KeyEvent.KEYCODE_MEDIA_SKIP_BACKWARD))
        assertEquals(10, DpadAction.MEDIA_NEXT.code)
        assertEquals(11, DpadAction.MEDIA_PREV.code)
        assertEquals(DpadAction.MEDIA_NEXT, DpadAction.fromWire("media_next"))
        assertEquals(DpadAction.MEDIA_PREV, DpadAction.fromWire("media_prev"))
    }

    @Test
    fun mediaKeysHopOncePerPressDuringEnginePlaybackAndSwallowRepeats() {
        fun route(media: Boolean = true, engine: Boolean = true, down: Boolean = true, repeat: Int = 0) =
            MediaKeyRouting.route(media, engine, down, repeat)
        assertEquals(MediaKeyRouting.Route.FORWARD, route())
        assertEquals(MediaKeyRouting.Route.SWALLOW, route(repeat = 1))
        assertEquals(MediaKeyRouting.Route.SWALLOW, route(repeat = 7))
        assertEquals(MediaKeyRouting.Route.SWALLOW, route(down = false))
        // Outside playback, or on the fallback canvas, the platform keeps the key as before.
        assertEquals(MediaKeyRouting.Route.PASS_THROUGH, route(media = false))
        assertEquals(MediaKeyRouting.Route.PASS_THROUGH, route(engine = false))
        assertEquals(MediaKeyRouting.Route.PASS_THROUGH, route(media = false, down = false))
    }

    @Test
    fun subtitleTimingCarriesTheNewDesiredState() {
        assertEquals(EngineCommand.SubtitleTiming(true), EngineCommand.parse("""{"cmd":"subtitle_timing","original":true}"""))
        assertEquals(EngineCommand.SubtitleTiming(false), EngineCommand.parse("""{"cmd":"subtitle_timing","original":false}"""))
        assertNull(EngineCommand.parse("""{"cmd":"subtitle_timing"}"""))
        assertNull(EngineCommand.parse("""{"cmd":"subtitle_timing","original":"yes"}"""))
    }

    @Test
    fun subtitleSearchNamesThePlayingReleaseForHashAndSyncLeases() {
        val ctx = PlayContext("movie:603", "movie", "The Matrix", null, null, null)
        val withRelease = ctx.subtitleSearchRequest(listOf("en"), "The.Matrix.1999.mkv", "ABCDEF", 3)
        assertEquals("ABCDEF", withRelease.getString("info_hash"))
        assertEquals(3, withRelease.getInt("file_idx"))
        assertEquals("The.Matrix.1999.mkv", withRelease.getString("filename"))

        val bare = ctx.subtitleSearchRequest(listOf("en"), null, null, 3)
        assertFalse(bare.has("info_hash"))
        assertFalse(bare.has("file_idx"))
        assertFalse(ctx.subtitleSearchRequest(listOf("en"), null, "abc", -1).has("file_idx"))
    }
}
