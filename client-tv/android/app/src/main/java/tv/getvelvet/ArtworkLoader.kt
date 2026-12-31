package tv.getvelvet

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.graphics.Color
import android.graphics.ImageDecoder
import android.os.Build
import android.util.Log
import okhttp3.Call
import okhttp3.OkHttpClient
import okhttp3.Request
import java.io.IOException
import java.nio.ByteBuffer
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.LinkedBlockingDeque
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

/** Tightly packed RGBA8 or pre-compressed ETC2 artwork backed by a direct [ByteBuffer]. */
class DecodedArt(
    val width: Int,
    val height: Int,
    val buffer: ByteBuffer,
    val byteCount: Int = buffer.remaining(),
    val variant: ArtVariant = ArtVariant.BACKDROP,
    val glFormat: Int = 0,
    val levels: Int = 1,
    private val onRelease: ((ByteBuffer) -> Unit)? = null,
) {
    private val released = AtomicBoolean(false)

    val isCompressed: Boolean
        get() = glFormat != 0

    constructor(
        width: Int,
        height: Int,
        rgba: ByteArray,
        variant: ArtVariant = ArtVariant.BACKDROP,
    ) : this(width, height, ByteBuffer.wrap(rgba), rgba.size, variant, 0, 1, null)

    /** Copies out a heap ByteArray for unit tests and legacy fallback upload. */
    val rgba: ByteArray
        get() = bufferToByteArray(buffer, byteCount)

    fun release() {
        if (released.compareAndSet(false, true)) onRelease?.invoke(buffer)
    }

    /** Drops the pixels without returning the buffer to its pool. */
    fun discard() {
        released.set(true)
    }
}

/**
 * Remembers artwork that failed so broken images are not hammered continuously while transient
 * misses (cold 404s, 503 warming, network blips) recover cleanly after an expiring backoff.
 * Bounded, least recently touched out first. Thread-safe.
 */
class ArtworkFailures(
    private val maxAttempts: Int = DEFAULT_ATTEMPTS,
    private val capacity: Int = 512,
    private val clockMs: () -> Long = { System.nanoTime() / 1_000_000L },
) {
    private data class Entry(
        var permanentCount: Int = 0,
        var transientStrikes: Int = 0,
        var blockedUntilMs: Long = 0L,
    )

    private val entries = object : LinkedHashMap<String, Entry>(16, 0.75f, true) {
        override fun removeEldestEntry(eldest: Map.Entry<String, Entry>) = size > capacity
    }

    /** Records a permanent-class failure (undecodable image, OOM); blocks after [maxAttempts]. */
    @Synchronized
    fun record(key: String) {
        val e = entries.getOrPut(key) { Entry() }
        e.permanentCount += 1
    }

    /**
     * Records a transient HTTP failure (404, 5xx, 429/503) with an expiring backoff. Never
     * permanently blocks a key. When [retryAfterMs] is supplied (e.g. `503 Retry-After`), uses
     * that cooldown without advancing strikes; speculative prefetches pass [advanceBackoff] = false
     * so they cannot exhaust backoff before the viewer lands on the row.
     */
    @Synchronized
    fun recordTransient(
        key: String,
        retryAfterMs: Long? = null,
        advanceBackoff: Boolean = true,
    ) {
        val now = clockMs()
        val e = entries.getOrPut(key) { Entry() }
        val delayMs = when {
            retryAfterMs != null -> retryAfterMs.coerceIn(MIN_RETRY_AFTER_MS, MAX_RETRY_AFTER_MS)
            advanceBackoff -> {
                val idx = e.transientStrikes.coerceAtMost(BACKOFF_MS.lastIndex)
                e.transientStrikes += 1
                BACKOFF_MS[idx]
            }
            else -> BACKOFF_MS[0]
        }
        e.blockedUntilMs = maxOf(e.blockedUntilMs, now + delayMs)
    }

    /** For art that can never work, such as SVG or an oversized response. */
    @Synchronized
    fun block(key: String) {
        val e = entries.getOrPut(key) { Entry() }
        e.permanentCount = maxAttempts
    }

    @Synchronized
    fun isBlocked(key: String): Boolean {
        val e = entries[key] ?: return false
        if (e.permanentCount >= maxAttempts) return true
        return e.blockedUntilMs > clockMs()
    }

    @Synchronized
    fun succeeded(key: String) {
        entries.remove(key)
    }

    /** Clears expiring HTTP backoffs (all keys when [keys] is null) while keeping permanent blocks. */
    @Synchronized
    fun clearTransient(keys: Iterable<String>? = null) {
        if (keys == null) {
            val it = entries.entries.iterator()
            while (it.hasNext()) {
                val e = it.next().value
                if (e.permanentCount < maxAttempts) {
                    it.remove()
                } else {
                    e.transientStrikes = 0
                    e.blockedUntilMs = 0L
                }
            }
            return
        }
        for (key in keys) {
            val e = entries[key] ?: continue
            if (e.permanentCount < maxAttempts) {
                entries.remove(key)
            } else {
                e.transientStrikes = 0
                e.blockedUntilMs = 0L
            }
        }
    }

    @Synchronized
    fun clear() = entries.clear()

    companion object {
        const val DEFAULT_ATTEMPTS = 3
        private const val MIN_RETRY_AFTER_MS = 500L
        private const val MAX_RETRY_AFTER_MS = 30_000L
        val BACKOFF_MS = longArrayOf(2_000L, 10_000L, 60_000L, 300_000L)
    }
}

/**
 * Fetches brain artwork, decodes it to straight-alpha RGBA into pooled direct buffers, and hands
 * it to [sink] on a worker thread. Encoded bytes live in the OkHttp disk cache, so re-uploading is cheap.
 */
class ArtworkLoader(
    private val http: OkHttpClient,
    decoder: ((encoded: ByteArray, maxWidth: Int) -> DecodedArt?)? = null,
    private val bufferPool: DirectBufferPool = DirectBufferPool(),
    clockMs: () -> Long = { System.nanoTime() / 1_000_000L },
    private val sink: (key: String, art: DecodedArt, priority: Boolean) -> Unit,
) {
    private val decodeFn: (ByteArray, ArtVariant) -> DecodedArt? = if (decoder != null) {
        { bytes, variant -> decoder(bytes, variant.maxWidth) }
    } else {
        { bytes, variant -> decodeArt(bytes, variant.maxWidth, bufferPool, variant) }
    }

    /** A queued load. Re-queueing a key replaces its ticket, which orphans the older task. */
    private class Ticket(
        val request: ArtRequest,
        val generation: Int,
        /** The screen this was prefetched for; null if it does not expire with a screen. */
        val screen: Int?,
        val budgeted: Boolean,
        val priority: Boolean,
    ) {
        /** The engine asked for it by name. */
        val demanded: Boolean get() = screen == null && !budgeted

        /** Set by [trim], which also gives up this ticket's claim. */
        @Volatile var cancelled = false
    }

    // What to load next lives in these two lanes, guarded by [lanes]. The executor's queue
    // only holds one interchangeable "take the next ticket" task per ticket.
    private val lanes = Any()
    private val demanded = ArrayDeque<Ticket>()
    private val planned = ArrayDeque<Ticket>()
    private var paused = false

    private val queue = LinkedBlockingDeque<Runnable>()
    // Lazily spawn workers on first artwork request instead of synchronously in onCreate().
    private val workers = ThreadPoolExecutor(
        WORKERS,
        WORKERS,
        WORKER_KEEP_ALIVE_SECS,
        TimeUnit.SECONDS,
        queue,
        ThreadPoolExecutor.DiscardPolicy(),
    ).apply {
        allowCoreThreadTimeOut(true)
    }
    private val claimed: MutableSet<String> = ConcurrentHashMap.newKeySet()
    private val queued = ConcurrentHashMap<String, Ticket>()
    private val activeCalls = ConcurrentHashMap<Ticket, Call>()

    /** Claimed keys [sink] has been handed; a ticket that is cancelled or fails leaves them claimed. */
    private val delivered: MutableSet<String> = ConcurrentHashMap.newKeySet()

    /** Tickets a worker has taken on and not finished. */
    private val loading: MutableSet<Ticket> = ConcurrentHashMap.newKeySet()

    /** Orders delivery against cancellation, so nothing cancelled reaches [sink] afterwards. */
    private val delivery = Any()
    private val prefetchedBytes = AtomicLong()
    private val failures = ArtworkFailures(clockMs = clockMs)

    /** `load_art` carries only a path, so remember what the plans said each one was. */
    private val variants = ConcurrentHashMap<String, ArtVariant>()

    @Volatile private var base = ""
    @Volatile private var generation = 0
    @Volatile private var screenGeneration = 0
    @Volatile private var compressedArtCapable = false
    @Volatile private var compressedArtDisabledByFailure = false

    var compressedArt: Boolean
        get() = compressedArtCapable && !compressedArtDisabledByFailure
        set(value) {
            compressedArtCapable = value
        }

    /** Permanently disables compressed artwork for this process after a driver/format rejection. */
    fun disableCompressedArtPermanently() {
        compressedArtDisabledByFailure = true
    }

    internal val isIdle: Boolean
        get() = queue.isEmpty() && workers.activeCount == 0

    /**
     * Pauses background artwork downloads/decodes during fullscreen media playback so 4K HDR
     * decoding gets full CPU/GPU/bandwidth, and resumes queued work immediately on return.
     */
    fun setPaused(paused: Boolean) {
        val pendingCount: Int
        synchronized(lanes) {
            if (this.paused == paused) return
            this.paused = paused
            if (paused) {
                queue.clear()
                return
            }
            pendingCount = demanded.size + planned.size
        }
        submitTasks(pendingCount)
    }

    /** Forget everything delivered so far (new brain, or the GL context was lost). */
    fun reset(brainBase: String) {
        // A lost context keeps permanent blocks (broken images); transient HTTP backoffs clear.
        if (brainBase != base) {
            failures.clear()
            variants.clear()
        } else {
            failures.clearTransient()
        }
        base = brainBase
        synchronized(delivery) { generation++ }
        cancelActiveCalls { true }
        queue.clear()
        synchronized(lanes) {
            demanded.clear()
            planned.clear()
        }
        queued.clear()
        claimed.clear()
        delivered.clear()
        prefetchedBytes.set(0)
    }

    /** Clears expiring HTTP failure backoffs (e.g. on resume or when fresh feed/home payloads land). */
    fun clearTransientFailures(keys: Iterable<String>? = null) {
        failures.clearTransient(keys)
    }

    private fun cancelActiveCalls(predicate: (Ticket) -> Boolean) {
        val it = activeCalls.entries.iterator()
        while (it.hasNext()) {
            val (ticket, call) = it.next()
            if (predicate(ticket)) {
                it.remove()
                call.cancel()
            }
        }
    }

    /** The engine never received this one, so it may be asked for again. */
    fun forget(key: String) {
        delivered.remove(key)
        claimed.remove(key)
    }

    fun prefetch(plan: List<ArtRequest>) {
        val current = generation
        val batch = mutableListOf<Ticket>()
        plan.forEachIndexed { index, request ->
            variants[request.key] = request.variant
            if (!failures.isBlocked(request.key) && claimed.add(request.key)) {
                batch += Ticket(request, current, null, true, index < PRIORITY_PLAN_ENTRIES)
            }
        }
        enqueue(batch, planned, front = false)
    }

    /**
     * Art for the feed or series the viewer is opening now: ahead of the queued home art, in
     * plan order. It skips the home budget, which is usually spent by then; the plan's size
     * and the engine's texture cache bound it. A [newScreen] cancels what is still queued for
     * the previous one; the next page of the same feed is not a new screen.
     */
    fun prefetchNext(plan: List<ArtRequest>, newScreen: Boolean = true) {
        val current = generation
        if (newScreen) {
            screenGeneration++
            val activeScreen = screenGeneration
            cancelActiveCalls { it.screen != null && it.screen != activeScreen }
        }
        val screen = screenGeneration
        val batch = mutableListOf<Ticket>()
        plan.forEachIndexed { index, request ->
            variants[request.key] = request.variant
            if (failures.isBlocked(request.key)) return@forEachIndexed
            // The engine asked for it by name, so it must not start expiring with a screen.
            if (queued[request.key]?.demanded == true) return@forEachIndexed
            // Still waiting from an earlier plan: this screen takes it over.
            if (claimed.add(request.key) || queued.containsKey(request.key)) {
                batch += Ticket(request, current, screen, false, index < PRIORITY_PLAN_ENTRIES)
            }
        }
        enqueue(batch, planned, front = true)
    }

    /**
     * The engine asked for this one now (`load_art`): ahead of every plan and outside the
     * budget. It asks in the order it draws, so these load in the order asked.
     */
    fun request(request: ArtRequest) {
        if (failures.isBlocked(request.key)) return
        // Asking again must not cost it its place in line.
        if (queued[request.key]?.demanded == true) return
        val known = variants[request.key]?.let { ArtRequest(request.key, it) } ?: request
        claimed.add(known.key)
        enqueue(listOf(Ticket(known, generation, null, false, true)), demanded, front = false)
    }

    /**
     * Memory pressure while nothing is on screen: cancels loads that have not been delivered and
     * forgets only those, so art already delivered is not fetched twice. [keepDemanded] spares
     * what the engine asked for by name.
     */
    fun trim(keepDemanded: Boolean) {
        synchronized(delivery) {
            synchronized(lanes) {
                planned.clear()
                if (!keepDemanded) demanded.clear()
            }
            val doomed = (queued.values + loading).filterNot { keepDemanded && it.demanded }
            for (ticket in doomed) {
                ticket.cancelled = true
                queued.remove(ticket.request.key, ticket)
            }
            for (ticket in doomed) releaseClaim(ticket.request.key)
        }
        cancelActiveCalls { it.cancelled }
    }

    /** Frees the idle decode buffers; the next decode allocates afresh. */
    fun trimBufferPool() {
        bufferPool.clear()
    }

    fun shutdown() {
        synchronized(delivery) { generation++ }
        cancelActiveCalls { true }
        workers.shutdownNow()
        bufferPool.clear()
    }

    /**
     * Queues [tickets] as one step. Added one by one, an idle worker would start on whichever
     * went in first, which for a batch going to the front is the last one in the plan.
     */
    private fun enqueue(tickets: List<Ticket>, lane: ArrayDeque<Ticket>, front: Boolean) {
        if (tickets.isEmpty()) return
        val shouldSubmit: Boolean
        synchronized(lanes) {
            for (ticket in tickets) queued[ticket.request.key] = ticket
            if (front) lane.addAll(0, tickets) else lane.addAll(tickets)
            shouldSubmit = !paused
        }
        if (shouldSubmit) submitTasks(tickets.size)
    }

    private fun submitTasks(count: Int) {
        repeat(count) {
            workers.execute { next()?.let(::load) }
        }
    }

    private fun next(): Ticket? = synchronized(lanes) {
        if (paused) null else demanded.removeFirstOrNull() ?: planned.removeFirstOrNull()
    }

    /** A cancelled or outdated ticket no longer owns its claim; a newer one may. */
    private fun unclaim(ticket: Ticket) {
        synchronized(delivery) {
            // Out first, or two tickets failing together would each leave the claim to the other.
            loading.remove(ticket)
            if (!ticket.cancelled && ticket.generation == generation) releaseClaim(ticket.request.key)
        }
    }

    /**
     * Gives up the claim on [key], unless the art was delivered or a live ticket still wants it.
     * Hold [delivery].
     */
    private fun releaseClaim(key: String) {
        if (key in delivered || queued.containsKey(key)) return
        val owned = loading.any { !it.cancelled && it.generation == generation && it.request.key == key }
        if (!owned) claimed.remove(key)
    }

    private fun load(ticket: Ticket) {
        synchronized(delivery) {
            if (ticket.generation != generation || !queued.remove(ticket.request.key, ticket)) return
            loading.add(ticket)
        }
        try {
            fetch(ticket)
        } finally {
            loading.remove(ticket)
        }
    }

    private fun fetch(ticket: Ticket) {
        val key = ticket.request.key
        if (failures.isBlocked(key)) {
            unclaim(ticket) // another ticket may have left the claim to this one
            return
        }
        val stale = ticket.screen != null && ticket.screen != screenGeneration
        if (stale || (ticket.budgeted && prefetchedBytes.get() >= PREFETCH_BUDGET_BYTES)) {
            unclaim(ticket)
            return
        }
        try {
            val url = BrainUrls.resolve(base, key) ?: return
            // Platform decoders have no SVG support, so do not even download one.
            if (url.substringBefore('?').endsWith(".svg", ignoreCase = true)) {
                failures.block(key)
                return
            }
            val requestEtc2 = compressedArt &&
                ticket.request.variant != ArtVariant.CLEARLOGO &&
                key.startsWith("/api/v1/artwork/") &&
                '?' !in key &&
                BrainUrls.isLanUrl(base)
            val requestUrl = if (requestEtc2) "$url?fmt=etc2" else url
            val call = http.newCall(Request.Builder().url(requestUrl).build())
            activeCalls[ticket] = call
            if (ticket.cancelled) call.cancel() // trimmed before the call was there to cancel
            val encoded = try {
                call.execute().use { response ->
                    if (!response.isSuccessful) {
                        if (response.code == 429 || response.code == 503) {
                            val retryAfterSec = response.header("Retry-After")?.trim()?.toLongOrNull()
                            val retryMs = retryAfterSec?.times(1_000L) ?: DEFAULT_BUSY_RETRY_MS
                            failures.recordTransient(key, retryAfterMs = retryMs, advanceBackoff = false)
                        } else {
                            failures.recordTransient(key, advanceBackoff = ticket.demanded)
                        }
                        throw IOException("HTTP ${response.code}")
                    }
                    BoundedBody.bytes(response.body ?: throw IOException("empty body"), BoundedBody.MAX_ARTWORK_BYTES)
                }
            } finally {
                activeCalls.remove(ticket, call)
            }
            val art = if (Etc2Art.isVet2(encoded)) {
                if (requestEtc2) Etc2Art.parseInto(encoded, ticket.request.variant, bufferPool) else null
            } else {
                decodeFn(encoded, ticket.request.variant)
            }
            if (art == null) {
                failures.record(key)
                throw IOException("undecodable image")
            }
            failures.succeeded(key)
            synchronized(delivery) {
                if (ticket.cancelled || ticket.generation != generation) {
                    art.discard()
                    return
                }
                if (ticket.budgeted) {
                    val budgetBytes = if (art.isCompressed) {
                        art.width.toLong() * art.height.toLong() * 4L
                    } else {
                        art.byteCount.toLong()
                    }
                    prefetchedBytes.addAndGet(budgetBytes)
                }
                delivered.add(key) // first, so a sink that drops it can [forget] it
                sink(key, art, ticket.priority)
                loading.remove(ticket)
            }
        } catch (e: ResponseTooLargeException) {
            failures.block(key) // it will not get smaller
            unclaim(ticket)
            Log.w(TAG, "Artwork $key: ${e.message}")
        } catch (e: IOException) {
            // Network trouble retries freely; broken art stops once [failures] blocks it.
            unclaim(ticket)
            Log.d(TAG, "Artwork $key: ${e.message}")
        } catch (e: IllegalArgumentException) {
            Log.w(TAG, "Artwork $key: ${e.message}")
        } catch (e: OutOfMemoryError) {
            failures.record(key)
            unclaim(ticket)
            Log.w(TAG, "Out of memory decoding $key")
        }
    }

    private companion object {
        const val TAG = "VelvetArtwork"
        /** One per core on the Fire TV: keep-alive downloads and decodes side by side. */
        const val WORKERS = 4
        const val WORKER_KEEP_ALIVE_SECS = 30L

        /** Decoded bytes of home art. Covers visible home wall + next screens without spiking ART heap. */
        const val PREFETCH_BUDGET_BYTES = 32L * 1024 * 1024

        /** Plans list the most visible art first. */
        const val PRIORITY_PLAN_ENTRIES = 8

        /** Default cooldown when the Brain answers 503/429 without a numeric `Retry-After`. */
        const val DEFAULT_BUSY_RETRY_MS = 2_000L
    }
}

private const val MAX_SOURCE_EDGE = 8192

private class OversizedImageException : IOException()

internal fun decodeArt(
    encoded: ByteArray,
    maxWidth: Int,
    pool: DirectBufferPool? = null,
    variant: ArtVariant = ArtVariant.BACKDROP,
): DecodedArt? {
    val bitmap = decodeBitmap(encoded, maxWidth) ?: return null
    val width = bitmap.width
    val height = bitmap.height
    val byteCount = width * height * 4
    val buffer = pool?.acquire(byteCount) ?: ByteBuffer.allocateDirect(byteCount)
    try {
        writeRgba(bitmap, buffer)
        buffer.position(0)
        buffer.limit(byteCount)
        return DecodedArt(width, height, buffer, byteCount, variant) { pool?.release(it) }
    } catch (t: Throwable) {
        pool?.release(buffer)
        throw t
    } finally {
        bitmap.recycle()
    }
}

private fun decodeBitmap(encoded: ByteArray, maxWidth: Int): Bitmap? {
    if (Build.VERSION.SDK_INT < Build.VERSION_CODES.P) return decodeBitmapFactory(encoded, maxWidth)
    try {
        val source = ImageDecoder.createSource(ByteBuffer.wrap(encoded))
        val bmp = ImageDecoder.decodeBitmap(source) { decoder, info, _ ->
            val srcW = info.size.width
            val srcH = info.size.height
            if (srcW <= 0 || srcH <= 0 || srcW > MAX_SOURCE_EDGE || srcH > MAX_SOURCE_EDGE) {
                throw OversizedImageException()
            }
            decoder.allocator = ImageDecoder.ALLOCATOR_SOFTWARE
            if (srcW > maxWidth) {
                val targetH = (srcH.toLong() * maxWidth / srcW).toInt().coerceAtLeast(1)
                decoder.setTargetSize(maxWidth, targetH)
            }
        }
        if (bmp.width <= maxWidth) return bmp
        // Robolectric's shadow ImageDecoder can ignore setTargetSize; fall back to BitmapFactory.
        bmp.recycle()
    } catch (_: OversizedImageException) {
        return null
    } catch (_: IOException) {
        // Fall through to BitmapFactory fallback.
    } catch (_: RuntimeException) {
        // Robolectric / vendor ImageDecoder quirk; fall through to BitmapFactory fallback.
    }
    return decodeBitmapFactory(encoded, maxWidth)
}

private fun decodeBitmapFactory(encoded: ByteArray, maxWidth: Int): Bitmap? {
    val options = BitmapFactory.Options().apply { inJustDecodeBounds = true }
    BitmapFactory.decodeByteArray(encoded, 0, encoded.size, options)
    if (options.outWidth <= 0 || options.outWidth > MAX_SOURCE_EDGE || options.outHeight > MAX_SOURCE_EDGE) {
        return null
    }
    var sample = 1
    while (options.outWidth / (sample * 2) >= maxWidth) sample *= 2
    options.inJustDecodeBounds = false
    options.inSampleSize = sample
    options.inPreferredConfig = Bitmap.Config.ARGB_8888
    val decoded = BitmapFactory.decodeByteArray(encoded, 0, encoded.size, options) ?: return null
    if (decoded.width <= maxWidth) return decoded
    val height = (decoded.height.toLong() * maxWidth / decoded.width).toInt().coerceAtLeast(1)
    val scaled = Bitmap.createScaledBitmap(decoded, maxWidth, height, true)
    if (scaled !== decoded) decoded.recycle()
    return scaled
}

/**
 * Whether `ARGB_8888` pixels sit in memory as R, G, B, A. Android documents that they do, but
 * a desktop build of Skia (the unit tests') stores B, G, R, A, so one pixel is checked once
 * instead of risking every poster with swapped colours.
 */
private val bitmapMemoryIsRgba: Boolean by lazy {
    val probe = Bitmap.createBitmap(1, 1, Bitmap.Config.ARGB_8888)
    probe.setPixel(0, 0, Color.rgb(1, 2, 3))
    val matches = copyPixels(probe).contentEquals(byteArrayOf(1, 2, 3, -1))
    probe.recycle()
    Log.i("VelvetArtwork", "Opaque artwork uses ${if (matches) "the native RGBA copy" else "getPixels"}")
    matches
}

private fun copyPixels(bitmap: Bitmap): ByteArray {
    val out = ByteArray(bitmap.byteCount)
    bitmap.copyPixelsToBuffer(ByteBuffer.wrap(out))
    return out
}

/**
 * Writes straight-alpha RGBA directly into [out] without allocating an intermediate full-image
 * ByteArray. Opaque bitmaps copy in one native memcpy; translucent bitmaps un-premultiply row by row.
 */
internal fun writeRgba(
    bitmap: Bitmap,
    out: ByteBuffer,
    memoryIsRgba: Boolean = bitmapMemoryIsRgba,
) {
    out.position(0)
    val copyable = memoryIsRgba && !bitmap.hasAlpha() && bitmap.config == Bitmap.Config.ARGB_8888 &&
        bitmap.rowBytes == bitmap.width * 4
    if (copyable) {
        bitmap.copyPixelsToBuffer(out)
        return
    }
    val width = bitmap.width
    val row = IntArray(width)
    val rowBytes = ByteArray(width * 4)
    for (y in 0 until bitmap.height) {
        bitmap.getPixels(row, 0, width, 0, y, width, 1)
        var o = 0
        for (argb in row) {
            rowBytes[o++] = (argb shr 16).toByte()
            rowBytes[o++] = (argb shr 8).toByte()
            rowBytes[o++] = argb.toByte()
            rowBytes[o++] = (argb ushr 24).toByte()
        }
        out.put(rowBytes)
    }
}

/**
 * The bitmap as straight-alpha RGBA. With no alpha, premultiplied and straight are the same,
 * so opaque art (every JPEG) is one native copy. Anything with alpha has to be
 * un-premultiplied pixel by pixel.
 */
internal fun rgbaBytes(bitmap: Bitmap, memoryIsRgba: Boolean = bitmapMemoryIsRgba): ByteArray {
    val copyable = memoryIsRgba && !bitmap.hasAlpha() && bitmap.config == Bitmap.Config.ARGB_8888 &&
        bitmap.rowBytes == bitmap.width * 4
    return if (copyable) copyPixels(bitmap) else straightRgba(bitmap)
}

/** `getPixels` returns un-premultiplied ARGB, which is what straight-alpha blending needs. */
private fun straightRgba(bitmap: Bitmap): ByteArray {
    val width = bitmap.width
    val row = IntArray(width)
    val out = ByteArray(width * bitmap.height * 4)
    var o = 0
    for (y in 0 until bitmap.height) {
        bitmap.getPixels(row, 0, width, 0, y, width, 1)
        for (argb in row) {
            out[o++] = (argb shr 16).toByte()
            out[o++] = (argb shr 8).toByte()
            out[o++] = argb.toByte()
            out[o++] = (argb ushr 24).toByte()
        }
    }
    return out
}
