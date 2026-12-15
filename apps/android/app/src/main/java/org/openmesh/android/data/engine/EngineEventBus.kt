package org.openmesh.android.data.engine

import kotlinx.coroutines.channels.BufferOverflow
import kotlinx.coroutines.flow.Flow
import kotlinx.coroutines.flow.MutableSharedFlow
import kotlinx.coroutines.flow.merge
import org.openmesh.android.util.ReliableEventQueue

/**
 * Event fan-out for the engine (ADR-0017 §2.6).
 *
 * Control/error events (errors, received messages, delivery/attachment lifecycle, store offers)
 * go through a lossless [ReliableEventQueue]: a slow or not-yet-subscribed consumer must never lose
 * a disconnect or an error. High-rate, coalescable telemetry (node announcements/resource progress)
 * uses a `SharedFlow` with `DROP_OLDEST`, which is allowed because the UI re-reads authoritative
 * state (node list, upload tracker) and a missed progress tick only delays a hint.
 */
class EngineEventBus {
    private val control = ReliableEventQueue<CoreEvent>()
    private val telemetry = MutableSharedFlow<CoreEvent>(
        extraBufferCapacity = 64,
        onBufferOverflow = BufferOverflow.DROP_OLDEST,
    )

    val events: Flow<CoreEvent> = merge(control.flow, telemetry)

    fun publish(event: CoreEvent) {
        if (event.isTelemetry) telemetry.tryEmit(event) else control.offer(event)
    }

    /** Exposed for tests/diagnostics: lossless backlog size. */
    val controlBacklog: Int get() = control.size
}

/** Telemetry is coalescable; everything else is a control/error event that must be delivered. */
val CoreEvent.isTelemetry: Boolean
    get() = this is CoreEvent.NodeSeen || this is CoreEvent.ResourceProgress
