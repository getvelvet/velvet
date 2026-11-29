package dev.bread.velvet

import android.os.Handler
import android.os.Looper
import android.util.AtomicFile
import android.util.Log
import okhttp3.Cache
import okhttp3.Call
import okhttp3.Callback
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
    private val profile: VelvetDeviceProfile,
    private val listener: Listener,
) {
    interface Listener {
        fun onHome(json: String, home: JSONObject, cached: Boolean)

        fun onStatus(status: Status)

        fun onPairing(info: JSONObject)

        fun onEnrollmentRequired(fingerprint: String) {}

        fun onBrainVerified() {}

        fun onRemoteCommand(command: RemoteCommand)

        /** The socket just (re)connected, so the brain needs this TV's current state. */
        fun onRemoteConnected()
    }

    data class Status(val reachable: Boolean, val socketOpen: Boolean, val error: String?)

    private val main = Handler(Looper.getMainLooper())
    private val disk = Executors.newSingleThreadExecutor()

    /** API + artwork client: cached, with timeouts suited to a LAN brain. */
    val http: OkHttpClient = OkHttpClient.Builder()
        .cache(Cache(File(cacheDir, "brain-http"), 96L * 1024 * 1024))
        .connectTimeout(4, TimeUnit.SECONDS)
        .readTimeout(20, TimeUnit.SECONDS)
        .build()

    /** Private API calls stay on the verified Brain and keep credentials out of the HTTP cache. */
    private val api = http.newBuilder()
        .cache(null)
        .followRedirects(false)
        .followSslRedirects(false)
        .build()

    /** Stream resolution fans out to several scrapers, so it gets longer to answer. */
    private val slow = api.newBuilder().readTimeout(45, TimeUnit.SECONDS).build()

    private val socketClient = api.newBuilder().pingInterval(20, TimeUnit.SECONDS).build()

    var baseUrl: String = ""
        private set
    private var epoch = 0
    private var running = false
    private var socket: WebSocket? = null
    private var socketOpen = false
    private var reachable = false
    private var lastError: String? = null
    private var homeRetry = Backoff()
    private var socketRetry = Backoff()
    private var homeGeneration = 0
    private var liveHomeShown = false

    private val retryHome = Runnable { refreshHome() }
    private val retrySocket = Runnable { prepareSession() }
    private val trustFile = AtomicFile(File(stateDir, "brain-trust.json"))
    private var verified = false
    private var bearer: String? = null
    private var enrollment: BrainIdentity.Proof? = null

    private data class Trust(val fingerprint: String, val token: String?)
    private class HttpFailure(val status: Int, path: String) : IOException("HTTP $status $path")

    private class Backoff {
        private var delayMs = 1_000L
        fun next(): Long = delayMs.also { delayMs = (delayMs * 2).coerceAtMost(15_000L) }
        fun reset() {
            delayMs = 1_000L
        }
    }

    fun start(brainUrl: String) {
        stop()
        baseUrl = brainUrl
        running = true
        homeRetry = Backoff()
        socketRetry = Backoff()
        liveHomeShown = false
        publishStatus()
        loadCachedHome()
        prepareSession()
    }

    /** Stops listening. In-flight POSTs (the final progress report) still complete. */
    fun stop() {
        running = false
        epoch++
        main.removeCallbacks(retryHome)
        main.removeCallbacks(retrySocket)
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

    private fun verifyIdentity(done: (Result<BrainIdentity.Proof>) -> Unit) {
        val nonce = BrainIdentity.nonce()
        val body = JSONObject().put("nonce", BrainIdentity.encodeHex(nonce))
        controlPost("/api/v1/identity/challenge", body, null) { result ->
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
                        val saved = readTrust()
                        require(saved == null || saved.fingerprint == proof.fingerprint) {
                            "Brain identity changed. Check the configured Brain address."
                        }
                        if (saved == null && !proof.requireAuth) {
                            writeTrust(Trust(proof.fingerprint, null))
                        }
                        saved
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
        controlPost("/api/v1/devices/register", profile.toJson(), token) { result ->
            result.onSuccess {
                bearer = token
                verified = true
                enrollment = null
                listener.onBrainVerified()
                refreshHome()
                fetchPairing()
                openSocket()
            }.onFailure {
                if (it is HttpFailure && it.status == 401) {
                    requestEnrollment(proof)
                } else {
                    sessionFailed(it)
                }
            }
        }
    }

    private fun requestEnrollment(proof: BrainIdentity.Proof) {
        enrollment = proof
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
                    val message = when ((it as? HttpFailure)?.status) {
                        403 -> "That code was rejected. Read the current TV pairing code on the Brain host."
                        409 -> "This TV ID is already enrolled. Clear Velvet’s app storage to enroll with a new ID."
                        429 -> "Too many pairing attempts. Wait a minute and try again."
                        else -> null
                    }
                    return@controlPost done(Result.failure(if (message == null) it else IOException(message)))
                }
                val expected = epoch
                disk.execute {
                    val saved = runCatching { writeTrust(Trust(proof.fingerprint, token)) }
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
        main.postDelayed(retrySocket, socketRetry.next())
    }

    // ---- Home ---------------------------------------------------------------------------

    fun refreshHome() {
        if (!verified) return
        main.removeCallbacks(retryHome)
        val generation = ++homeGeneration
        getText("/api/v1/home") { result ->
            if (generation != homeGeneration) return@getText // a newer refresh superseded this
            result.mapCatching { it to JSONObject(it) }
                .onSuccess { (text, home) ->
                    homeRetry.reset()
                    liveHomeShown = true
                    listener.onHome(text, home, false)
                    saveCachedHome(text)
                }
                .onFailure { main.postDelayed(retryHome, homeRetry.next()) }
        }
    }

    // One file per brain, so switching brains never shows another brain's library.
    private fun homeCacheFile(base: String) = File(stateDir, "home-${base.hashCode().toUInt()}.json")

    /** Paints the last known home immediately, before the network answers. */
    private fun loadCachedHome() {
        val expected = epoch
        val file = homeCacheFile(baseUrl)
        disk.execute {
            val text = try {
                if (file.isFile) file.readText() else return@execute
            } catch (_: IOException) {
                return@execute
            }
            val home = try {
                JSONObject(text)
            } catch (_: JSONException) {
                return@execute
            }
            main.post {
                // Never overwrite a live snapshot that beat the disk read.
                if (expected == epoch && !liveHomeShown) {
                    listener.onHome(text, home, true)
                }
            }
        }
    }

    private fun saveCachedHome(text: String) {
        val file = homeCacheFile(baseUrl)
        disk.execute {
            try {
                val temp = File(file.path + ".tmp")
                temp.writeText(text)
                if (!temp.renameTo(file)) temp.delete()
            } catch (e: IOException) {
                Log.w(TAG, "Could not cache home: ${e.message}")
            }
        }
    }

    // ---- REST ---------------------------------------------------------------------------

    fun fetchPairing(onFailure: ((Throwable) -> Unit)? = null) {
        getText("/api/v1/pairing") { result ->
            result.mapCatching { JSONObject(it) }
                .onSuccess { listener.onPairing(it) }
                .onFailure { onFailure?.invoke(it) }
        }
    }

    fun search(query: String, done: (Result<JSONArray>) -> Unit) {
        val url = "$baseUrl/api/v1/search".toHttpUrlOrNull()
            ?.newBuilder()?.addQueryParameter("q", query)?.build()
            ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(api, Request.Builder().url(url).build()) { result ->
            done(result.mapCatching { JSONArray(it) })
        }
    }

    fun fetchMedia(mediaId: String, done: (Result<JSONObject>) -> Unit) {
        val url = "$baseUrl/api/v1/media".toHttpUrlOrNull()?.newBuilder()?.addPathSegment(mediaId)?.build()
            ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(api, Request.Builder().url(url).build()) { result ->
            done(result.mapCatching { JSONObject(it) })
        }
    }

    // Each of these returns the raw JSON for the engine along with the parsed object.

    /** `DiscoveryCatalog`. */
    fun fetchDiscovery(onResult: (Result<Pair<String, JSONObject>>) -> Unit) {
        getObject(api, apiUrl("discovery"), onResult)
    }

    /** `FeedPageResponse`. The brain fans out to plugins, so these get the patient client. */
    fun fetchFeed(feed: String, page: Int, onResult: (Result<Pair<String, JSONObject>>) -> Unit) {
        // A dot segment would climb out of /feed/.
        if (feed == "." || feed == "..") return onResult(Result.failure(IOException("Bad feed id")))
        // Path-segment encoding leaves the ":" in "genre:movie:53" alone.
        val url = apiUrl("feed", feed)?.newBuilder()?.addQueryParameter("page", page.toString())?.build()
        getObject(slow, url, onResult)
    }

    /** `SeriesDetailResponse`. */
    fun fetchSeries(tmdbId: Long, onResult: (Result<Pair<String, JSONObject>>) -> Unit) {
        getObject(slow, apiUrl("series", tmdbId.toString()), onResult)
    }

    /** `SeasonEpisodesResponse`. */
    fun fetchSeason(tmdbId: Long, season: Int, onResult: (Result<Pair<String, JSONObject>>) -> Unit) {
        getObject(slow, apiUrl("series", tmdbId.toString(), "season", season.toString()), onResult)
    }

    /** Returns the raw `StreamResolveResponse` JSON. */
    fun resolveStreams(request: JSONObject, done: (Result<String>) -> Unit) {
        post(slow, "/api/v1/streams/resolve", request, done)
    }

    fun playStream(request: JSONObject, done: (Result<JSONObject>) -> Unit) {
        post(slow, "/api/v1/streams/play", request) { result -> done(result.mapCatching { JSONObject(it) }) }
    }

    fun fetchTrailer(ref: MediaRef, done: (Result<JSONObject>) -> Unit) {
        val tmdb = ref.tmdbId ?: return done(Result.failure(IOException("No TMDb id")))
        getText("/api/v1/trailer/${ref.kind}/$tmdb") { result -> done(result.mapCatching { JSONObject(it) }) }
    }

    /** For a `play_trailer` command that carries the trailer endpoint rather than a stream. */
    fun fetchTrailerAt(url: String, done: (Result<JSONObject>) -> Unit) {
        execute(api, Request.Builder().url(url).build()) { result -> done(result.mapCatching { JSONObject(it) }) }
    }

    fun postProgress(progress: JSONObject, done: () -> Unit = {}) {
        post(api, "/api/v1/progress", progress) { result ->
            result.onSuccess { done() }
                .onFailure { Log.w(TAG, "Progress upsert failed: ${it.message}") }
        }
    }

    private fun apiUrl(vararg segments: String): HttpUrl? {
        val builder = "$baseUrl/api/v1".toHttpUrlOrNull()?.newBuilder() ?: return null
        segments.forEach { builder.addPathSegment(it) }
        return builder.build()
    }

    private fun getObject(client: OkHttpClient, url: HttpUrl?, done: (Result<Pair<String, JSONObject>>) -> Unit) {
        if (url == null) return done(Result.failure(IOException("Bad brain URL")))
        execute(client, Request.Builder().url(url).build()) { result ->
            done(result.mapCatching { it to JSONObject(it) })
        }
    }

    private fun getText(path: String, done: (Result<String>) -> Unit) {
        val url = BrainUrls.resolve(baseUrl, path) ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(api, Request.Builder().url(url).build(), done)
    }

    private fun post(client: OkHttpClient, path: String, body: JSONObject, done: (Result<String>) -> Unit) {
        val url = BrainUrls.resolve(baseUrl, path) ?: return done(Result.failure(IOException("Bad brain URL")))
        val request = Request.Builder().url(url).post(body.toString().toRequestBody(JSON)).build()
        execute(client, request, done)
    }

    private fun controlPost(path: String, body: JSONObject, token: String?, done: (Result<String>) -> Unit) {
        val url = BrainUrls.resolve(baseUrl, path) ?: return done(Result.failure(IOException("Bad Brain URL")))
        val request = Request.Builder().url(url).post(body.toString().toRequestBody(JSON))
        if (token != null) request.header("Authorization", "Bearer $token")
        executeRequest(api, request.build(), true, done)
    }

    private fun execute(client: OkHttpClient, request: Request, done: (Result<String>) -> Unit) {
        if (!verified) return done(Result.failure(IOException("Waiting for Brain verification")))
        val toBrain = request.url.toString().startsWith("$baseUrl/")
        val token = bearer
        val authenticated = if (toBrain && token != null) {
            request.newBuilder().header("Authorization", "Bearer $token").build()
        } else {
            request
        }
        executeRequest(client, authenticated, toBrain, done)
    }

    private fun executeRequest(
        client: OkHttpClient,
        request: Request,
        toBrain: Boolean,
        done: (Result<String>) -> Unit,
    ) {
        val expected = epoch
        client.newCall(request).enqueue(object : Callback {
            override fun onFailure(call: Call, e: IOException) {
                finish(Result.failure(e), networkError = e.message ?: e.javaClass.simpleName)
            }

            override fun onResponse(call: Call, response: Response) {
                val result = try {
                    response.use {
                        if (it.isSuccessful) {
                            val body = it.body
                            Result.success(
                                if (body == null) "" else BoundedBody.text(body, BoundedBody.MAX_JSON_BYTES),
                            )
                        } else {
                            Result.failure(HttpFailure(it.code, request.url.encodedPath))
                        }
                    }
                } catch (e: ResponseTooLargeException) {
                    Result.failure(e) // it answered, so the brain is reachable
                } catch (e: IOException) {
                    return onFailure(call, e)
                }
                finish(result, networkError = null)
            }

            private fun finish(result: Result<String>, networkError: String?) {
                main.post {
                    if (expected != epoch) return@post
                    if (toBrain) {
                        reachable = networkError == null
                        lastError = networkError ?: result.exceptionOrNull()?.message
                        publishStatus()
                    }
                    done(result)
                }
            }
        })
    }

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

                override fun onMessage(webSocket: WebSocket, text: String) = onMain(webSocket) {
                    RemoteCommand.parse(text, profile.deviceId)?.let { listener.onRemoteCommand(it) }
                }

                override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
                    webSocket.close(1000, null)
                }

                override fun onClosed(webSocket: WebSocket, code: Int, reason: String) =
                    onMain(webSocket) { socketDropped("closed ($code)") }

                override fun onFailure(webSocket: WebSocket, t: Throwable, response: Response?) =
                    onMain(webSocket) { socketDropped(t.message ?: t.javaClass.simpleName) }
            },
        )
    }

    private fun socketDropped(reason: String) {
        socket = null
        socketOpen = false
        verified = false
        bearer = null
        main.removeCallbacks(retryHome)
        lastError = reason
        publishStatus()
        if (running) main.postDelayed(retrySocket, socketRetry.next())
    }

    private fun publishStatus() {
        listener.onStatus(Status(reachable, socketOpen, lastError))
    }

    private companion object {
        const val TAG = "VelvetBrain"
        val JSON = "application/json; charset=utf-8".toMediaType()
    }
}
