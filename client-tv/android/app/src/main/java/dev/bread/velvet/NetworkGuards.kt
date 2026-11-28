package dev.bread.velvet

import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.ResponseBody
import java.io.IOException
import java.net.InetAddress

// Limits on what the network is allowed to do to this TV (no Android types).

class ResponseTooLargeException : IOException("Response exceeded size limit")

/** Whole-body reads with a ceiling, so no server can exhaust a 32-bit heap. */
object BoundedBody {
    const val MAX_JSON_BYTES = 4L * 1024 * 1024
    const val MAX_ARTWORK_BYTES = 12L * 1024 * 1024

    /** The limit applies to the decoded stream, so neither chunking nor gzip gets around it. */
    fun bytes(body: ResponseBody, limit: Long): ByteArray {
        if (body.contentLength() > limit) throw ResponseTooLargeException()
        val source = body.source()
        if (source.request(limit + 1)) throw ResponseTooLargeException()
        return source.readByteArray()
    }

    fun text(body: ResponseBody, limit: Long): String {
        val charset = body.contentType()?.charset(Charsets.UTF_8) ?: Charsets.UTF_8
        return String(bytes(body, limit), charset).removePrefix("\uFEFF")
    }
}

/**
 * Stream and trailer URLs come from scrapers and third-party APIs, so they must not be able
 * to point the player at this TV or its LAN. The configured brain's host is the exception.
 *
 * This checks the URL as written. It does not resolve names, and Media3 follows same-protocol
 * redirects itself without coming back here.
 */
object PlaybackUrlGuard {
    /**
     * The URL to give the player, or null if it is not allowed. It is returned normalised: the
     * player parses URLs differently from this check (`\` and `@` especially), so it must
     * only ever see the form that was checked.
     */
    fun sanitize(url: String, brainUrl: String): String? {
        if (!BrainUrls.isHttp(url)) return null
        val parsed = url.toHttpUrlOrNull() ?: return null
        val brainHost = brainUrl.toHttpUrlOrNull()?.host
        return parsed.toString().takeIf { parsed.host == brainHost || !isLocalHost(parsed.host) }
    }

    /** [host] is an `HttpUrl.host`: lower case, and IPv6 without brackets. */
    private fun isLocalHost(host: String): Boolean {
        val name = host.trimEnd('.')
        if (name == "localhost" || name.endsWith(".localhost") || name == "localhost.localdomain") return true
        if (':' in name) return isLocalIpv6(name)
        // Only a name ending in a number can be an IPv4 address.
        if (!NUMERIC_LABEL.matches(name.substringAfterLast('.'))) return false
        // Resolvers also accept "127.1", "2130706433" and octal or hex parts. Nothing
        // legitimate writes an address that way, so only the plain dotted quad gets through.
        val parts = name.split('.')
        val octets = parts.mapNotNull { part ->
            part.toIntOrNull()?.takeIf { it in 0..255 && it.toString() == part }
        }
        if (parts.size != 4 || octets.size != 4) return true
        return isLocalIpv4(octets[0], octets[1])
    }

    private fun isLocalIpv4(a: Int, b: Int): Boolean =
        a == 0 || a == 127 || a == 10 ||
            (a == 169 && b == 254) ||
            (a == 192 && b == 168) ||
            (a == 172 && b in 16..31)

    private fun isLocalIpv6(literal: String): Boolean {
        val bytes = try {
            InetAddress.getByName(literal).address // a literal, so there is no DNS lookup
        } catch (_: IOException) {
            return true
        }
        val b = IntArray(bytes.size) { bytes[it].toInt() and 0xff }
        if (b.size == 4) return isLocalIpv4(b[0], b[1]) // an IPv4-mapped literal
        val zeroUpTo96 = (0 until 12).all { b[it] == 0 }
        val nat64 = b[0] == 0 && b[1] == 0x64 && b[2] == 0xff && b[3] == 0x9b && (4 until 12).all { b[it] == 0 }
        // These carry an IPv4 address in the last four bytes. `::` and `::1` land here too.
        if (zeroUpTo96 || nat64) return isLocalIpv4(b[12], b[13])
        return (b[0] == 0xfe && b[1] >= 0x80) || // link-local and site-local
            (b[0] and 0xfe) == 0xfc // unique local
    }

    private val NUMERIC_LABEL = Regex("[0-9]+|0x[0-9a-f]*")
}
