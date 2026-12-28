package tv.getvelvet

/**
 * Pure-JVM classification and copy policy for playback outage recovery (States A/B/C/D).
 *
 * Product invariants:
 * - Never surface State C ("Brain has no internet") for local/LAN streams or while buffered video
 *   is still advancing. Only classify after playback actually stalled and ran out of buffer.
 * - Never consume backup sources or report `network_error` on States A, B, or C.
 */
enum class OutageCause {
    /** State A: TV has no active Wi-Fi or Ethernet link. */
    TV_OFFLINE,

    /** State B: TV has LAN link, but Velvet Brain failed health verification. */
    BRAIN_UNREACHABLE,

    /** State C: Brain answered `/health` with `wan: "offline"` (or `X-Velvet-Fault: brain_no_internet`) on an online stream. */
    BRAIN_NO_INTERNET,

    /** State D: TV, Brain, and required network path are healthy; the source itself failed. */
    SOURCE_FAILED,
}

object OutageRecovery {
    /** Stop automatic resume after 10 minutes so a film never restarts in an empty room. */
    const val MAX_AUTO_RESUME_MS = 10L * 60L * 1000L

    fun classify(
        tvLanConnected: Boolean,
        healthReply: HealthReply?,
        velvetFault: String?,
        streamRoute: String,
    ): OutageCause {
        if (!tvLanConnected) return OutageCause.TV_OFFLINE
        val isLocal = streamRoute == "local"
        val isOnline = streamRoute == "brain_online" || streamRoute == "direct_online"
        if (velvetFault == "brain_no_internet") {
            return if (isLocal) OutageCause.SOURCE_FAILED else OutageCause.BRAIN_NO_INTERNET
        }
        if (healthReply == null) return OutageCause.BRAIN_UNREACHABLE
        if (healthReply.wan == "offline" && isOnline) return OutageCause.BRAIN_NO_INTERNET
        return OutageCause.SOURCE_FAILED
    }

    fun holdNotice(cause: OutageCause, expiredAtSecs: Double? = null): String {
        if (expiredAtSecs != null) {
            return "Press Play to pick up at ${formatClock(expiredAtSecs)}"
        }
        return when (cause) {
            OutageCause.TV_OFFLINE -> "This TV is off your network. Check its Wi-Fi or cable — we’ll resume here."
            OutageCause.BRAIN_UNREACHABLE -> "Can’t reach your Velvet Brain. We’ll resume here when it’s back."
            OutageCause.BRAIN_NO_INTERNET -> "Velvet Brain has no internet. Check your router — we’ll resume here."
            OutageCause.SOURCE_FAILED -> "That source stopped. Trying another…"
        }
    }

    /**
     * True when a Brain-origin 401/403/404/410 should try one fenced `/streams/play` re-mint
     * (e.g. Brain restarted and rotated in-memory LAN/local/adapter ticket keys) before falling
     * back as a source failure. Capped at one attempt per session via [alreadyRetried].
     */
    fun shouldReauthorizeBrainUrl(
        httpStatus: Int?,
        isBrainOrigin: Boolean,
        hasCandidate: Boolean,
        alreadyRetried: Boolean,
    ): Boolean = isBrainOrigin && hasCandidate && !alreadyRetried && httpStatus in setOf(401, 403, 404, 410)

    /**
     * Carries a spent re-mint marker from [oldSessionKey] onto [newSessionKey] when Brain mints
     * a fresh playback ID during recovery, preventing an unbounded 4xx re-mint loop if the new
     * URL also fails before rendering a frame. Cleared once a frame actually renders.
     */
    fun carryReauthKey(currentKey: String?, oldSessionKey: String, newSessionKey: String): String? =
        if (currentKey == oldSessionKey) newSessionKey else currentKey

    /**
     * Whenever we have a candidate, always fence automatic recovery through `/streams/play` with
     * `expected_playback_id` so we honor cross-device handoff (409 SUPERSEDED) and survive Brain
     * restarts at the same IP. Only fall back to in-place `prepare()` for candidate-less streams.
     */
    fun needsFreshPlay(
        hasCandidate: Boolean,
        httpStatus: Int?,
        isBrainOrigin: Boolean,
        brainUrlChanged: Boolean,
    ): Boolean = hasCandidate || brainUrlChanged || (isBrainOrigin && httpStatus in setOf(401, 403, 404, 410))

    fun formatClock(positionSecs: Double): String {
        val total = positionSecs.toLong().coerceAtLeast(0L)
        val hours = total / 3600L
        val mins = (total % 3600L) / 60L
        val secs = total % 60L
        return if (hours > 0L) {
            String.format(java.util.Locale.US, "%d:%02d:%02d", hours, mins, secs)
        } else {
            String.format(java.util.Locale.US, "%d:%02d", mins, secs)
        }
    }
}
