package dev.bread.velvet

class PendingTexture(
    val key: String,
    val width: Int,
    val height: Int,
    val rgba: ByteArray,
    /** On screen now or about to be; the last kind to be dropped. */
    val priority: Boolean,
)

/**
 * Decoded artwork waiting for the GL thread. It is capped because decoding carries on while
 * GL is stalled or paused, and each entry is up to about 1 MB on a 32-bit heap. Thread-safe.
 */
class PendingTextureQueue(private val capacity: Int = DEFAULT_CAPACITY) {
    private val entries = ArrayDeque<PendingTexture>()

    /**
     * Returns the keys that were dropped to make room (oldest non-priority first). The caller
     * must let those be requested again, since the engine never got them.
     */
    @Synchronized
    fun offer(texture: PendingTexture): List<String> {
        entries.removeAll { it.key == texture.key }
        entries.addLast(texture)
        val dropped = mutableListOf<String>()
        while (entries.size > capacity) {
            val victim = entries.indexOfFirst { !it.priority }.coerceAtLeast(0)
            dropped += entries.removeAt(victim).key
        }
        return dropped
    }

    @Synchronized
    fun poll(): PendingTexture? = entries.removeFirstOrNull()

    @Synchronized
    fun clear() = entries.clear()

    val size: Int
        @Synchronized get() = entries.size

    companion object {
        const val DEFAULT_CAPACITY = 24
    }
}
