package dev.bread.velvet

import okhttp3.OkHttpClient
import okhttp3.mockwebserver.Dispatcher
import okhttp3.mockwebserver.MockResponse
import okhttp3.mockwebserver.MockWebServer
import okhttp3.mockwebserver.RecordedRequest
import okio.Buffer
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import org.junit.runner.RunWith
import org.robolectric.RobolectricTestRunner
import org.robolectric.annotation.Config
import java.nio.ByteBuffer
import java.nio.ByteOrder
import java.util.concurrent.CopyOnWriteArrayList
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit

@RunWith(RobolectricTestRunner::class)
@Config(sdk = [28])
class Etc2ArtTest {

    private fun makeVet2(width: Int, height: Int, levels: Int): ByteArray {
        val payloadLen = Etc2Art.etc2ByteCount(width, height, levels)!!
        val out = ByteArray(Etc2Art.ETC2_HEADER_BYTES + payloadLen)
        val bb = ByteBuffer.wrap(out).order(ByteOrder.LITTLE_ENDIAN)
        bb.put('V'.code.toByte())
        bb.put('E'.code.toByte())
        bb.put('T'.code.toByte())
        bb.put('2'.code.toByte())
        bb.put(Etc2Art.ETC2_CONTAINER_VERSION.toByte())
        bb.put(Etc2Art.ETC2_FORMAT_RGB8_ETC2.toByte())
        bb.put(levels.toByte())
        bb.put(0.toByte())
        bb.putShort(width.toShort())
        bb.putShort(height.toShort())
        bb.putInt(payloadLen)
        for (i in 0 until payloadLen) {
            out[Etc2Art.ETC2_HEADER_BYTES + i] = (i and 0xFF).toByte()
        }
        return out
    }

    @Test
    fun byteCountsMatchVelvetVariantsAndRejectInvalidBounds() {
        assertEquals(90_912, Etc2Art.etc2ByteCount(300, 450, 9))
        assertEquals(153_960, Etc2Art.etc2ByteCount(640, 360, 10))
        assertEquals(460_800, Etc2Art.etc2ByteCount(1280, 720, 1))
        assertNull(Etc2Art.etc2ByteCount(0, 450, 1))
        assertNull(Etc2Art.etc2ByteCount(300, 450, 0))
        assertNull(Etc2Art.etc2ByteCount(300, 450, 10))
        assertNull(Etc2Art.etc2ByteCount(4097, 64, 1))
    }

    @Test
    fun parseIntoValidatesContainerAndUsesPooledDirectBuffer() {
        val pool = DirectBufferPool()
        val raw = makeVet2(300, 450, 9)
        val art = Etc2Art.parseInto(raw, ArtVariant.POSTER, pool)
        assertNotNull(art)
        art!!
        assertEquals(300, art.width)
        assertEquals(450, art.height)
        assertEquals(90_912, art.byteCount)
        assertEquals(Etc2Art.GL_COMPRESSED_RGB8_ETC2, art.glFormat)
        assertEquals(9, art.levels)
        assertTrue(art.isCompressed)
        assertTrue(art.buffer.isDirect)
        art.release()
        assertEquals(1, pool.pooledCount)

        // Rejects clearlogos, truncated payloads, bad version, non-zero flags.
        assertNull(Etc2Art.parseInto(raw, ArtVariant.CLEARLOGO, pool))
        assertNull(Etc2Art.parseInto(raw.copyOf(raw.size - 1), ArtVariant.POSTER, pool))
        val badVer = raw.copyOf().also { it[4] = 2 }
        assertNull(Etc2Art.parseInto(badVer, ArtVariant.POSTER, pool))
        val badFlags = raw.copyOf().also { it[7] = 1 }
        assertNull(Etc2Art.parseInto(badFlags, ArtVariant.POSTER, pool))
    }

    @Test
    fun lanHostDetectionExcludesTailscaleAndPublicHosts() {
        assertTrue(BrainUrls.isLanUrl("http://127.0.0.1:7420"))
        assertTrue(BrainUrls.isLanUrl("http://localhost:7420"))
        assertTrue(BrainUrls.isLanUrl("http://192.168.1.20:7420"))
        assertTrue(BrainUrls.isLanUrl("http://10.0.0.5:7420"))
        assertTrue(BrainUrls.isLanUrl("http://172.16.4.2:7420"))
        assertTrue(BrainUrls.isLanUrl("http://169.254.1.2:7420"))
        assertTrue(BrainUrls.isLanUrl("http://velvet-brain.local:7420"))
        assertTrue(BrainUrls.isLanUrl("http://velvet-brain.lan:7420"))
        assertTrue(BrainUrls.isLanUrl("http://[::1]:7420"))
        assertTrue(BrainUrls.isLanUrl("http://[fe80::1]:7420"))
        assertTrue(BrainUrls.isLanUrl("http://[fd12:3456:789a::1]:7420"))
        assertFalse(BrainUrls.isLanUrl("http://100.64.0.12:7420"))
        assertFalse(BrainUrls.isLanUrl("http://[fd7a:115c:a1e0::1234]:7420"))
        assertFalse(BrainUrls.isLanUrl("http://[2001:db8::1]:7420"))
        assertFalse(BrainUrls.isLanUrl("https://velvet.tail1234.ts.net"))
        assertFalse(BrainUrls.isLanUrl("https://image.tmdb.org"))
    }

    @Test
    fun loaderRequestsEtc2OnLanForOpaqueVariantsAndKeepsKeyUnchanged() {
        val server = MockWebServer()
        val paths = CopyOnWriteArrayList<String>()
        val vet2Poster = makeVet2(16, 16, 5)
        server.dispatcher = object : Dispatcher() {
            override fun dispatch(request: RecordedRequest): MockResponse {
                val p = request.path.orEmpty()
                paths += p
                return if (p.endsWith("?fmt=etc2") && "/poster/" in p) {
                    MockResponse().setBody(Buffer().write(vet2Poster))
                } else {
                    MockResponse().setBody("fallback-jpeg")
                }
            }
        }
        server.start()
        val delivered = CopyOnWriteArrayList<Pair<String, DecodedArt>>()
        val latch = CountDownLatch(2)
        val loader = ArtworkLoader(OkHttpClient(), { _, _ ->
            DecodedArt(4, 4, ByteArray(4 * 4 * 4))
        }) { key, art, _ ->
            delivered += key to art
            latch.countDown()
        }
        try {
            loader.compressedArt = true
            loader.reset(server.url("/").toString().trimEnd('/'))
            val posterKey = "/api/v1/artwork/poster/${"a".repeat(64)}.webp"
            val logoKey = "/api/v1/artwork/clearlogo/${"b".repeat(64)}.webp"
            loader.request(ArtRequest(posterKey, ArtVariant.POSTER))
            loader.request(ArtRequest(logoKey, ArtVariant.CLEARLOGO))
            assertTrue("timed out waiting for artwork", latch.await(5, TimeUnit.SECONDS))

            assertTrue("poster request should opt into ?fmt=etc2: $paths", paths.contains("$posterKey?fmt=etc2"))
            assertTrue("clearlogo request must never append ?fmt=etc2: $paths", paths.contains(logoKey))

            val poster = delivered.first { it.first == posterKey }.second
            assertTrue(poster.isCompressed)
            assertEquals(Etc2Art.GL_COMPRESSED_RGB8_ETC2, poster.glFormat)
            assertEquals(5, poster.levels)
            poster.release()

            val logo = delivered.first { it.first == logoKey }.second
            assertFalse(logo.isCompressed)
            logo.release()
        } finally {
            loader.shutdown()
            runCatching { server.shutdown() }
        }
    }
}
