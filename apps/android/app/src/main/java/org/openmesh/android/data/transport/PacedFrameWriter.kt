package org.openmesh.android.data.transport

import kotlinx.coroutines.CoroutineScope
import kotlinx.coroutines.Job
import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.launch
import kotlinx.coroutines.withTimeoutOrNull
import org.openmesh.android.util.MeshLog

/**
 * Writes the engine's outbound OMP frames to the companion radio one at a time under the
 * [TxPacer] rules, so a batch (manifest + first chunks) no longer reaches the half-duplex channel
 * back-to-back (see [TxPacer]).
 *
 * Rules:
 *  - Gate for every frame: at least [TxPacing.TX_MIN_GAP_MS] since the previous write *completed*
 *    (the write time is the instant the sink's send returns, like the bridge).
 *  - Manifest ACK windows apply only to non-ACK frames ([isAckFrame]); an ACK is written as soon
 *    as the gap allows, even inside a quiet window.
 *  - Ordering: ACK frames first (FIFO among themselves), then every other frame strictly FIFO in
 *    engine order. A manifest always precedes its chunks and chunk order is never changed: the
 *    writer writes the oldest ACK whose gate is open, else the oldest non-ACK frame when the
 *    resource gate is open. If nothing can be written yet it sleeps (coroutine [kotlin.coroutines.delay]
 *    via the scope's dispatcher) until the earliest instant one pending frame can be written.
 *  - While the link is not usable frames are dropped with a warning, never queued: stale frames are
 *    useless after a BLE reconnect and the engine's retry logic regenerates them. Frames that were
 *    still pending when the link went down are dropped the same way.
 *  - Relay copies ([isRelayFrame]) released together go out back-to-back instead of one gap apart.
 *  - [restart] on a READY handshake gives a fresh pacer: the first frame after (re)connect is
 *    immediate (the app announces ~1 s after connect and must not be delayed).
 *  - The pending queue is bounded ([MAX_PENDING_FRAMES]); on overflow the oldest non-ACK frame is
 *    dropped with a warning, and an ACK only when nothing else can be dropped (never silently).
 *
 * No frame body is ever logged; only sizes, peers and hold durations.
 */
class PacedFrameWriter(
    private val sink: Sink,
    private val nowMs: () -> Long = System::currentTimeMillis,
    private val capacity: Int = MAX_PENDING_FRAMES,
    private val pacer: TxPacer = TxPacer(),
    /** Called after every frame that was handed to the sink (the caller keeps its sequence bookkeeping). */
    private val onWritten: () -> Unit = {},
) {

    /** The radio link the writer writes to; implemented by the repository over the companion client. */
    interface Sink {
        /** True while frames may be handed to the radio right now. */
        fun isUsable(): Boolean

        /** Short reason the link is not usable ("no companion", "link down"); used in drop logs. */
        fun dropReason(): String

        /** Write one frame; returns once the write completed. Throws when the link failed. */
        suspend fun send(frame: ByteArray)
    }

    private class Pending(
        val frame: ByteArray,
        val peer: String?,
        val ack: Boolean,
        val manifest: Boolean,
        /** A relay copy of another node's frame ([isRelayFrame]). */
        val relay: Boolean,
    ) {
        val size: Int get() = frame.size
    }

    private val lock = Any()
    private val pending = ArrayDeque<Pending>()
    private val wake = Channel<Unit>(Channel.CONFLATED)
    private var job: Job? = null

    /** Key of the last hold decision that was logged, so one hold produces one log line. */
    private var lastHoldLogKey: String? = null

    fun start(scope: CoroutineScope) {
        if (job?.isActive == true) return
        job = scope.launch { run() }
    }

    /** Stop the loop and forget everything pending (owner shutting down); [start] restarts it. */
    fun stop() {
        job?.cancel()
        job = null
        synchronized(lock) { pending.clear() }
        pacer.reset()
    }

    /**
     * Offer one engine frame. Never suspends. Returns false when the frame was dropped because the
     * link is not usable (the drop is logged here).
     */
    fun submit(frame: ByteArray, peer: String? = null): Boolean {
        if (!sink.isUsable()) {
            MeshLog.w("radio tx dropped (${sink.dropReason()}) frame=${frame.size}")
            return false
        }
        val entry = Pending(frame, peer, isAckFrame(frame), isManifestFrame(frame), isRelayFrame(frame))
        synchronized(lock) { enqueueBounded(entry) }
        wake.trySend(Unit)
        return true
    }

    /** Number of frames waiting for their write slot (diagnostics and tests). */
    val pendingCount: Int get() = synchronized(lock) { pending.size }

    /**
     * Fresh session after a successful handshake: nothing pending from the previous link is kept
     * (it is stale) and the next frame is written immediately.
     */
    fun restart() {
        val dropped = synchronized(lock) {
            val count = pending.size
            pending.clear()
            lastHoldLogKey = null
            count
        }
        pacer.reset()
        if (dropped > 0) MeshLog.w("radio tx queue cleared on reconnect: dropped=$dropped")
    }

    private fun enqueueBounded(entry: Pending) {
        if (pending.size < capacity) {
            pending.addLast(entry)
            return
        }
        val oldestNonAck = pending.indexOfFirst { !it.ack }
        if (oldestNonAck >= 0) {
            val dropped = pending.removeAt(oldestNonAck)
            MeshLog.w("radio tx queue full: dropped oldest frame size=${dropped.size} pending=$capacity")
        } else {
            val dropped = pending.removeFirst()
            MeshLog.w("radio tx queue full: dropped oldest ACK frame size=${dropped.size} pending=$capacity")
        }
        pending.addLast(entry)
    }

    /** Result of one lock-held decision: the frame to write now, or how long to wait. */
    private class Turn(val entry: Pending?, val sleepMs: Long)

    private suspend fun run() {
        while (true) {
            // Decide under the lock; write and sleep outside it.
            val turn = synchronized(lock) { decide() }
            val entry = turn.entry
            if (entry != null) {
                write(entry)
                continue
            }
            when (turn.sleepMs) {
                // Nothing to write: wait for the next submission only (no polling).
                WAIT_FOR_SUBMIT -> wake.receive()
                // Held by the gap or a quiet window: sleep until the earliest write slot; a new
                // submission wakes the writer early to re-evaluate (e.g. an ACK arrives).
                else -> withTimeoutOrNull(turn.sleepMs.coerceAtLeast(1L)) { wake.receive() }
            }
        }
    }

    /**
     * One decision under the lock: pick the frame to write now (already removed from [pending]),
     * or compute the sleep. Oldest ACK whose gate is open, else the oldest non-ACK frame when the
     * resource gate (gap + quiet windows) is open. Frames still queued while the link is unusable
     * are dropped here too.
     */
    private fun decide(): Turn {
        if (!sink.isUsable()) {
            dropAll(sink.dropReason())
            return Turn(null, WAIT_FOR_SUBMIT)
        }
        if (pending.isEmpty()) {
            lastHoldLogKey = null
            return Turn(null, WAIT_FOR_SUBMIT)
        }
        val now = nowMs()
        // A relay copy continues a run of relay copies without waiting for the gap: the engine
        // releases a burst's held copies together into the sender's quiet gap, and spacing them
        // one gap apart lets them drift onto the sender's next frames. The quiet windows still hold.
        val next: Pending? = pending.firstOrNull { it.ack && pacer.gapOpen(now) }
            ?: pending.firstOrNull { !it.ack }?.takeIf {
                (pacer.gapOpen(now) || (it.relay && pacer.continuesRelayRun())) &&
                    !pacer.inManifestAckWindow(now)
            }
        if (next != null) {
            pending.remove(next)
            lastHoldLogKey = null
            return Turn(next, KEEP_RUNNING)
        }
        val decision = holdDecision(now)
        logHold(decision)
        return Turn(null, decision.sleepMs)
    }

    private class HoldDecision(val sleepMs: Long, val key: String)

    private fun holdDecision(now: Long): HoldDecision {
        var sleepMs = Long.MAX_VALUE
        var key = "none"
        if (pending.any { it.ack }) {
            val at = pacer.nextReadyMs(now, ack = true)
            if (at != null && at - now < sleepMs) {
                sleepMs = at - now
                key = "gap"
            }
        }
        if (pending.any { !it.ack }) {
            val at = pacer.nextReadyMs(now, ack = false)
            if (at != null && at - now < sleepMs) {
                sleepMs = at - now
                // What binds the slot: if the slot the gap would give lies inside a quiet window,
                // the window is what holds the frame (the gap would have released it earlier).
                val gapSlot = pacer.nextReadyMs(now, ack = true) ?: now
                key = if (pacer.inManifestAckWindow(gapSlot)) "ack_window" else "gap"
            }
        }
        return HoldDecision(if (sleepMs == Long.MAX_VALUE) WAIT_FOR_SUBMIT else sleepMs, key)
    }

    private fun logHold(decision: HoldDecision) {
        if (decision.sleepMs == WAIT_FOR_SUBMIT) return
        val key = "${decision.key}@${decision.sleepMs}"
        if (key == lastHoldLogKey) return
        lastHoldLogKey = key
        MeshLog.i("radio tx paced hold_ms=${decision.sleepMs} reason=${decision.key} pending=${pending.size}")
    }

    private suspend fun write(entry: Pending) {
        MeshLog.i("radio tx frame size=${entry.size} peer=${entry.peer ?: "broadcast"}")
        val failure = runCatching { sink.send(entry.frame) }.exceptionOrNull()
        // Write time = the instant the send returned (also after a failure: the radio may have
        // received part of it and the engine already consumed the sequence number).
        val doneMs = nowMs()
        pacer.wrote(doneMs, entry.manifest, entry.relay)
        if (failure != null) MeshLog.w("radio tx failed: ${failure.message}", failure)
        onWritten()
    }

    private fun dropAll(reason: String) {
        if (pending.isEmpty()) return
        for (entry in pending) {
            MeshLog.w("radio tx dropped ($reason) frame=${entry.size}")
        }
        pending.clear()
        lastHoldLogKey = null
    }

    companion object {
        /** Pending-frame bound, like the bridge's OUTBOUND_QUEUE. */
        const val MAX_PENDING_FRAMES: Int = 64

        /** [decide] result marker: a frame was picked and removed; write it next. */
        private const val KEEP_RUNNING: Long = -1L

        /** [decide] result: nothing to write, wait for a submission only. */
        private const val WAIT_FOR_SUBMIT: Long = -2L
    }
}
