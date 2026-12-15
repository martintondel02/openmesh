package org.openmesh.android.data.pages

import java.security.MessageDigest
import org.openmesh.android.util.Hex
import uniffi.openmesh_ffi.openmeshPageBlockIdHex

/**
 * SHA-256 block ids used by OMPage manifests and the cache.
 *
 * The primary path calls the Rust core's block-id helper through UniFFI so the content address
 * matches the bridge/core byte-for-byte. The JCA fallback keeps pure fixture metadata tooling
 * working when the Rust library is not linked (for example a test that only reads hashes).
 */
object PageHashes {
    fun blockIdHex(bytes: ByteArray): String = try {
        openmeshPageBlockIdHex(bytes)
    } catch (_: LinkageError) {
        sha256HexJca(bytes)
    }

    fun sha256Hex(bytes: ByteArray): String = blockIdHex(bytes)

    private fun sha256HexJca(bytes: ByteArray): String =
        Hex.encode(MessageDigest.getInstance("SHA-256").digest(bytes))

    fun matches(bytes: ByteArray, expectedHex: String): Boolean =
        blockIdHex(bytes).equals(expectedHex.trim(), ignoreCase = true)
}
