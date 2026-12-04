package dev.bread.velvet

import java.nio.ByteBuffer

/**
 * Parser and validator for Velvet's `VET2` hardware-compressed ETC2 RGB8 texture container
 * (`GL_COMPRESSED_RGB8_ETC2 = 0x9274`).
 *
 * Constants are checked for cross-layer parity against `crates/velvet-artwork/src/etc2.rs`
 * and `client-tv/engine/src/render/textures.zig` by `scripts/check-contracts.py`.
 */
object Etc2Art {
    const val ETC2_MAGIC = "VET2"
    const val ETC2_CONTAINER_VERSION = 1
    const val ETC2_FORMAT_RGB8_ETC2 = 1
    const val ETC2_HEADER_BYTES = 16
    const val GL_COMPRESSED_RGB8_ETC2 = 0x9274
    const val COMPRESSED_FORMAT_BIT_ETC2_RGB8 = 1
    private const val MAX_TEXTURE_EDGE = 4096

    fun isVet2(bytes: ByteArray): Boolean =
        bytes.size >= ETC2_HEADER_BYTES &&
            bytes[0] == 'V'.code.toByte() &&
            bytes[1] == 'E'.code.toByte() &&
            bytes[2] == 'T'.code.toByte() &&
            bytes[3] == '2'.code.toByte()

    fun maxMipLevels(width: Int, height: Int): Int {
        if (width <= 0 || height <= 0) return 0
        return 32 - Integer.numberOfLeadingZeros(maxOf(width, height))
    }

    fun etc2ByteCount(width: Int, height: Int, levels: Int): Int? {
        if (width !in 1..MAX_TEXTURE_EDGE || height !in 1..MAX_TEXTURE_EDGE) return null
        val maxLevels = maxMipLevels(width, height)
        if (levels !in 1..maxLevels) return null
        var total = 0L
        var w = width
        var h = height
        repeat(levels) {
            val bx = (w + 3L) / 4L
            val by = (h + 3L) / 4L
            total += bx * by * 8L
            if (total > Int.MAX_VALUE) return null
            w = maxOf(1, w / 2)
            h = maxOf(1, h / 2)
        }
        return total.toInt()
    }

    /**
     * Validates a `VET2` payload and copies its mip chain into a pooled direct [ByteBuffer]
     * ready for zero-copy `glCompressedTexImage2D` upload on the GL thread.
     */
    fun parseInto(
        bytes: ByteArray,
        variant: ArtVariant,
        pool: DirectBufferPool? = null,
    ): DecodedArt? {
        if (variant == ArtVariant.CLEARLOGO || !isVet2(bytes)) return null
        val version = bytes[4].toInt() and 0xFF
        val format = bytes[5].toInt() and 0xFF
        val levels = bytes[6].toInt() and 0xFF
        val flags = bytes[7].toInt() and 0xFF
        if (version != ETC2_CONTAINER_VERSION || format != ETC2_FORMAT_RGB8_ETC2 || flags != 0) {
            return null
        }
        val width = (bytes[8].toInt() and 0xFF) or ((bytes[9].toInt() and 0xFF) shl 8)
        val height = (bytes[10].toInt() and 0xFF) or ((bytes[11].toInt() and 0xFF) shl 8)
        val payloadLen = (bytes[12].toLong() and 0xFFL) or
            ((bytes[13].toLong() and 0xFFL) shl 8) or
            ((bytes[14].toLong() and 0xFFL) shl 16) or
            ((bytes[15].toLong() and 0xFFL) shl 24)
        val expected = etc2ByteCount(width, height, levels) ?: return null
        if (payloadLen != expected.toLong() || bytes.size != ETC2_HEADER_BYTES + expected) {
            return null
        }

        val buffer = pool?.acquire(expected) ?: ByteBuffer.allocateDirect(expected)
        try {
            buffer.position(0)
            buffer.limit(expected)
            buffer.put(bytes, ETC2_HEADER_BYTES, expected)
            buffer.position(0)
            buffer.limit(expected)
            return DecodedArt(
                width = width,
                height = height,
                buffer = buffer,
                byteCount = expected,
                variant = variant,
                glFormat = GL_COMPRESSED_RGB8_ETC2,
                levels = levels,
            ) { pool?.release(it) }
        } catch (t: Throwable) {
            pool?.release(buffer)
            throw t
        }
    }
}
