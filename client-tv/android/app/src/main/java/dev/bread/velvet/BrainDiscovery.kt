package dev.bread.velvet

import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import java.net.Inet4Address
import java.net.Inet6Address
import java.net.InetAddress

/**
 * A `velvet-brain` that answered on the LAN. [url] is ready for [VelvetBrainClient.start]:
 * normalised by [BrainUrls.normalize], IPv6 in brackets, no trailing slash.
 */
data class DiscoveredBrain(
    val name: String,
    val url: String,
    /** The address [url] points at: a bare IPv4 or compressed IPv6 literal, no brackets. */
    val host: String,
    val port: Int,
    /** The brain's TXT `auth` flag: `require_auth` is on, so API calls need a token. */
    val authRequired: Boolean,
    val version: String? = null,
    /** Persistent brain identity from TXT `id`, stable across reboots and DHCP leases. */
    val id: String? = null,
)

/**
 * Finds brains advertising [SERVICE_TYPE] over mDNS / DNS-SD.
 *
 * This class is the platform-free state machine: it never touches `android.net.nsd` itself.
 * [Platform] browses and resolves (production: [NsdBrainPlatform]), [MulticastLockHandle]
 * keeps Wi-Fi multicast open (production: [WifiMulticastLock]), and [Scheduler] runs the
 * timeouts. Every method, and every [Platform] callback, runs on one thread (the main one).
 *
 * A scan is a burst of at most [scanTimeoutMs]. The multicast lock is held for exactly that
 * long: it is acquired by [start] and released by [stop], by the timeout, or by a browse
 * failure, whichever comes first, and never twice. Services are resolved one at a time
 * (pre-14 NsdManager fails concurrent resolves with FAILURE_ALREADY_ACTIVE), duplicates are
 * resolved once per scan, and each brain URL is reported once per scan.
 */
class BrainDiscovery(
    private val platform: Platform,
    private val lock: MulticastLockHandle,
    private val scheduler: Scheduler,
    private val listener: Listener,
    private val scanTimeoutMs: Long = SCAN_TIMEOUT_MS,
    private val resolveTimeoutMs: Long = RESOLVE_TIMEOUT_MS,
) {
    /** One `onServiceFound`. [handle] is the platform's own record (an `NsdServiceInfo`). */
    data class FoundService(val name: String, val type: String, val handle: Any? = null)

    /** A resolved SRV + A/AAAA + TXT answer. TXT keys are as received; values may be null. */
    class ResolvedService(
        val name: String,
        val addresses: List<InetAddress>,
        val port: Int,
        val txt: Map<String, ByteArray?>,
    )

    interface Platform {
        /**
         * Starts browsing for [serviceType]. Results go to [sink] on the discovery thread.
         * May throw, which counts as a failure to start.
         */
        fun startBrowse(serviceType: String, sink: BrowseSink)

        /** Stops browsing. Safe to call when browsing never started or already stopped. */
        fun stopBrowse()

        /** Resolves one service; exactly one [ResolveSink] call follows unless cancelled. */
        fun resolve(service: FoundService, sink: ResolveSink)

        /** Abandons the resolve in flight, if any. A late answer is ignored by the caller. */
        fun cancelResolve()

        /** Frees whatever the platform holds. The instance is not used again. */
        fun release() = Unit
    }

    interface BrowseSink {
        fun onFound(service: FoundService)

        fun onLost(service: FoundService)

        fun onBrowseFailed(reason: String)
    }

    interface ResolveSink {
        fun onResolved(service: ResolvedService)

        /** [retryable]: the platform was busy or slow, so the same service may work later. */
        fun onResolveFailed(reason: String, retryable: Boolean)
    }

    interface MulticastLockHandle {
        /** False when the lock could not be taken; discovery carries on without it. */
        fun acquire(): Boolean

        fun release()
    }

    interface Scheduler {
        fun postDelayed(task: Runnable, delayMs: Long)

        fun cancel(task: Runnable)
    }

    interface Listener {
        fun onBrainDiscovered(brain: DiscoveredBrain)

        /** A scan ended by itself. Not called for [stop]. */
        fun onScanFinished(outcome: ScanOutcome, brainsFound: Int)
    }

    enum class ScanOutcome(val wire: String) {
        TIMED_OUT("timed_out"),
        FAILED("failed"),
    }

    /** Everything belonging to one burst. Callbacks from an older scan see a stale [Scan]. */
    private inner class Scan : BrowseSink {
        val timeout = Runnable { finish(this, ScanOutcome.TIMED_OUT) }
        val resolveTimeout = Runnable {
            val stuck = resolution ?: return@Runnable
            runCatching { platform.cancelResolve() }
            resolveFailed(stuck, retryable = true)
        }
        val retry = Runnable { pump(this) }
        var lockHeld = false
        val queue = ArrayDeque<FoundService>()

        /** Names queued, resolving or resolved in this scan: the duplicate filter. */
        val known = HashSet<String>()
        val attempts = HashMap<String, Int>()
        val reported = HashSet<String>()

        /** The attempt in flight. A retry is a new attempt, so a late answer to an old one is stale. */
        var resolution: Resolution? = null

        override fun onFound(service: FoundService) {
            if (scan !== this || !isVelvetType(service.type) || service.name.isEmpty()) return
            if (!known.add(service.name)) return
            queue.addLast(service)
            pump(this)
        }

        override fun onLost(service: FoundService) {
            if (scan !== this) return
            // Seen again later, it is resolved again: its address may have changed.
            known.remove(service.name)
            attempts.remove(service.name)
            queue.removeAll { it.name == service.name }
        }

        override fun onBrowseFailed(reason: String) = finish(this, ScanOutcome.FAILED)
    }

    private inner class Resolution(val owner: Scan, val service: FoundService) : ResolveSink {
        val current: Boolean get() = scan === owner && owner.resolution === this

        override fun onResolved(service: ResolvedService) = resolved(this, answer = service)

        // The reason is for whoever debugs the platform; only retryability changes what happens.
        override fun onResolveFailed(reason: String, retryable: Boolean) = resolveFailed(this, retryable)
    }

    private var scan: Scan? = null

    val isScanning: Boolean get() = scan != null

    /**
     * Starts a burst. False if one is already running, or if this one failed at once (the
     * listener has then already heard [ScanOutcome.FAILED]).
     */
    fun start(): Boolean {
        if (scan != null) return false
        val next = Scan()
        scan = next
        next.lockHeld = try {
            lock.acquire()
        } catch (_: RuntimeException) {
            false
        }
        scheduler.postDelayed(next.timeout, scanTimeoutMs)
        try {
            platform.startBrowse(SERVICE_TYPE, next)
        } catch (_: RuntimeException) {
            finish(next, ScanOutcome.FAILED)
        }
        return scan === next
    }

    /** Ends the burst now, without [Listener.onScanFinished]. Idempotent. */
    fun stop() {
        scan?.let(::teardown)
    }

    /** [stop], then frees the platform. */
    fun shutdown() {
        stop()
        runCatching { platform.release() }
    }

    private fun finish(owner: Scan, outcome: ScanOutcome) {
        if (scan !== owner) return
        teardown(owner)
        listener.onScanFinished(outcome, owner.reported.size)
    }

    private fun teardown(owner: Scan) {
        if (scan !== owner) return
        scan = null
        scheduler.cancel(owner.timeout)
        scheduler.cancel(owner.resolveTimeout)
        scheduler.cancel(owner.retry)
        if (owner.resolution != null) {
            owner.resolution = null
            runCatching { platform.cancelResolve() }
        }
        owner.queue.clear()
        runCatching { platform.stopBrowse() }
        if (owner.lockHeld) {
            owner.lockHeld = false
            runCatching { lock.release() }
        }
    }

    private fun pump(owner: Scan) {
        if (scan !== owner || owner.resolution != null) return
        val next = owner.queue.removeFirstOrNull() ?: return
        val attempt = Resolution(owner, next)
        owner.resolution = attempt
        scheduler.postDelayed(owner.resolveTimeout, resolveTimeoutMs)
        try {
            platform.resolve(next, attempt)
        } catch (_: RuntimeException) {
            resolveFailed(attempt, retryable = false)
        }
    }

    private fun resolved(attempt: Resolution, answer: ResolvedService) {
        if (!attempt.current) return
        val owner = attempt.owner
        scheduler.cancel(owner.resolveTimeout)
        owner.resolution = null
        val brain = DiscoveredBrains.from(answer, fallbackName = attempt.service.name)
        if (brain != null && owner.reported.add(brain.url)) {
            listener.onBrainDiscovered(brain)
        }
        pump(owner) // a no-op if the listener stopped the scan
    }

    private fun resolveFailed(attempt: Resolution, retryable: Boolean) {
        if (!attempt.current) return
        val owner = attempt.owner
        val service = attempt.service
        scheduler.cancel(owner.resolveTimeout)
        owner.resolution = null
        val tries = (owner.attempts[service.name] ?: 0) + 1
        owner.attempts[service.name] = tries
        if (retryable && tries < MAX_RESOLVE_ATTEMPTS) {
            owner.queue.addLast(service)
            // Straight back in, the platform is usually still busy with the one that failed.
            scheduler.postDelayed(owner.retry, RESOLVE_RETRY_DELAY_MS)
        } else {
            owner.known.remove(service.name) // a fresh onServiceFound may try again
            pump(owner)
        }
    }

    companion object {
        /** What `velvet-brain` advertises: `_velvet._tcp.local.`, in NsdManager's spelling. */
        const val SERVICE_TYPE = "_velvet._tcp"
        const val SCAN_TIMEOUT_MS = 12_000L
        const val RESOLVE_TIMEOUT_MS = 4_000L
        const val RESOLVE_RETRY_DELAY_MS = 500L
        const val MAX_RESOLVE_ATTEMPTS = 3

        /** NsdManager reports `_velvet._tcp.`, `_velvet._tcp` or `_velvet._tcp.local.`. */
        fun isVelvetType(type: String): Boolean =
            type.trim().trimEnd('.').lowercase().removeSuffix(".local").trimEnd('.') == SERVICE_TYPE
    }
}

/** Turns a resolved DNS-SD answer into a [DiscoveredBrain] (no Android types). */
object DiscoveredBrains {
    private const val MAX_NAME_CHARS = 64
    private const val MAX_ID_CHARS = 64
    private const val MAX_PATH_CHARS = 128
    private val SAFE_PATH = Regex("^/[A-Za-z0-9._~/-]*$")
    private val ESCAPED_DECIMAL = Regex("""\\(\d{3})""")
    private val ESCAPED_CHAR = Regex("""\\(.)""")

    fun from(service: BrainDiscovery.ResolvedService, fallbackName: String = service.name): DiscoveredBrain? {
        if (service.port !in 1..65535) return null
        val address = pickAddress(service.addresses) ?: return null
        val txt = TxtRecord(service.txt)
        val url = urlFor(address, service.port, txt.string("path")) ?: return null
        val host = url.toHttpUrlOrNull()?.host ?: return null
        val name = cleanName(txt.string("name"))
            ?: cleanName(unescapeServiceName(fallbackName))
            ?: cleanName(unescapeServiceName(service.name))
            ?: "Velvet Brain"
        return DiscoveredBrain(
            name = name,
            url = url,
            host = host,
            port = service.port,
            authRequired = txt.flag("auth"),
            version = txt.string("version")?.let(::cleanName),
            id = cleanId(txt.string("id")),
        )
    }

    /**
     * The address a TV should use: a private LAN IPv4 first, then any other routable IPv4,
     * then a routable IPv6, then IPv4 link-local, and loopback only when nothing else came
     * back. IPv6 link-local needs a zone index no URL here can carry, so it never wins.
     */
    fun pickAddress(addresses: List<InetAddress>): InetAddress? {
        var best: InetAddress? = null
        var bestRank = Int.MAX_VALUE
        for (address in addresses) {
            val rank = rank(address) ?: continue
            if (rank < bestRank) {
                best = address
                bestRank = rank
            }
        }
        return best
    }

    private fun rank(address: InetAddress): Int? = when {
        address.isAnyLocalAddress || address.isMulticastAddress -> null
        address is Inet6Address && address.isLinkLocalAddress -> null
        address is Inet4Address && address.isSiteLocalAddress -> 0
        address is Inet4Address && !address.isLoopbackAddress && !address.isLinkLocalAddress -> 1
        address is Inet6Address && !address.isLoopbackAddress -> 2
        address is Inet4Address && address.isLinkLocalAddress -> 3
        address is Inet4Address -> 4 // loopback
        else -> 5 // IPv6 loopback
    }

    /** `http://192.168.1.50:7420`, `http://[fd00::5]:7420`, plus a safe TXT `path`. */
    fun urlFor(address: InetAddress, port: Int, path: String? = null): String? {
        if (port !in 1..65535) return null
        val literal = address.hostAddress?.substringBefore('%') ?: return null
        val host = if (address is Inet6Address) "[$literal]" else literal
        return BrainUrls.normalize("http://$host:$port${safePath(path)}")
    }

    /** Only a plain absolute path survives; anything odd means the brain is at the root. */
    fun safePath(path: String?): String {
        val p = path?.trim().orEmpty()
        if (p.isEmpty() || p == "/" || p.length > MAX_PATH_CHARS || !SAFE_PATH.matches(p)) return ""
        val segments = p.trimEnd('/').split('/').drop(1)
        if (segments.any { it.isEmpty() || it == "." || it == ".." }) return ""
        return p.trimEnd('/')
    }

    /** Old NsdManager builds hand back `Velvet\032Brain` for "Velvet Brain". */
    fun unescapeServiceName(name: String): String =
        ESCAPED_CHAR.replace(
            ESCAPED_DECIMAL.replace(name) { m ->
                val code = m.groupValues[1].toInt()
                if (code in 0..255) code.toChar().toString() else m.value
            },
        ) { it.groupValues[1] }

    /**
     * A brain ID from TXT `id` or `/health` `brain_id`, cleaned the same way so the two
     * compare equal. The brain keeps IDs non-blank and at most 64 characters; anything longer
     * is rejected rather than truncated, so two IDs can't collide on a shared prefix.
     */
    fun cleanId(raw: String?): String? =
        raw?.filter { !it.isISOControl() }?.trim()?.takeIf { it.isNotEmpty() && it.length <= MAX_ID_CHARS }

    private fun cleanName(raw: String?): String? {
        val cleaned = raw?.filter { !it.isISOControl() }?.trim()?.take(MAX_NAME_CHARS)?.trim()
        return cleaned?.takeIf { it.isNotEmpty() }
    }

    /** DNS-SD TXT keys are case-insensitive; a key with no value is a boolean true. */
    class TxtRecord(raw: Map<String, ByteArray?>) {
        private val entries: Map<String, ByteArray?> = raw.entries.associate { (k, v) -> k.lowercase() to v }

        fun has(key: String) = entries.containsKey(key)

        fun string(key: String): String? =
            entries[key]?.let { String(it, Charsets.UTF_8).trim() }?.takeIf { it.isNotEmpty() }

        /** `auth`, `auth=`, `auth=1`, `auth=true`... are true; `auth=0`, `auth=false` and absent are not. */
        fun flag(key: String): Boolean {
            if (!has(key)) return false
            val value = entries[key]?.let { String(it, Charsets.UTF_8).trim().lowercase() } ?: return true
            return value in TRUTHY
        }

        private companion object {
            val TRUTHY = setOf("", "1", "true", "yes", "on", "required", "enabled")
        }
    }
}

/** How the TV came by its brain URL, which decides whether LAN discovery may replace it. */
enum class BrainSource(val wire: String) {
    /** Nothing saved (the build default), or a remembered loopback: not really configured. */
    DEFAULT("default"),

    /** Found on the LAN and saved; looked for again if it stops answering (a new DHCP lease). */
    DISCOVERED("discovered"),

    /** Set on purpose: ADB provisioning, or `--es brain_url` on a debug build. Discovery never touches it. */
    EXPLICIT("intent");

    val mayDiscover: Boolean get() = this != EXPLICIT

    companion object {
        /**
         * [savedSource] is null for URLs saved before discovery existed: those were set by
         * the debug intent, so they are explicit, unless they are the loopback default that
         * only works with `adb reverse`.
         */
        fun of(savedUrl: String?, savedSource: String?): BrainSource = when {
            savedUrl == null -> DEFAULT
            savedSource == DISCOVERED.wire -> DISCOVERED
            savedSource == EXPLICIT.wire -> EXPLICIT
            isLoopback(savedUrl) -> DEFAULT
            else -> EXPLICIT
        }

        fun isLoopback(url: String): Boolean {
            val host = url.toHttpUrlOrNull()?.host ?: return false
            return host == "localhost" || host == "::1" || host.startsWith("127.")
        }
    }
}
