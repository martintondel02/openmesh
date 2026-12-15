package org.openmesh.android.util

import kotlinx.coroutines.channels.Channel
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.flow

/**
 * Lossless queue for control/error events (ADR-0017 §2.6).
 *
 * `MutableSharedFlow.tryEmit` silently drops an event when there is no collector or the buffer is
 * full; that can hide a disconnect or an engine error. This queue never drops an offered value:
 * values are appended to a lock-protected deque and a conflated signal wakes the single consumer.
 *
 * The queue is intentionally lossless because it carries only low-rate control events
 * (errors, message lifecycle, outbound frames that must reach the radio). High-rate, coalescable
 * telemetry does **not** use this class: it stays on a `SharedFlow(onBufferOverflow = DROP_OLDEST)`
 * where the UI re-reads authoritative state.
 *
 * Single-consumer: [flow] must be collected once (the repository/service owns it). It is not a
 * broadcast bus.
 */
class ReliableEventQueue<T> {
    private val lock = Any()
    private val buffer = ArrayDeque<T>()
    private val signal = Channel<Unit>(Channel.CONFLATED)
    private var closed = false

    @Volatile
    private var acceptedCount: Long = 0

    /** Total values accepted (delivered or waiting); diagnostics and tests. */
    val accepted: Long get() = acceptedCount

    /** Current backlog; useful for tests and pressure diagnostics. */
    val size: Int get() = synchronized(lock) { buffer.size }

    /** Offer a value without suspending. Always accepts while the queue is open. */
    fun offer(value: T): Boolean {
        synchronized(lock) {
            if (closed) return false
            buffer.addLast(value)
            acceptedCount += 1
        }
        signal.trySend(Unit)
        return true
    }

    /**
     * Single-consumer stream. Buffered values are emitted in offer order; [close] lets the consumer
     * drain the tail and then finish.
     */
    val flow: Flow<T> = flow {
        while (true) {
            val batch = synchronized(lock) { drainLocked(DRAIN_BATCH) }
            if (batch.isNotEmpty()) {
                for (value in batch) emit(value)
                continue
            }
            val received = signal.receiveCatching()
            if (received.isClosed) {
                // Drain anything appended between the signal close and this check, then finish.
                val tail = synchronized(lock) { drainLocked(Int.MAX_VALUE) }
                for (value in tail) emit(value)
                if (tail.isEmpty()) return@flow
                continue
            }
        }
    }

    /** Must be called with [lock] held. */
    private fun drainLocked(limit: Int): List<T> {
        if (buffer.isEmpty()) return emptyList()
        val count = minOf(buffer.size, limit)
        val out = ArrayList<T>(count)
        repeat(count) { out.add(buffer.removeFirst()) }
        return out
    }

    fun close() {
        synchronized(lock) { closed = true }
        signal.close()
    }

    companion object {
        private const val DRAIN_BATCH = 64
    }
}
