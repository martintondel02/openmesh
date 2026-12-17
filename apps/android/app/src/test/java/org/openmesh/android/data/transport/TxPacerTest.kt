package org.openmesh.android.data.transport

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * JVM port of the bridge's pacer tests (`crates/openmesh-bridge/src/transport/serial.rs`):
 * `tx_pacer_gates_later_frames_but_not_the_first`, `tx_pacer_holds_frames_out_of_the_receiver_ack_window`,
 * `tx_pacer_holds_second_receiver_ack_window`, `is_manifest_frame_peeks_at_the_sealed_body_flags`.
 * The phone-side constants and byte peeks MUST equal the bridge's contract.
 */
class TxPacerTest {

    private val t0 = 1_000_000L

    private fun header(type: Int, flags: Int = OmpHeader.FLAG_ENCRYPTED, size: Int = 198): ByteArray =
        ByteArray(size).also { bytes ->
            bytes[0] = ((1 shl 5) or type).toByte()
            bytes[1] = flags.toByte()
        }

    private fun manifestFrame(payloadFlags: Int = OmpHeader.PAYLOAD_IS_MANIFEST): ByteArray =
        header(OmpHeader.TYPE_DATA).also { it[OmpHeader.HEADER_LEN] = payloadFlags.toByte() }

    private fun chunkFrame(): ByteArray = header(OmpHeader.TYPE_RESOURCE, flags = 0)

    // ------------------------------------------------------------ constants

    @Test
    fun constants_match_the_bridge_contract() {
        assertEquals(2700L, TxPacing.TX_MIN_GAP_MS)
        assertEquals(5000L, TxPacing.MANIFEST_ACK_HOLD1_START_MS)
        assertEquals(6800L, TxPacing.MANIFEST_ACK_HOLD1_END_MS)
        assertEquals(9900L, TxPacing.MANIFEST_ACK_HOLD2_START_MS)
        assertEquals(11900L, TxPacing.MANIFEST_ACK_HOLD2_END_MS)
        // Guards from the Rust tests: the gap covers the ~2.2 s manifest stage, the windows sit
        // after the measured ACK air ends and inside the 20 s page waiter.
        assertTrue(TxPacing.TX_MIN_GAP_MS >= 2500L)
        assertTrue(TxPacing.MANIFEST_ACK_HOLD1_END_MS >= 6600L)
        assertTrue(TxPacing.MANIFEST_ACK_HOLD1_START_MS < TxPacing.MANIFEST_ACK_HOLD1_END_MS)
        assertTrue(TxPacing.MANIFEST_ACK_HOLD2_START_MS > TxPacing.MANIFEST_ACK_HOLD1_END_MS)
        assertTrue(TxPacing.MANIFEST_ACK_HOLD2_END_MS >= 11830L)
        assertTrue(TxPacing.MANIFEST_ACK_HOLD2_END_MS < 12500L)
    }

    // ------------------------------------------------------------ gap

    /** Port of `tx_pacer_gates_later_frames_but_not_the_first`. */
    @Test
    fun tx_pacer_gates_later_frames_but_not_the_first() {
        val pacer = TxPacer()
        assertTrue("first frame after connect/idle is immediate", pacer.ready(t0))
        assertTrue("a fresh session (e.g. after a reconnect) starts un-gated", TxPacer().ready(t0))

        pacer.wrote(t0, false)
        assertFalse("no second frame at the same instant", pacer.ready(t0))
        assertFalse("one millisecond short of the gap must still wait", pacer.ready(t0 + TxPacing.TX_MIN_GAP_MS - 1))
        assertTrue("the gate opens exactly TX_MIN_GAP after the previous write", pacer.ready(t0 + TxPacing.TX_MIN_GAP_MS))

        // The gate is measured from the last write, not from the first.
        pacer.wrote(t0 + TxPacing.TX_MIN_GAP_MS, false)
        assertFalse(pacer.ready(t0 + TxPacing.TX_MIN_GAP_MS + 2699))
        assertTrue(pacer.ready(t0 + TxPacing.TX_MIN_GAP_MS + TxPacing.TX_MIN_GAP_MS))
        // A long idle period only makes the gate more open (the next frame is immediate).
        assertTrue(pacer.ready(t0 + 600_000))

        // A clock that goes backwards never opens the gate early (saturating difference).
        assertFalse(TxPacer().also { it.wrote(t0, false) }.ready(t0 - 5_000))

        // reset() = fresh session after a reconnect.
        pacer.reset()
        assertTrue(pacer.ready(t0 + 1))
    }

    /** Port of `tx_pacer_holds_frames_out_of_the_receiver_ack_window`. */
    @Test
    fun tx_pacer_holds_frames_out_of_the_receiver_ack_window() {
        // A manifest written at t0 arms the window; chunk0 at +2.7 is allowed, chunk1 (due at
        // +5.4) is held, and the gate reopens at +6.8.
        val pacer = TxPacer()
        pacer.wrote(t0, true)
        assertFalse("gap still closed at +2.699 s", pacer.ready(t0 + 2699))
        assertTrue("chunk0 at +2.7 s is allowed", pacer.ready(t0 + TxPacing.TX_MIN_GAP_MS))
        pacer.wrote(t0 + TxPacing.TX_MIN_GAP_MS, false)
        assertFalse("chunk1 due at +5.4 s is held out of the receiver's ACK window", pacer.ready(t0 + 5400))
        assertFalse("the hold starts at manifest+5.0 s", pacer.ready(t0 + TxPacing.MANIFEST_ACK_HOLD1_START_MS))
        assertFalse("one millisecond before the window closes must still wait", pacer.ready(t0 + 6799))
        assertTrue("the held frame goes out at manifest+6.8 s", pacer.ready(t0 + TxPacing.MANIFEST_ACK_HOLD1_END_MS))
        pacer.wrote(t0 + TxPacing.MANIFEST_ACK_HOLD1_END_MS, false)
        assertTrue("normal pacing resumes after the held frame", pacer.ready(t0 + 6800 + TxPacing.TX_MIN_GAP_MS))

        // A frame that would be written just before the window (5.1 s) is still held.
        val early = TxPacer()
        early.wrote(t0, true)
        assertTrue("a frame due at +4.9 s is before the window", early.ready(t0 + 4900))
        assertFalse("a frame due at +5.1 s is held", early.ready(t0 + 5100))

        // Non-manifest frames never arm the window.
        val plain = TxPacer()
        plain.wrote(t0, false)
        assertTrue("only manifests arm the window", plain.ready(t0 + 5400))

        // Two manifests 2.7 s apart keep both windows.
        val two = TxPacer()
        two.wrote(t0, true)
        two.wrote(t0 + TxPacing.TX_MIN_GAP_MS, true)
        assertFalse("first window", two.ready(t0 + 5400))
        assertTrue("between the two windows", two.ready(t0 + 7000))
        assertFalse("second window from the second manifest", two.ready(t0 + 8000))
        assertTrue("second window closed at +9.5 s", two.ready(t0 + 9600))
    }

    /** Port of `tx_pacer_holds_second_receiver_ack_window`. */
    @Test
    fun tx_pacer_holds_second_receiver_ack_window() {
        val pacer = TxPacer()
        pacer.wrote(t0, true)
        assertTrue(pacer.ready(t0 + 7200))
        assertTrue("a frame at manifest+9.5 s is before the second window", pacer.ready(t0 + 9500))
        pacer.wrote(t0 + 7200, false)
        assertFalse("the second hold window starts at manifest+9.9 s", pacer.ready(t0 + TxPacing.MANIFEST_ACK_HOLD2_START_MS))
        assertFalse("one millisecond before the second window closes must still wait", pacer.ready(t0 + 11899))
        assertTrue("the held frame goes out at manifest+11.9 s", pacer.ready(t0 + TxPacing.MANIFEST_ACK_HOLD2_END_MS))
        pacer.wrote(t0 + TxPacing.MANIFEST_ACK_HOLD2_END_MS, false)
        assertFalse(pacer.ready(t0 + 11900 + 2699))
        assertTrue(pacer.ready(t0 + 11900 + TxPacing.TX_MIN_GAP_MS))

        // A frame due just before the second window (+9.8 s) is allowed.
        val early = TxPacer()
        early.wrote(t0, true)
        early.wrote(t0 + 7100, false)
        assertTrue(early.ready(t0 + 9800))

        // Non-manifest frames never arm either window.
        val plain = TxPacer()
        plain.wrote(t0, false)
        assertTrue(plain.ready(t0 + 5400))
        assertTrue(plain.ready(t0 + 10000))
        assertTrue(plain.ready(t0 + 11900))
    }

    /** Manifests older than 11.9 s are dropped and at most 4 are remembered. */
    @Test
    fun manifest_memory_is_bounded_to_four_recent_writes() {
        val pacer = TxPacer()
        pacer.wrote(t0, true)
        assertTrue(pacer.inManifestAckWindow(t0 + 5500))
        // Five manifests 100 ms apart: only the last four are remembered, so a time inside the
        // window of the first (and only the first) is no longer held.
        repeat(5) { index -> pacer.wrote(t0 + 20_000 + index * 100L, true) }
        // +5.0 s after the first of the five would be inside its window only; it was forgotten.
        assertFalse("only the last 4 manifests are remembered", pacer.inManifestAckWindow(t0 + 25_000))
        assertTrue("the newest manifest still arms its window", pacer.inManifestAckWindow(t0 + 20_400 + 5000))
        // A manifest written 11.9 s after an earlier one drops it from the bookkeeping (both of
        // its windows are over by then), which keeps the window check cheap during a long transfer.
        val aged = TxPacer()
        aged.wrote(t0, true)
        aged.wrote(t0 + TxPacing.MANIFEST_ACK_HOLD2_END_MS, true)
        assertTrue(aged.ready(t0 + 11900 + 2700))
    }

    // ------------------------------------------------------------ nextReadyMs

    @Test
    fun next_ready_ms_agrees_with_ready_and_skips_windows() {
        assertNull(TxPacer().nextReadyMs(t0, ack = false))

        val pacer = TxPacer()
        pacer.wrote(t0, true)
        // Gap closed: both kinds wait for the gap end (which is before the first window).
        assertEquals(t0 + TxPacing.TX_MIN_GAP_MS, pacer.nextReadyMs(t0, ack = false))
        assertEquals(t0 + TxPacing.TX_MIN_GAP_MS, pacer.nextReadyMs(t0, ack = true))
        pacer.wrote(t0 + TxPacing.TX_MIN_GAP_MS, false)
        // Non-ACK: the gap end (+5.4 s) sits in the first window → +6.8 s. ACK: the gap end only.
        assertEquals(t0 + 6800, pacer.nextReadyMs(t0 + 2700, ack = false))
        assertEquals(t0 + 5400, pacer.nextReadyMs(t0 + 2700, ack = true))
        // Gap open but inside the window: the window end.
        assertEquals(t0 + 6800, pacer.nextReadyMs(t0 + 6000, ack = false))
        assertNull(pacer.nextReadyMs(t0 + 6800, ack = false))
        assertNull(pacer.nextReadyMs(t0 + 6800, ack = true))
        // A gap end that lands in the second window is skipped too: write at +7.2 s → gap end
        // +9.9 s is the start of the second window → +11.9 s.
        pacer.wrote(t0 + 7200, false)
        assertEquals(t0 + 11900, pacer.nextReadyMs(t0 + 7200, ack = false))
        assertNull(pacer.nextReadyMs(t0 + 11900, ack = false))
        assertTrue(pacer.ready(t0 + 11900))
    }

    // ------------------------------------------------------------ byte peeks

    /** Port of `is_manifest_frame_peeks_at_the_sealed_body_flags`. */
    @Test
    fun is_manifest_frame_peeks_at_the_sealed_body_flags() {
        val manifest = manifestFrame()
        assertTrue(isManifestFrame(manifest))

        // Identity hint + manifest: both payload flags set.
        assertTrue(isManifestFrame(manifestFrame(OmpHeader.PAYLOAD_IS_MANIFEST or OmpHeader.PAYLOAD_IDENTITY_INCLUDED)))

        // A chunk is a Resource frame and must never arm the window.
        val chunk = chunkFrame().also { it[OmpHeader.HEADER_LEN] = OmpHeader.PAYLOAD_IS_MANIFEST.toByte() }
        assertFalse(isManifestFrame(chunk))

        // A plaintext Data frame (no ENCRYPTED flag) is never a manifest.
        assertFalse(isManifestFrame(header(OmpHeader.TYPE_DATA, flags = 0).also { it[OmpHeader.HEADER_LEN] = 0x04 }))
        assertFalse(isManifestFrame(header(OmpHeader.TYPE_DATA, flags = OmpHeader.FLAG_PRIORITY).also { it[OmpHeader.HEADER_LEN] = 0x04 }))

        // A Data frame with other payload flags only.
        assertFalse(isManifestFrame(manifestFrame(OmpHeader.PAYLOAD_IS_ACK)))
        assertFalse(isManifestFrame(manifestFrame(0)))

        // Too short to hold the header + payload flags.
        assertFalse(isManifestFrame(manifest.copyOf(OmpHeader.HEADER_LEN)))
        assertFalse(isManifestFrame(manifest.copyOf(OmpHeader.HEADER_LEN + 1).also { it[OmpHeader.HEADER_LEN] = 0 }))
    }

    @Test
    fun is_ack_frame_peeks_at_the_header_and_body_flags() {
        // Dedicated Ack frame type.
        assertTrue(isAckFrame(header(OmpHeader.TYPE_ACK)))
        assertTrue(isAckFrame(header(OmpHeader.TYPE_ACK, flags = 0)))
        // PRIORITY header flag on any frame type.
        assertTrue(isAckFrame(header(OmpHeader.TYPE_DATA, flags = OmpHeader.FLAG_PRIORITY)))
        assertTrue(isAckFrame(header(OmpHeader.TYPE_ANNOUNCE, flags = OmpHeader.FLAG_PRIORITY or OmpHeader.FLAG_ENCRYPTED)))
        // Sealed Data frame whose payload flags say ACK.
        assertTrue(isAckFrame(manifestFrame(OmpHeader.PAYLOAD_IS_ACK)))
        assertTrue(isAckFrame(manifestFrame(OmpHeader.PAYLOAD_IS_ACK or OmpHeader.PAYLOAD_IDENTITY_INCLUDED)))
        // Not ACKs: a manifest, a chunk, a plaintext Data frame with the ACK bit set by chance.
        assertFalse(isAckFrame(manifestFrame()))
        assertFalse(isAckFrame(chunkFrame()))
        assertFalse(isAckFrame(header(OmpHeader.TYPE_DATA, flags = 0).also { it[OmpHeader.HEADER_LEN] = 0x02 }))
        assertFalse(isAckFrame(header(OmpHeader.TYPE_RESOURCE).also { it[OmpHeader.HEADER_LEN] = 0x02 }))
        // Too short for a body peek (header only): not an ACK unless the header says so.
        assertFalse(isAckFrame(header(OmpHeader.TYPE_DATA).copyOf(OmpHeader.HEADER_LEN)))
        assertTrue(isAckFrame(header(OmpHeader.TYPE_ACK).copyOf(OmpHeader.HEADER_LEN)))
        assertFalse(isAckFrame(ByteArray(0)))
        assertFalse(isAckFrame(ByteArray(1)))
    }
    @Test
    fun relay_frame_peeks_the_ttl_below_the_origin_defaults() {
        // Originated frames carry TTL 5 (announces 8); a relay copy one less.
        fun frame(type: Int, ttl: Int): ByteArray = ByteArray(40).also {
            it[0] = type.toByte()
            it[1] = ((ttl shl 4) or OmpHeader.FLAG_ENCRYPTED).toByte()
        }
        assertFalse(isRelayFrame(frame(OmpHeader.TYPE_RESOURCE, 5)))
        assertTrue(isRelayFrame(frame(OmpHeader.TYPE_RESOURCE, 4)))
        assertFalse(isRelayFrame(frame(OmpHeader.TYPE_ANNOUNCE, 8)))
        assertTrue(isRelayFrame(frame(OmpHeader.TYPE_ANNOUNCE, 7)))
        assertFalse(isRelayFrame(ByteArray(1)))
    }

    @Test
    fun relay_run_continues_without_the_gap_but_not_the_windows() {
        val pacer = TxPacer()
        pacer.wrote(1_000, manifest = false, relay = false)
        assertFalse("the first relay copy waits like any frame", pacer.continuesRelayRun())
        pacer.wrote(4_000, manifest = false, relay = true)
        assertTrue(pacer.continuesRelayRun())
        pacer.wrote(4_100, manifest = false, relay = false)
        assertFalse("the run ended with a non-relay write", pacer.continuesRelayRun())
        val windows = TxPacer()
        windows.wrote(1_000, manifest = true, relay = true)
        windows.wrote(6_100, manifest = false, relay = true)
        assertTrue(windows.continuesRelayRun())
        assertTrue(windows.inManifestAckWindow(6_200))
        assertFalse(windows.inManifestAckWindow(8_000))
        windows.reset()
        assertFalse(windows.continuesRelayRun())
    }
}
