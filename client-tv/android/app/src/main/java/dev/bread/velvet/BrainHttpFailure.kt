package dev.bread.velvet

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
) : IOException(serverMessage ?: fallback) {
    companion object {
        private const val MAX_ERROR_BYTES = 4096L

        fun read(status: Int, path: String, body: ResponseBody?): BrainHttpFailure {
            val playback = path == "/api/v1/streams/play" || path.startsWith("/api/v1/pins/")
            val error = if (playback && body != null) {
                runCatching { JSONObject(BoundedBody.text(body, MAX_ERROR_BYTES)) }.getOrNull()
            } else {
                null
            }
            val code = (error?.opt("code") as? String)?.takeIf {
                it.length in 1..64 && it.all { ch -> ch in 'A'..'Z' || ch in '0'..'9' || ch == '_' }
            }
            return BrainHttpFailure(
                status, code, cleanText(error?.opt("hint")), cleanText(error?.opt("error")),
                if (playback) "HTTP $status" else "HTTP $status $path",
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
