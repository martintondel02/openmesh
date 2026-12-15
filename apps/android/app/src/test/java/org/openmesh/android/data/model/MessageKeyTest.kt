package org.openmesh.android.data.model

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNotEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** ADR-0017 §2.1: message/media cache keys are `(sender_node_id, msg_id)` end to end. */
class MessageKeyTest {

    private fun message(sender: String, id: Long, text: String? = null, outgoing: Boolean = false) = Message(
        id = id,
        peerId = "c63c92c033aac7b9",
        fromId = sender,
        toId = "c63c92c033aac7b9",
        kind = MessageKind.TEXT,
        text = text,
        sentAtMs = 1_000,
        outgoing = outgoing,
        delivery = DeliveryState.DELIVERED,
    )

    @Test
    fun `the same message id from two senders produces different keys and attachment names`() {
        val a = MessageKey.of("aaaaaaaaaaaaaaaa", 42)
        val b = MessageKey.of("bbbbbbbbbbbbbbbb", 42)
        assertNotEquals(a, b)
        assertNotEquals(a.attachmentId, b.attachmentId)
        // Both are stable/deterministic, so a lookup always lands on the same file.
        assertEquals(a.attachmentId, MessageKey.of("AAAAAAAAAAAAAAAA", 42).attachmentId)
    }

    @Test
    fun `attachment names are filesystem safe and never the raw sender`() {
        val key = MessageKey.of("../evil sender/with spaces", 7)
        assertFalse(key.attachmentId.contains('/'))
        assertFalse(key.attachmentId.contains(' '))
        assertFalse(key.attachmentId.contains("evil"))
        assertTrue(key.attachmentId.startsWith("att_"))
        assertTrue(key.attachmentId.endsWith("_7"))
    }

    @Test
    fun `sender ids are normalised and blanks fall back to unknown`() {
        assertEquals("aabbccddeeff0011", MessageKey.of("  AABBCCDDEEFF0011 ", 1).senderId)
        assertEquals(MessageKey.UNKNOWN_SENDER, MessageKey.of("", 1).senderId)
        assertEquals(MessageKey.UNKNOWN_SENDER, MessageKey.of(null, 1).senderId)
    }

    @Test
    fun `legacy attachment id is still addressable but distinct from the scoped name`() {
        val key = MessageKey.of("aaaaaaaaaaaaaaaa", 42)
        assertEquals("att_42", MessageKey.legacyAttachmentId(42))
        assertNotEquals(MessageKey.legacyAttachmentId(42), key.attachmentId)
    }

    @Test
    fun `message key extension uses the sender field`() {
        assertEquals(MessageKey.of("aaaaaaaaaaaaaaaa", 9), message("aaaaaaaaaaaaaaaa", 9).key)
    }

    @Test
    fun `cache keeps both senders' rows for a reused id`() {
        val first = message("aaaaaaaaaaaaaaaa", 42, text = "from A")
        val second = message("bbbbbbbbbbbbbbbb", 42, text = "from B")
        val thread = MessageBook.upsert(MessageBook.upsert(emptyList(), first), second)
        assertEquals(2, thread.size)
        assertEquals("from A", MessageBook.find(listOf(thread), first.key)?.text)
        assertEquals("from B", MessageBook.find(listOf(thread), second.key)?.text)
    }

    @Test
    fun `upsert only replaces the matching sender`() {
        val a = message("aaaaaaaaaaaaaaaa", 42, text = "A v1")
        val b = message("bbbbbbbbbbbbbbbb", 42, text = "B v1")
        val a2 = a.copy(text = "A v2")
        val thread = MessageBook.upsert(MessageBook.upsert(MessageBook.upsert(emptyList(), a), b), a2)
        assertEquals(2, thread.size)
        assertEquals("A v2", MessageBook.find(listOf(thread), a.key)?.text)
        assertEquals("B v1", MessageBook.find(listOf(thread), b.key)?.text)
    }

    @Test
    fun `lookup by one sender never returns the other sender's row`() {
        val a = message("aaaaaaaaaaaaaaaa", 42, text = "from A")
        val b = message("bbbbbbbbbbbbbbbb", 42, text = "from B")
        val threads = listOf(listOf(a), listOf(b))
        assertEquals(a, MessageBook.find(threads, MessageKey.of("aaaaaaaaaaaaaaaa", 42)))
        assertEquals(b, MessageBook.find(threads, MessageKey.of("bbbbbbbbbbbbbbbb", 42)))
        assertNull(MessageBook.find(threads, MessageKey.of("cccccccccccccccc", 42)))
    }

    @Test
    fun `a different sender reusing the id is never merged into an outgoing row`() {
        val own = message("aaaaaaaaaaaaaaaa", 42, outgoing = true, text = "mine")
        val sameSenderEcho = message("aaaaaaaaaaaaaaaa", 42, text = "mine")
        assertEquals(own, MessageBook.findForIncoming(listOf(own), sameSenderEcho))

        // Another sender's message with the same numeric id is a distinct message (data safety
        // wins over the old id-only echo merge; a real loopback echo carries our own sender id).
        val other = message("bbbbbbbbbbbbbbbb", 42, text = "theirs")
        assertNull(MessageBook.findForIncoming(listOf(own), other))
    }
}
