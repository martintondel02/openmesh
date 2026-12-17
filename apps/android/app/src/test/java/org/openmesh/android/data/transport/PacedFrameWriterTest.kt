package org.openmesh.android.data.transport

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.Job
import kotlinx.coroutines.test.StandardTestDispatcher
import kotlinx.coroutines.test.TestScope
import kotlinx.coroutines.test.advanceTimeBy
import kotlinx.coroutines.test.advanceUntilIdle
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.After
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Before
import org.junit.Test
import org.openmesh.android.util.MeshLog

/**
 * JVM tests for [PacedFrameWriter] on a virtual clock (`kotlinx-coroutines-test`): the write time of
 * a frame is the virtual instant the sink's send returned, exactly like the bridge's pacer.
 *
 * Sequencing note: the writer coroutine only runs when the test yields (`advanceUntilIdle`), so
 * frames submitted in a row before the first yield are all pending at the first decision.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class PacedFrameWriterTest {

    private val previousSink = MeshLog.sink
    private val lines = mutableListOf<String>()
    private val writers = mutableListOf<PacedFrameWriter>()

    @Before
    fun captureLogs() {
        MeshLog.sink = MeshLog.Sink { _, message, _ -> lines += message }
    }

    @After
    fun restoreLogs() {
        writers.forEach { it.stop() }
        MeshLog.sink = previousSink
    }

    /** Records `(bytes, virtual write time)` per attempt; the write time is read after [send] returned. */
    private class FakeSink(private val clock: () -> Long) : PacedFrameWriter.Sink {
        var usable = true
        var failWrites = false
        val attempts = mutableListOf<Pair<ByteArray, Long>>()

        override fun isUsable(): Boolean = usable

        override fun dropReason(): String = "link down"

        override suspend fun send(frame: ByteArray) {
            val at = clock()
            attempts += frame to at
            if (failWrites) throw IllegalStateException("write failed")
        }

        fun times(): List<Long> = attempts.map { it.second }
        fun marks(): List<Int> = attempts.map { it.first[MARK].toInt() }
        fun isAckAt(index: Int): Boolean = isAckFrame(attempts[index].first)
    }

    private companion object {
        /** Synthetic frames carry a test mark in body byte 8 (offset 30). */
        const val MARK = 30
    }

    private fun frame(type: Int, flags: Int = OmpHeader.FLAG_ENCRYPTED, payloadFlags: Int = 0, mark: Int = 0): ByteArray =
        ByteArray(198).also { bytes ->
            bytes[0] = ((1 shl 5) or type).toByte()
            // Originated frames carry the default TTL (8 for announces): a lower one marks a relay copy.
            val ttl = if (type == OmpHeader.TYPE_ANNOUNCE) OmpHeader.ANNOUNCE_TTL else OmpHeader.DEFAULT_TTL
            bytes[1] = ((ttl shl 4) or flags).toByte()
            bytes[OmpHeader.HEADER_LEN] = payloadFlags.toByte()
            bytes[MARK] = mark.toByte()
        }

    private fun manifest() = frame(OmpHeader.TYPE_DATA, payloadFlags = OmpHeader.PAYLOAD_IS_MANIFEST)
    private fun chunk(mark: Int) = frame(OmpHeader.TYPE_RESOURCE, mark = mark)
    private fun ack(mark: Int) = frame(OmpHeader.TYPE_ACK, mark = mark)
    private fun text(mark: Int) = frame(OmpHeader.TYPE_DATA, payloadFlags = 0, mark = mark)

    private fun TestScope.writer(sink: FakeSink, capacity: Int = PacedFrameWriter.MAX_PENDING_FRAMES) =
        PacedFrameWriter(sink, nowMs = { testScheduler.currentTime }, capacity = capacity)

    /**
     * The writer loop runs on a plain scope backed by the test scheduler (not [TestScope.backgroundScope],
     * whose tasks `advanceUntilIdle` does not reliably run in this setup); virtual time still comes
     * from the scheduler, so writes carry exact virtual instants.
     */
    private fun TestScope.startWriter(sink: FakeSink, capacity: Int = PacedFrameWriter.MAX_PENDING_FRAMES): PacedFrameWriter {
        val scope = CoroutineScope(StandardTestDispatcher(testScheduler) + Job())
        return writer(sink, capacity).also {
            it.start(scope)
            writers += it
        }
    }

    private fun TestScope.now(): Long = testScheduler.currentTime

    private fun logged(part: String): Int = lines.count { it.contains(part) }

    // ------------------------------------------------------------ burst pacing

    /**
     * The measured failure: a 3-frame batch (manifest + two chunks) written back-to-back. Now the
     * first write is immediate (< 1 s) and the next two are ≥ TX_MIN_GAP apart.
     */
    @Test
    fun three_frame_burst_is_written_one_gap_apart() = runTest {
        val sink = FakeSink { now() }
        val writer = startWriter(sink)
        writer.submit(manifest(), peer = null)
        writer.submit(chunk(1))
        writer.submit(chunk(2))
        advanceUntilIdle()

        // Manifest at +0, chunk 1 at +2.7 s; chunk 2's gap slot (+5.4 s) falls inside the
        // receiver's quiet window, so it waits for the window to close at +6.8 s.
        assertEquals(listOf(0L, TxPacing.TX_MIN_GAP_MS, TxPacing.MANIFEST_ACK_HOLD1_END_MS), sink.times())
        assertTrue("first write < 1 s", sink.times()[0] < 1_000L)
        assertTrue("frames are never closer than TX_MIN_GAP", sink.times().zipWithNext().all { (a, b) -> b - a >= TxPacing.TX_MIN_GAP_MS })
        assertEquals("manifest, then its chunks in engine order", listOf(0, 1, 2), sink.marks())
        // One log line per written frame (bench analysis depends on it) and one concise line per
        // hold; metadata only, never a frame body.
        assertEquals(3, logged("radio tx frame size=198 peer="))
        assertTrue(logged("radio tx paced hold_ms=2700 reason=gap") >= 1)
        assertTrue(logged("radio tx paced hold_ms=4100 reason=ack_window") >= 1)
        assertEquals(0, writer.pendingCount)
    }

    /**
     * Manifest + chunk burst: the chunk whose slot falls in [5.0 s, 6.8 s) after the manifest is
     * held until the window closes (≥ 6.8 s).
     */
    @Test
    fun chunk_in_the_receiver_ack_window_is_held_until_the_window_closes() = runTest {
        val sink = FakeSink { now() }
        val writer = startWriter(sink)
        writer.submit(manifest())
        writer.submit(chunk(1))
        writer.submit(chunk(2))
        advanceUntilIdle()

        val manifestAt = sink.times()[0]
        assertEquals(listOf(0L, 2700L, 6800L), sink.times())
        assertTrue(sink.times()[2] - manifestAt >= TxPacing.MANIFEST_ACK_HOLD1_END_MS)
        assertFalse(
            "no write inside the quiet window",
            sink.times().any { (it - manifestAt) in 5000L until 6800L },
        )
        assertTrue(logged("reason=ack_window") >= 1)
        assertEquals(listOf(0, 1, 2), sink.marks())
    }

    /** An ACK queued behind a held chunk is written before it: ACKs bypass the windows, not the gap. */
    @Test
    fun ack_bypasses_the_hold_window_but_respects_the_gap() = runTest {
        val sink = FakeSink { now() }
        val writer = startWriter(sink)
        writer.submit(manifest()) // +0.0 s
        writer.submit(chunk(1)) // +2.7 s
        writer.submit(chunk(2)) // gap slot +5.4 s → inside the receiver's window → held until +6.8 s
        testScheduler.advanceTimeBy(TxPacing.TX_MIN_GAP_MS)
        runCurrent()
        assertEquals("manifest and chunk 1 are out, chunk 2 is held", listOf(0L, 2700L), sink.times())
        // The ACK arrives while chunk 2 is held: written as soon as the gap allows (+5.4 s),
        // ahead of the older chunk; the chunk then follows at its own slot.
        writer.submit(ack(9))
        advanceUntilIdle()

        assertEquals(listOf(0L, 2700L, 5400L, 8100L), sink.times())
        assertEquals(listOf(0, 1, 9, 2), sink.marks())
        assertTrue(sink.isAckAt(2))
        assertFalse(sink.isAckAt(3))

        // An ACK right behind another frame still waits for the gap (now = +8.1 s → +10.8 s).
        assertEquals(8100L, now())
        val submittedAt = now()
        writer.submit(text(3))
        writer.submit(ack(8))
        advanceUntilIdle()
        assertEquals(listOf(0L, 2700L, 5400L, 8100L, 10800L, 13500L), sink.times())
        assertEquals(listOf(0, 1, 9, 2, 8, 3), sink.marks())
        assertTrue(sink.times()[4] - submittedAt >= TxPacing.TX_MIN_GAP_MS)
    }

    // ------------------------------------------------------------ ordering

    @Test
    fun non_ack_frames_keep_engine_order() = runTest {
        val sink = FakeSink { now() }
        val writer = startWriter(sink)
        writer.submit(manifest())
        writer.submit(chunk(1))
        writer.submit(text(2))
        writer.submit(chunk(3))
        writer.submit(text(4))
        advanceUntilIdle()

        assertEquals(listOf(0, 1, 2, 3, 4), sink.marks())
        // Manifest +0; chunk 1 +2.7; text 2's slot (+5.4) is inside the quiet window → +6.8;
        // chunk 3 +9.5 (before the second window at +9.9); text 4 +12.2.
        assertEquals(listOf(0L, 2700L, 6800L, 9500L, 12200L), sink.times())
    }

    @Test
    fun acks_go_first_and_are_fifo_among_themselves() = runTest {
        val sink = FakeSink { now() }
        val writer = startWriter(sink)
        writer.submit(text(0))
        advanceUntilIdle() // text 0 is written at +0 s
        writer.submit(text(1)) // non-ACK due +2.7 s
        writer.submit(ack(2))
        writer.submit(ack(3))
        writer.submit(text(4))
        advanceUntilIdle()

        // ACKs first (FIFO: 2 then 3), then the non-ACK frames in engine order.
        assertEquals(listOf(0, 2, 3, 1, 4), sink.marks())
        assertEquals(listOf(0L, 2700L, 5400L, 8100L, 10800L), sink.times())
    }

    // ------------------------------------------------------------ link down / reconnect

    @Test
    fun frames_while_the_link_is_down_are_dropped_not_queued() = runTest {
        val sink = FakeSink { now() }
        val writer = startWriter(sink)
        sink.usable = false
        assertFalse(writer.submit(text(1)))
        assertFalse(writer.submit(ack(2)))
        assertEquals(0, writer.pendingCount)
        advanceUntilIdle()
        assertTrue("nothing written and nothing buffered", sink.attempts.isEmpty())
        assertEquals(2, logged("radio tx dropped (link down) frame=198"))

        // A frame still waiting for its slot when the link drops is dropped the same way.
        sink.usable = true
        writer.submit(text(3))
        advanceUntilIdle() // text 3 is written at +0 s
        writer.submit(text(4)) // due at +2.7 s
        assertEquals(1, writer.pendingCount)
        sink.usable = false
        advanceUntilIdle()
        assertEquals("only the frames written before the drop reached the radio", listOf(0L), sink.times())
        assertEquals(0, writer.pendingCount)
        assertEquals(3, logged("radio tx dropped (link down) frame=198"))
    }

    @Test
    fun nothing_is_kept_or_reordered_across_a_reconnect() = runTest {
        val sink = FakeSink { now() }
        val writer = startWriter(sink)
        writer.submit(text(1))
        advanceUntilIdle() // text 1 is written at +0 s
        writer.submit(text(2)) // due at +2.7 s
        writer.submit(text(3))
        // Link lost while 2 and 3 wait: they are stale and dropped.
        sink.usable = false
        advanceUntilIdle()
        assertEquals(listOf(0L), sink.times())
        assertEquals(0, writer.pendingCount)

        // Link back + READY handshake: fresh pacer; the next frame goes out immediately and
        // nothing from before the reconnect is written after it.
        sink.usable = true
        writer.restart()
        writer.submit(manifest())
        val submittedAt = now()
        advanceUntilIdle()
        assertEquals(listOf(0L, submittedAt), sink.times())
        assertEquals(listOf(1, 0), sink.marks())
    }

    @Test
    fun failed_write_still_consumes_a_slot_and_is_logged() = runTest {
        val sink = FakeSink { now() }
        val writer = startWriter(sink)
        sink.failWrites = true
        writer.submit(text(1))
        writer.submit(text(2))
        advanceUntilIdle()
        // Both frames were attempted, the second only after the gap, and both failures logged.
        assertEquals(listOf(0L, 2700L), sink.times())
        assertEquals(2, logged("radio tx failed:"))
        assertEquals(0, writer.pendingCount)
        sink.failWrites = false
        writer.submit(text(3))
        advanceUntilIdle()
        assertEquals(listOf(0L, 2700L, 5400L), sink.times())
    }

    // ------------------------------------------------------------ bounded queue

    @Test
    fun queue_overflow_drops_the_oldest_non_ack_frame() = runTest {
        val sink = FakeSink { now() }
        val writer = startWriter(sink, capacity = 3)
        writer.submit(ack(0))
        advanceUntilIdle() // the ACK is written at +0 s
        writer.submit(text(1))
        writer.submit(text(2))
        writer.submit(text(3)) // queue full
        writer.submit(text(4)) // oldest non-ACK (1) dropped with a warning
        assertEquals(3, writer.pendingCount)
        assertEquals(1, logged("radio tx queue full: dropped oldest frame size=198 pending=3"))
        advanceUntilIdle()
        assertEquals(listOf(0, 2, 3, 4), sink.marks())
    }

    @Test
    fun queue_overflow_never_drops_an_ack_silently() = runTest {
        val sink = FakeSink { now() }
        val writer = writer(sink, capacity = 2)
        writer.start(CoroutineScope(StandardTestDispatcher(testScheduler) + Job()))
        writers += writer
        // Three ACKs before the writer runs: the queue (2) holds only ACKs, so the oldest ACK is
        // dropped — with a warning, never silently.
        writer.submit(ack(1))
        writer.submit(ack(2))
        writer.submit(ack(3))
        assertEquals(2, writer.pendingCount)
        assertEquals(1, logged("radio tx queue full: dropped oldest ACK frame size=198 pending=2"))
        advanceUntilIdle()
        assertEquals(listOf(2, 3), sink.marks())
    }
    /**
     * Relay copies of a received burst are released together; the second and third follow the
     * first without the gap (the gap is for frames that make a receiver answer), while a frame the
     * node originates itself still waits for the gap after the run.
     */
    @Test
    fun relay_copies_go_out_back_to_back() = runTest {
        val sink = FakeSink { now() }
        val writer = startWriter(sink)
        fun relay(mark: Int): ByteArray = frame(OmpHeader.TYPE_RESOURCE, mark = mark).also {
            it[1] = ((4 shl 4) or OmpHeader.FLAG_ENCRYPTED).toByte()
        }
        writer.submit(frame(OmpHeader.TYPE_ANNOUNCE, flags = 0, mark = 9))
        advanceUntilIdle()
        writer.submit(relay(1))
        writer.submit(relay(2))
        writer.submit(relay(3))
        writer.submit(text(4))
        advanceUntilIdle()
        assertEquals(listOf(0L, TxPacing.TX_MIN_GAP_MS), sink.times().take(2))
        val relayTimes = sink.times().drop(1).take(3)
        assertTrue("relay copies back-to-back: ${relayTimes}", relayTimes.zipWithNext().all { (a, b) -> b - a < TxPacing.TX_MIN_GAP_MS })
        assertEquals(
            "the originated frame waits for the gap after the run",
            relayTimes.last() + TxPacing.TX_MIN_GAP_MS,
            sink.times().last(),
        )
        assertEquals(listOf(9, 1, 2, 3, 4), sink.marks())
    }
}
