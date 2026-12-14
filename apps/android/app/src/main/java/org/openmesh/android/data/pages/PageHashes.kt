package org.openmesh.android.data.pages

import java.security.MessageDigest
import org.openmesh.android.util.Hex

/** SHA-256 block ids used by the OMPage fixture replay and the demo provenance label. */
object PageHashes {
    fun sha256Hex(bytes: ByteArray): String =
        Hex.encode(MessageDigest.getInstance("SHA-256").digest(bytes))

    fun matches(bytes: ByteArray, expectedHex: String): Boolean =
        sha256Hex(bytes).equals(expectedHex.trim(), ignoreCase = true)
}
