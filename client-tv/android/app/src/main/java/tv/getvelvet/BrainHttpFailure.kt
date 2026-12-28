package tv.getvelvet

import okhttp3.ResponseBody
import org.json.JSONObject
import java.io.IOException
import java.time.Instant
import java.time.ZonedDateTime
import java.time.format.DateTimeFormatter

/** Playback, parental PIN, and blocked-content errors use the Brain's bounded, human-readable response. */
internal class BrainHttpFailure private constructor(
    val status: Int,
    val code: String?,
    val hint: String?,
    val serverMessage: String?,
    fallback: String,
    val profileConflict: String? = null,
    val attemptsLeft: Int? = null,
    val retryAfterSecs: Int? = null,
    val pinLength: Int? = null,
    val pinError: String? = null,
    val ownerName: String? = null,
    val provider: String? = null,
    val skipProvider: Boolean = false,
) : IOException(serverMessage ?: fallback) {
    val isContentBlocked: Boolean
        get() = status == 403 && code == "CONTENT_BLOCKED"

    val isBrainNoInternet: Boolean
        get() = status == 503 && code == "BRAIN_NO_INTERNET"

    val isSuperseded: Boolean
        get() = status == 409 && code == "SUPERSEDED"

    fun contentBlockedMessage(): String = serverMessage ?: "Not available on this profile."

    companion object {
        private const val MAX_ERROR_BYTES = 4096L
        private const val MAX_RETRY_AFTER_SECS = 86_400

        fun read(
            status: Int,
            path: String,
            body: ResponseBody?,
            retryAfterHeader: String? = null,
        ): BrainHttpFailure {
            val playback = path == "/api/v1/streams/play" ||
                path == "/api/v1/streams/resolve" ||
                path.startsWith("/api/v1/pins/")
            val structuredStatus = status == 403 || status == 423 || status == 429 || status == 503
            val error = if ((playback || status == 409 || structuredStatus) && body != null) {
                runCatching { JSONObject(BoundedBody.text(body, MAX_ERROR_BYTES)) }.getOrNull()
            } else {
                null
            }
            val conflict = (error?.opt("error") as? String)?.takeIf {
                status == 409 && (it == "profile_changed" || it == "playback_active")
            }
            val detail = error.takeIf { (playback || status == 409 || structuredStatus) && conflict == null }
            val code = (detail?.opt("code") as? String)?.takeIf {
                it.length in 1..64 && it.all { ch -> ch in 'A'..'Z' || ch in '0'..'9' || ch == '_' }
            }
            // Each PIN state needs its Brain code and status together, so an
            // untagged 423/429 (a proxy or rate limiter) never locks the keypad.
            val pinError = when {
                status == 403 && code == "PIN_REQUIRED" -> "required"
                status == 403 && code == "PIN_INVALID" -> "invalid"
                status == 429 && code == "PIN_LOCKED" -> "locked"
                else -> null
            }
            val attemptsLeft = detail?.intOrNull("attempts_left")?.takeIf { it >= 0 }
            val pinLength = detail?.intOrNull("pin_length")?.takeIf { it in 1..12 }
            val retryAfterSecs = (
                detail?.intOrNull("retry_after")?.takeIf { it >= 0 }
                    ?: detail?.intOrNull("retry_after_secs")?.takeIf { it >= 0 }
                    ?: parseRetryAfter(retryAfterHeader)
                )?.coerceAtMost(MAX_RETRY_AFTER_SECS)
            return BrainHttpFailure(
                status = status,
                code = code,
                hint = cleanText(detail?.opt("hint")),
                serverMessage = cleanText(detail?.opt("error")),
                fallback = if (playback) "HTTP $status" else "HTTP $status $path",
                profileConflict = conflict,
                attemptsLeft = attemptsLeft,
                retryAfterSecs = retryAfterSecs,
                pinLength = pinLength,
                pinError = pinError,
                ownerName = cleanText(detail?.opt("owner_name")),
                provider = (detail?.opt("provider") as? String)?.takeIf { it in ServiceNotices.names },
                skipProvider = detail?.opt("skip_provider") == true && ServiceNotices.providerFailure(code),
            )
        }

        private fun parseRetryAfter(header: String?): Int? {
            val trimmed = header?.trim()?.takeIf { it.isNotEmpty() } ?: return null
            trimmed.toLongOrNull()?.let { secs ->
                if (secs < 0L) return null
                return secs.coerceAtMost(MAX_RETRY_AFTER_SECS.toLong()).toInt()
            }
            return runCatching {
                val target = ZonedDateTime.parse(trimmed, DateTimeFormatter.RFC_1123_DATE_TIME).toInstant()
                val delta = target.epochSecond - Instant.now().epochSecond
                delta.coerceIn(0L, MAX_RETRY_AFTER_SECS.toLong()).toInt()
            }.getOrNull()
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
