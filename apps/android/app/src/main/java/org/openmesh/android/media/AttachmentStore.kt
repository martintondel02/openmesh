package org.openmesh.android.media

import java.io.File
import java.io.FileOutputStream
import java.security.MessageDigest

/**
 * Crash-safe attachment storage (ADR-0017 §2.4).
 *
 * Writes go to `<name>.part`, are flushed with `fd.sync()` and only then renamed over the final
 * name, so a crash mid-write can never leave a truncated file that later reads as valid. Startup
 * calls [discardStaleParts]. Readers verify the stored length and SHA-256 before use and report a
 * corrupt file explicitly instead of handing damaged bytes to a decoder.
 */
class AttachmentStore(private val dir: File) {

    data class Stored(val file: File, val sizeBytes: Int, val sha256: String)

    sealed interface ReadResult {
        data class Ok(val file: File) : ReadResult
        data class Missing(val name: String) : ReadResult
        data class Corrupt(val name: String, val reason: String) : ReadResult
    }

    /** Atomically store [data] under [name]; returns the verified metadata to persist. */
    fun write(name: String, data: ByteArray): Result<Stored> = runCatching {
        require(isPlainName(name)) { "invalid attachment name" }
        dir.mkdirs()
        val target = File(dir, name)
        val part = File(dir, "$name.part")
        try {
            FileOutputStream(part).use { stream ->
                stream.write(data)
                stream.flush()
                stream.fd.sync()
            }
            if (!part.renameTo(target)) {
                throw java.io.IOException("could not rename ${part.name} to ${target.name}")
            }
            Stored(target, data.size, sha256(data))
        } catch (e: Throwable) {
            runCatching { part.delete() }
            throw e
        }
    }

    /**
     * Resolve and verify a stored attachment. [expectedSize]/[expectedSha256] come from the
     * persisted message row; when absent (legacy rows) only existence is checked.
     */
    fun read(name: String, expectedSize: Int? = null, expectedSha256: String? = null): ReadResult {
        if (!isPlainName(name)) return ReadResult.Corrupt(name, "invalid attachment name")
        val file = File(dir, name)
        if (!file.isFile) return ReadResult.Missing(name)
        if (expectedSize != null && file.length() != expectedSize.toLong()) {
            return ReadResult.Corrupt(
                name,
                "stored length ${file.length()} != expected $expectedSize",
            )
        }
        if (!expectedSha256.isNullOrBlank()) {
            val actual = runCatching { sha256(file.readBytes()) }.getOrNull()
                ?: return ReadResult.Corrupt(name, "could not read attachment bytes")
            if (!actual.equals(expectedSha256, ignoreCase = true)) {
                return ReadResult.Corrupt(name, "checksum mismatch")
            }
        }
        return ReadResult.Ok(file)
    }

    /** Delete every leftover `*.part` file from an interrupted write; returns the count removed. */
    fun discardStaleParts(): Int {
        val parts = dir.listFiles { file -> file.isFile && file.name.endsWith(PART_SUFFIX) } ?: return 0
        var removed = 0
        for (part in parts) if (runCatching { part.delete() }.getOrDefault(false)) removed += 1
        return removed
    }

    fun delete(name: String) {
        if (!isPlainName(name)) return
        runCatching { File(dir, name).delete() }
        runCatching { File(dir, "$name$PART_SUFFIX").delete() }
    }

    fun file(name: String): File = File(dir, name)

    companion object {
        const val PART_SUFFIX = ".part"

        fun sha256(data: ByteArray): String =
            MessageDigest.getInstance("SHA-256").digest(data).joinToString(DIGEST_SEPARATOR) {
                "%02x".format(it)
            }

        private const val DIGEST_SEPARATOR = ""

        /** Attachment names are generated internally; reject separators/empty names defensively. */
        fun isPlainName(name: String): Boolean =
            name.isNotBlank() && !name.contains('/') && !name.contains('\\') && name != ".."
    }
}
