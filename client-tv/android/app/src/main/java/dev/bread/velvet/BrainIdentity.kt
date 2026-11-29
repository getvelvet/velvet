package dev.bread.velvet

import java.security.KeyFactory
import java.security.MessageDigest
import java.security.SecureRandom
import java.security.Signature
import java.security.spec.X509EncodedKeySpec
import org.json.JSONObject

internal object BrainIdentity {
    private val random = SecureRandom()
    private val context = "velvet-brain-identity-v1\u0000".toByteArray(Charsets.UTF_8)
    // SubjectPublicKeyInfo for id-ecPublicKey/prime256v1 with a 65-byte SEC1 point.
    private val p256Prefix = "3059301306072a8648ce3d020106082a8648ce3d030107034200".decodeHex()

    data class Proof(val fingerprint: String, val requireAuth: Boolean)

    fun nonce() = ByteArray(32).also(random::nextBytes)

    fun encodeHex(bytes: ByteArray): String = bytes.joinToString("") { "%02x".format(it.toInt() and 0xff) }

    fun verify(nonce: ByteArray, response: JSONObject): Proof {
        val publicKey = response.getString("public_key").decodeHex()
        val requireAuth = response.getBoolean("require_auth")
        val signature = response.getString("signature").decodeHex()
        require(nonce.size == 32 && publicKey.size == 65 && publicKey[0] == 4.toByte()) {
            "Invalid Brain identity proof"
        }
        val key = KeyFactory.getInstance("EC").generatePublic(X509EncodedKeySpec(p256Prefix + publicKey))
        val verifier = Signature.getInstance("SHA256withECDSA")
        verifier.initVerify(key)
        verifier.update(context)
        verifier.update(nonce)
        verifier.update(if (requireAuth) 1.toByte() else 0.toByte())
        require(verifier.verify(signature)) { "Invalid Brain identity signature" }
        return Proof(encodeHex(MessageDigest.getInstance("SHA-256").digest(publicKey)), requireAuth)
    }

    private fun String.decodeHex(): ByteArray {
        require(length % 2 == 0)
        return ByteArray(length / 2) { substring(it * 2, it * 2 + 2).toInt(16).toByte() }
    }
}
