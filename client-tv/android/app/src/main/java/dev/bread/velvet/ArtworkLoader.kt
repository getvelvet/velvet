package dev.bread.velvet

import android.graphics.Bitmap
import android.graphics.BitmapFactory
import android.util.Log
import okhttp3.OkHttpClient
import okhttp3.Request
import java.io.IOException
import java.util.concurrent.ConcurrentHashMap
import java.util.concurrent.LinkedBlockingDeque
import java.util.concurrent.ThreadPoolExecutor
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicLong

/** Tightly packed straight-alpha RGBA8, top row first. */
class DecodedArt(val width: Int, val height: Int, val rgba: ByteArray)

/**
 * Remembers artwork that keeps failing, so a broken image is not downloaded again every time
 * something asks for it. Bounded, least recently touched out first. Thread-safe.
 */
class ArtworkFailures(
    private val maxAttempts: Int = DEFAULT_ATTEMPTS,
    private val capacity: Int = 512,
) {
    private val counts = object : LinkedHashMap<String, Int>(16, 0.75f, true) {
        override fun removeEldestEntry(eldest: Map.Entry<String, Int>) = size > capacity
    }

    @Synchronized
    fun record(key: String) {
        counts[key] = (counts[key] ?: 0) + 1
    }

    /** For art that can never work, such as a format Android cannot decode. */
    @Synchronized
    fun block(key: String) {
        counts[key] = maxAttempts
    }

    @Synchronized
    fun isBlocked(key: String): Boolean = (counts[key] ?: 0) >= maxAttempts

    @Synchronized
    fun succeeded(key: String) {
        counts.remove(key)
    }

    @Synchronized
    fun clear() = counts.clear()

    companion object {
        const val DEFAULT_ATTEMPTS = 3
    }
}

/**
 * Fetches brain artwork, decodes it to straight-alpha RGBA and hands it to [sink] on a
 * worker thread. Encoded bytes live in the OkHttp disk cache, so re-uploading is cheap.
 */
class ArtworkLoader(
    private val http: OkHttpClient,
    private val decoder: (encoded: ByteArray, maxWidth: Int) -> DecodedArt? = ::decodeArt,
    private val sink: (key: String, art: DecodedArt, priority: Boolean) -> Unit,
) {
    /** A queued load. Re-queueing a key replaces its ticket, which orphans the older task. */
    private class Ticket(
        val request: ArtRequest,
        val generation: Int,
        /** The screen this was prefetched for; null if it does not expire with a screen. */
        val screen: Int?,
        val budgeted: Boolean,
        val priority: Boolean,
    )

    private val queue = LinkedBlockingDeque<Runnable>()
    private val workers = ThreadPoolExecutor(2, 2, 0L, TimeUnit.MILLISECONDS, queue).apply {
        prestartAllCoreThreads() // so on-demand work can be pushed to the front of the deque
    }
    private val claimed: MutableSet<String> = ConcurrentHashMap.newKeySet()
    private val queued = ConcurrentHashMap<String, Ticket>()
    private val prefetchedBytes = AtomicLong()
    private val failures = ArtworkFailures()

    /** `load_art` carries only a path, so remember what the plans said each one was. */
    private val variants = ConcurrentHashMap<String, ArtVariant>()

    @Volatile private var base = ""
    @Volatile private var generation = 0
    @Volatile private var screenGeneration = 0

    internal val isIdle: Boolean
        get() = queue.isEmpty() && workers.activeCount == 0

    /** Forget everything delivered so far (new brain, or the GL context was lost). */
    fun reset(brainBase: String) {
        // A lost context says nothing new about which images are broken; a new brain might.
        if (brainBase != base) {
            failures.clear()
            variants.clear()
        }
        base = brainBase
        generation++
        queue.clear()
        queued.clear()
        claimed.clear()
        prefetchedBytes.set(0)
    }

    /** The engine never received this one, so it may be asked for again. */
    fun forget(key: String) {
        claimed.remove(key)
    }

    fun prefetch(plan: List<ArtRequest>) {
        val current = generation
        plan.forEachIndexed { index, request ->
            variants[request.key] = request.variant
            if (!failures.isBlocked(request.key) && claimed.add(request.key)) {
                enqueue(Ticket(request, current, null, true, index < PRIORITY_PLAN_ENTRIES), front = false)
            }
        }
    }

    /**
     * Art for the feed or series the viewer is opening now: ahead of the queued home art, in
     * plan order. It skips the home budget, which is usually spent by then; the plan's size
     * and the engine's texture cache bound it. A [newScreen] cancels what is still queued for
     * the previous one; the next page of the same feed is not a new screen.
     */
    fun prefetchNext(plan: List<ArtRequest>, newScreen: Boolean = true) {
        val current = generation
        if (newScreen) screenGeneration++
        val screen = screenGeneration
        // Pushed to the front one at a time, so go backwards to load in order.
        for (index in plan.indices.reversed()) {
            val request = plan[index]
            variants[request.key] = request.variant
            if (failures.isBlocked(request.key)) continue
            // The engine asked for it by name, so it must not start expiring with a screen.
            val waiting = queued[request.key]
            if (waiting != null && waiting.screen == null && !waiting.budgeted) continue
            // Still waiting from an earlier plan: this screen takes it over.
            if (claimed.add(request.key) || queued.containsKey(request.key)) {
                enqueue(Ticket(request, current, screen, false, index < PRIORITY_PLAN_ENTRIES), front = true)
            }
        }
    }

    /** The engine asked for this one now (`load_art`): jump the queue and ignore the budget. */
    fun request(request: ArtRequest) {
        if (failures.isBlocked(request.key)) return
        val known = variants[request.key]?.let { ArtRequest(request.key, it) } ?: request
        claimed.add(known.key)
        enqueue(Ticket(known, generation, null, false, true), front = true)
    }

    fun shutdown() {
        generation++
        workers.shutdownNow()
    }

    private fun enqueue(ticket: Ticket, front: Boolean) {
        queued[ticket.request.key] = ticket
        val task = Runnable { load(ticket) }
        if (front) queue.addFirst(task) else queue.addLast(task)
    }

    private fun load(ticket: Ticket) {
        val key = ticket.request.key
        if (ticket.generation != generation || !queued.remove(key, ticket)) return
        if (failures.isBlocked(key)) return
        val stale = ticket.screen != null && ticket.screen != screenGeneration
        if (stale || (ticket.budgeted && prefetchedBytes.get() >= PREFETCH_BUDGET_BYTES)) {
            claimed.remove(key)
            return
        }
        try {
            val url = BrainUrls.resolve(base, key) ?: return
            // BitmapFactory has no SVG support, so do not even download one.
            if (url.substringBefore('?').endsWith(".svg", ignoreCase = true)) {
                failures.block(key)
                return
            }
            val encoded = http.newCall(Request.Builder().url(url).build()).execute().use { response ->
                if (!response.isSuccessful) {
                    // "Busy, come back later" says nothing about the image.
                    if (response.code != 429 && response.code != 503) failures.record(key)
                    throw IOException("HTTP ${response.code}")
                }
                BoundedBody.bytes(response.body ?: throw IOException("empty body"), BoundedBody.MAX_ARTWORK_BYTES)
            }
            val art = decoder(encoded, ticket.request.variant.maxWidth)
            if (art == null) {
                failures.record(key)
                throw IOException("undecodable image")
            }
            failures.succeeded(key)
            if (ticket.generation != generation) return
            if (ticket.budgeted) prefetchedBytes.addAndGet(art.rgba.size.toLong())
            sink(key, art, ticket.priority)
        } catch (e: ResponseTooLargeException) {
            failures.block(key) // it will not get smaller
            claimed.remove(key)
            Log.w(TAG, "Artwork $key: ${e.message}")
        } catch (e: IOException) {
            // Network trouble retries freely; broken art stops once [failures] blocks it.
            claimed.remove(key)
            Log.d(TAG, "Artwork $key: ${e.message}")
        } catch (e: IllegalArgumentException) {
            Log.w(TAG, "Artwork $key: ${e.message}")
        } catch (e: OutOfMemoryError) {
            failures.record(key)
            claimed.remove(key)
            Log.w(TAG, "Out of memory decoding $key")
        }
    }

    private companion object {
        const val TAG = "VelvetArtwork"
        const val PREFETCH_BUDGET_BYTES = 48L * 1024 * 1024

        /** Plans list the most visible art first. */
        const val PRIORITY_PLAN_ENTRIES = 8
    }
}

private const val MAX_SOURCE_EDGE = 8192

private fun decodeArt(encoded: ByteArray, maxWidth: Int): DecodedArt? {
    val bitmap = decodeBitmap(encoded, maxWidth) ?: return null
    val art = DecodedArt(bitmap.width, bitmap.height, straightRgba(bitmap))
    bitmap.recycle()
    return art
}

private fun decodeBitmap(encoded: ByteArray, maxWidth: Int): Bitmap? {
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
