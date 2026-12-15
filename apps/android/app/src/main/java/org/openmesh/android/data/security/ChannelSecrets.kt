package org.openmesh.android.data.security

import java.util.Base64

/**
 * PSK-bearing material at rest (ADR-0017 §2.3).
 *
 * Channel invite URLs embed the channel PSK (`…&psk=…`). They are stored wrapped with the existing
 * Keystore AES-GCM helper (`enc:v1:` prefix) and unwrapped on read. Legacy plaintext rows stay
 * readable and are re-wrapped on the next write. A failed unwrap is reported as [SecretRead.Unreadable]
 * with a user-facing reason — it is never turned into "no invite" and never drops the channel.
 */
class ChannelSecretStore(private val cipher: SecretCipher) {

    /** Encrypt a value for persistence. Null stays null (no invite for this channel). */
    suspend fun seal(plain: String?): String? = cipher.seal(plain)

    /** Read a persisted value, classifying legacy/wrapped/unreadable rows. */
    suspend fun read(stored: String?): SecretRead {
        if (stored.isNullOrEmpty()) return SecretRead.Absent
        if (!SecretAtRest.isWrapped(stored)) return SecretRead.Plaintext(stored)
        val opened = cipher.open(stored)
        return if (opened == null) {
            SecretRead.Unreadable(UNREADABLE_MESSAGE)
        } else {
            SecretRead.Wrapped(opened)
        }
    }

    /**
     * Re-wrap a legacy plaintext row. Returns the sealed value for plaintext input, the input for
     * already-wrapped values, and null when the row is absent or unreadable (the latter must be
     * surfaced, not overwritten).
     */
    suspend fun rewrap(stored: String?): String? = when (val read = read(stored)) {
        is SecretRead.Plaintext -> seal(read.value)
        is SecretRead.Wrapped -> stored
        SecretRead.Absent, is SecretRead.Unreadable -> null
    }

    /** Engine-state export contains channel keys, so it is wrapped with the same helper. */
    suspend fun sealBytes(bytes: ByteArray): String? =
        cipher.seal(Base64.getEncoder().encodeToString(bytes))

    /** Read a wrapped/legacy engine-state blob. Legacy plaintext base64 is decoded as-is. */
    suspend fun readBytes(stored: String?): BytesRead {
        if (stored.isNullOrEmpty()) return BytesRead.Absent
        val plain = if (SecretAtRest.isWrapped(stored)) {
            cipher.open(stored) ?: return BytesRead.Unreadable(UNREADABLE_MESSAGE)
        } else {
            stored
        }
        val bytes = runCatching { Base64.getDecoder().decode(plain) }.getOrNull()
            ?: return BytesRead.Unreadable(STATE_UNREADABLE_MESSAGE)
        return BytesRead.Available(bytes, legacyPlaintext = !SecretAtRest.isWrapped(stored))
    }

    companion object {
        const val UNREADABLE_MESSAGE =
            "A saved channel key could not be unlocked on this device. The channel is kept; " +
                "rejoin it with a fresh invite if sending fails."
        const val STATE_UNREADABLE_MESSAGE =
            "Saved channel keys could not be unlocked on this device. Channels are kept; " +
                "rejoin any that stop working with a fresh invite."
    }
}

/** Result of reading a persisted secret; never collapses "failed" into "absent". */
sealed interface SecretRead {
    data object Absent : SecretRead
    data class Plaintext(val value: String) : SecretRead
    data class Wrapped(val value: String) : SecretRead
    data class Unreadable(val message: String) : SecretRead
}

/** Result of reading the wrapped engine-state blob. */
sealed interface BytesRead {
    data object Absent : BytesRead

    /** [legacyPlaintext] is true for rows written before ADR-0017; re-wrap on the next write. */
    data class Available(val bytes: ByteArray, val legacyPlaintext: Boolean) : BytesRead
    data class Unreadable(val message: String) : BytesRead
}
