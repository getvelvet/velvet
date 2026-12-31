package tv.getvelvet

import java.nio.ByteBuffer
import java.util.concurrent.atomic.AtomicBoolean

internal fun bufferToByteArray(buffer: ByteBuffer, byteCount: Int): ByteArray {
    if (buffer.hasArray() && buffer.arrayOffset() == 0 && buffer.array().size == byteCount) {
        return buffer.array()
    }
    val out = ByteArray(byteCount)
    val dup = buffer.duplicate()
    dup.position(0)
    dup.limit(byteCount)
    dup.get(out)
    return out
}

/**
 * Bounded pool of reusable direct [ByteBuffer]s for zero-copy JNI texture upload.
 * Buffers are bucketed to typical artwork sizes (poster, landscape/clearlogo, backdrop) so
 * decoded RGBA frames recycle off-heap memory instead of churning the 32-bit ART heap.
 */
class DirectBufferPool(
    private val maxPooledBytes: Long = DEFAULT_MAX_POOLED_BYTES,
) {
    private val small = ArrayDeque<ByteBuffer>()
    private val medium = ArrayDeque<ByteBuffer>()
    private val large = ArrayDeque<ByteBuffer>()
    private var bytes = 0L

    val pooledBytes: Long
        @Synchronized get() = bytes

    val pooledCount: Int
        @Synchronized get() = small.size + medium.size + large.size

    @Synchronized
    fun acquire(minBytes: Int): ByteBuffer {
        require(minBytes >= 0) { "minBytes must be non-negative: $minBytes" }
        val (bucket, capacity) = when {
            minBytes <= BUCKET_SMALL -> small to BUCKET_SMALL
            minBytes <= BUCKET_MEDIUM -> medium to BUCKET_MEDIUM
            minBytes <= BUCKET_LARGE -> large to BUCKET_LARGE
            else -> null to minBytes
        }
        val reused = bucket?.removeLastOrNull()
        val buf = if (reused != null) {
            bytes -= reused.capacity()
            reused.clear()
            reused
        } else {
            ByteBuffer.allocateDirect(capacity)
        }
        buf.limit(minBytes)
        return buf
    }

    @Synchronized
    fun release(buffer: ByteBuffer) {
        if (!buffer.isDirect) return
        val cap = buffer.capacity()
        val (bucket, maxCount) = when (cap) {
            BUCKET_SMALL -> small to MAX_SMALL_BUFFERS
            BUCKET_MEDIUM -> medium to MAX_MEDIUM_BUFFERS
            BUCKET_LARGE -> large to MAX_LARGE_BUFFERS
            else -> return
        }
        if (bucket.size >= maxCount || bytes + cap > maxPooledBytes) return
        buffer.clear()
        bucket.addLast(buffer)
        bytes += cap
    }

    @Synchronized
    fun clear() {
        small.clear()
        medium.clear()
        large.clear()
        bytes = 0L
    }

    companion object {
        const val BUCKET_SMALL = 640 * 1024
        const val BUCKET_MEDIUM = 1024 * 1024
        const val BUCKET_LARGE = 4 * 1024 * 1024
        const val DEFAULT_MAX_POOLED_BYTES = 8L * 1024 * 1024

        private const val MAX_SMALL_BUFFERS = 4
        private const val MAX_MEDIUM_BUFFERS = 3
        private const val MAX_LARGE_BUFFERS = 1
    }
}

class PendingTexture(
    val key: String,
    val width: Int,
    val height: Int,
    val buffer: ByteBuffer,
    val byteCount: Int = buffer.remaining(),
    val variant: Int = ArtVariant.fromPath(key).ordinal,
    /** On screen now or about to be: uploaded first, and the last kind to be dropped. */
    priority: Boolean,
    val glFormat: Int = 0,
    val levels: Int = 1,
    private val onRelease: (() -> Unit)? = null,
) {
    @Volatile
    var priority: Boolean = priority
        private set

    private val released = AtomicBoolean(false)

    constructor(
        key: String,
        width: Int,
        height: Int,
        rgba: ByteArray,
        priority: Boolean,
    ) : this(key, width, height, ByteBuffer.wrap(rgba), rgba.size, ArtVariant.fromPath(key).ordinal, priority)

    val rgba: ByteArray
        get() = bufferToByteArray(buffer, byteCount)

    internal fun promote() {
        priority = true
    }

    fun release() {
        if (released.compareAndSet(false, true)) onRelease?.invoke()
    }
}

/**
 * Decoded artwork waiting for the GL thread: priority entries first, each kind strictly in the
 * order it arrived. It is capped because decoding carries on while GL is stalled or paused,
 * and an HD backdrop is about 3.5 MiB on a 32-bit heap. Thread-safe.
 */
class PendingTextureQueue(
    private val capacity: Int = DEFAULT_CAPACITY,
    /** A ceiling for the memory held. Only non-priority entries are dropped to meet it. */
    private val byteCapacity: Long = DEFAULT_BYTE_CAPACITY,
) {
    private val urgent = ArrayDeque<PendingTexture>()
    private val normal = ArrayDeque<PendingTexture>()
    private var bytes = 0L

    /**
     * Newer pixels for a waiting key keep its place; one that has become priority joins the
     * back of that line, and none is ever demoted.
     *
     * Returns the keys that were dropped to make room (oldest non-priority first). The caller
     * must let those be requested again, since the engine never got them.
     */
    @Synchronized
    fun offer(texture: PendingTexture): List<String> {
        val urgentAt = urgent.indexOfFirst { it.key == texture.key }
        val normalAt = normal.indexOfFirst { it.key == texture.key }
        when {
            urgentAt >= 0 -> {
                texture.promote()
                val old = urgent.set(urgentAt, texture)
                bytes -= old.byteCount
                old.release()
            }
            normalAt >= 0 && !texture.priority -> {
                val old = normal.set(normalAt, texture)
                bytes -= old.byteCount
                old.release()
            }
            else -> {
                if (normalAt >= 0) {
                    val old = normal.removeAt(normalAt)
                    bytes -= old.byteCount
                    old.release()
                }
                if (texture.priority) urgent.addLast(texture) else normal.addLast(texture)
            }
        }
        bytes += texture.byteCount

        val dropped = mutableListOf<String>()
        while (size > capacity || (bytes > byteCapacity && normal.isNotEmpty())) {
            val victim = normal.removeFirstOrNull() ?: urgent.removeFirst()
            bytes -= victim.byteCount
            victim.release()
            dropped += victim.key
        }
        return dropped
    }

    @Synchronized
    fun peek(): PendingTexture? = urgent.firstOrNull() ?: normal.firstOrNull()

    @Synchronized
    fun poll(): PendingTexture? =
        (urgent.removeFirstOrNull() ?: normal.removeFirstOrNull())?.also { bytes -= it.byteCount }

    /**
     * Peeks before polling so a large backdrop never overshoots a frame's upload budget when
     * smaller textures have already been uploaded. Always allows at least one texture when
     * [forceOne] is true so oversized art can never starve the queue.
     */
    @Synchronized
    fun pollWithinBudget(remainingBytes: Int, forceOne: Boolean): PendingTexture? {
        val head = peek() ?: return null
        if (!forceOne && head.byteCount > remainingBytes) return null
        return poll()
    }

    @Synchronized
    fun isNotEmpty(): Boolean = urgent.isNotEmpty() || normal.isNotEmpty()

    @Synchronized
    fun clear() {
        drop(keepPriority = false)
    }

    /** Releases waiting art and returns its keys; [keepPriority] spares the priority line. */
    @Synchronized
    fun drop(keepPriority: Boolean): List<String> {
        val victims = if (keepPriority) normal.toList() else urgent + normal
        normal.clear()
        if (!keepPriority) urgent.clear()
        for (victim in victims) {
            bytes -= victim.byteCount
            victim.release()
        }
        return victims.map { it.key }
    }

    val size: Int
        @Synchronized get() = urgent.size + normal.size

    companion object {
        const val DEFAULT_CAPACITY = 40
        const val DEFAULT_BYTE_CAPACITY = 24L * 1024 * 1024
    }
}
