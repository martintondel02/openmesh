package org.openmesh.android.util

import kotlinx.coroutines.flow.take
import kotlinx.coroutines.flow.toList
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test

/** ADR-0017 §2.6: control events are never silently dropped under buffer pressure. */
class ReliableEventQueueTest {

    @Test
    fun `offers before any collector are all delivered`() = runBlocking {
        val queue = ReliableEventQueue<String>()
        repeat(500) { queue.offer("event-$it") }
        assertEquals(500, queue.size)

        val received = withTimeout(5_000) { queue.flow.take(500).toList() }
        assertEquals(500, received.size)
        assertEquals("event-0", received.first())
        assertEquals("event-499", received.last())
        queue.close()
    }

    @Test
    fun `a large burst is delivered in offer order`() = runBlocking {
        val queue = ReliableEventQueue<Int>()
        repeat(50) { queue.offer(it) }
        val received = withTimeout(5_000) { queue.flow.take(50).toList() }
        assertEquals((0 until 50).toList(), received)
        queue.close()
    }

    @Test
    fun `close drains the tail and then completes`() = runBlocking {
        val queue = ReliableEventQueue<String>()
        repeat(10) { queue.offer("tail-$it") }
        queue.close()
        val received = withTimeout(5_000) { queue.flow.toList() }
        assertEquals(10, received.size)
        assertEquals("tail-9", received.last())
    }

    @Test
    fun `concurrent producers do not lose events`() = runBlocking {
        val queue = ReliableEventQueue<Int>()
        val threads = (0 until 8).map { worker ->
            Thread {
                repeat(100) { queue.offer(worker * 100 + it) }
            }.apply { start() }
        }
        threads.forEach { it.join() }
        val received = withTimeout(5_000) { queue.flow.take(800).toList() }
        assertEquals(800, received.size)
        assertEquals(800, received.toSet().size)
        queue.close()
    }

    @Test
    fun `closed queue rejects new offers instead of pretending to deliver`() {
        val queue = ReliableEventQueue<String>()
        queue.close()
        assertTrue(!queue.offer("too-late"))
    }
}
