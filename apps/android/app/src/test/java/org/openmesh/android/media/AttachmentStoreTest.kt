package org.openmesh.android.media

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Rule
import org.junit.Test
import org.junit.rules.TemporaryFolder
import java.io.File

/**
 * ADR-0017 §2.4: attachment writes are `*.part` + fsync + rename, stale parts are discarded on
 * startup, and readers verify stored length/checksum before use.
 */
class AttachmentStoreTest {

    @get:Rule
    val tmp = TemporaryFolder()

    private fun store(): AttachmentStore = AttachmentStore(tmp.newFolder("attachments"))

    @Test
    fun `write is atomic and leaves no part file`() {
        val store = store()
        val bytes = ByteArray(4_096) { (it % 251).toByte() }
        val stored = store.write("att_aabbccddeeff0011_7", bytes).getOrThrow()

        assertTrue(stored.file.isFile)
        assertEquals(bytes.size, stored.file.length().toInt())
        assertEquals(AttachmentStore.sha256(bytes), stored.sha256)
        assertFalse(File(stored.file.parentFile, stored.file.name + AttachmentStore.PART_SUFFIX).exists())
        val read = store.read(stored.file.name, stored.sizeBytes, stored.sha256)
        assertTrue(read is AttachmentStore.ReadResult.Ok)
    }

    @Test
    fun `rewriting the same name replaces the payload atomically`() {
        val store = store()
        store.write("att_x_1", byteArrayOf(1, 2, 3)).getOrThrow()
        val second = store.write("att_x_1", byteArrayOf(9, 8, 7, 6)).getOrThrow()
        val read = store.read("att_x_1", second.sizeBytes, second.sha256) as AttachmentStore.ReadResult.Ok
        org.junit.Assert.assertArrayEquals(byteArrayOf(9, 8, 7, 6), read.file.readBytes())
    }

    @Test
    fun `interrupted write leaves only a part file and is discarded on startup`() {
        val store = store()
        val dir = File(tmp.root, "attachments").apply { mkdirs() }
        // Simulate a crash after the bytes hit the .part file but before the rename.
        File(dir, "att_aabbccddeeff0011_8.part").writeBytes(byteArrayOf(1, 2, 3, 4, 5))

        assertTrue(store.read("att_aabbccddeeff0011_8") is AttachmentStore.ReadResult.Missing)
        assertEquals(1, store.discardStaleParts())
        assertFalse(File(dir, "att_aabbccddeeff0011_8.part").exists())
        assertTrue(store.read("att_aabbccddeeff0011_8") is AttachmentStore.ReadResult.Missing)
    }

    @Test
    fun `discard stale parts never touches complete attachments`() {
        val store = store()
        val stored = store.write("att_keep_1", byteArrayOf(1, 2, 3)).getOrThrow()
        File(stored.file.parentFile, "att_other_2.part").writeBytes(byteArrayOf(9))
        assertEquals(1, store.discardStaleParts())
        assertTrue(stored.file.isFile)
        assertTrue(File(stored.file.parentFile, "att_other_2").exists().not())
    }

    @Test
    fun `a corrupt payload is detected by the checksum`() {
        val store = store()
        val bytes = ByteArray(128) { it.toByte() }
        val stored = store.write("att_aabbccddeeff0011_9", bytes).getOrThrow()
        // Flip one byte, keeping the length identical (a length check alone would miss it).
        val corrupt = stored.file.readBytes().also { it[10] = (it[10] + 1).toByte() }
        stored.file.writeBytes(corrupt)

        val read = store.read(stored.file.name, stored.sizeBytes, stored.sha256)
        assertTrue(read is AttachmentStore.ReadResult.Corrupt)
        assertTrue((read as AttachmentStore.ReadResult.Corrupt).reason.contains("checksum"))
    }

    @Test
    fun `a truncated payload is detected by the stored length`() {
        val store = store()
        val stored = store.write("att_aabbccddeeff0011_10", ByteArray(64) { 7 }).getOrThrow()
        stored.file.writeBytes(stored.file.readBytes().copyOf(16))

        val read = store.read(stored.file.name, stored.sizeBytes, stored.sha256)
        assertTrue(read is AttachmentStore.ReadResult.Corrupt)
        assertTrue((read as AttachmentStore.ReadResult.Corrupt).reason.contains("length"))
    }

    @Test
    fun `legacy rows without checksum still get a length check`() {
        val store = store()
        val stored = store.write("att_11", byteArrayOf(1, 2, 3, 4)).getOrThrow()
        stored.file.writeBytes(byteArrayOf(1, 2))
        assertTrue(store.read("att_11", 4, null) is AttachmentStore.ReadResult.Corrupt)
        assertTrue(store.read("att_11", 2, null) is AttachmentStore.ReadResult.Ok)
    }

    @Test
    fun `missing attachments are reported separately from corrupt ones`() {
        val store = store()
        assertTrue(store.read("att_nope_1", 1, null) is AttachmentStore.ReadResult.Missing)
    }

    @Test
    fun `invalid names are rejected and never escape the attachments directory`() {
        val store = store()
        assertTrue(store.write("../escape", byteArrayOf(1)).isFailure)
        assertTrue(store.read("a/b", 1, null) is AttachmentStore.ReadResult.Corrupt)
        store.delete("../escape")
        assertFalse(File(tmp.root.parentFile, "escape").exists())
    }
}
