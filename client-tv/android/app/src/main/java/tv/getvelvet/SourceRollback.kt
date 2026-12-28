package tv.getvelvet

import org.json.JSONObject

/**
 * Remembers the source a manual switch replaced until the new one proves itself, and decides
 * when to go back to it. Pure state: the host samples the player into [tick], reports failures,
 * and acts on the returned [Effect]. `client-tv/web-shell/js/source-rollback.js` is the same machine;
 * both replay `testdata/contract/source_rollback.json`.
 *
 * One revert at most: the restored source is never armed.
 */
internal class SourceRollback<T : Any> {
    enum class State { IDLE, STARTING, PROVING, SUSPENDED, REVERTING }

    enum class Reason { DECODE, START }

    enum class Effect {
        NONE,

        /** No progress for [STALL_MS]: hold the player and ask the outage classifier why. */
        CHECK_OUTAGE,

        /** Release the new source, then play [saved] once. */
        REVERT,

        /** The previous source is on screen again: say why ([reason]). */
        RESTORED,

        /** The previous source could not be restored. */
        FAILED,
    }

    var state = State.IDLE
        private set
    var saved: T? = null
        private set
    var reason = Reason.START
        private set

    /** Changes at every arm and end, so a late reply can tell it is no longer wanted. */
    var token = 0
        private set

    /** The new source is still on trial; its failure goes back to [saved]. */
    val armed get() = state == State.STARTING || state == State.PROVING || state == State.SUSPENDED
    val reverting get() = state == State.REVERTING
    val active get() = state != State.IDLE

    private var savedLocal = false
    private var restarted = false
    private var lastNowMs = 0L
    private var lastPositionMs = 0L
    private var idleMs = 0L
    private var provedMs = 0L

    /** The new source starts now. [local]: [saved] plays without the internet. */
    fun arm(saved: T, local: Boolean, nowMs: Long) {
        token++
        this.saved = saved
        savedLocal = local
        restarted = false
        start(nowMs)
    }

    private fun start(nowMs: Long) {
        state = State.STARTING
        lastNowMs = nowMs
        idleMs = 0L
        provedMs = 0L
    }

    /**
     * One player sample. [frame]: the current item has shown video. [playing]: it is meant to be
     * advancing (not paused, not behind another window); both clocks freeze otherwise.
     */
    fun tick(nowMs: Long, positionMs: Long, frame: Boolean, playing: Boolean): Effect {
        val elapsed = (nowMs - lastNowMs).coerceIn(0L, MAX_GAP_MS)
        val moved = positionMs - lastPositionMs
        lastNowMs = nowMs
        lastPositionMs = positionMs
        if (reverting && restarted) {
            if (playing) idleMs += elapsed
            if (!frame && idleMs < STALL_MS) return Effect.NONE
            end()
            return if (frame) Effect.RESTORED else Effect.FAILED
        }
        if (!playing || (state != State.STARTING && state != State.PROVING)) return Effect.NONE
        if (state == State.STARTING && frame) {
            state = State.PROVING
            idleMs = 0L
            return Effect.NONE
        }
        if (state == State.PROVING && moved != 0L) {
            idleMs = 0L
            // A seek moves the position too, by more than the clock did.
            if (moved > 0L && moved <= elapsed + SEEK_SLACK_MS) provedMs += minOf(moved, elapsed)
            if (provedMs >= PROVE_MS) end()
            return Effect.NONE
        }
        idleMs += elapsed
        if (idleMs < STALL_MS) return Effect.NONE
        state = State.SUSPENDED
        return Effect.CHECK_OUTAGE
    }

    /** The outage classifier holds the player: nothing is on trial until it answers. */
    fun suspend() {
        if (armed) state = State.SUSPENDED
    }

    /** The held source plays again, from the start of its trial, or of its wait for a picture. */
    fun resume(nowMs: Long) {
        if (state == State.SUSPENDED) start(nowMs) else idleMs = 0L
    }

    /** The hold is a real outage. Only a local source is worth going back to without the internet. */
    fun outage(noInternet: Boolean): Effect =
        if (state == State.SUSPENDED && noInternet && savedLocal) revert(Reason.START) else Effect.NONE

    /** The source itself failed. */
    fun fail(reason: Reason): Effect = when {
        armed -> revert(reason)
        reverting -> {
            end()
            Effect.FAILED
        }
        else -> Effect.NONE
    }

    private fun revert(reason: Reason): Effect {
        state = State.REVERTING
        this.reason = reason
        return Effect.REVERT
    }

    /**
     * [saved] is in the player and has yet to show a frame. It gets as long as the source it
     * stands in for did.
     */
    fun restarting() {
        if (!reverting) return
        restarted = true
        idleMs = 0L
    }

    /** Back, Stop, another pick, title or viewer, or another screen: nothing is owed any more. */
    fun cancel() {
        if (active) end()
    }

    private fun end() {
        token++
        state = State.IDLE
        saved = null
        restarted = false
    }

    companion object {
        const val TICK_MS = 500L
        const val PROVE_MS = 5_000L
        const val STALL_MS = 25_000L

        /** A sampling gap longer than this was the device sleeping, not the source stalling. */
        const val MAX_GAP_MS = 2_000L
        private const val SEEK_SLACK_MS = 1_000L

        const val FAILED_NOTICE = "Couldn't restore your previous source. Hold OK for other sources."

        fun notice(reason: Reason): String = when (reason) {
            Reason.DECODE -> "That source couldn't play. Back to your previous one."
            Reason.START -> "That source didn't start. Back to your previous one."
        }

        /** The unit [candidate] would open is the one [other] opens. Unknown is never "same". */
        fun sameSource(candidate: JSONObject, other: JSONObject): Boolean {
            fun text(c: JSONObject, key: String) = c.str(key)?.trim()?.lowercase()?.takeIf { it.isNotEmpty() }
            val hash = text(candidate, "info_hash")
            val otherHash = text(other, "info_hash")
            if (hash != null && otherHash != null) {
                fun service(c: JSONObject) = text(c, "debrid_provider") ?: text(c, "provider")
                return hash == otherHash && candidate.intOrNull("file_idx") == other.intOrNull("file_idx") &&
                    service(candidate) == service(other)
            }
            fun id(c: JSONObject) = c.str("id")?.takeIf { it.isNotBlank() } ?: c.str("direct_url")
            return id(candidate).let { it != null && it == id(other) }
        }

        fun canArm(rendered: Boolean, replayable: Boolean, sameUnit: Boolean, sameSource: Boolean): Boolean =
            rendered && replayable && sameUnit && !sameSource

        /** A season offer lapses minutes after its list was made; the file it chose does not. */
        fun savedCandidate(candidate: JSONObject): JSONObject = JSONObject(candidate.toString()).apply {
            for (key in SEASON_OFFER) remove(key)
        }

        private val SEASON_OFFER =
            listOf("season_choice", "season_pin", "season_revision", "season_work", "season_pick")
    }
}
