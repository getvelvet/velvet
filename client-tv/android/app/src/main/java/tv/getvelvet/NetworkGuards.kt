package tv.getvelvet

import okhttp3.Call
import okhttp3.ConnectionPool
import okhttp3.Dns
import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.Interceptor
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.Response
import okhttp3.ResponseBody
import java.io.IOException
import java.net.InetAddress
import java.net.ProtocolException
import java.net.Proxy
import java.net.UnknownHostException
import java.util.concurrent.TimeUnit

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
 * Mirrors `velvet_proto::net::is_public_ip`: true only for globally routable unicast addresses.
 * On IPv6 it is slightly stricter (old site-local, discard-only and benchmarking ranges too).
 */
object PublicIp {
    fun isPublic(address: InetAddress): Boolean = isPublic(address.address)

    /** [bytes] is a raw 4- or 16-byte address. Anything else is not public. */
    fun isPublic(bytes: ByteArray): Boolean {
        val b = IntArray(bytes.size) { bytes[it].toInt() and 0xff }
        return when (b.size) {
            4 -> isPublicV4(b[0], b[1], b[2])
            16 -> isPublicV6(b)
            else -> false
        }
    }

    private fun isPublicV4(a: Int, b: Int, c: Int): Boolean = !(
        a == 0 || // "this network", including 0.0.0.0
            a == 10 || // RFC1918
            (a == 100 && b in 64..127) || // CGNAT, which Tailscale uses for tailnet addresses
            a == 127 || // loopback
            (a == 169 && b == 254) || // link-local, including cloud metadata
            (a == 172 && b in 16..31) || // RFC1918
            (a == 192 && b == 0 && (c == 0 || c == 2)) || // IETF protocol assignments, TEST-NET-1
            (a == 192 && b == 168) || // RFC1918
            (a == 198 && (b == 18 || b == 19)) || // benchmarking
            (a == 198 && b == 51 && c == 100) || // TEST-NET-2
            (a == 203 && b == 0 && c == 113) || // TEST-NET-3
            a >= 224 // multicast, reserved and broadcast
        )

    private fun isPublicV6(b: IntArray): Boolean {
        fun prefix(vararg bytes: Int) = bytes.indices.all { b[it] == bytes[it] }
        // ::ffff:a.b.c.d. A resolver can return one as an Inet6Address, unconverted.
        if (prefix(0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff)) return isPublicV4(b[12], b[13], b[14])
        return !(
            prefix(0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0) || // ::, ::1 and the old IPv4-compatible ::/96
                prefix(0, 0x64, 0xff, 0x9b) || // NAT64, well-known and local-use (64:ff9b::/32)
                prefix(0x01, 0, 0, 0, 0, 0, 0, 0) || // discard-only (100::/64)
                prefix(0x20, 0x01, 0x00, 0x02, 0, 0) || // benchmarking (2001:2::/48)
                prefix(0x20, 0x01, 0x0d, 0xb8) || // documentation (2001:db8::/32)
                (b[0] == 0x3f && b[1] == 0xff && b[2] < 0x10) || // documentation (3fff::/20, RFC 9637)
                (b[0] and 0xfe) == 0xfc || // unique local (fc00::/7), including Tailscale's fd7a:115c:a1e0::/48
                (b[0] == 0xfe && b[1] >= 0x80) || // link-local (fe80::/10) and old site-local (fec0::/10)
                b[0] == 0xff // multicast
            )
    }
}

/** Scheme, host and effective port: what a URL has to match to count as the brain. */
data class HttpOrigin(val scheme: String, val host: String, val port: Int) {
    companion object {
        fun of(url: HttpUrl) = HttpOrigin(url.scheme, url.host, url.port)

        fun parse(url: String): HttpOrigin? = url.toHttpUrlOrNull()?.let(::of)
    }
}

/**
 * Stream and trailer URLs come from scrapers and third-party APIs, so they must not be able
 * to point the player at this TV, its LAN or the tailnet. The configured brain's exact origin
 * (scheme, host and port) is the one exception.
 *
 * [sanitize] checks a URL as written. [PlaybackHttp] applies the same rule to every request
 * the player sends, including each redirect hop, and checks what each name resolves to.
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
        return parsed.toString().takeIf { allows(parsed, HttpOrigin.parse(brainUrl)) }
    }

    /**
     * True when [url] may be requested as written. A name must still resolve to public
     * addresses only, which [PublicOnlyDns] checks.
     */
    fun allows(url: HttpUrl, brain: HttpOrigin?): Boolean {
        if (brain != null) {
            if (HttpOrigin.of(url) == brain) return true
            // The brain's host is trusted at the brain's scheme and port only. Its name also
            // skips the DNS check, so nothing else may reach the network under that name.
            if (url.host.trimEnd('.') == brain.host.trimEnd('.')) return false
        }
        return !isLocalHost(url.host)
    }

    /** [host] is an `HttpUrl.host`: lower case, and IPv6 without brackets. */
    private fun isLocalHost(host: String): Boolean {
        val name = host.trimEnd('.')
        if (':' in name) return isLocalIpv6(name)
        // Single-label names and private suffixes, as in `velvet_proto::net::is_local_hostname`.
        if ('.' !in name || name == "localhost" || LOCAL_SUFFIXES.any { name.endsWith(it) }) return true
        // Only a name ending in a number can be an IPv4 address.
        if (!NUMERIC_LABEL.matches(name.substringAfterLast('.'))) return false
        // Resolvers also accept "127.1", "2130706433" and octal or hex parts. Nothing
        // legitimate writes an address that way, so only the plain dotted quad gets through.
        val parts = name.split('.')
        val octets = parts.mapNotNull { part ->
            part.toIntOrNull()?.takeIf { it in 0..255 && it.toString() == part }
        }
        if (parts.size != 4 || octets.size != 4) return true
        return !PublicIp.isPublic(ByteArray(4) { octets[it].toByte() })
    }

    private fun isLocalIpv6(literal: String): Boolean = try {
        !PublicIp.isPublic(InetAddress.getByName(literal)) // a literal, so there is no DNS lookup
    } catch (_: IOException) {
        true
    }

    private val LOCAL_SUFFIXES = listOf(".localhost", ".local", ".internal", ".lan", ".home.arpa", ".localdomain")
    private val NUMERIC_LABEL = Regex("[0-9]+|0x[0-9a-f]*")
}

/** A playback request, redirect hop or DNS answer that [PlaybackHttp] refused. */
class BlockedDestinationException(message: String) : IOException(message)

/**
 * The player's HTTP stack. Every request the player sends passes through here: the stream,
 * each HLS playlist, key and segment, and each redirect hop. OkHttp's own redirect following is
 * off; [GuardedRedirects] follows up to [MAX_REDIRECTS] and checks each hop before sending it.
 * Names resolve through [PublicOnlyDns], which OkHttp calls right before connecting.
 */
object PlaybackHttp {
    const val MAX_REDIRECTS = 5
    private const val CONNECT_TIMEOUT_MS = 15_000L
    private const val READ_TIMEOUT_MS = 30_000L

    /** Debrid CDN traffic: no HTTP cache (these are multi-gigabyte bodies), patient reads. */
    fun baseClient(): OkHttpClient = OkHttpClient.Builder()
        .connectTimeout(CONNECT_TIMEOUT_MS, TimeUnit.MILLISECONDS)
        .readTimeout(READ_TIMEOUT_MS, TimeUnit.MILLISECONDS)
        .build()

    /**
     * Shared base client for ExoPlayer streaming and MKV chapter probes so both reuse one
     * OkHttp connection pool, dispatcher, and warmed TLS trust context instead of running
     * duplicate TLS handshakes against the same debrid CDN at Play start.
     */
    private val lazySharedBaseClient = lazy { baseClient() }
    val sharedBaseClient: OkHttpClient by lazySharedBaseClient

    /** The shared pool for a memory trim to drain, without building a client just to do so. */
    internal fun idleConnectionPoolIfInitialized(): ConnectionPool? =
        if (lazySharedBaseClient.isInitialized()) sharedBaseClient.connectionPool else null

    /**
     * Warms OkHttp's TLS trust store / SSLContext off the main thread so the first HTTPS
     * stream or trailer open does not pay Android's cold certificate-store initialization.
     */
    fun warmTls() {
        runCatching {
            sharedBaseClient.sslSocketFactory
            javax.net.ssl.SSLContext.getDefault()
        }
    }

    /**
     * Calls guarded against [brainUrl]'s current value. [resolver] and [isPublic] are seams for
     * tests, which can't serve a real public address.
     *
     * [manualBrain] is asked about each brain URL read: true when that address was typed by
     * hand on the TV. The brain's host then resolves through a [ManualBrainDns] (via
     * [manualResolver]) instead of skipping the DNS check, so sidecar and chapter requests to
     * it obey the same loopback / cleartext-public policy as the Brain client itself.
     */
    fun callFactory(
        brainUrl: () -> String,
        base: OkHttpClient = sharedBaseClient,
        resolver: Dns = Dns.SYSTEM,
        isPublic: (InetAddress) -> Boolean = PublicIp::isPublic,
        manualBrain: (String) -> Boolean = { false },
        manualResolver: (String) -> List<InetAddress> = ManualBrainDns.SYSTEM_RESOLVER,
    ): Call.Factory = object : Call.Factory {
        // One client per brain origin (and policy), so a call's hop checks and its DNS
        // exemption always agree on which origin is the brain, even if the brain changes mid-call.
        @Volatile private var current: Pair<Pair<HttpOrigin?, Boolean>, OkHttpClient>? = null

        override fun newCall(request: Request): Call {
            val url = brainUrl()
            val brain = HttpOrigin.parse(url)
            val key = brain to (brain != null && manualBrain(url))
            val client = current?.takeIf { it.first == key }?.second
                ?: client(brain, key.second, base, resolver, isPublic, manualResolver).also { current = key to it }
            return client.newCall(request)
        }
    }

    private fun client(
        brain: HttpOrigin?,
        manual: Boolean,
        base: OkHttpClient,
        resolver: Dns,
        isPublic: (InetAddress) -> Boolean,
        manualResolver: (String) -> List<InetAddress>,
    ): OkHttpClient = base.newBuilder()
        // A proxy would resolve names itself, out of PublicOnlyDns's (and ManualBrainDns's) reach.
        .proxy(Proxy.NO_PROXY)
        .followRedirects(false)
        .followSslRedirects(false)
        .dns(
            PublicOnlyDns(
                resolver,
                exemptHost = brain?.host,
                isPublic,
                exemptDns = if (manual && brain != null) ManualBrainDns(brain.scheme, brain.host, manualResolver) else null,
            ),
        )
        .apply { interceptors().add(0, GuardedRedirects(brain)) }
        .build()
}

/**
 * Resolves a name, and refuses the whole answer if any address in it is not public. OkHttp
 * connects only to addresses this returns, and asks right before connecting, so a name can't
 * pass a check and then rebind to somewhere private. OkHttp doesn't call this for IP
 * literals; [GuardedRedirects] checks those itself.
 *
 * [exemptHost] is the brain's host. [GuardedRedirects] only lets that name through at the
 * brain's exact origin. When the brain was typed by hand, [exemptDns] (a [ManualBrainDns])
 * answers for it instead, so the manual address policy still applies.
 */
internal class PublicOnlyDns(
    private val resolver: Dns,
    private val exemptHost: String?,
    private val isPublic: (InetAddress) -> Boolean = PublicIp::isPublic,
    private val exemptDns: Dns? = null,
) : Dns {
    override fun lookup(hostname: String): List<InetAddress> {
        if (hostname == exemptHost) return (exemptDns ?: resolver).lookup(hostname)
        val addresses = resolver.lookup(hostname)
        if (!addresses.all(isPublic)) throw BlockedDestinationException("$hostname resolves to a non-public address")
        return addresses
    }
}

/**
 * Follows redirects in OkHttp's place, checking every hop before it is sent. A hop must keep
 * its scheme (so HTTPS can't fall back to HTTP), go somewhere [PlaybackUrlGuard] allows, and
 * may only reach the brain's origin from the brain's origin. The first request is checked too,
 * which covers the URLs inside HLS playlists.
 */
internal class GuardedRedirects(
    private val brain: HttpOrigin?,
    private val maxRedirects: Int = PlaybackHttp.MAX_REDIRECTS,
) : Interceptor {
    override fun intercept(chain: Interceptor.Chain): Response {
        var request = chain.request()
        if (!PlaybackUrlGuard.allows(request.url, brain)) {
            throw BlockedDestinationException("Refused to open ${request.url.host}")
        }
        var redirects = 0
        while (true) {
            val activeChain = if (brain != null && HttpOrigin.of(request.url) == brain) {
                chain.withConnectTimeout(BRAIN_CONNECT_TIMEOUT_MS, TimeUnit.MILLISECONDS)
            } else {
                chain
            }
            val response = activeChain.proceed(request)
            val next = followUp(response) ?: return response
            response.close()
            if (++redirects > maxRedirects) throw ProtocolException("More than $maxRedirects redirects")
            request = next
        }
    }

    /** The next hop, already checked, or null when [response] is not a redirect. */
    private fun followUp(response: Response): Request? {
        if (response.code !in REDIRECT_CODES) return null
        val location = response.header("Location") ?: return null
        val from = response.request
        val to = from.url.resolve(location) ?: throw refuse(response, "a redirect to a non-http URL")
        when {
            to.scheme != from.url.scheme -> throw refuse(response, "a cross-protocol redirect")
            HttpOrigin.of(to) == brain && HttpOrigin.of(from.url) != brain ->
                throw refuse(response, "a redirect into the brain")
            !PlaybackUrlGuard.allows(to, brain) -> throw refuse(response, "a redirect to ${to.host}")
        }

        val builder = from.newBuilder().url(to)
        // As browsers do: 307 and 308 repeat the request, the rest turn it into a GET.
        if (from.method != "GET" && from.method != "HEAD" && response.code != 307 && response.code != 308) {
            builder.method("GET", null)
                .removeHeader("Transfer-Encoding")
                .removeHeader("Content-Length")
                .removeHeader("Content-Type")
        }
        // Credentials stay with the origin they were sent to.
        if (HttpOrigin.of(to) != HttpOrigin.of(from.url)) builder.removeHeader("Authorization")
        return builder.build()
    }

    private fun refuse(response: Response, what: String): BlockedDestinationException {
        response.close()
        return BlockedDestinationException("Refused $what")
    }

    private companion object {
        const val BRAIN_CONNECT_TIMEOUT_MS = 4_000
        val REDIRECT_CODES = setOf(300, 301, 302, 303, 307, 308)
    }
}

/**
 * Enforces [ManualBrainUrl]'s address policy when OkHttp connects, for a Brain address typed
 * by hand on the TV. OkHttp connects only to the addresses this returns and asks right before
 * opening a socket, so a hostname can't pass the dialog's check and then rebind to this TV, an
 * unusable address, or (over cleartext `http://`) a public host. OkHttp never asks a [Dns]
 * about an IP literal; [ManualBrainUrl.parse] has already vetted those, and they can't rebind.
 *
 * [host] scopes the policy to the Brain's own name when the client also reaches other hosts
 * (artwork CDNs and the like go through [Dns.SYSTEM]); null applies it to every lookup, as
 * the dialog's probe does. Failures are [Rejected], whose message is viewer-facing and never
 * carries the typed name.
 */
class ManualBrainDns(
    private val scheme: String,
    private val host: String? = null,
    private val resolver: (String) -> List<InetAddress> = SYSTEM_RESOLVER,
) : Dns {
    class Rejected(val reason: ManualBrainUrl.Reason) : UnknownHostException(reason.message)

    /** True when [hostname] (a URL or URI host; IPv6 may be bracketed) is under this policy. */
    fun covers(hostname: String): Boolean =
        host == null || canonical(hostname.removePrefix("[").removeSuffix("]")) == canonical(host)

    override fun lookup(hostname: String): List<InetAddress> {
        if (!covers(hostname)) return Dns.SYSTEM.lookup(hostname)
        val addresses = try {
            resolver(hostname)
        } catch (_: Exception) {
            throw Rejected(ManualBrainUrl.Reason.UNRESOLVED)
        }
        ManualBrainUrl.checkAddresses(scheme, addresses)?.let { throw Rejected(it) }
        return addresses
    }

    companion object {
        val SYSTEM_RESOLVER: (String) -> List<InetAddress> = { InetAddress.getAllByName(it).toList() }

        /** Scoped to [url]'s host and scheme; null when [url] isn't an http(s) address. */
        fun forBrain(url: String, resolver: (String) -> List<InetAddress> = SYSTEM_RESOLVER): ManualBrainDns? {
            val parsed = url.toHttpUrlOrNull() ?: return null
            return ManualBrainDns(parsed.scheme, parsed.host, resolver)
        }

        /** The [Rejected] somewhere in an OkHttp failure (it may arrive wrapped or suppressed). */
        fun rejectionIn(error: Throwable?): Rejected? {
            var e = error
            var depth = 0
            while (e != null && depth++ < 8) {
                if (e is Rejected) return e
                e.suppressed.firstNotNullOfOrNull { rejectionIn(it) }?.let { return it }
                e = e.cause
            }
            return null
        }

        private fun canonical(name: String) = name.trimEnd('.').lowercase(java.util.Locale.ROOT)
    }
}
