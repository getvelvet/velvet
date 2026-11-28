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

/**
 * Fetches brain artwork, decodes it to straight-alpha RGBA and hands it to [sink] on a
 * worker thread. Encoded bytes live in the OkHttp disk cache, so re-uploading is cheap.
 */
class ArtworkLoader(
    private val http: OkHttpClient,
    private val sink: (key: String, width: Int, height: Int, rgba: ByteArray) -> Unit,
) {
    private val queue = LinkedBlockingDeque<Runnable>()
    private val workers = ThreadPoolExecutor(2, 2, 0L, TimeUnit.MILLISECONDS, queue).apply {
        prestartAllCoreThreads() // so on-demand work can be pushed to the front of the deque
    }
    private val claimed: MutableSet<String> = ConcurrentHashMap.newKeySet()
    private val prefetchedBytes = AtomicLong()

    @Volatile private var base = ""
    @Volatile private var generation = 0

    /** Forget everything delivered so far (new brain, or the GL context was lost). */
    fun reset(brainBase: String) {
        base = brainBase
        generation++
        queue.clear()
        claimed.clear()
        prefetchedBytes.set(0)
    }

    fun prefetch(plan: List<ArtRequest>) {
        val current = generation
        for (request in plan) {
            if (claimed.add(request.key)) queue.addLast(Runnable { load(request, current, true) })
        }
    }

    /**
     * Art for the feed or series the viewer is opening now: ahead of the queued home art, in
     * plan order. It skips the home budget, which is usually spent by then; the plan's size
     * and the engine's texture cache bound it.
     */
    fun prefetchNext(plan: List<ArtRequest>) {
        val current = generation
        // Pushed to the front one at a time, so go backwards to load in order.
        for (request in plan.asReversed()) {
            if (claimed.add(request.key)) queue.addFirst(Runnable { load(request, current, false) })
        }
    }

    /** The engine asked for this one now (`load_art`): jump the queue and ignore the budget. */
    fun request(request: ArtRequest) {
        val current = generation
        claimed.add(request.key)
        queue.addFirst(Runnable { load(request, current, false) })
    }

    fun shutdown() {
        generation++
        workers.shutdownNow()
    }

    private fun load(request: ArtRequest, expected: Int, budgeted: Boolean) {
        if (expected != generation) return
        if (budgeted && prefetchedBytes.get() >= PREFETCH_BUDGET_BYTES) {
            claimed.remove(request.key)
            return
        }
        try {
            val url = BrainUrls.resolve(base, request.key) ?: return
            val encoded = http.newCall(Request.Builder().url(url).build()).execute().use { response ->
                if (!response.isSuccessful) throw IOException("HTTP ${response.code}")
                response.body?.bytes() ?: throw IOException("empty body")
            }
            val bitmap = decode(encoded, request.variant.maxWidth) ?: throw IOException("undecodable image")
            val width = bitmap.width
            val height = bitmap.height
            val rgba = straightRgba(bitmap)
            bitmap.recycle()
            if (expected != generation) return
            if (budgeted) prefetchedBytes.addAndGet(rgba.size.toLong())
            sink(request.key, width, height, rgba)
        } catch (e: IOException) {
            claimed.remove(request.key) // retry on the next home refresh
            Log.d(TAG, "Artwork ${request.key}: ${e.message}")
        } catch (e: IllegalArgumentException) {
            Log.w(TAG, "Artwork ${request.key}: ${e.message}")
        } catch (e: OutOfMemoryError) {
            claimed.remove(request.key)
            Log.w(TAG, "Out of memory decoding ${request.key}")
        }
    }

    private fun decode(encoded: ByteArray, maxWidth: Int): Bitmap? {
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

    private companion object {
        const val TAG = "VelvetArtwork"
        const val PREFETCH_BUDGET_BYTES = 48L * 1024 * 1024
        const val MAX_SOURCE_EDGE = 8192
    }
}
