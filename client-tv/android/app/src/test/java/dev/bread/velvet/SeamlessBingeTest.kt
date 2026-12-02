package dev.bread.velvet

import androidx.media3.common.Player
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Test

class SeamlessBingeTest {
    private fun commit(
        present: Boolean = true,
        generation: Boolean = true,
        outgoing: Boolean = true,
        playbackId: Boolean = true,
        target: Boolean = true,
    ) = SeamlessBinge.commitBlocker(present, generation, outgoing, playbackId, target)

    private fun player(
        media: Boolean = true,
        holding: Boolean = false,
        session: Boolean = true,
        state: Int? = Player.STATE_READY,
        error: Boolean = false,
        count: Int = 1,
        expected: Boolean = true,
    ) = SeamlessBinge.playerBlocker(media, holding, session, state, error, count, expected)

    @Test
    fun aLiveCommitForThePlayingSessionAdopts() {
        assertNull(commit())
        assertNull(player())
        assertNull(player(state = Player.STATE_BUFFERING))
    }

    @Test
    fun everyStaleCommitFallsBackToAFreshStart() {
        assertEquals(SeamlessBinge.Blocker.NO_COMMIT, commit(present = false))
        assertEquals(SeamlessBinge.Blocker.STALE_COMMIT, commit(generation = false))
        assertEquals(SeamlessBinge.Blocker.OUTGOING_REPLACED, commit(outgoing = false))
        assertEquals(SeamlessBinge.Blocker.PLAYBACK_ID_CHANGED, commit(playbackId = false))
        assertEquals(SeamlessBinge.Blocker.TARGET_CHANGED, commit(target = false))
    }

    @Test
    fun eofOrAClearedPlayerDuringTheResolveFallsBack() {
        assertEquals(SeamlessBinge.Blocker.PLAYER_ENDED, player(state = Player.STATE_ENDED))
        assertEquals(SeamlessBinge.Blocker.PLAYER_CLEARED, player(state = Player.STATE_IDLE))
        assertEquals(SeamlessBinge.Blocker.PLAYER_CLEARED, player(state = null))
        assertEquals(SeamlessBinge.Blocker.PLAYER_CLEARED, player(count = 0))
        assertEquals(SeamlessBinge.Blocker.NOT_MEDIA, player(media = false))
        assertEquals(SeamlessBinge.Blocker.HOLDING_FALLBACK, player(holding = true))
        assertEquals(SeamlessBinge.Blocker.NO_SESSION, player(session = false))
        assertEquals(SeamlessBinge.Blocker.PLAYER_ERROR, player(error = true))
    }

    @Test
    fun onlyTheRegisteredSingleItemPlaylistIsAdopted() {
        assertEquals(SeamlessBinge.Blocker.UNEXPECTED_ITEM, player(count = 2))
        assertEquals(SeamlessBinge.Blocker.UNEXPECTED_ITEM, player(expected = false))
    }

    @Test
    fun theSuccessorIsLookedUpAndEverythingElsePrunedByIdHighestIndexFirst() {
        val ids = listOf("velvet-item-1", "velvet-item-2")
        assertEquals(1, SeamlessBinge.indexOfMediaId(ids, "velvet-item-2"))
        assertEquals(-1, SeamlessBinge.indexOfMediaId(ids, "velvet-item-9"))
        assertEquals(listOf(0), SeamlessBinge.pruneIndices(ids, "velvet-item-2"))
        assertEquals(listOf(3, 2, 0), SeamlessBinge.pruneIndices(listOf("a", "keep", "b", null), "keep"))
        assertEquals(emptyList<Int>(), SeamlessBinge.pruneIndices(listOf("keep"), "keep"))
    }
}
