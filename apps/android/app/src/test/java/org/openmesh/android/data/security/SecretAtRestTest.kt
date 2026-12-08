package org.openmesh.android.data.security

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** Framing rules for secrets at rest (the Keystore-backed wrap itself is device-tested). */
class SecretAtRestTest {
    @Test
    fun wrappedValuesCarryAStablePrefix() {
        val stored = SecretAtRest.encode("base64ciphertext")
        assertTrue(SecretAtRest.isWrapped(stored))
        assertEquals("base64ciphertext", SecretAtRest.payload(stored))
        assertEquals(stored, SecretAtRest.encode(SecretAtRest.payload(stored)))
    }

    @Test
    fun legacyPlaintextIsNotTreatedAsWrapped() {
        val legacy = "openmesh://channel?name=Field&psk=abc"
        assertFalse(SecretAtRest.isWrapped(legacy))
        // Payload() is only meaningful for wrapped values; callers keep legacy text unchanged.
        assertEquals(legacy, SecretAtRest.payload(legacy))
    }

    @Test
    fun payloadDoesNotStripPrefixesFromTheCiphertext() {
        val stored = SecretAtRest.encode("enc:v1:nested")
        assertEquals("enc:v1:nested", SecretAtRest.payload(stored))
    }
}
