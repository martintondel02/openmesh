package org.openmesh.android.data.security

import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotNull
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test
import java.util.Base64

/**
 * ADR-0017 §2.3: invite URLs (PSK material) are wrapped at rest, legacy plaintext stays readable,
 * legacy rows are re-wrapped on the next write and a failed unwrap is a visible error.
 */
class ChannelSecretsTest {

    /** Reversible stand-in for the Keystore AES-GCM helper (the real one is device-tested). */
    private class FakeCipher : SecretCipher {
        override suspend fun seal(plain: String?): String? =
            plain?.let { "enc:v1:" + Base64.getEncoder().encodeToString(it.toByteArray()) }

        override suspend fun open(stored: String?): String? {
            if (stored == null || !stored.startsWith("enc:v1:")) return stored
            val payload = stored.removePrefix("enc:v1:")
            if (payload == "corrupt") return null
            return runCatching { String(Base64.getDecoder().decode(payload)) }.getOrNull()
        }
    }

    private val store = ChannelSecretStore(FakeCipher())
    private val invite = "openmesh://channel?name=Field&id=aabbccddeeff0011&psk=c2VjcmV0LXBzaw"

    @Test
    fun `wrap then read round-trips and carries the enc v1 prefix`() = runTest {
        val sealed = store.seal(invite)
        assertNotNull(sealed)
        assertTrue(sealed!!.startsWith("enc:v1:"))
        assertFalse(sealed.contains("psk=c2VjcmV0LXBzaw"))
        val read = store.read(sealed)
        assertTrue(read is SecretRead.Wrapped)
        assertEquals(invite, (read as SecretRead.Wrapped).value)
    }

    @Test
    fun `legacy plaintext rows stay readable`() = runTest {
        val read = store.read(invite)
        assertTrue(read is SecretRead.Plaintext)
        assertEquals(invite, (read as SecretRead.Plaintext).value)
    }

    @Test
    fun `legacy plaintext is re-wrapped on the next write`() = runTest {
        val resealed = store.rewrap(invite)
        assertNotNull(resealed)
        assertTrue(resealed!!.startsWith("enc:v1:"))
        assertEquals(invite, (store.read(resealed) as SecretRead.Wrapped).value)
    }

    @Test
    fun `already wrapped rows are not re-wrapped`() = runTest {
        val sealed = store.seal(invite)
        assertEquals(sealed, store.rewrap(sealed))
        assertNull(store.rewrap(null))
    }

    @Test
    fun `a failed unwrap is distinguishable from an absent invite`() = runTest {
        val failed = store.read("enc:v1:corrupt")
        assertTrue(failed is SecretRead.Unreadable)
        assertTrue((failed as SecretRead.Unreadable).message.isNotBlank())
        assertTrue(store.read(null) is SecretRead.Absent)
        assertTrue(store.read("") is SecretRead.Absent)
        // Re-wrapping a failed row returns null (the caller must surface it, not overwrite it).
        assertNull(store.rewrap("enc:v1:corrupt"))
    }

    @Test
    fun `engine state blobs are wrapped and legacy base64 is still readable`() = runTest {
        val bytes = ByteArray(128) { (it * 7).toByte() }
        val sealed = store.sealBytes(bytes)
        assertNotNull(sealed)
        assertTrue(sealed!!.startsWith("enc:v1:"))
        val read = store.readBytes(sealed)
        assertTrue(read is BytesRead.Available)
        assertEquals(bytes.toList(), (read as BytesRead.Available).bytes.toList())
        assertFalse(read.legacyPlaintext)

        val legacy = Base64.getEncoder().encodeToString(bytes)
        val legacyRead = store.readBytes(legacy)
        assertTrue(legacyRead is BytesRead.Available)
        assertTrue((legacyRead as BytesRead.Available).legacyPlaintext)
        assertEquals(bytes.toList(), legacyRead.bytes.toList())
    }

    @Test
    fun `an unreadable engine state blob is a visible error not a silent reset`() = runTest {
        val read = store.readBytes("enc:v1:corrupt")
        assertTrue(read is BytesRead.Unreadable)
        assertTrue((read as BytesRead.Unreadable).message.isNotBlank())
        assertTrue(store.readBytes(null) is BytesRead.Absent)
        assertTrue(store.readBytes("not base64 !!!") is BytesRead.Unreadable)
    }
}
