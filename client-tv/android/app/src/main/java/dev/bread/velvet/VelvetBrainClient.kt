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

    interface Listener {
        fun onHome(json: String, home: JSONObject, cached: Boolean)

        /** Optional overload carrying an [ArtworkPlan] built off the main thread. */
        fun onHome(json: String, home: JSONObject, artPlan: List<ArtRequest>, cached: Boolean) {
            onHome(json, home, cached)
        }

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

    var baseUrl: String = ""
        private set
    private var epoch = 0
    private var running = false
    private var socket: WebSocket? = null
    private var socketOpen = false
    private var initialSocketAttempt = true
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
        initialSocketAttempt = true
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
        val url = BrainUrls.resolve(baseUrl, "/api/v1/home") ?: return
        execute(
            http,
            Request.Builder().url(url).build(),
            parse = { text ->
                val home = JSONObject(text)
                ParsedPayload(text, home, ArtworkPlan.forHome(home))
            },
        ) { result ->
            if (generation != homeGeneration) return@execute // a newer refresh superseded this
            result
                .onSuccess { payload ->
                    homeRetry.reset()
                    liveHomeShown = true
                    listener.onHome(payload.raw, payload.json, payload.artPlan, false)
                    saveCachedHome(payload.raw)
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
            val artPlan = ArtworkPlan.forHome(home)
            main.post {
                // Never overwrite a live snapshot that beat the disk read.
                if (expected == epoch && !liveHomeShown) {
                    listener.onHome(text, home, artPlan, true)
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
        val url = BrainUrls.resolve(baseUrl, "/api/v1/pairing")
            ?: return onFailure?.invoke(IOException("Bad brain URL")) ?: Unit
        execute(http, Request.Builder().url(url).build(), parse = ::JSONObject) { result ->
            result
                .onSuccess { listener.onPairing(it) }
                .onFailure { onFailure?.invoke(it) }
        }
    }

    fun registerDevice() {
        post(http, "/api/v1/devices/register", profile.toJson(), parse = { it }) { result ->
            result.onFailure { Log.w(TAG, "Device registration failed: ${it.message}") }
        }
    }

    fun search(query: String, done: (Result<JSONArray>) -> Unit) {
        val url = "$baseUrl/api/v1/search".toHttpUrlOrNull()
            ?.newBuilder()?.addQueryParameter("q", query)?.build()
            ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(http, Request.Builder().url(url).build(), parse = ::JSONArray, done = done)
    }

    fun fetchMedia(mediaId: String, done: (Result<JSONObject>) -> Unit) {
        val url = "$baseUrl/api/v1/media".toHttpUrlOrNull()?.newBuilder()?.addPathSegment(mediaId)?.build()
            ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(http, Request.Builder().url(url).build(), parse = ::JSONObject, done = done)
    }

    // Each of these parses on OkHttp's worker thread and returns raw JSON, parsed object, and art plan.

    /** `DiscoveryCatalog`. */
    fun fetchDiscovery(onResult: (Result<Pair<String, JSONObject>>) -> Unit) {
        getObject(http, apiUrl("discovery"), onResult)
    }

    /** `FeedPageResponse`. The brain fans out to plugins, so these get the patient client. */
    fun fetchFeed(feed: String, page: Int, onResult: (Result<ParsedPayload>) -> Unit) {
        // A dot segment would climb out of /feed/.
        if (feed == "." || feed == "..") return onResult(Result.failure(IOException("Bad feed id")))
        // Path-segment encoding leaves the ":" in "genre:movie:53" alone.
        val url = apiUrl("feed", feed)?.newBuilder()?.addQueryParameter("page", page.toString())?.build()
            ?: return onResult(Result.failure(IOException("Bad brain URL")))
        execute(
            slow,
            Request.Builder().url(url).build(),
            parse = { raw ->
                val json = JSONObject(raw)
                ParsedPayload(
                    raw = raw,
                    json = json,
                    artPlan = ArtworkPlan.forFeedPage(json),
                    titleTags = ResponseCache.feedTitles(json).takeIf { it.isNotEmpty() },
                )
            },
            done = onResult,
        )
    }

    /** `SeriesDetailResponse`. */
    fun fetchSeries(tmdbId: Long, onResult: (Result<ParsedPayload>) -> Unit) {
        val url = apiUrl("series", tmdbId.toString())
            ?: return onResult(Result.failure(IOException("Bad brain URL")))
        execute(
            slow,
            Request.Builder().url(url).build(),
            parse = { raw ->
                val json = JSONObject(raw)
                ParsedPayload(raw = raw, json = json, artPlan = ArtworkPlan.forSeries(json))
            },
            done = onResult,
        )
    }

    /** `SeasonEpisodesResponse`. */
    fun fetchSeason(tmdbId: Long, season: Int, onResult: (Result<ParsedPayload>) -> Unit) {
        val url = apiUrl("series", tmdbId.toString(), "season", season.toString())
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

    /** Parses `StreamResolveResponse` and prepares the trimmed engine JSON off the main thread. */
    fun resolveStreams(request: JSONObject, done: (Result<ResolvedStreams>) -> Unit) {
        post(
            slow,
            "/api/v1/streams/resolve",
            request,
            parse = { raw ->
                val json = JSONObject(raw)
                val empty = (json.optJSONArray("candidates")?.length() ?: 0) == 0
                val engineJson = if (empty) "" else StreamPayloads.prepareForEngine(json)
                ResolvedStreams(raw, json, engineJson)
            },
            done = done,
        )
    }

    fun playStream(request: JSONObject, done: (Result<JSONObject>) -> Unit) {
        post(slow, "/api/v1/streams/play", request, parse = ::JSONObject, done = done)
    }

    fun fetchTrailer(ref: MediaRef, done: (Result<JSONObject>) -> Unit) {
        val tmdb = ref.tmdbId ?: return done(Result.failure(IOException("No TMDb id")))
        val url = BrainUrls.resolve(baseUrl, "/api/v1/trailer/${ref.kind}/$tmdb")
            ?: return done(Result.failure(IOException("Bad brain URL")))
        execute(http, Request.Builder().url(url).build(), parse = ::JSONObject, done = done)
    }

    /** For a `play_trailer` command that carries the trailer endpoint rather than a stream. */
    fun fetchTrailerAt(url: String, done: (Result<JSONObject>) -> Unit) {
        execute(http, Request.Builder().url(url).build(), parse = ::JSONObject, done = done)
    }

    fun postProgress(progress: JSONObject, done: () -> Unit = {}) {
        post(http, "/api/v1/progress", progress, parse = { it }) { result ->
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
        execute(client, Request.Builder().url(url).build(), parse = { it to JSONObject(it) }, done = done)
    }

    private fun <T> post(
        client: OkHttpClient,
        path: String,
        body: JSONObject,
        parse: (String) -> T,
        done: (Result<T>) -> Unit,
    ) {
        val url = BrainUrls.resolve(baseUrl, path) ?: return done(Result.failure(IOException("Bad brain URL")))
        val request = Request.Builder().url(url).post(body.toString().toRequestBody(JSON)).build()
        execute(client, request, parse, done)
    }

    private fun <T> execute(
        client: OkHttpClient,
        request: Request,
        parse: (String) -> T,
        done: (Result<T>) -> Unit,
    ) {
        val expected = epoch
        // Only requests aimed at the brain say anything about whether it is reachable.
        val toBrain = request.url.toString().startsWith("$baseUrl/")
        client.newCall(request).enqueue(object : Callback {
            override fun onFailure(call: Call, e: IOException) {
                finish(Result.failure(e), networkError = e.message ?: e.javaClass.simpleName)
            }

            override fun onResponse(call: Call, response: Response) {
                val result: Result<T> = try {
                    val text = response.use {
                        if (it.isSuccessful) {
                            val body = it.body
                            if (body == null) "" else BoundedBody.text(body, BoundedBody.MAX_JSON_BYTES)
                        } else {
                            return finish(
                                Result.failure(IOException("HTTP ${it.code} ${request.url.encodedPath}")),
                                networkError = null,
                            )
                        }
                    }
                    // Parse JSON and compute artwork plans on OkHttp's worker thread before posting to main.
                    try {
                        Result.success(parse(text))
                    } catch (e: JSONException) {
                        Result.failure(e)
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
                    val reconnected = !initialSocketAttempt
                    initialSocketAttempt = false
                    socketOpen = true
                    reachable = true
                    lastError = null
                    socketRetry.reset()
                    webSocket.send(
                        JSONObject().put("type", "register_device").put("profile", profile.toJson()).toString(),
                    )
                    publishStatus()
                    // Re-sync after a disconnect or initial failure, but skip duplicating the
                    // cold-start requests start() just fired milliseconds earlier.
                    if (reconnected) {
                        refreshHome()
                        fetchPairing()
                        registerDevice()
                    }
                    listener.onRemoteConnected()
                }

                override fun onMessage(webSocket: WebSocket, text: String) {
                    val command = RemoteCommand.parse(text, profile.deviceId) ?: return
                    onMain(webSocket) { listener.onRemoteCommand(command) }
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
        initialSocketAttempt = false
        socket = null
        socketOpen = false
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
