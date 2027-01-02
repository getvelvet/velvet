package tv.getvelvet

import android.os.Handler
import android.os.Looper
import android.util.AtomicFile
import android.util.Log
import okhttp3.Cache
import okhttp3.Call
import okhttp3.Callback
import okhttp3.ConnectionPool
import okhttp3.Dns
import okhttp3.HttpUrl
import okhttp3.HttpUrl.Companion.toHttpUrlOrNull
import okhttp3.MediaType.Companion.toMediaType
import okhttp3.OkHttpClient
import okhttp3.Request
import okhttp3.RequestBody.Companion.toRequestBody
import okhttp3.Response
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import org.json.JSONArray
import org.json.JSONException
import org.json.JSONObject
import java.io.File
import java.io.IOException
import java.net.InetAddress
import java.net.Proxy
import java.net.ProxySelector
import java.net.SocketAddress
import java.net.URI
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit

/**
 * HTTP + WebSocket client for `velvet-brain` (docs/ARCHITECTURE.md, port 7420).
 *
 * Public methods are main-thread only and every callback is delivered on the main thread.
 * Changing the brain URL or stopping bumps [epoch], which silences older callbacks.
 */
class VelvetBrainClient(
    cacheDir: File,
    private val stateDir: File,
    @Volatile private var profile: VelvetDeviceProfile,
    private val listener: Listener,
) {
    var ownedOnly: Boolean = false

    private fun HttpUrl.episodes(owned: Boolean = ownedOnly): HttpUrl = newBuilder()
        .addQueryParameter("inline_specials", "1")
        .apply { if (owned) addQueryParameter("owned_only", "1") }
        .build()

    /** Specials an `.nfo` places stay between the episodes of a work. All of them are in [specials]. */
    private fun HttpUrl.workUnits(owned: Boolean = ownedOnly): HttpUrl = newBuilder()
        .addQueryParameter("inline_specials", "1")
        .addQueryParameter("split_specials", "1")
        .apply { if (owned) addQueryParameter("owned_only", "1") }
        .build()

    /** Every owned Season 0 episode of the franchise. */
    private fun HttpUrl.specials(): HttpUrl = newBuilder().addQueryParameter("scope", "specials").build()

    /** Worker-thread-parsed catalog response along with its precomputed artwork plan. */
    data class ParsedPayload(
        val raw: String,
        val json: JSONObject,
        val artPlan: List<ArtRequest> = emptyList(),
        val titleTags: Set<String>? = null,
    )

    /** Worker-thread-parsed stream resolve response with pre-prepared engine JSON. */
    data class ResolvedStreams(
        val raw: String,
        val json: JSONObject,
        val engineJson: String,
    )

    /** Poster columns used to prioritize eager feed/wall prefetch rows. */
    @Volatile
    var feedColumns: Int = 6

    /** One `segments[]` / `timeline[]` entry of the episode timeline endpoint. */
    data class EpisodeSegment(
        val kind: MkvChapterReader.SegmentKind,
        /** `"chapter"`, `"intro_db"`, `"aniskip"`, etc.; informational only. */
        val source: String,
        val startSecs: Double,
        val endSecs: Double,
        val displayOnly: Boolean = false,
    )

    /** One chapter marker for the Fore-Edge scrub bar ticks. */
    data class TimelineChapter(
        val startSecs: Double,
        val endSecs: Double?,
        val title: String,
    )

    /** The Brain's intro/recap/credits/preview spans, chapter ticks, and post-credits stinger guard. */
    data class EpisodeSegments(
        val segments: List<EpisodeSegment>,
        val outroStartSecs: Double?,
        val suppressUpNext: Boolean = false,
        val chapters: List<TimelineChapter> = emptyList(),
    ) {
        companion object {
            val EMPTY = EpisodeSegments(emptyList(), null, false, emptyList())
            private const val MAX_SEGMENTS = 8
            private const val MAX_CHAPTERS = 32

            /** Lenient: unknown kinds and malformed spans are dropped; a bad body is [EMPTY]. */
            fun parse(raw: String): EpisodeSegments =
                try {
                    parseStrict(raw)
                } catch (_: JSONException) {
                    EMPTY
                }

            /** Strict on top-level JSON framing (rejects trailing junk) so POST callers distinguish failure (`null`) from empty. */
            fun parseStrict(raw: String): EpisodeSegments {
                if (raw.indexOf('\u0000') >= 0) {
                    throw JSONException("Unexpected NUL byte in timeline JSON")
                }
                val tokener = org.json.JSONTokener(raw)
                val value = tokener.nextValue()
                val root = value as? JSONObject ?: throw JSONException("Expected JSON object")
                if (tokener.nextClean() != '\u0000') {
                    throw JSONException("Unexpected trailing tokens in timeline JSON")
                }
                val suppressUpNext = root.optBoolean("suppress_up_next", false)
                val out = ArrayList<EpisodeSegment>(4)
                val timelineArr = root.optJSONArray("timeline")
                val arr = timelineArr ?: root.optJSONArray("segments")
                if (arr != null) {
                    for (i in 0 until arr.length()) {
                        if (out.size >= MAX_SEGMENTS) break
                        val o = arr.optJSONObject(i) ?: continue
                        val kind = if (timelineArr != null) {
                            MkvChapterReader.SegmentKind.fromTimelineWire(o.str("kind"))
                        } else {
                            MkvChapterReader.SegmentKind.fromWire(o.str("kind"))
                        } ?: continue
                        val startMs = o.doubleOrNull("start_ms") ?: continue
                        val endMs = o.doubleOrNull("end_ms") ?: continue
                        if (startMs < 0.0 || endMs <= startMs) continue
                        val displayOnly = o.optBoolean("display_only", false)
                        out += EpisodeSegment(kind, o.str("source").orEmpty(), startMs / 1000.0, endMs / 1000.0, displayOnly)
                    }
                }
                val chapters = ArrayList<TimelineChapter>(8)
                val chArr = root.optJSONArray("chapters")
                if (chArr != null) {
                    for (i in 0 until chArr.length()) {
                        if (chapters.size >= MAX_CHAPTERS) break
                        val o = chArr.optJSONObject(i) ?: continue
                        val startMs = o.doubleOrNull("start_ms") ?: continue
                        if (startMs < 0.0) continue
                        val endMs = o.doubleOrNull("end_ms")?.takeIf { it > startMs }
                        chapters += TimelineChapter(startMs / 1000.0, endMs?.div(1000.0), o.str("title").orEmpty())
                    }
                }
                val outro = root.doubleOrNull("outro_start_ms")?.takeIf { it > 0.0 }?.let { it / 1000.0 }
                return EpisodeSegments(out, outro, suppressUpNext, chapters)
            }
        }
    }

    interface Listener {
        fun onHome(json: String, home: JSONObject, cached: Boolean)

        /** Optional overload carrying an [ArtworkPlan] built off the main thread. */
        fun onHome(json: String, home: JSONObject, artPlan: List<ArtRequest>, cached: Boolean) {
            onHome(json, home, cached)
        }

        fun onStatus(status: Status)

        fun onPairing(info: JSONObject)

        fun onEnrollmentRequired(fingerprint: String) {}

        /** A verified (re)connect or change of viewer, with the selected scope installed. */
        fun onBrainVerified() {}

        /** Same Brain reconnected at a new LAN address while keeping the active viewer intact. */
        fun onViewerBaseUrlUpdated() {}

        /** Close the old player while its final report still belongs to its original viewer. */
        fun onViewerLeaving() {}

        fun onProfiles(json: String, viewerChanged: Boolean) {}

        fun onPlaybackPolicyChanged() {}

        /** Active viewer's parental/source policy_rev changed without switching viewers. */
        fun onContentPolicyChanged() {}

        fun onRadarSaved(mediaId: String) {}

        fun onRadar(json: String) {}

        /** The Brain's Dolby Vision policy for this TV. `Override(null)` follows the hardware. */
        fun onDolbyVisionPolicy(policy: DolbyVisionPolicy) {}

        fun onRemoteCommand(command: RemoteCommand)

        /** The socket just (re)connected, so the brain needs this TV's current state. */
        fun onRemoteConnected()
    }

    data class Status(val reachable: Boolean, val socketOpen: Boolean, val error: String?)

    private val main = Handler(Looper.getMainLooper())
    private val disk = Executors.newSingleThreadExecutor()

    /**
     * Every client below resolves through this. While the Brain in use was typed by hand on
     * the TV it holds a [ManualBrainDns] scoped to that Brain's host (see [start]), so the
     * manual address policy is enforced when each socket connects, not only when it was saved.
     */
    private class BrainDns : Dns {
        @Volatile var guard: ManualBrainDns? = null

        override fun lookup(hostname: String): List<InetAddress> = (guard ?: Dns.SYSTEM).lookup(hostname)
    }

    private val brainDns = BrainDns()

    /**
     * A system HTTP or SOCKS proxy resolves names itself, out of [ManualBrainDns]'s reach. So
     * while [BrainDns.guard] is set, every request to the hand-typed Brain's host goes direct
     * ([Proxy.NO_PROXY]); other hosts (artwork CDNs) keep the system's proxy choice.
     */
    private class BrainProxySelector(private val dns: BrainDns) : ProxySelector() {
        override fun select(uri: URI?): List<Proxy> {
            val host = uri?.host
            if (host != null && dns.guard?.covers(host) == true) return listOf(Proxy.NO_PROXY)
            return getDefault()?.select(uri) ?: listOf(Proxy.NO_PROXY)
        }

        override fun connectFailed(uri: URI?, sa: SocketAddress?, ioe: IOException?) {
            getDefault()?.connectFailed(uri, sa, ioe)
        }
    }

    /** API + artwork client: cached, with timeouts suited to a LAN brain. */
    val http: OkHttpClient = OkHttpClient.Builder()
        .cache(Cache(File(cacheDir, "brain-http"), 96L * 1024 * 1024))
        .connectTimeout(4, TimeUnit.SECONDS)
        .readTimeout(20, TimeUnit.SECONDS)
        .dns(brainDns)
        .proxySelector(BrainProxySelector(brainDns))
        .let(httpCustomizer)
        .build()

    /** Private API calls stay on the verified Brain and keep credentials out of the HTTP cache. */
    private val api = http.newBuilder()
        .cache(null)
        .followRedirects(false)
        .followSslRedirects(false)
        .build()

    /** Stream resolution fans out to several scrapers, so it gets longer to answer. */
    private val slow: OkHttpClient by lazy { api.newBuilder().readTimeout(45, TimeUnit.SECONDS).build() }

    private val socketClient: OkHttpClient by lazy { api.newBuilder().pingInterval(20, TimeUnit.SECONDS).build() }

    /**
     * For brains found on the LAN: uncached and quick to give up, as most guesses are cheap.
     * Redirects aren't followed, so the candidate address has to answer `/health` itself
     * instead of pointing at some other server that does.
     */
    private val probeClient: OkHttpClient by lazy {
        http.newBuilder()
            .cache(null)
            .followRedirects(false)
            .followSslRedirects(false)
            .connectTimeout(3, TimeUnit.SECONDS)
            .readTimeout(3, TimeUnit.SECONDS)
            .callTimeout(5, TimeUnit.SECONDS)
            .build()
    }

    var baseUrl: String = ""
        private set

    /**
     * Bumped by [stop] (and so by every [start]). Volatile and bumped under [trustLock], so a
     * trust write that checks it under the same lock can never land for a superseded session.
     */
    @Volatile private var epoch = 0
    private var running = false
    private var socket: WebSocket? = null
    private var socketOpen = false
    private var reachable = false
    private var lastError: String? = null
    private var homeRetry = Backoff()
    private var socketRetry = Backoff()
    private var homeGeneration = 0
    private var liveHomeShown = false
    internal var savedRevision = 0L
        private set
    @Volatile internal var viewer: ViewerScope? = null
        private set
    private var resetProfiles = false
    private var profileRequest = 0L
    private var selectingProfile = false
    private var refreshAfterSelect = false
    private var audience: RemoteCommand.DeviceAudience? = null
    private var lastDolbyVision: DolbyVisionPolicy? = null
    private var policy: ViewerPolicy? = null
    internal val pendingRoomPlay = PendingRoomPlay()
    private var radarRequest = 0L
    private var refreshAfterRadar = false
    private val radarChanges = ArrayDeque<EngineCommand.SetRadar>()

    private val retryHome = Runnable { refreshHome() }
    private val retrySocket = Runnable { prepareSession() }
    private val retryProfiles = Runnable { refreshProfiles() }
    private val refreshRoster = Runnable { refreshProfiles() }
    private val trustFile = AtomicFile(File(stateDir, "brain-trust.json"))
    private var verified = false
    private var bearer: String? = null
    private var enrollment: BrainIdentity.Proof? = null
    private var recoveryHoldActive = false
    private data class QueuedProgress(
        val viewer: ViewerScope,
        val playbackId: String,
        val eventSeq: Long,
        val body: JSONObject,
    )
    private var queuedFinalProgress: QueuedProgress? = null

    /** True once the current Brain passed identity verification and device registration. */
    val isVerified: Boolean get() = verified

    /** Caps reconnect backoff while playback is held for outage recovery and kicks an immediate retry. */
    fun setRecoveryHoldActive(active: Boolean) {
        if (recoveryHoldActive == active) return
        recoveryHoldActive = active
        if (active && running && (!verified || !socketOpen)) {
            main.removeCallbacks(retrySocket)
            socketRetry.reset()
            prepareSession()
        }
    }

    /** Triggers an immediate reconnect check (e.g. when the TV's Wi-Fi/Ethernet link returns). */
    fun reconnectNow() {
        if (!running || (verified && socketOpen)) return
        main.removeCallbacks(retrySocket)
        socketRetry.reset()
        prepareSession()
    }

    private fun nextSocketRetryMs(): Long =
        socketRetry.next().let { if (recoveryHoldActive) minOf(it, RECOVERY_RETRY_CAP_MS) else it }

    /** Read on the disk thread under [trustLock] when a different key would replace the pin. */
    @Volatile private var allowRepin = false

    /**
     * The key the TV's address dialog verified for a hand-typed Brain ([start]'s `manualPin`).
     * While nothing is pinned yet, only that key may be pinned, so the live session cannot
     * trust a different Brain than the one the dialog checked. Read under [trustLock].
     */
    @Volatile private var manualPin: String? = null

    /** Serializes every pin read-compare-write against [stop], [start] and [revokeRepin]. */
    private val trustLock = Any()

    /** A trust write for a session [stop] has already superseded; it is dropped, never written. */
    private class SupersededSession : IOException("Superseded Brain session")

    private data class Trust(val fingerprint: String, val token: String?)


    /** True when [error] is the Brain answering `404 Not Found` (not a network failure). */
    fun isNotFound(error: Throwable): Boolean = error is BrainHttpFailure && error.status == 404

    private class Backoff {
        private var delayMs = 1_000L
        fun next(): Long = delayMs.also { delayMs = (delayMs * 2).coerceAtMost(15_000L) }
        fun reset() {
            delayMs = 1_000L
        }
    }

    /**
     * Connects to [brainUrl]. The first Brain this TV verifies is pinned by its P-256 key, and
     * any other key is refused. [allowRepin] is the one exception: an operator deliberately
     * retargeted the TV over ADB ([ProvisioningReceiver]), so the next Brain to prove its
     * identity replaces the pin (and any bearer bound to the old one). It lasts until a Brain
     * verifies; discovery, launch extras and the TV's own address dialog never set it.
     *
     * [manualGuard] is set when [brainUrl] was typed by hand on the TV: every connection to its
     * host then re-checks [ManualBrainUrl]'s address policy as the socket opens, and goes
     * direct, never through a system proxy ([BrainProxySelector]). [manualPin] is the
     * fingerprint the address dialog verified ([checkManualCandidate]); on a TV with no pin
     * yet, a Brain proving any other key is refused instead of pinned.
     */
    fun start(
        brainUrl: String,
        allowRepin: Boolean = false,
        manualGuard: ManualBrainDns? = null,
        manualPin: String? = null,
    ) {
        stop()
        if (baseUrl.isNotEmpty() && baseUrl != brainUrl) {
            viewer = null
            resetProfiles = true
            lastDolbyVision = null
            listener.onDolbyVisionPolicy(DolbyVisionPolicy.Override(null))
        }
        baseUrl = brainUrl
        synchronized(trustLock) {
            this.allowRepin = allowRepin
            this.manualPin = manualPin
        }
        if (brainDns.guard !== manualGuard) {
            brainDns.guard = manualGuard
            // Idle connections were opened under the previous policy; none may be reused.
            http.connectionPool.evictAll()
        }
        running = true
        homeRetry = Backoff()
        socketRetry = Backoff()
        liveHomeShown = false
        publishStatus()
        prepareSession()
    }

    /**
     * Rebinds to the same Brain at a new LAN address while keeping [viewer] intact until
     * identity verification confirms it. Only call when `brainId` matched during a playback hold.
     */
    fun rebindSameBrain(newUrl: String) {
        if (baseUrl == newUrl) {
            reconnectNow()
            return
        }
        val preservedViewer = viewer
        stop()
        viewer = preservedViewer
        baseUrl = newUrl
        synchronized(trustLock) {
            allowRepin = false
            manualPin = null
        }
        if (brainDns.guard != null) {
            brainDns.guard = null
            http.connectionPool.evictAll()
        }
        running = true
        homeRetry = Backoff()
        socketRetry = Backoff()
        liveHomeShown = false
        publishStatus()
        prepareSession()
    }

    /** Stops listening. In-flight POSTs (the final progress report) still complete. */
    fun stop() {
        running = false
        // Waits out a trust write already in progress; any later one sees the new epoch.
        synchronized(trustLock) { epoch++ }
        main.removeCallbacks(retryHome)
        main.removeCallbacks(retrySocket)
        cancelViewerRequests()
        socket?.close(1000, "bye")
        socket = null
        socketOpen = false
        reachable = false
        lastError = null
        verified = false
        bearer = null
        enrollment = null
    }

    fun shutdown() {
        stop()
        disk.shutdown()
    }

    /**
     * Withdraws a pending ADB repin ([start]'s `allowRepin`) without reconnecting. The TV's own
     * Brain address dialog calls this, so a hand-entered or discovered Brain can never inherit
     * the release an operator granted to a different, provisioned address.
     */
    fun revokeRepin() {
        synchronized(trustLock) { allowRepin = false }
    }

    private fun verifyIdentity(done: (Result<BrainIdentity.Proof>) -> Unit) {
        val nonce = BrainIdentity.nonce()
        val body = JSONObject().put("nonce", BrainIdentity.encodeHex(nonce))
        // Silent: the host answering is not yet "the Brain is reachable". Status changes only once
        // the proof is accepted (registration) or refused (sessionFailed), so LAN discovery never
        // sees a wrong-key host flicker to reachable and back.
        controlPost("/api/v1/identity/challenge", body, null, publish = false) { result ->
            done(result.mapCatching { BrainIdentity.verify(nonce, JSONObject(it)) })
        }
    }

    private fun prepareSession() {
        if (!running) return
        verifyIdentity { result ->
            result.onFailure { sessionFailed(it) }.onSuccess { proof ->
                val expected = epoch
                disk.execute {
                    val trust = runCatching {
                        synchronized(trustLock) {
                            ensureCurrent(expected)
                            val saved = readTrust()
                            val kept = when {
                                saved == null -> {
                                    // The dialog verified one key; nothing else may become the pin.
                                    val required = manualPin
                                    if (required != null && required != proof.fingerprint) {
                                        throw IllegalArgumentException(IDENTITY_CHANGED)
                                    }
                                    null
                                }
                                saved.fingerprint == proof.fingerprint -> saved
                                allowRepin -> null // operator retargeted this TV; the old pin and bearer go
                                else -> throw IllegalArgumentException(IDENTITY_CHANGED)
                            }
                            if (kept == null && !proof.requireAuth) {
                                storeTrust(Trust(proof.fingerprint, null), expected)
                            }
                            kept
                        }
                    }
                    main.post {
                        if (expected != epoch) return@post
                        trust.onFailure { sessionFailed(it) }.onSuccess {
                            checkRegistration(proof, it?.token)
                        }
                    }
                }
            }
        }
    }

    private fun checkRegistration(proof: BrainIdentity.Proof, token: String?) {
        if (proof.requireAuth && token == null) {
            requestEnrollment(proof)
            return
        }
        controlPost("/api/v1/devices/register", profile.toJson(), token, publish = false) { result ->
            result.onSuccess { body ->
                // HTTP /register may return a stale online base while a previous socket lingers on
                // Brain (lib.rs short-circuit), so only turn Dolby Vision off here; device_list turns
                // it on or clears an override once this TV's socket is registered (RegistrationWatch).
                runCatching {
                    JSONObject(body).let { DeviceProfiles.parseDolbyVisionPolicy(it, it, profile.deviceId) }
                }.getOrNull()?.takeIf { it.turnsOff }?.let(::applyDolbyVision)
                bearer = token
                enrollment = null
                revokeRepin()
                reachable = true
                lastError = null
                publishStatus()
                // Never fetch personal data or display a previous Home until we know whose
                // screen this is. An unsupported route is the only legacy fallback.
                readProfiles(proof.fingerprint, connecting = true)
            }.onFailure {
                if (it is BrainHttpFailure && it.status == 401) {
                    requestEnrollment(proof)
                } else {
                    sessionFailed(it)
                }
            }
        }
    }

    private fun requestEnrollment(proof: BrainIdentity.Proof) {
        enrollment = proof
        reachable = true // the pinned (or first) Brain answered; it just wants this TV enrolled
        lastError = "TV enrollment required"
        publishStatus()
        listener.onEnrollmentRequired(proof.fingerprint)
    }

    fun enroll(code: String, done: (Result<Unit>) -> Unit) {
        val pending = enrollment
            ?: return done(Result.failure(IOException("Brain enrollment is unavailable")))
        if (!code.matches(Regex("[0-9]{8}"))) {
            return done(Result.failure(IOException("Enter the eight-digit TV pairing code")))
        }
        // Check the pin again before sending the code, including after the dialog has been idle.
        verifyIdentity { result ->
            val proof = result.getOrElse { return@verifyIdentity done(Result.failure(it)) }
            if (proof.fingerprint != pending.fingerprint) {
                return@verifyIdentity done(Result.failure(IOException("Brain identity changed")))
            }
            val body = JSONObject()
                .put("code", code)
                .put("role", "tv")
                .put("device_id", profile.deviceId)
                .put("device_name", profile.name)
            controlPost("/api/v1/pairing/exchange", body, null) { exchange ->
                val token = exchange.mapCatching {
                    JSONObject(it).getString("token").also { token ->
                        require(token.matches(Regex("[0-9a-f]{64}"))) { "Invalid TV credential" }
                    }
                }.getOrElse {
                    val message = when ((it as? BrainHttpFailure)?.status) {
                        403 -> "That code was rejected. Read the current TV pairing code on the Brain host."
                        409 -> "This TV ID is already enrolled. Clear Velvet’s app storage to enroll with a new ID."
                        429 -> "Too many pairing attempts. Wait a minute and try again."
                        else -> null
                    }
                    return@controlPost done(Result.failure(if (message == null) it else IOException(message)))
                }
                val expected = epoch
                disk.execute {
                    val saved = runCatching { storeTrust(Trust(proof.fingerprint, token), expected) }
                    main.post {
                        if (expected != epoch) return@post
                        done(saved)
                        if (saved.isSuccess) checkRegistration(proof, token)
                    }
                }
            }
        }
    }

    private fun readTrust(): Trust? {
        val bytes = try {
            trustFile.readFully()
        } catch (e: java.io.FileNotFoundException) {
            if (!trustFile.baseFile.exists()) return null
            throw e
        }
        val json = JSONObject(bytes.toString(Charsets.UTF_8))
        return Trust(json.getString("fingerprint"), json.optString("token").ifEmpty { null })
    }

    private fun ensureCurrent(expected: Int) {
        if (expected != epoch) throw SupersededSession()
    }

    /**
     * The only way a fingerprint reaches disk. Under [trustLock] it re-checks that [expected]
     * is still the live session (so a connection [stop] superseded can never pin its Brain)
     * and that a different key replaces the pin only while an ADB repin is still granted. A
     * first pin for a hand-typed Brain must be the key its address dialog verified.
     */
    private fun storeTrust(trust: Trust, expected: Int) = synchronized(trustLock) {
        ensureCurrent(expected)
        val saved = readTrust()
        if (saved != null && saved.fingerprint != trust.fingerprint && !allowRepin) {
            throw IllegalArgumentException(IDENTITY_CHANGED)
        }
        val required = manualPin
        if (saved == null && required != null && required != trust.fingerprint) {
            throw IllegalArgumentException(IDENTITY_CHANGED)
        }
        writeTrust(trust)
    }

    private fun writeTrust(trust: Trust) {
        val json = JSONObject().put("fingerprint", trust.fingerprint).put("token", trust.token)
        val writer = trustFile.startWrite()
        try {
            writer.write(json.toString().toByteArray(Charsets.UTF_8))
            trustFile.finishWrite(writer)
        } catch (e: IOException) {
            trustFile.failWrite(writer)
            throw e
        }
    }

    private fun sessionFailed(error: Throwable) {
        reachable = false
        lastError = error.message ?: "Brain verification failed"
        publishStatus()
        main.postDelayed(retrySocket, nextSocketRetryMs())
    }

    // ---- Viewer selection ----------------------------------------------------------------

    private fun cancelViewerRequests() {
        main.removeCallbacks(retryProfiles)
        main.removeCallbacks(refreshRoster)
        profileRequest++
        if (selectingProfile) listener.onProfiles(ViewerProfiles.failure(), false)
        selectingProfile = false
        refreshAfterSelect = false
        audience = null
        pendingRoomPlay.clear()
        radarRequest++
        refreshAfterRadar = false
        for (command in radarChanges) listener.onRadar(ReleaseRadar.result(command))
        radarChanges.clear()
    }

    internal fun onDeviceAudience(next: RemoteCommand.DeviceAudience) {
        if (viewer?.profileId == null) return
        val sameAudience = next == audience
        audience = next
        if (sameAudience) {
            // Editing a different row broadcasts the same device audience. Coalesce those
            // notifications, since the Brain also publishes lists for playback ticks.
            main.removeCallbacks(refreshRoster)
            main.postDelayed(refreshRoster, PROFILE_RETRY_MS)
            return
        }
        pendingRoomPlay.announce(next.expectedViewer, viewer?.viewerId)
        refreshProfiles()
    }

    internal fun onProfilesChanged() {
        // A per-work preference can change even if every visible roster field is identical.
        listener.onPlaybackPolicyChanged()
        refreshProfiles()
    }

    private fun refreshProfiles() {
        main.removeCallbacks(refreshRoster)
        val current = viewer ?: return
        if (!verified || current.profileId == null) return
        if (selectingProfile) {
            refreshAfterSelect = true
            return
        }
        readProfiles(current.fingerprint, connecting = false)
    }

    private fun readProfiles(fingerprint: String, connecting: Boolean) {
        val url = apiUrl("profiles")?.newBuilder()?.addQueryParameter("device_id", profile.deviceId)?.build()
            ?: return sessionFailed(IOException("Bad Brain URL"))
        main.removeCallbacks(retryProfiles)
        val generation = ++profileRequest
        val request = Request.Builder().url(url).header("X-Velvet-Device", profile.deviceId).apply {
            bearer?.let { header("Authorization", "Bearer $it") }
            viewer?.takeIf { it.fingerprint == fingerprint }?.profileHeader?.let { header("X-Velvet-Profile", it) }
        }.build()
        executeRequest(api, request, toBrain = false, parse = ViewerProfiles::parse) { result ->
            if (generation != profileRequest) return@executeRequest
            val failure = result.exceptionOrNull()
            if (failure != null && !isNotFound(failure)) {
                pendingRoomPlay.cancel()
                if (connecting) {
                    sessionFailed(IOException("Could not load TV profiles"))
                } else {
                    listener.onProfiles(ViewerProfiles.failure(), false)
                    main.postDelayed(retryProfiles, PROFILE_RETRY_MS)
                }
                return@executeRequest
            }
            activateViewer(fingerprint, result.getOrNull(), connecting)
        }
    }

    internal fun selectProfile(command: EngineCommand.SelectProfile) {
        val current = viewer
        if (!verified || current?.profileId == null) {
            listener.onProfiles(ViewerProfiles.failure(), false)
            return
        }
        if (selectingProfile) return
        if (current.profileId != command.expectedProfileId) return refreshProfiles()
        pendingRoomPlay.announce(command.profileId, current.viewerId)
        val url = apiUrl("profiles", "select") ?: return listener.onProfiles(ViewerProfiles.failure(), false)
        val request = Request.Builder().url(url)
            .post(command.requestBody(current.deviceId).toString().toRequestBody(JSON))
            .apply { bearer?.let { header("Authorization", "Bearer $it") } }
            .build()
        main.removeCallbacks(retryProfiles)
        val generation = ++profileRequest // orphan a roster read begun before this selection
        selectingProfile = true
        executeRequest(api, request, toBrain = false, scope = current, parse = ViewerProfiles::parse) { result ->
            if (generation != profileRequest) return@executeRequest
            selectingProfile = false
            val refresh = refreshAfterSelect
            refreshAfterSelect = false
            result.onSuccess {
                activateViewer(current.fingerprint, it, connecting = false)
            }.onFailure { error ->
                pendingRoomPlay.clear()
                val httpError = error as? BrainHttpFailure
                val conflict = httpError?.profileConflict
                if (conflict == "profile_changed") return@executeRequest refreshProfiles()
                val pinFailure = httpError?.takeIf { it.pinError != null }
                val pinError = pinFailure?.pinError
                listener.onProfiles(
                    ViewerProfiles.failure(
                        confirmStop = conflict == "playback_active",
                        pinError = pinError,
                        retryAfterSecs = if (pinError != null) pinFailure?.retryAfterSecs else null,
                        attemptsLeft = if (pinError != null) pinFailure?.attemptsLeft else null,
                        pinLength = if (pinError != null) pinFailure?.pinLength else null,
                    ),
                    false,
                )
                // A lost response can still mean the selection took effect. Reconcile, never retry a POST.
                if (error !is BrainHttpFailure) return@executeRequest refreshProfiles()
            }
            if (refresh) refreshProfiles()
        }
    }

    private fun activateViewer(fingerprint: String, profiles: ViewerProfiles?, connecting: Boolean) {
        val old = viewer
        val reset = resetProfiles || old != null && (
            old.fingerprint != fingerprint || old.deviceId != profile.deviceId ||
                (old.profileId == null) != (profiles == null)
            )
        val changed = reset || old == null || old.profileId != profiles?.activeId
        val baseUrlChanged = !changed && old.baseUrl != baseUrl
        if (changed) {
            val expected = epoch
            if (old != null) listener.onViewerLeaving()
            if (epoch != expected) return // stopping playback may adopt a deferred Brain
            viewer = ViewerScope(baseUrl, fingerprint, profile.deviceId, profiles?.activeId)
            radarRequest++
            refreshAfterRadar = false
            radarChanges.clear()
            main.removeCallbacks(retryHome)
            homeRetry.reset()
            liveHomeShown = false
        } else if (baseUrlChanged) {
            viewer = ViewerScope(baseUrl, fingerprint, profile.deviceId, profiles?.activeId)
            listener.onViewerBaseUrlUpdated()
        }
        verified = true
        resetProfiles = false
        flushQueuedProgress()
        val previousPolicy = policy
        val nextPolicy = profiles?.policy
        val contentPolicyChanged = !changed &&
            previousPolicy != null &&
            nextPolicy != null &&
            previousPolicy.policyRev != nextPolicy.policyRev
        if (!changed && previousPolicy != nextPolicy) listener.onPlaybackPolicyChanged()
        policy = nextPolicy
        if (profiles != null) {
            listener.onProfiles(profiles.engineJson(reset), changed)
        } else if (reset) {
            listener.onProfiles(ViewerProfiles.failure(reset = true), true)
        }
        if (connecting || changed) {
            listener.onBrainVerified()
            loadCachedHome()
            refreshHome()
        } else if (contentPolicyChanged) {
            savedRevision++
            liveHomeShown = false
            viewer?.let { scope ->
                homeCacheFile(scope)?.let { file -> disk.execute { file.delete() } }
            }
            listener.onContentPolicyChanged()
            refreshHome()
        }
        if (connecting) {
            fetchPairing()
            openSocket()
        }
        pendingRoomPlay.confirm(viewer)?.let(listener::onRemoteCommand)
    }

    // ---- Release Radar -------------------------------------------------------------------

    internal fun refreshRadar() {
        val scope = viewer ?: return
        if (!verified || !scope.canMonitor) return
        if (radarChanges.isNotEmpty()) {
            refreshAfterRadar = true
            return
        }
        refreshAfterRadar = false
        val url = apiUrl("radar") ?: return
        val generation = ++radarRequest
        val request = Request.Builder().url(url).apply {
            bearer?.let { header("Authorization", "Bearer $it") }
        }.build()
        executeRequest(api, request, toBrain = false, scope = scope, parse = { ReleaseRadar.parse(it) }) { result ->
            if (generation == radarRequest) result.onSuccess(listener::onRadar)
        }
    }

    internal fun setRadar(command: EngineCommand.SetRadar) {
        val current = viewer
        if (!verified || current?.canMonitor != true) {
            listener.onRadar(ReleaseRadar.result(command))
            return
        }
        // Every mutation returns the entire list. Keep writes ordered and invalidate older reads.
        radarRequest++
        radarChanges.addLast(command)
        if (radarChanges.size == 1) postNextRadarChange()
    }

    private fun postNextRadarChange() {
        val command = radarChanges.firstOrNull() ?: return
        post(api, "/api/v1/radar", command.requestBody(), parse = { ReleaseRadar.parse(it, command) }) { result ->
            if (radarChanges.firstOrNull() !== command) return@post
            radarChanges.removeFirst()
            // A stale dismissal (409) or a lost reply invalidated the previous GET without
            // supplying its replacement. Reconcile once after all queued writes, never replay.
            if (result.isFailure) refreshAfterRadar = true
            if (result.isSuccess && (command.mode == "copy" || command.mode == "season")) {
                listener.onRadarSaved(command.mediaId)
            }
            listener.onRadar(result.getOrElse { ReleaseRadar.result(command) })
            if (radarChanges.isEmpty() && refreshAfterRadar) refreshRadar() else postNextRadarChange()
        }
    }

    // ---- Home ---------------------------------------------------------------------------

    fun refreshHome() {
        refreshRadar()
        requestHome()
    }

    private fun requestHome() {
        val scope = viewer ?: return
        if (!verified) return
        val saved = savedRevision
        main.removeCallbacks(retryHome)
        val generation = ++homeGeneration
        val url = BrainUrls.resolve(baseUrl, "/api/v1/home") ?: return
        execute(
            api,
            Request.Builder().url(url).build(),
            parse = { text ->
                val home = JSONObject(text)
                ParsedPayload(text, home, ArtworkPlan.forHome(home))
            },
        ) { result ->
            if (generation != homeGeneration) return@execute // a newer refresh superseded this
            if (saved != savedRevision) return@execute requestHome()
            result
                .onSuccess { payload ->
                    homeRetry.reset()
                    liveHomeShown = true
                    listener.onHome(payload.raw, payload.json, payload.artPlan, false)
                    saveCachedHome(scope, payload.raw)
                }
                .onFailure { main.postDelayed(retryHome, homeRetry.next()) }
        }
    }

    private fun homeCacheFile(scope: ViewerScope): File? =
        scope.cacheKey?.let { File(stateDir, "home-$it.json") }

    /** Home and raw catalog requests share the same Saved revision. Writes on the single
     * disk worker remain ordered, so a patched catalog always supersedes any earlier write. */
    internal fun onSavedChanged(patchedHome: String?) {
        savedRevision++
        val scope = viewer ?: return
        if (patchedHome != null) return saveCachedHome(scope, patchedHome)
        val file = homeCacheFile(scope) ?: return
        disk.execute { file.delete() }
    }

    // Arrivals depend on current availability and the viewer's dismissal revision. Strip
    // them on read too, since older caches included them. Keep raw engine JSON in sync
    // with the parsed catalog and artwork plan without modifying a live Home response.
    private fun cachedHome(text: String): Pair<String, JSONObject> {
        val home = JSONObject(text)
        val rails = home.optJSONArray("rails") ?: return text to home
        val count = rails.length()
        for (i in count - 1 downTo 0) {
            if (rails.optJSONObject(i)?.optString("id")?.startsWith("newly_ready_") == true) {
                rails.remove(i)
            }
        }
        return (if (count == rails.length()) text else home.toString()) to home
    }

    /** Only a verified Brain and a resolved viewer may supply the cache key. */
    private fun loadCachedHome() {
        val scope = viewer ?: return
        val file = homeCacheFile(scope) ?: return
        val expected = epoch
        val saved = savedRevision
        disk.execute {
            val text = try {
                if (file.isFile) file.readText() else return@execute
            } catch (_: IOException) {
                return@execute
            }
            val (cached, home) = try {
                cachedHome(text)
            } catch (_: JSONException) {
                return@execute
            }
            val plan = ArtworkPlan.forHome(home)
            main.post {
                if (expected == epoch && scope === viewer && saved == savedRevision && !liveHomeShown) {
                    listener.onHome(cached, home, plan, true)
                }
            }
        }
    }

    private fun saveCachedHome(scope: ViewerScope, text: String) {
        val file = homeCacheFile(scope) ?: return
        disk.execute {
            try {
                val temp = File(file.path + ".tmp")
                temp.writeText(if ("newly_ready_" in text) cachedHome(text).first else text)
                if (!temp.renameTo(file)) temp.delete()
            } catch (e: IOException) {
                Log.w(TAG, "Could not cache home: ${e.message}")
            }
        }
    }

    // ---- REST ---------------------------------------------------------------------------

    fun fetchPairing(onFailure: ((Throwable) -> Unit)? = null) {
        val url = BrainUrls.resolve(baseUrl, "/api/v1/pairing")
            ?: return onFailure?.invoke(IOException("Bad brain URL")) ?: Unit
        execute(api, Request.Builder().url(url).build(), parse = ::JSONObject, scope = null) { result ->
            result
                .onSuccess { listener.onPairing(it) }
                .onFailure { onFailure?.invoke(it) }
        }
    }

    /** Quick-to-give-up client for [fetchUpdateStatus]: a slow Brain never holds a socket for long. */
    private val updateClient: OkHttpClient by lazy {
        api.newBuilder()
            .connectTimeout(BrainUpdateCheck.CONNECT_TIMEOUT_MS, TimeUnit.MILLISECONDS)
            .readTimeout(BrainUpdateCheck.READ_TIMEOUT_MS, TimeUnit.MILLISECONDS)
            .callTimeout(BrainUpdateCheck.CALL_TIMEOUT_MS, TimeUnit.MILLISECONDS)
            .build()
    }

    /**
     * `GET /api/v1/system/update` on the verified Brain, handing the main thread the raw body or
     * null on any failure. Deliberately outside the status path (`toBrain = false`): a timeout,
     * 401 or 404 here never marks the Brain unreachable or surfaces an error.
     */
    fun fetchUpdateStatus(done: (String?) -> Unit) {
        fetchCachedStatus(BrainUpdateCheck.PATH, null, done)
    }

    fun fetchServiceStatus(done: (String?) -> Unit) {
        val scope = viewer ?: return done(null)
        fetchCachedStatus("/api/v1/system/status", scope, done)
    }

    private fun fetchCachedStatus(path: String, scope: ViewerScope?, done: (String?) -> Unit) {
        val url = BrainUrls.resolve(baseUrl, path)
        if (!verified || url == null) {
            main.post { done(null) }
            return
        }
        val request = Request.Builder().url(url).header("Cache-Control", "no-store")
        bearer?.let { request.header("Authorization", "Bearer $it") }
        executeRequest(updateClient, request.build(), toBrain = false, scope = scope, parse = { it }) { done(it.getOrNull()) }
    }

    /** Re-registers the active profile on the verified Brain, carrying the enrolled TV bearer if any. */
    private fun registerDevice() {
        if (!verified) return
        controlPost("/api/v1/devices/register", profile.toJson(), bearer) { result ->
            result.onFailure { Log.w(TAG, "Device registration failed: ${it.message}") }
        }
    }

    private fun applyDolbyVision(policy: DolbyVisionPolicy) {
        if (lastDolbyVision == policy) return
        lastDolbyVision = policy
        listener.onDolbyVisionPolicy(policy)
    }

    /** Updates the active TV profile (audio route or display change) and re-registers with Brain immediately. */
    fun updateProfile(next: VelvetDeviceProfile) {
        // The same effective policy means something else against a new base, so report it again.
        if (next.supportsDolbyVision != profile.supportsDolbyVision) lastDolbyVision = null
        profile = next
        if (!running) return
        registerDevice()
        if (socketOpen) {
            socket?.send(
                JSONObject().put("type", "register_device").put("profile", profile.toJson()).toString(),
            )
        }
    }

    /**
     * Closes idle keep-alive sockets for memory pressure; calls in flight keep theirs. Off the
     * main thread, because closing a TLS socket writes to it. [also] is a second pool to drain.
     */
    fun evictIdleConnections(also: ConnectionPool? = null) {
        if (disk.isShutdown) return
        disk.execute {
            runCatching { http.connectionPool.evictAll() }
            runCatching { also?.evictAll() }
        }
    }

    /** Evicts HTTP/artwork disk cache and cached home snapshots without affecting Brain watch progress. */
    fun clearCaches() {
        disk.execute {
            runCatching { http.cache?.evictAll() }
            stateDir.listFiles { file -> file.name.startsWith("home-") && file.name.endsWith(".json") }
                ?.forEach { runCatching { it.delete() } }
        }
    }

    fun search(query: String, done: (Result<JSONArray>) -> Unit) {
        val url = "$baseUrl/api/v1/search".toHttpUrlOrNull()
            ?.newBuilder()?.addQueryParameter("q", query)?.build()
            ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(api, Request.Builder().url(url).build(), parse = ::JSONArray, done = done)
    }

    /**
     * `RecallResponse`: sub-50 ms local works and Entity Hops (`Director · Denis Villeneuve`).
     * Search paints this first, then merges [search] without moving focus.
     */
    fun recall(query: String, done: (Result<JSONObject>) -> Unit) {
        val url = apiUrl("recall")?.newBuilder()?.addQueryParameter("q", query)?.build()
            ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(api, Request.Builder().url(url).build(), parse = ::JSONObject, done = done)
    }

    /** The Detail Connection Strip: `Vec<WorkConnection>` for one title (at most four). */
    fun fetchMediaConnections(mediaId: String, done: (Result<JSONArray>) -> Unit) {
        val url = apiUrl("media", mediaId, "connections")
            ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(api, Request.Builder().url(url).build(), parse = ::JSONArray, done = done)
    }

    /**
     * `ConnectionWall` for `kind`/`id` (`person` + `tmdb:person:137427`). [localOnly] answers from
     * the brain's own graph for the first paint; the full answer adds provider titles.
     */
    fun fetchConnectionWall(
        kind: String,
        id: String,
        role: String?,
        localOnly: Boolean,
        done: (Result<ParsedPayload>) -> Unit,
    ) {
        if (kind == "." || kind == ".." || id == "." || id == "..") {
            return done(Result.failure(IOException("Bad connection id")))
        }
        val url = apiUrl("connections", kind, id)?.newBuilder()?.apply {
            if (!role.isNullOrEmpty()) addQueryParameter("role", role)
            if (localOnly) addQueryParameter("local", "1")
        }?.build() ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(
            if (localOnly) api else slow,
            Request.Builder().url(url).build(),
            parse = { raw ->
                val json = JSONObject(raw)
                ParsedPayload(raw = raw, json = json, artPlan = ArtworkPlan.forFeedPage(json, feedColumns))
            },
            done = done,
        )
    }

    fun fetchMedia(
        mediaId: String,
        prefetch: Boolean = false,
        done: (Result<JSONObject>) -> Unit,
    ): Call? {
        val url = "$baseUrl/api/v1/media".toHttpUrlOrNull()?.newBuilder()?.addPathSegment(mediaId)?.build()
        if (url == null) {
            done(Result.failure(IOException("Bad brain URL")))
            return null
        }
        return execute(api, Request.Builder().url(url).build(), parse = ::JSONObject, prefetch = prefetch, done = done)
    }

    // Each of these parses on OkHttp's worker thread and returns raw JSON, parsed object, and art plan.

    /** `DiscoveryCatalog`. */
    fun fetchDiscovery(onResult: (Result<Pair<String, JSONObject>>) -> Unit) {
        getObject(api, apiUrl("discovery"), onResult)
    }

    /** Additive anime-native discovery catalog (`This Season`, `Genres`, `Studios`, `Films`). */
    fun fetchAnimeDiscovery(onResult: (Result<JSONObject>) -> Unit) {
        val url = apiUrl("anime", "discovery") ?: return onResult(Result.failure(IOException("Bad brain URL")))
        if (!verified) return onResult(Result.failure(IOException("Waiting for Brain verification")))
        val token = bearer
        val request = Request.Builder().url(url).apply {
            if (token != null) header("Authorization", "Bearer $token")
        }.build()
        executeRequest(api, request, toBrain = false, scope = viewer, parse = ::JSONObject, done = onResult)
    }

    /** `FeedPageResponse`. The brain fans out to plugins, so these get the patient client. */
    fun fetchFeed(
        feed: String,
        page: Int,
        filter: LibraryFilter = LibraryFilter.NONE,
        onResult: (Result<ParsedPayload>) -> Unit,
    ): Call? {
        // A dot segment would climb out of /feed/.
        if (feed == "." || feed == "..") {
            onResult(Result.failure(IOException("Bad feed id")))
            return null
        }
        // Path-segment encoding leaves the ":" in "genre:movie:53" alone.
        val url = apiUrl("feed", feed)?.newBuilder()?.addQueryParameter("page", page.toString())
            ?.let(filter::addTo)?.build()
        if (url == null) {
            onResult(Result.failure(IOException("Bad brain URL")))
            return null
        }
        return execute(
            slow,
            Request.Builder().url(url).build(),
            parse = { raw ->
                val json = JSONObject(raw)
                ParsedPayload(
                    raw = raw,
                    json = json,
                    artPlan = ArtworkPlan.forFeedPage(json, feedColumns),
                    titleTags = if (feed.startsWith("history_")) {
                        null
                    } else {
                        ResponseCache.feedTitles(json).takeIf { it.isNotEmpty() }
                    },
                )
            },
            done = onResult,
        )
    }

    /** `LibraryFacetsResponse` for one Library tab, raw for the engine. Never cached: it is this viewer's alone. */
    fun fetchLibraryFacets(section: String, onResult: (Result<String>) -> Unit): Call? {
        val url = apiUrl("library", "facets")?.newBuilder()?.addQueryParameter("section", section)?.build()
        if (url == null) {
            onResult(Result.failure(IOException("Bad brain URL")))
            return null
        }
        return execute(
            api,
            Request.Builder().url(url).header("Cache-Control", "no-store").build(),
            parse = { it },
            done = onResult,
        )
    }

    /** `CollectionDetail`, the videos behind a folder card. Never cached: they are this viewer's alone. */
    fun fetchCollection(id: String, onResult: (Result<ParsedPayload>) -> Unit): Call? =
        fetchClips(apiUrl("library", "collection", id), "items", onResult)

    /** `{"extras":[…]}` of a title, out of whichever detail lists them. Never cached either. */
    fun fetchExtras(command: EngineCommand.LoadExtras, onResult: (Result<ParsedPayload>) -> Unit): Call? =
        fetchClips(
            when {
                command.showId != null -> apiUrl("series", command.showId)
                command.workId != null -> apiUrl("works", command.workId.toString())
                MediaIds.isNativeWork(command.mediaId) -> apiUrl("works", "by-media", command.mediaId)
                else -> apiUrl("media", command.mediaId)
            },
            "extras",
        ) { result ->
            onResult(
                result.map {
                    val extras = JSONObject().put("extras", it.json.optJSONArray("extras") ?: JSONArray())
                    ParsedPayload(extras.toString(), extras, it.artPlan)
                },
            )
        }

    private fun fetchClips(url: HttpUrl?, list: String, onResult: (Result<ParsedPayload>) -> Unit): Call? {
        if (url == null) {
            onResult(Result.failure(IOException("Bad brain URL")))
            return null
        }
        return execute(
            slow,
            Request.Builder().url(url).header("Cache-Control", "no-store").build(),
            parse = { raw ->
                val json = JSONObject(raw)
                ParsedPayload(raw = raw, json = json, artPlan = ArtworkPlan.forClips(json.optJSONArray(list)))
            },
            done = onResult,
        )
    }

    /** `SeriesDetailResponse`. */
    fun fetchSeries(
        tmdbId: Long,
        prefetch: Boolean = false,
        onResult: (Result<ParsedPayload>) -> Unit,
    ): Call? = fetchSeries(tmdbId.toString(), prefetch, onResult)

    /** [showId] is a TMDb id, or the `tt…` of a show no TMDb id is known for. */
    fun fetchSeries(
        showId: String,
        prefetch: Boolean = false,
        onResult: (Result<ParsedPayload>) -> Unit,
    ): Call? {
        val url = apiUrl("series", showId)?.episodes()
        if (url == null) {
            onResult(Result.failure(IOException("Bad brain URL")))
            return null
        }
        return execute(
            slow,
            Request.Builder().url(url).build(),
            parse = { raw ->
                val json = JSONObject(raw)
                ParsedPayload(raw = raw, json = json, artPlan = ArtworkPlan.forSeries(json))
            },
            prefetch = prefetch,
            done = onResult,
        )
    }

    /** `SeasonEpisodesResponse`. */
    fun fetchSeason(tmdbId: Long, season: Int, onResult: (Result<ParsedPayload>) -> Unit) =
        fetchSeason(tmdbId.toString(), season, onResult)

    fun fetchSeason(showId: String, season: Int, onResult: (Result<ParsedPayload>) -> Unit) {
        val url = apiUrl("series", showId, "season", season.toString())?.episodes()
            ?: return onResult(Result.failure(IOException("Bad brain URL")))
        execute(
            slow,
            Request.Builder().url(url).build(),
            parse = { raw ->
                val json = JSONObject(raw)
                ParsedPayload(raw = raw, json = json, artPlan = ArtworkPlan.forSeason(json))
            },
            done = onResult,
        )
    }

    /**
     * Synchronously pages `GET /api/v1/works/{workId}/units?from=...&limit=100` on OkHttp's
     * worker thread up to `total` (capped at 20 pages / 2000 episodes). Throws [IOException] if
     * a subsequent page fails before `total` is reached so truncated slices are never published.
     */
    private fun fetchAllWorkUnitsSync(
        workId: Long,
        token: String?,
        expectedTotal: Int,
        scope: ViewerScope,
        owned: Boolean,
        specials: Boolean = false,
    ): JSONArray {
        val all = JSONArray()
        var from = 1
        val pageLimit = 100
        var pages = 0
        var total = expectedTotal
        while (pages < 20) {
            if (scope !== viewer) throw SupersededSession()
            val base = "${scope.baseUrl}/api/v1/works/$workId/units".toHttpUrlOrNull()
                ?: throw IOException("Bad brain URL")
            val url = (if (specials) base.specials() else base.workUnits(owned)).newBuilder()
                .addQueryParameter("from", from.toString())
                .addQueryParameter("limit", pageLimit.toString())
                .build()
            val req = Request.Builder().url(url).apply {
                if (token != null) header("Authorization", "Bearer $token")
            }.build()
            val pageJson = slow.newCall(scope.bind(req)).execute().use { resp ->
                if (!resp.isSuccessful) {
                    throw BrainHttpFailure.read(resp.code, url.encodedPath, resp.body, resp.header("Retry-After"))
                }
                val body = resp.body ?: throw IOException("Empty units response")
                JSONObject(BoundedBody.text(body, BoundedBody.MAX_JSON_BYTES))
            }
            val units = pageJson.optJSONArray("units")
                ?: throw IOException("Missing units array in page response")
            val count = units.length()
            for (i in 0 until count) {
                units.optJSONObject(i)?.let { all.put(it) }
            }
            total = pageJson.optInt("total", maxOf(total, all.length()))
            if (count == 0) {
                if (all.length() < total) {
                    throw IOException("Incomplete work units pagination: got ${all.length()} of $total")
                }
                break
            }
            from += count
            pages++
            if (all.length() >= total || count < pageLimit) break
        }
        if (all.length() < total) {
            throw IOException("Incomplete work units pagination: got ${all.length()} of $total")
        }
        return all
    }

    /** Work-native detail adapted into `SeriesDetailResponse` for the TV engine & playback queue. */
    fun fetchWorkDetail(
        mediaId: String,
        workId: Long?,
        prefetch: Boolean = false,
        onResult: (Result<ParsedPayload>) -> Unit,
    ): Call? {
        val owned = ownedOnly
        val url = if (workId != null && workId > 0L) {
            apiUrl("works", workId.toString())
        } else {
            apiUrl("works", "by-media", mediaId)
        }?.workUnits(owned)
        if (url == null) {
            onResult(Result.failure(IOException("Bad brain URL")))
            return null
        }
        val token = bearer
        val scope = viewer
        return execute(
            slow,
            Request.Builder().url(url).build(),
            parse = { raw ->
                val workJson = JSONObject(raw)
                val activeWorkId = workJson.longOrNull("active_work_id") ?: workJson.longOrNull("work_id") ?: 0L
                val totalUnits = workJson.optInt("total_units", 0)
                val inlineCount = workJson.optJSONArray("units")?.length() ?: 0
                val onlySpecials = WorkDetailAdapter.onlySpecials(workJson)
                val fullUnits = if (activeWorkId > 0L && (onlySpecials || totalUnits > inlineCount)) {
                    val expected = if (onlySpecials) workJson.optInt("specials_count") else totalUnits
                    fetchAllWorkUnitsSync(activeWorkId, token, expected, scope ?: throw SupersededSession(), owned, onlySpecials)
                } else {
                    null
                }
                val adapted = WorkDetailAdapter.toSeriesDetailJson(
                    workDetail = workJson,
                    fallbackMediaId = mediaId,
                    allUnitsOverride = fullUnits,
                )
                ParsedPayload(
                    raw = adapted.toString(),
                    json = adapted,
                    artPlan = ArtworkPlan.forSeries(adapted),
                )
            },
            prefetch = prefetch,
            done = onResult,
        )
    }

    /**
     * Work-native cour/part units adapted into `SeasonEpisodesResponse` (paging full cour units).
     * Season zero is the franchise's Specials list, which any of its works can be asked for.
     */
    fun fetchWorkSeason(
        workId: Long,
        seasonNumber: Int,
        rootMediaId: String,
        partName: String? = null,
        entityKind: String? = null,
        onResult: (Result<ParsedPayload>) -> Unit,
    ) {
        if (workId <= 0L) return onResult(Result.failure(IOException("Invalid work id")))
        val base = apiUrl("works", workId.toString(), "units")?.let { if (seasonNumber == 0) it.specials() else it.workUnits() }
            ?: return onResult(Result.failure(IOException("Bad brain URL")))
        val url = base.newBuilder()
            .addQueryParameter("from", "1")
            .addQueryParameter("limit", "100")
            .build()
        val token = bearer
        val scope = viewer
        execute(
            slow,
            Request.Builder().url(url).build(),
            parse = { raw ->
                val pageJson = JSONObject(raw)
                val all = JSONArray()
                val firstUnits = pageJson.optJSONArray("units")
                    ?: throw IOException("Missing units array in page 1 response")
                for (i in 0 until firstUnits.length()) {
                    firstUnits.optJSONObject(i)?.let { all.put(it) }
                }
                val total = pageJson.optInt("total", all.length())
                var from = 1 + all.length()
                var pages = 1
                while (all.length() < total && pages < 20) {
                    if (scope == null || scope !== viewer) throw SupersededSession()
                    val nextUrl = base.newBuilder()
                        .addQueryParameter("from", from.toString())
                        .addQueryParameter("limit", "100")
                        .build()
                    val nextReq = Request.Builder().url(nextUrl).apply {
                        if (token != null) header("Authorization", "Bearer $token")
                    }.build()
                    val nextPage = slow.newCall(scope.bind(nextReq)).execute().use { resp ->
                        if (!resp.isSuccessful) {
                            throw BrainHttpFailure.read(resp.code, nextUrl.encodedPath, resp.body, resp.header("Retry-After"))
                        }
                        val body = resp.body ?: throw IOException("Empty units page response")
                        JSONObject(BoundedBody.text(body, BoundedBody.MAX_JSON_BYTES))
                    }
                    val nextUnits = nextPage.optJSONArray("units")
                        ?: throw IOException("Missing units array in subsequent page")
                    val n = nextUnits.length()
                    if (n == 0) {
                        throw IOException("Incomplete work units pagination: got ${all.length()} of $total")
                    }
                    for (i in 0 until n) nextUnits.optJSONObject(i)?.let { all.put(it) }
                    from += n
                    pages++
                }
                if (all.length() < total) {
                    throw IOException("Incomplete work units pagination: got ${all.length()} of $total")
                }
                val adapted = WorkDetailAdapter.toSeasonEpisodesJson(
                    units = all,
                    seasonNumber = seasonNumber,
                    rootMediaId = rootMediaId,
                    name = partName,
                    entityKind = entityKind,
                    workId = workId,
                )
                ParsedPayload(
                    raw = adapted.toString(),
                    json = adapted,
                    artPlan = ArtworkPlan.forSeason(adapted),
                )
            },
            done = onResult,
        )
    }

    /**
     * Intro / recap / outro markers for one episode. Never fails: a 404 (a Brain from before
     * this endpoint), an I/O error, or a bad body all deliver [EpisodeSegments.EMPTY], and the
     * outcome never touches this client's reachability status. [done] runs on the main thread
     * (silently dropped if the brain changes meanwhile; callers keep their own timeout).
     */
    fun fetchEpisodeSegments(
        tmdbId: Long,
        season: Int,
        episode: Int,
        actualDurationMs: Long? = null,
        done: (EpisodeSegments) -> Unit,
    ) {
        // IntroDB / Brain segment route requires season >= 1 (Season 0 specials use local chapters only).
        if (tmdbId <= 0L || season <= 0 || episode <= 0) return done(EpisodeSegments.EMPTY)
        val base = apiUrl("series", tmdbId.toString(), "season", season.toString(), "episode", episode.toString(), "segments")
            ?: return done(EpisodeSegments.EMPTY)
        val url = if (actualDurationMs != null && actualDurationMs > 0L) {
            base.newBuilder().addQueryParameter("actual_duration_ms", actualDurationMs.toString()).build()
        } else {
            base
        }
        if (!verified) return done(EpisodeSegments.EMPTY)
        val token = bearer
        val request = Request.Builder().url(url).apply {
            if (token != null) header("Authorization", "Bearer $token")
        }.build()
        executeRequest(api, request, toBrain = false, scope = viewer, parse = EpisodeSegments::parse) { result ->
            done(result.getOrNull() ?: EpisodeSegments.EMPTY)
        }
    }

    /** Work-native timeline lookup (zero-TMDb AniSkip + chapters + stinger guard). */
    fun fetchWorkUnitTimeline(
        workId: Long,
        unit: Int,
        actualDurationMs: Long? = null,
        done: (EpisodeSegments) -> Unit,
    ) {
        if (workId <= 0L || unit <= 0 || !verified) return done(EpisodeSegments.EMPTY)
        val base = apiUrl("works", workId.toString(), "units", unit.toString(), "timeline")
            ?: return done(EpisodeSegments.EMPTY)
        val url = if (actualDurationMs != null && actualDurationMs > 0L) {
            base.newBuilder().addQueryParameter("actual_duration_ms", actualDurationMs.toString()).build()
        } else {
            base
        }
        val token = bearer
        val request = Request.Builder().url(url).apply {
            if (token != null) header("Authorization", "Bearer $token")
        }.build()
        executeRequest(api, request, toBrain = false, scope = viewer, parse = EpisodeSegments::parse) { result ->
            done(result.getOrNull() ?: EpisodeSegments.EMPTY)
        }
    }

    /**
     * Submits local MKV chapters and actual duration (`?actual_duration_ms=`) to the Brain's
     * timeline endpoint so the Brain runs AniSkip, the ±15s duration guard, and `suppress_up_next`
     * post-credits stinger detection. Returns `null` on failure so callers never overwrite valid
     * GET segments with empty results.
     */
    fun postEpisodeTimeline(
        tmdbId: Long,
        season: Int,
        episode: Int,
        workId: Long?,
        actualDurationMs: Long?,
        body: JSONObject,
        done: (EpisodeSegments?) -> Unit,
    ) {
        if (!verified) return done(null)
        val base = when {
            workId != null && workId > 0L && episode > 0 ->
                apiUrl("works", workId.toString(), "units", episode.toString(), "timeline")
            tmdbId > 0L && season > 0 && episode > 0 ->
                apiUrl("series", tmdbId.toString(), "season", season.toString(), "episode", episode.toString(), "segments")
            else -> null
        } ?: return done(null)
        val url = if (actualDurationMs != null && actualDurationMs > 0L) {
            base.newBuilder().addQueryParameter("actual_duration_ms", actualDurationMs.toString()).build()
        } else {
            base
        }
        val token = bearer
        val request = Request.Builder()
            .url(url)
            .post(body.toString().toRequestBody(JSON))
            .apply { if (token != null) header("Authorization", "Bearer $token") }
            .build()
        executeRequest(api, request, toBrain = false, scope = viewer, parse = EpisodeSegments::parseStrict) { result ->
            done(result.getOrNull())
        }
    }

    /** [done] runs on the main thread once the Brain answered or could not be reached. */
    fun releasePlaybackLease(body: JSONObject, done: () -> Unit = {}) {
        val url = BrainUrls.resolve(baseUrl, "/api/v1/streams/release")
        if (!verified || url == null) return done()
        releasePlaybackLease(url, bearer, body, done)
    }

    private fun releasePlaybackLease(url: String, token: String?, body: JSONObject, done: () -> Unit = {}) {
        val request = Request.Builder()
            .url(url)
            .post(body.toString().toRequestBody(JSON))
            .apply { if (token != null) header("Authorization", "Bearer $token") }
            .build()
        executeRequest(api, request, toBrain = false, parse = { it }) { result ->
            result.onFailure { Log.d(TAG, "Playback lease release failed: ${it.message}") }
            done()
        }
    }

    /** Reports playback outcome (`ok` / `decode_error` / `network_error`) to close the Goose v2 truth loop. */
    fun postPlaybackOutcome(body: JSONObject) {
        if (!verified || viewer?.guest == true) return
        val url = BrainUrls.resolve(baseUrl, "/api/v1/playback/outcome") ?: return
        val token = bearer
        val request = Request.Builder()
            .url(url)
            .post(body.toString().toRequestBody(JSON))
            .apply { if (token != null) header("Authorization", "Bearer $token") }
            .build()
        executeRequest(api, request, toBrain = false, scope = viewer, parse = { it }) { result ->
            result.onFailure { Log.d(TAG, "Playback outcome report ignored: ${it.message}") }
        }
    }

    /** Parses `StreamResolveResponse` and prepares the trimmed engine JSON off the main thread. */
    fun resolveStreams(
        request: JSONObject,
        engineMeta: StreamPayloads.EngineMeta? = null,
        prefetch: Boolean = false,
        done: (Result<ResolvedStreams>) -> Unit,
    ): Call? {
        return post(
            slow,
            "/api/v1/streams/resolve",
            request,
            parse = { raw ->
                val json = JSONObject(raw)
                SeasonPlayback.attach(json)
                val empty = (json.optJSONArray("candidates")?.length() ?: 0) == 0
                val engineJson = if (empty) "" else StreamPayloads.prepareForEngine(json, engineMeta)
                ResolvedStreams(raw, json, engineJson)
            },
            prefetch = prefetch,
            picker = engineMeta?.unsolicited == false,
            done = done,
        )
    }

    internal fun forgetPrint(pin: SeasonPlayback.Remembered, done: (Result<Unit>) -> Unit) {
        post(api, "/api/v1/pins/${pin.work}/clear", pin.clearBody(), parse = { Unit }, done = done)
    }

    internal fun stagePin(target: PinTarget, done: (Result<JSONObject>) -> Unit) {
        val body = JSONObject().put("intent", "credits_window").put("cut", "default").put("target", target.unit())
        leasedRequest("/api/v1/pins/${target.work}/resolve?stage_for_play=true", body, true, done)
    }

    fun playStream(request: JSONObject, done: (Result<JSONObject>) -> Unit) =
        leasedRequest("/api/v1/streams/play", request, false, done)

    private fun leasedRequest(path: String, request: JSONObject, prefetch: Boolean, done: (Result<JSONObject>) -> Unit) {
        if (!verified) return done(Result.failure(IOException("Waiting for Brain verification")))
        val url = BrainUrls.resolve(baseUrl, path)
            ?: return done(Result.failure(IOException("Bad brain URL")))
        val releaseUrl = BrainUrls.resolve(baseUrl, "/api/v1/streams/release") ?: return
        val token = bearer
        val play = Request.Builder().url(url).post(request.toString().toRequestBody(JSON))
            .apply { if (prefetch) header(PREFETCH_HEADER, "1") }
            .apply { if (token != null) header("Authorization", "Bearer $token") }
            .build()
        executeRequest(
            slow, play, toBrain = !prefetch, scope = viewer, prefetch = prefetch, parse = ::JSONObject,
            onDiscarded = { response ->
                // A play can finish after stop() or a Brain change. Release on
                // the original connection, without sending its token to the new Brain.
                PlaybackLease.fromResponse(response)?.release { releasePlaybackLease(releaseUrl, token, it) }
            },
            done = done,
        )
    }

    fun searchSubtitles(request: JSONObject, done: (Result<JSONObject>) -> Unit) {
        post(api, "/api/v1/subtitles/search", request, parse = ::JSONObject, done = done)
    }

    /**
     * `GET /api/v1/subtitles/sync?id=` (authenticated): what a Cue-Clock lease applied. The id
     * is a capability, so it only travels in the query (failures report the path alone) and the
     * outcome never touches this client's reachability status. [done] runs on the main thread.
     */
    fun fetchSubtitleSync(syncId: String, done: (Result<JSONObject>) -> Unit) {
        if (!verified) return done(Result.failure(IOException("Waiting for Brain verification")))
        val url = apiUrl("subtitles", "sync")?.newBuilder()?.addQueryParameter("id", syncId)?.build()
            ?: return done(Result.failure(IOException("Bad brain URL")))
        val token = bearer
        val request = Request.Builder().url(url).apply {
            if (token != null) header("Authorization", "Bearer $token")
        }.build()
        executeRequest(api, request, toBrain = false, scope = viewer, parse = ::JSONObject, done = done)
    }

    /** The playing file's own subtitles for a soundtrack. Like every timing call, it never moves this client's reachability. */
    internal fun subtitleInventory(id: String, audio: Int?, done: (Result<JSONObject>) -> Unit) {
        if (!verified) return done(Result.failure(IOException("Waiting for Brain verification")))
        val url = apiUrl("streams", id, "tracks")?.newBuilder()?.apply {
            if (audio != null) addQueryParameter("audio_index", audio.toString())
        }?.build() ?: return done(Result.failure(IOException("Invalid playback")))
        val request = Request.Builder().url(url).apply {
            bearer?.let { header("Authorization", "Bearer $it") }
        }.build()
        executeRequest(api, request, toBrain = false, scope = viewer, parse = ::JSONObject, done = done)
    }

    internal fun timedCaptions(path: String, variant: String, from: Long, companion: Boolean, done: (Result<SpeechCaptions>) -> Unit) {
        // Only a path of this Brain's: an absolute URL would take the bearer elsewhere.
        if (!verified || !path.startsWith("/api/v1/") || !SubtitleSync.isValidSyncId(variant)) {
            return done(Result.failure(IOException("Invalid subtitle lease")))
        }
        val url = BrainUrls.resolve(baseUrl, path)?.toHttpUrlOrNull()?.newBuilder()?.apply {
            addQueryParameter("v", variant)
            addQueryParameter("from", (from / 1000.0).toString())
            if (companion) addQueryParameter("companion", "auto")
        }?.build() ?: return done(Result.failure(IOException("Invalid subtitle path")))
        val req = Request.Builder().url(url).apply {
            bearer?.let { header("Authorization", "Bearer $it") }
        }.build()
        executeRequest(api, req, toBrain = false, scope = viewer, parse = SpeechCaptions::parse, done = done)
    }

    fun fetchTrailer(ref: MediaRef, done: (Result<JSONObject>) -> Unit) {
        val tmdb = ref.tmdbId ?: return done(Result.failure(IOException("No TMDb id")))
        val url = BrainUrls.resolve(baseUrl, "/api/v1/trailer/${ref.kind}/$tmdb")
            ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(api, Request.Builder().url(url).build(), parse = ::JSONObject, done = done)
    }

    /** For a `play_trailer` command that carries the trailer endpoint rather than a stream. */
    fun fetchTrailerAt(url: String, done: (Result<JSONObject>) -> Unit) {
        execute(api, Request.Builder().url(url).build(), parse = ::JSONObject, done = done)
    }

    /** [done] gets the brain's verdict: a fenced report may be answered `applied: false`. */
    fun postProgress(progress: JSONObject, onFinally: () -> Unit = {}, done: (ProgressAck) -> Unit = {}) {
        val currentViewer = viewer
        val isGuest = currentViewer?.guest == true
        if (isGuest && (progress.opt("viewer_id") != "guest" ||
                (progress.str("playback_id") == null && progress.str("lease_id") == null))) return onFinally()
        val playbackId = progress.str("playback_id").orEmpty()
        val eventSeq = progress.optLong("event_seq", 0L)
        val canQueue = currentViewer != null && !isGuest && playbackId.isNotBlank()
        post(api, "/api/v1/progress", progress, parse = ProgressAck::parse) { result ->
            try {
                result.onSuccess { ack ->
                    val queued = queuedFinalProgress
                    if (canQueue && queued != null &&
                        queued.viewer.fingerprint == currentViewer?.fingerprint &&
                        queued.viewer.profileId == currentViewer?.profileId &&
                        queued.playbackId == playbackId &&
                        queued.eventSeq <= eventSeq
                    ) {
                        queuedFinalProgress = null
                    }
                    done(ack)
                }.onFailure { err ->
                    if (canQueue && err !is BrainHttpFailure) {
                        val existing = queuedFinalProgress
                        // eventSeq is process-wide monotonic, so an older failed heartbeat from
                        // a previous playback can never overwrite a newer stop report.
                        val isNewer = existing == null || eventSeq >= existing.eventSeq
                        if (isNewer) {
                            queuedFinalProgress = QueuedProgress(
                                viewer = currentViewer!!,
                                playbackId = playbackId,
                                eventSeq = eventSeq,
                                body = JSONObject(progress.toString()),
                            )
                        }
                    }
                    Log.w(TAG, "Progress upsert failed: ${err.message}")
                }
            } finally {
                onFinally()
            }
        }
    }

    private fun flushQueuedProgress() {
        val queued = queuedFinalProgress ?: return
        queuedFinalProgress = null
        val current = viewer ?: return
        if (current.guest ||
            queued.viewer.fingerprint != current.fingerprint ||
            queued.viewer.profileId != current.profileId ||
            queued.viewer.deviceId != current.deviceId
        ) {
            return
        }
        postProgress(queued.body)
    }

    fun removeHistory(mediaId: String, onResult: (Result<JSONObject>) -> Unit) {
        val body = JSONObject().put("media_id", mediaId)
        post(api, "/api/v1/history/remove", body, parse = ::JSONObject, done = onResult)
    }

    /**
     * `POST /api/v1/watched`: marks a title, a season or one episode watched / unwatched.
     * [workId] overrides the command's (the shell resolves a Franchise Spine part's work).
     * A reply with `ok: false` is reported as a failure. [done] runs on the main thread.
     */
    fun postMarkWatched(
        command: EngineCommand.MarkWatched,
        workId: Long? = command.workId,
        done: (Result<MarkWatchedReply>) -> Unit,
    ) {
        post(api, "/api/v1/watched", command.requestBody(workId), parse = MarkWatchedReply::parse) { result ->
            done(result.mapCatching { reply -> if (reply.ok) reply else throw IOException("Brain refused the mark") })
        }
    }

    /** `POST /api/v1/saved`: adds or removes a title from the household Saved list. */
    fun postSetSaved(
        command: EngineCommand.SetSaved,
        done: (Result<SetSavedReply>) -> Unit,
    ) {
        post(api, "/api/v1/saved", command.requestBody(), parse = SetSavedReply::parse) { result ->
            done(result.mapCatching { reply -> if (reply.ok) reply else throw IOException("Brain refused saved update") })
        }
    }

    fun restoreHistory(removalId: String, onResult: (Result<JSONObject>) -> Unit) {
        val body = JSONObject().put("removal_id", removalId)
        post(api, "/api/v1/history/restore", body, parse = ::JSONObject, done = onResult)
    }

    internal fun getPlaybackPrefs(done: (Result<JSONObject>) -> Unit) {
        val url = apiUrl("playback", "prefs") ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(api, Request.Builder().url(url).build(), parse = ::JSONObject, done = done)
    }

    internal fun postPlaybackPrefs(patch: JSONObject, done: (Result<JSONObject>) -> Unit) {
        post(api, "/api/v1/playback/prefs", patch, parse = ::JSONObject, done = done)
    }

    /** `GET /api/v1/household/prefs`: the household's shared prefs (Lights out) and their rev. */
    fun getHouseholdPrefs(done: (Result<HouseholdPrefsReply>) -> Unit) {
        val url = apiUrl("household", "prefs") ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(api, Request.Builder().url(url).build(), parse = HouseholdPrefsReply::parse, done = done)
    }

    /**
     * `POST /api/v1/household/prefs`: shares this TV's Lights out (`null` = Off). With
     * [onlyIfDefault] the Brain keeps a value someone already chose (a first-run migration of
     * a TV-only setting never overwrites the household's).
     */
    fun postHouseholdPrefs(mins: Int?, onlyIfDefault: Boolean = false, done: (Result<HouseholdPrefsReply>) -> Unit = {}) {
        val body = JSONObject().put("lights_out_mins", mins ?: JSONObject.NULL)
        if (onlyIfDefault) body.put("only_if_default", true)
        post(api, "/api/v1/household/prefs", body, parse = HouseholdPrefsReply::parse) { result ->
            result.onFailure { Log.w(TAG, "Household prefs update failed: ${it.message}") }
            done(result)
        }
    }

    /** `GET /api/v1/wrestling/settings`: the household's opt-in Wrestling flag and its rev. */
    fun getWrestlingSettings(done: (Result<WrestlingPrefsReply>) -> Unit) {
        val url = apiUrl("wrestling", "settings") ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(api, Request.Builder().url(url).build(), parse = WrestlingPrefsReply::parse, done = done)
    }

    /** `POST /api/v1/wrestling/settings` `{"enabled":bool}`. */
    fun postWrestlingSettings(enabled: Boolean, done: (Result<WrestlingPrefsReply>) -> Unit) {
        val body = JSONObject().put("enabled", enabled)
        post(api, "/api/v1/wrestling/settings", body, parse = WrestlingPrefsReply::parse) { result ->
            result.onFailure { Log.w(TAG, "Wrestling settings update failed: ${it.message}") }
            done(result)
        }
    }

    /** `GET /api/v1/wrestling/discovery` (only ever called while the section is on). */
    fun fetchWrestlingDiscovery(onResult: (Result<JSONObject>) -> Unit) {
        val url = apiUrl("wrestling", "discovery") ?: return onResult(Result.failure(IOException("Bad brain URL")))
        execute(api, Request.Builder().url(url).build(), parse = ::JSONObject, done = onResult)
    }

    private fun apiUrl(vararg segments: String): HttpUrl? {
        val builder = "$baseUrl/api/v1".toHttpUrlOrNull()?.newBuilder() ?: return null
        segments.forEach { builder.addPathSegment(it) }
        return builder.build()
    }

    private fun getObject(client: OkHttpClient, url: HttpUrl?, done: (Result<Pair<String, JSONObject>>) -> Unit) {
        if (url == null) return done(Result.failure(IOException("Bad brain URL")))
        execute(client, Request.Builder().url(url).build(), parse = { it to JSONObject(it) }, done = done)
    }

    private fun <T> post(
        client: OkHttpClient,
        path: String,
        body: JSONObject,
        parse: (String) -> T,
        prefetch: Boolean = false,
        picker: Boolean = false,
        done: (Result<T>) -> Unit,
    ): Call? {
        if (viewer?.guest == true && path in GUEST_WRITES) {
            done(Result.failure(IOException("Guest changes are not saved")))
            return null
        }
        val url = BrainUrls.resolve(baseUrl, path)
        if (url == null) {
            done(Result.failure(IOException("Bad brain URL")))
            return null
        }
        val request = Request.Builder().url(url).post(body.toString().toRequestBody(JSON))
            .apply { if (picker) header("X-Velvet-Picker", "1") }
            .build()
        return execute(client, request, parse, prefetch = prefetch, done = done)
    }

    private fun controlPost(
        path: String,
        body: JSONObject,
        token: String?,
        publish: Boolean = true,
        done: (Result<String>) -> Unit,
    ) {
        val url = BrainUrls.resolve(baseUrl, path) ?: return done(Result.failure(IOException("Bad Brain URL")))
        val request = Request.Builder().url(url).post(body.toString().toRequestBody(JSON))
        if (token != null) request.header("Authorization", "Bearer $token")
        executeRequest(api, request.build(), publish, { it }, done = done)
    }

    /** Brain API call: gated on verification, carries the enrolled bearer to the Brain only. */
    private fun <T> execute(
        client: OkHttpClient,
        request: Request,
        parse: (String) -> T,
        prefetch: Boolean = false,
        scope: ViewerScope? = viewer,
        done: (Result<T>) -> Unit,
    ): Call? {
        if (!verified) {
            done(Result.failure(IOException("Waiting for Brain verification")))
            return null
        }
        val toBrain = request.url.toString().startsWith("$baseUrl/")
        val token = bearer
        val needsAuth = toBrain && token != null
        val authenticated = if (needsAuth || prefetch) {
            request.newBuilder().apply {
                if (needsAuth) header("Authorization", "Bearer $token")
                if (prefetch) header(PREFETCH_HEADER, "1")
            }.build()
        } else {
            request
        }
        return executeRequest(
            client,
            authenticated,
            toBrain = toBrain && !prefetch,
            scope = scope,
            parse = parse,
            prefetch = prefetch,
            done = done,
        )
    }

    /**
     * Runs [request] and parses the bounded body with [parse] on OkHttp's worker thread (JSON
     * and artwork plans stay off the main thread). [toBrain] lets the outcome update status.
     */
    private fun <T> executeRequest(
        client: OkHttpClient,
        request: Request,
        toBrain: Boolean,
        parse: (String) -> T,
        scope: ViewerScope? = null,
        onDiscarded: (T) -> Unit = {},
        prefetch: Boolean = false,
        done: (Result<T>) -> Unit,
    ): Call {
        val expected = epoch
        val call = client.newCall(scope?.bind(request) ?: request)
        call.enqueue(object : Callback {
            override fun onFailure(call: Call, e: IOException) {
                finish(Result.failure(e), networkError = if (prefetch || call.isCanceled()) null else (e.message ?: e.javaClass.simpleName))
            }

            override fun onResponse(call: Call, response: Response) {
                val result: Result<T> = try {
                    val text = response.use {
                        if (prefetch && it.code == 204) {
                            return finish(Result.failure(PrefetchSkippedException()), networkError = null)
                        }
                        if (it.isSuccessful) {
                            val body = it.body
                            if (body == null) "" else BoundedBody.text(body, BoundedBody.MAX_JSON_BYTES)
                        } else {
                            return finish(
                                Result.failure(BrainHttpFailure.read(it.code, request.url.encodedPath, it.body, it.header("Retry-After"))),
                                networkError = null,
                            )
                        }
                    }
                    // Parse JSON and compute artwork plans on OkHttp's worker thread before posting to main.
                    try {
                        Result.success(parse(text))
                    } catch (e: Exception) {
                        Result.failure(e) // malformed JSON: the brain answered, the payload is bad
                    }
                } catch (e: ResponseTooLargeException) {
                    Result.failure(e) // it answered, so the brain is reachable
                } catch (e: IOException) {
                    return onFailure(call, e)
                }
                finish(result, networkError = null)
            }

            private fun finish(result: Result<T>, networkError: String?) {
                main.post {
                    if (expected != epoch || (scope != null && scope !== viewer)) {
                        result.onSuccess(onDiscarded)
                        return@post
                    }
                    val failure = result.exceptionOrNull() as? BrainHttpFailure
                    if (scope?.profileId != null && failure?.profileConflict == "profile_changed") {
                        refreshProfiles()
                    }
                    if (toBrain) {
                        reachable = networkError == null
                        lastError = networkError ?: result.exceptionOrNull()?.message
                        publishStatus()
                    }
                    done(result)
                }
            }
        })
        return call
    }

    /**
     * Asks [base] for `GET /health` (auth-exempt on the brain) and hands the main thread its
     * [HealthReply], or null unless it said exactly `"status": "ok"` (see [HealthReplies]).
     * It deliberately sits outside [epoch] and never touches this client's status: [base] is
     * a candidate, not the brain in use.
     */
    fun probeHealth(base: String, checkWan: Boolean = false, done: (HealthReply?) -> Unit) {
        val path = if (checkWan) "/health?check_wan=1" else "/health"
        val url = BrainUrls.resolve(base, path)?.takeIf { BrainUrls.isHttp(it) }
        if (url == null) {
            main.post { done(null) }
            return
        }
        probeClient.newCall(Request.Builder().url(url).build()).enqueue(object : Callback {
            override fun onFailure(call: Call, e: IOException) {
                main.post { done(null) }
            }

            override fun onResponse(call: Call, response: Response) {
                val reply = try {
                    response.use {
                        val body = it.body?.takeIf { _ -> it.isSuccessful }?.let { b -> BoundedBody.text(b, MAX_HEALTH_BYTES) }
                        HealthReplies.parse(it.isSuccessful, body)
                    }
                } catch (_: IOException) {
                    null
                }
                main.post { done(reply) }
            }
        })
    }

    /** What [checkManualCandidate] concluded; every message is viewer-facing and URL-free. */
    sealed interface ManualCandidate {
        data class Accepted(val brainId: String, val fingerprint: String) : ManualCandidate

        data class Rejected(val message: String) : ManualCandidate
    }

    enum class CandidateProblem(val message: String) {
        UNREACHABLE("Couldn’t reach a Velvet Brain at that address."),
        NOT_A_BRAIN("That address answered, but it isn’t a Velvet Brain."),
        NO_PROOF("That address didn’t prove it’s a Velvet Brain."),
        DIFFERENT_BRAIN(
            "That’s a different Velvet Brain from the one this TV trusts, so the current address was kept.",
        ),
        TRUST_UNREADABLE("Couldn’t check the Brain this TV trusts. Try again."),
    }

    /**
     * Vets a Brain address typed by hand before anything is saved. Blocking: call it off the
     * main thread. Every connection resolves through a [ManualBrainDns] (so the typed host is
     * policed at connect time, with no DNS-rebinding gap) and follows no redirects. It asks
     * `GET /health` for a Brain, then checks that Brain's signed P-256 identity against what
     * this TV already trusts: a pinned key (and a remembered [trustedBrainId]) must match, or
     * the candidate is refused and the working address stays. A TV that trusts nothing yet
     * accepts any Brain that proves an identity; the caller saves the [ManualCandidate.Accepted]
     * fingerprint with the address and passes it to [start] as `manualPin`, so only that key
     * can be pinned. The probe never uses a system proxy ([manualProbeClient]). Sits outside
     * [epoch] and never touches this client's session or status.
     */
    fun checkManualCandidate(
        base: String,
        trustedBrainId: String?,
        resolver: (String) -> List<InetAddress> = ManualBrainDns.SYSTEM_RESOLVER,
    ): ManualCandidate {
        fun rejected(problem: CandidateProblem) = ManualCandidate.Rejected(problem.message)
        fun failed(e: Throwable, problem: CandidateProblem) =
            ManualBrainDns.rejectionIn(e)?.let { ManualCandidate.Rejected(it.reason.message) } ?: rejected(problem)

        val parsed = base.toHttpUrlOrNull() ?: return ManualCandidate.Rejected(ManualBrainUrl.Reason.MALFORMED.message)
        val healthUrl = BrainUrls.resolve(base, "/health")?.takeIf { BrainUrls.isHttp(it) }
        val challengeUrl = BrainUrls.resolve(base, "/api/v1/identity/challenge")?.takeIf { BrainUrls.isHttp(it) }
        if (healthUrl == null || challengeUrl == null) {
            return ManualCandidate.Rejected(ManualBrainUrl.Reason.MALFORMED.message)
        }
        val client = manualProbeClient(parsed.scheme, resolver)

        val health = try {
            client.newCall(Request.Builder().url(healthUrl).build()).execute().use {
                val body = it.body?.takeIf { _ -> it.isSuccessful }?.let { b -> BoundedBody.text(b, MAX_HEALTH_BYTES) }
                HealthReplies.parse(it.isSuccessful, body)
            }
        } catch (e: IOException) {
            return failed(e, CandidateProblem.UNREACHABLE)
        } ?: return rejected(CandidateProblem.UNREACHABLE)
        val brainId = health.brainId ?: return rejected(CandidateProblem.NOT_A_BRAIN)
        if (trustedBrainId != null && trustedBrainId != brainId) return rejected(CandidateProblem.DIFFERENT_BRAIN)

        val nonce = BrainIdentity.nonce()
        val body = JSONObject().put("nonce", BrainIdentity.encodeHex(nonce)).toString().toRequestBody(JSON)
        val proof = try {
            client.newCall(Request.Builder().url(challengeUrl).post(body).build()).execute().use {
                if (!it.isSuccessful) return rejected(CandidateProblem.NO_PROOF)
                val text = it.body?.let { b -> BoundedBody.text(b, MAX_PROOF_BYTES) } ?: return rejected(CandidateProblem.NO_PROOF)
                BrainIdentity.verify(nonce, JSONObject(text))
            }
        } catch (e: IOException) {
            return failed(e, CandidateProblem.UNREACHABLE)
        } catch (_: Exception) {
            return rejected(CandidateProblem.NO_PROOF) // malformed JSON or a bad signature
        }

        val pinned = try {
            synchronized(trustLock) { readTrust() }?.fingerprint
        } catch (_: Exception) {
            return rejected(CandidateProblem.TRUST_UNREADABLE)
        }
        if (pinned != null && pinned != proof.fingerprint) return rejected(CandidateProblem.DIFFERENT_BRAIN)
        return ManualCandidate.Accepted(brainId, proof.fingerprint)
    }

    /**
     * The address dialog's probe: every lookup through [ManualBrainDns], and no system HTTP or
     * SOCKS proxy, which would resolve the typed name itself and skip the policy.
     */
    internal fun manualProbeClient(scheme: String, resolver: (String) -> List<InetAddress>): OkHttpClient =
        probeClient.newBuilder()
            .proxy(Proxy.NO_PROXY)
            .dns(ManualBrainDns(scheme, null, resolver))
            .build()

    // ---- /ws/remote ---------------------------------------------------------------------

    /** Sends a `RemoteEvent`; dropped silently while disconnected. */
    fun sendEvent(event: JSONObject) {
        if (socketOpen) socket?.send(event.toString())
    }

    private fun openSocket() {
        if (!verified) return
        main.removeCallbacks(retrySocket)
        val url = BrainUrls.resolve(baseUrl, "/ws/remote") ?: return
        val expected = epoch
        val request = Request.Builder().url(url)
        bearer?.let { request.header("Authorization", "Bearer $it") }
        socket = socketClient.newWebSocket(
            request.build(),
            object : WebSocketListener() {
                // Reader-thread only. Adjacent device_list and Play frames can both arrive
                // before the main thread has even started the authoritative roster read.
                private var announced: RemoteCommand.DeviceAudience? = null
                private val registration = RegistrationWatch()

                private fun onMain(webSocket: WebSocket, block: () -> Unit) {
                    main.post { if (expected == epoch && socket === webSocket) block() }
                }

                override fun onOpen(webSocket: WebSocket, response: Response) = onMain(webSocket) {
                    socketOpen = true
                    reachable = true
                    lastError = null
                    socketRetry.reset()
                    webSocket.send(
                        JSONObject().put("type", "register_device").put("profile", profile.toJson()).toString(),
                    )
                    publishStatus()
                    listener.onRemoteConnected()
                }

                // Parsed on OkHttp's reader thread; only the dispatch hops to main.
                override fun onMessage(webSocket: WebSocket, text: String) {
                    RemoteCommand.parseRegisteredRoomRev(text, profile.deviceId)?.let(registration::acknowledge)
                    RemoteCommand.parseOwnDeviceRow(text, profile.deviceId)
                        ?.let(registration::dolbyVisionFrom)
                        ?.let { dolbyVision -> onMain(webSocket) { applyDolbyVision(dolbyVision) } }
                    val receivedFor = viewer
                    val command = RemoteCommand.parse(text, profile.deviceId) ?: return
                    if (command is RemoteCommand.DeviceAudience) announced = command
                    val hint = announced
                    val target = hint?.expectedViewer
                    val forAnnouncedViewer = target != null && target != receivedFor?.viewerId &&
                        ((command is RemoteCommand.PlayMedia && command.viewerId == target) ||
                            (command.isStop && command.matches(target)))
                    if (!command.acceptedFor(receivedFor) && !forAnnouncedViewer) return
                    onMain(webSocket) {
                        if (command.acceptedFor(viewer, receivedFor) || (forAnnouncedViewer && hint === audience)) {
                            listener.onRemoteCommand(command)
                        }
                    }
                }

                override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                    webSocket.close(1000, null)
                }

                override fun onClosed(webSocket: WebSocket, code: Int, reason: String) =
                    onMain(webSocket) { socketDropped("closed ($code)", hostAnswered = true) }

                // No response at all means the host itself is gone (refused, reset, timed
                // out). An HTTP answer, even a 404 or 401, means it is up, just not upgrading.
                override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) = onMain(webSocket) {
                    socketDropped(t.message ?: t.javaClass.simpleName, hostAnswered = response != null)
                }
            },
        )
    }

    private fun socketDropped(reason: String, hostAnswered: Boolean) {
        socket = null
        socketOpen = false
        reachable = hostAnswered
        verified = false
        bearer = null
        main.removeCallbacks(retryHome)
        cancelViewerRequests()
        lastError = reason
        publishStatus()
        if (running) main.postDelayed(retrySocket, nextSocketRetryMs())
    }

    private fun publishStatus() {
        listener.onStatus(Status(reachable, socketOpen, lastError))
    }

    companion object {
        const val PREFETCH_HEADER = "X-Velvet-Prefetch"
        private const val TAG = "VelvetBrain"
        private const val PROFILE_RETRY_MS = 3_000L
        private const val RECOVERY_RETRY_CAP_MS = 2_000L
        private val GUEST_WRITES = setOf(
            "/api/v1/saved", "/api/v1/watched", "/api/v1/history/remove", "/api/v1/history/restore",
            "/api/v1/playback/prefs",
        )
        private const val MAX_HEALTH_BYTES = 64L * 1024
        private const val MAX_PROOF_BYTES = 16L * 1024
        private const val IDENTITY_CHANGED = "Brain identity changed. Check the configured Brain address."
        private val JSON = "application/json; charset=utf-8".toMediaType()

        /** Applied to the base client before it is built. Tests route sockets through it. */
        internal var httpCustomizer: (OkHttpClient.Builder) -> OkHttpClient.Builder = { it }
    }
}

/** Returned when the Brain sheds a speculative prefetch (`204 No Content`). */
class PrefetchSkippedException : IOException("Prefetch skipped")
