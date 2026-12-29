package tv.getvelvet

import androidx.media3.common.Player

/**
 * Seamless binge (Wave 2A contract §7, Sol B1/B4/B5): the pure part of deciding whether a
 * committed next episode may be adopted into the SAME ExoPlayer, and how the playlist is pruned
 * afterwards. Anything that blocks adoption falls back to the ordinary fresh start
 * ([VelvetPlaybackController.playMedia]), which is exactly the pre-Wave-2A path.
 *
 * Commit rules (B1): `/streams/play` only runs behind a Play Next press or a valid countdown
 * expiry, so a commit is captured at that moment, scoped to the outgoing playback id and the
 * exact play generation, and nothing is ever pre-appended into the active playlist. The engine
 * marks those commands `binge` with the playback id they were pressed on; tray and resume picks
 * never carry it, and a binge stamped with any other id than the live one is dropped outright (no
 * watch mark, no restart). The intended successor is checked before resolving (it must be the
 * queue's own known next episode; no queue means no adoption) and again before adoption
 * ([Blocker.TARGET_CHANGED]).
 *
 * [CreditsPin] is a provisional reference only. Only a matching commit may send it through
 * ordinary playback, and the player always consumes the play response.
 */
internal object SeamlessBinge {
    enum class Blocker {
        /** No Play Next / countdown commit is pending for this start. */
        NO_COMMIT,

        /** Another play superseded the commit (play generation moved on). */
        STALE_COMMIT,

        /** The outgoing session is gone (EOF closed it, Stop, or another title replaced it). */
        OUTGOING_REPLACED,

        /** The playback id the commit was scoped to is no longer the one playing. */
        PLAYBACK_ID_CHANGED,

        /** The resolved item is not the successor the commit was pressed for. */
        TARGET_CHANGED,

        NOT_MEDIA,
        HOLDING_FALLBACK,
        NO_SESSION,

        /** STATE_IDLE or an empty playlist: the player was stopped or cleared during the resolve. */
        PLAYER_CLEARED,

        /** STATE_ENDED: the outgoing episode reached EOF during the resolve. */
        PLAYER_ENDED,
        PLAYER_ERROR,

        /** The playlist is not exactly the one item the outgoing session registered. */
        UNEXPECTED_ITEM,

        /** Effective Dolby Vision policy changed since the outgoing item prepared. */
        VIDEO_POLICY_CHANGED,
    }

    /** Why the captured commit no longer applies to this start, or null when it does. */
    fun commitBlocker(
        commitPresent: Boolean,
        generationMatches: Boolean,
        outgoingStillCurrent: Boolean,
        playbackIdMatches: Boolean,
        targetMatches: Boolean,
    ): Blocker? = when {
        !commitPresent -> Blocker.NO_COMMIT
        !generationMatches -> Blocker.STALE_COMMIT
        !outgoingStillCurrent -> Blocker.OUTGOING_REPLACED
        !playbackIdMatches -> Blocker.PLAYBACK_ID_CHANGED
        !targetMatches -> Blocker.TARGET_CHANGED
        else -> null
    }

    /** Why the live player cannot take a successor in place, or null when it can. */
    fun playerBlocker(
        modeIsMedia: Boolean,
        holdingForFallback: Boolean,
        hasSession: Boolean,
        playerState: Int?,
        hasPlayerError: Boolean,
        mediaItemCount: Int,
        currentIsExpected: Boolean,
    ): Blocker? = when {
        !modeIsMedia -> Blocker.NOT_MEDIA
        holdingForFallback -> Blocker.HOLDING_FALLBACK
        !hasSession -> Blocker.NO_SESSION
        playerState == null || playerState == Player.STATE_IDLE || mediaItemCount == 0 -> Blocker.PLAYER_CLEARED
        playerState == Player.STATE_ENDED -> Blocker.PLAYER_ENDED
        hasPlayerError -> Blocker.PLAYER_ERROR
        mediaItemCount != 1 || !currentIsExpected -> Blocker.UNEXPECTED_ITEM
        else -> null
    }

    /** Index of the item registered as [id], looked up after the append rather than assumed. */
    fun indexOfMediaId(ids: List<String?>, id: String): Int = ids.indexOf(id)

    /** Indices to remove (descending, so each removal keeps the rest valid) so only [keepId] remains. */
    fun pruneIndices(ids: List<String?>, keepId: String): List<Int> =
        ids.indices.filter { ids[it] != keepId }.sortedDescending()
}
