package dev.bread.velvet

import android.os.Handler
import android.os.Looper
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

    /** Stream resolution fans out to several scrapers, so it gets longer to answer. */
    private val slow = http.newBuilder().readTimeout(45, TimeUnit.SECONDS).build()

    private val socketClient = http.newBuilder().pingInterval(20, TimeUnit.SECONDS).build()

    /**
     * For brains found on the LAN: uncached and quick to give up, as most guesses are cheap.
     * Redirects aren't followed, so the candidate address has to answer `/health` itself
     * instead of pointing at some other server that does.
     */
    private val probeClient = http.newBuilder()
        .cache(null)
        .followRedirects(false)
        .followSslRedirects(false)
        .connectTimeout(3, TimeUnit.SECONDS)
        .readTimeout(3, TimeUnit.SECONDS)
        .callTimeout(5, TimeUnit.SECONDS)
        .build()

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
    private val retrySocket = Runnable { openSocket() }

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
        refreshHome()
        fetchPairing()
        registerDevice()
        openSocket()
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
    }

    fun shutdown() {
        stop()
        disk.shutdown()
    }

    // ---- Home ---------------------------------------------------------------------------

    fun refreshHome() {
        if (!running) return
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

    fun registerDevice() {
        post(http, "/api/v1/devices/register", profile.toJson()) { result ->
            result.onFailure { Log.w(TAG, "Device registration failed: ${it.message}") }
        }
    }

    fun search(query: String, done: (Result<JSONArray>) -> Unit) {
        val url = "$baseUrl/api/v1/search".toHttpUrlOrNull()
            ?.newBuilder()?.addQueryParameter("q", query)?.build()
            ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(http, Request.Builder().url(url).build()) { result ->
            done(result.mapCatching { JSONArray(it) })
        }
    }

    fun fetchMedia(mediaId: String, done: (Result<JSONObject>) -> Unit) {
        val url = "$baseUrl/api/v1/media".toHttpUrlOrNull()?.newBuilder()?.addPathSegment(mediaId)?.build()
            ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(http, Request.Builder().url(url).build()) { result ->
            done(result.mapCatching { JSONObject(it) })
        }
    }

    // Each of these returns the raw JSON for the engine along with the parsed object.

    /** `DiscoveryCatalog`. */
    fun fetchDiscovery(onResult: (Result<Pair<String, JSONObject>>) -> Unit) {
        getObject(http, apiUrl("discovery"), onResult)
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
        execute(http, Request.Builder().url(url).build()) { result -> done(result.mapCatching { JSONObject(it) }) }
    }

    fun postProgress(progress: JSONObject, done: () -> Unit = {}) {
        post(http, "/api/v1/progress", progress) { result ->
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
        execute(http, Request.Builder().url(url).build(), done)
    }

    private fun post(client: OkHttpClient, path: String, body: JSONObject, done: (Result<String>) -> Unit) {
        val url = BrainUrls.resolve(baseUrl, path) ?: return done(Result.failure(IOException("Bad brain URL")))
        val request = Request.Builder().url(url).post(body.toString().toRequestBody(JSON)).build()
        execute(client, request, done)
    }

    private fun execute(client: OkHttpClient, request: Request, done: (Result<String>) -> Unit) {
        val expected = epoch
        // Only requests aimed at the brain say anything about whether it is reachable.
        val toBrain = request.url.toString().startsWith("$baseUrl/")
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
                            Result.failure(IOException("HTTP ${it.code} ${request.url.encodedPath}"))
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

    /**
     * Asks [base] for `GET /health` (auth-exempt on the brain) and hands the main thread its
     * [HealthReply], or null unless it said exactly `"status": "ok"` (see [HealthReplies]).
     * It deliberately sits outside [epoch] and never touches this client's status: [base] is
     * a candidate, not the brain in use.
     */
    fun probeHealth(base: String, done: (HealthReply?) -> Unit) {
        val url = BrainUrls.resolve(base, "/health")?.takeIf { BrainUrls.isHttp(it) }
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

    // ---- /ws/remote ---------------------------------------------------------------------

    /** Sends a `RemoteEvent`; dropped silently while disconnected. */
    fun sendEvent(event: JSONObject) {
        if (socketOpen) socket?.send(event.toString())
    }

    private fun openSocket() {
        if (!running) return
        main.removeCallbacks(retrySocket)
        val url = BrainUrls.resolve(baseUrl, "/ws/remote") ?: return
        val expected = epoch
        socket = socketClient.newWebSocket(
            Request.Builder().url(url).build(),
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
                    // Anything may have changed while we were away.
                    refreshHome()
                    fetchPairing()
                    registerDevice()
                    listener.onRemoteConnected()
                }

                override fun onMessage(webSocket: WebSocket, text: String) = onMain(webSocket) {
                    RemoteCommand.parse(text, profile.deviceId)?.let { listener.onRemoteCommand(it) }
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
        lastError = reason
        publishStatus()
        if (running) main.postDelayed(retrySocket, socketRetry.next())
    }

    private fun publishStatus() {
        listener.onStatus(Status(reachable, socketOpen, lastError))
    }

    private companion object {
        const val TAG = "VelvetBrain"
        const val MAX_HEALTH_BYTES = 64L * 1024
        val JSON = "application/json; charset=utf-8".toMediaType()
    }
}
