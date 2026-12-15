package org.openmesh.android.data.engine

import kotlinx.coroutines.flow.filterIsInstance
import kotlinx.coroutines.flow.first
import kotlinx.coroutines.runBlocking
import kotlinx.coroutines.withTimeout
import org.junit.Assert.assertEquals
import org.junit.Assert.assertTrue
import org.junit.Test
import org.openmesh.android.data.model.NodeClass
import org.openmesh.android.data.model.NodeInfo

/** ADR-0017 §2.6: an error or disconnect event must not be lost under telemetry pressure. */
class EngineEventBusTest {

    private fun node(id: String) = CoreEvent.NodeSeen(
        NodeInfo(
            nodeId = id,
            name = "node",
            nodeClass = NodeClass.CLIENT,
            lastSeenMs = 1L,
        ),
    )

    @Test
    fun `error offered before the collector subscribes is still delivered`() = runBlocking {
        val bus = EngineEventBus()
        bus.publish(CoreEvent.CoreError("radio link lost"))
        bus.publish(CoreEvent.CoreError("second error"))
        val first = withTimeout(3_000) { bus.events.filterIsInstance<CoreEvent.CoreError>().first() }
        assertEquals("radio link lost", first.message)
        assertTrue(bus.controlBacklog <= 1)
    }

    @Test
    fun `a flood of telemetry cannot displace a control error`() = runBlocking {
        val bus = EngineEventBus()
        // Fill/drop telemetry without a collector (allowed: the UI re-reads state).
        repeat(10_000) { bus.publish(node("aabbccddeeff%04d".format(it))) }
        bus.publish(CoreEvent.CoreError("engine failure after telemetry flood"))
        val error = withTimeout(3_000) { bus.events.filterIsInstance<CoreEvent.CoreError>().first() }
        assertEquals("engine failure after telemetry flood", error.message)
    }

    @Test
    fun `control events are classified separately from coalescable telemetry`() {
        assertTrue(node("aabbccddeeff0011").isTelemetry)
        assertTrue(CoreEvent.ResourceProgress(peerId = "x", messageId = 1, received = 1, total = 2).isTelemetry)
        assertTrue(!CoreEvent.CoreError("x").isTelemetry)
        assertTrue(!CoreEvent.DeliveryChanged(1, org.openmesh.android.data.model.DeliveryState.SENT).isTelemetry)
    }
}
