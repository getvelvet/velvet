package dev.bread.velvet

class PendingTexture(
    val key: String,
    val width: Int,
    val height: Int,
    val rgba: ByteArray,
    /** On screen now or about to be: uploaded first, and the last kind to be dropped. */
    val priority: Boolean,
)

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
            urgentAt >= 0 -> bytes -= urgent.set(urgentAt, texture.asPriority()).rgba.size
            normalAt >= 0 && !texture.priority -> bytes -= normal.set(normalAt, texture).rgba.size
            else -> {
                if (normalAt >= 0) bytes -= normal.removeAt(normalAt).rgba.size
                if (texture.priority) urgent.addLast(texture) else normal.addLast(texture)
            }
        }
        bytes += texture.rgba.size

        val dropped = mutableListOf<String>()
        while (size > capacity || (bytes > byteCapacity && normal.isNotEmpty())) {
            val victim = normal.removeFirstOrNull() ?: urgent.removeFirst()
            bytes -= victim.rgba.size
            dropped += victim.key
        }
        return dropped
    }

    private fun PendingTexture.asPriority() =
        if (priority) this else PendingTexture(key, width, height, rgba, true)

    @Synchronized
    fun poll(): PendingTexture? =
        (urgent.removeFirstOrNull() ?: normal.removeFirstOrNull())?.also { bytes -= it.rgba.size }

    @Synchronized
    fun clear() {
        urgent.clear()
        normal.clear()
        bytes = 0
    }

    val size: Int
        @Synchronized get() = urgent.size + normal.size

    companion object {
        const val DEFAULT_CAPACITY = 40
        const val DEFAULT_BYTE_CAPACITY = 48L * 1024 * 1024
    }
}
