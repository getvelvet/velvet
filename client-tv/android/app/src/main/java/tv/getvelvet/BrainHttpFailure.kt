package tv.getvelvet

import okhttp3.ResponseBody
import org.json.JSONObject
import java.io.IOException

/** Playback errors use the Brain's bounded, human-readable response. */
internal class BrainHttpFailure private constructor(
    val status: Int,
    val code: String?,
    val hint: String?,
    val serverMessage: String?,
    fallback: String,
    val profileConflict: String? = null,
) : IOException(serverMessage ?: fallback) {
    companion object {
        private const val MAX_ERROR_BYTES = 4096L

        fun read(status: Int, path: String, body: ResponseBody?): BrainHttpFailure {
            val playback = path == "/api/v1/streams/play" || path.startsWith("/api/v1/pins/")
            val error = if ((playback || status == 409) && body != null) {
                runCatching { JSONObject(BoundedBody.text(body, MAX_ERROR_BYTES)) }.getOrNull()
            } else {
                null
            }
            val conflict = (error?.opt("error") as? String)?.takeIf {
                status == 409 && (it == "profile_changed" || it == "playback_active")
            }
            val detail = error.takeIf { playback && conflict == null }
            val code = (detail?.opt("code") as? String)?.takeIf {
                it.length in 1..64 && it.all { ch -> ch in 'A'..'Z' || ch in '0'..'9' || ch == '_' }
            }
            return BrainHttpFailure(
                status, code, cleanText(detail?.opt("hint")), cleanText(detail?.opt("error")),
                if (playback) "HTTP $status" else "HTTP $status $path",
                profileConflict = conflict,
            )
        }

        private fun cleanText(value: Any?): String? {
            val text = value as? String ?: return null
            return text.mapNotNull { ch ->
                when {
                    ch.isWhitespace() -> ' '
                    ch.isISOControl() || Character.getType(ch) == Character.FORMAT.toInt() -> null
                    else -> ch
                }
            }.joinToString("").trim().take(240).trimEnd().takeIf { it.isNotEmpty() }
        }
    }
}
