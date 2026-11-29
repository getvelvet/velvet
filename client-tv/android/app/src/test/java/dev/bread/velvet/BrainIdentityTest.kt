package dev.bread.velvet

import java.security.KeyPairGenerator
import java.security.Signature
import java.security.interfaces.ECPublicKey
import java.security.spec.ECGenParameterSpec
import okhttp3.WebSocket
import okhttp3.WebSocketListener
import okhttp3.mockwebserver.MockResponse
import org.json.JSONObject
import org.junit.Assert.assertEquals
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertThrows
import org.junit.Test

internal class TestBrainIdentity {
    private val keys = KeyPairGenerator.getInstance("EC").apply {
        initialize(ECGenParameterSpec("secp256r1"))
    }.generateKeyPair()

    fun proof(nonce: ByteArray, requireAuth: Boolean): JSONObject {
        val signer = Signature.getInstance("SHA256withECDSA")
        signer.initSign(keys.private)
        signer.update("velvet-brain-identity-v1\u0000".toByteArray())
        signer.update(nonce)
        signer.update(if (requireAuth) 1.toByte() else 0.toByte())
        val publicKey = keys.public as ECPublicKey
        val point = "04" + publicKey.w.affineX.toString(16).padStart(64, '0') +
            publicKey.w.affineY.toString(16).padStart(64, '0')
        return JSONObject()
            .put("public_key", point)
            .put("signature", BrainIdentity.encodeHex(signer.sign()))
            .put("require_auth", requireAuth)
    }

    fun challenge(body: String, requireAuth: Boolean): MockResponse {
        val nonce = JSONObject(body).getString("nonce").chunked(2).map { it.toInt(16).toByte() }.toByteArray()
        return MockResponse().setBody(proof(nonce, requireAuth).toString())
    }
}

internal fun websocketResponse() = MockResponse().withWebSocketUpgrade(object : WebSocketListener() {
    override fun onClosing(webSocket: WebSocket, code: Int, reason: String) {
        webSocket.close(1000, null)
    }
})

class BrainIdentityTest {
    @Test
    fun aValidProofPinsTheKeyAndRejectsTamperingAndReplay() {
        val brain = TestBrainIdentity()
        val nonce = BrainIdentity.nonce()
        val proof = brain.proof(nonce, true)
        val pinned = BrainIdentity.verify(nonce, proof)
        assertEquals(64, pinned.fingerprint.length)
        assertEquals(true, pinned.requireAuth)

        val fresh = BrainIdentity.nonce()
        assertEquals(pinned.fingerprint, BrainIdentity.verify(fresh, brain.proof(fresh, false)).fingerprint)
        assertNotEquals(pinned.fingerprint, BrainIdentity.verify(fresh, TestBrainIdentity().proof(fresh, true)).fingerprint)
        assertThrows(IllegalArgumentException::class.java) { BrainIdentity.verify(fresh, proof) }
        proof.put("require_auth", false)
        assertThrows(IllegalArgumentException::class.java) { BrainIdentity.verify(nonce, proof) }
    }
}
