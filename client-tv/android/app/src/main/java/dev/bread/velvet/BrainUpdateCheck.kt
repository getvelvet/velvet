package dev.bread.velvet

/**
 * Lazy, silent Brain release check behind Settings › System › About.
 *
 * Reads `GET /api/v1/system/update`, a cache-only read on the Brain (it never makes the Brain
 * call GitHub), and hands the body to the engine verbatim. The engine parses it once in Zig
 * and shows a notice only when the Brain says a newer release exists. Everything else
 * (pending, disabled, up to date, offline, 401/404, timeouts, junk) is silent.
 */
internal object BrainUpdateCheck {
    const val PATH = "/api/v1/system/update"

    /** Well past first paint and the first live home, so it never competes with cold start or browse. */
    const val DELAY_MS = 15_000L

    const val CONNECT_TIMEOUT_MS = 3_000L
    const val READ_TIMEOUT_MS = 3_000L
    const val CALL_TIMEOUT_MS = 5_000L

    /** The engine payload: the Brain's JSON object verbatim, or `""` (clears the notice) for anything else. */
    fun engineJson(body: String?): String {
        val trimmed = body?.trim().orEmpty()
        return if (trimmed.startsWith("{") && trimmed.endsWith("}")) trimmed else ""
    }
}
