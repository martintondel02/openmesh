package org.openmesh.android.data.repository

import kotlinx.coroutines.CompletableDeferred
import kotlinx.coroutines.ExperimentalCoroutinesApi
import kotlinx.coroutines.async
import kotlinx.coroutines.awaitAll
import kotlinx.coroutines.launch
import kotlinx.coroutines.test.runCurrent
import kotlinx.coroutines.test.runTest
import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/**
 * ADR-0017 §2.5: one state machine/mutex owns start/stop/reset/demo switches; reset cancels jobs,
 * stops the engine, wipes stores and starts exactly once; a concurrent second reset is rejected.
 */
@OptIn(ExperimentalCoroutinesApi::class)
class MeshLifecycleTest {

    private class FakeHooks(private val wipeGate: CompletableDeferred<Unit>? = null) : LifecycleHooks {
        val log = mutableListOf<String>()
        var starts = 0
        var stops = 0
        var wipes = 0
        var cancels = 0
        var failStart = false
        var wipeError: Throwable? = null
        val errors = mutableListOf<String>()

        override suspend fun startEngine(): Boolean {
            starts += 1
            log += "start"
            return !failStart
        }

        override suspend fun stopEngine() {
            stops += 1
            log += "stop"
        }

        override fun cancelJobs() {
            cancels += 1
            log += "cancel"
        }

        override suspend fun wipeStores() {
            wipes += 1
            log += "wipe"
            wipeGate?.await()
            wipeError?.let { throw it }
        }

        override fun onError(message: String) {
            errors += message
        }
    }

    @Test
    fun `concurrent starts run the engine exactly once`() = runTest {
        val hooks = FakeHooks()
        val lifecycle = MeshLifecycle(hooks)
        val results = listOf(
            async { lifecycle.start() },
            async { lifecycle.start() },
            async { lifecycle.start() },
        ).awaitAll()
        assertTrue(results.all { it })
        assertEquals(1, hooks.starts)
        assertEquals(LifecycleState.RUNNING, lifecycle.state.value)
    }

    @Test
    fun `stop cancels jobs before stopping the engine`() = runTest {
        val hooks = FakeHooks()
        val lifecycle = MeshLifecycle(hooks)
        lifecycle.start()
        lifecycle.stop()
        assertEquals(listOf("start", "cancel", "stop"), hooks.log)
        assertEquals(LifecycleState.STOPPED, lifecycle.state.value)
    }

    @Test
    fun `reset cancels stops wipes and restarts exactly once`() = runTest {
        val hooks = FakeHooks()
        val lifecycle = MeshLifecycle(hooks)
        lifecycle.start()
        hooks.log.clear()

        val startsBeforeReset = hooks.starts
        val outcome = lifecycle.reset(restart = true)
        assertTrue(outcome is ResetOutcome.Completed)
        assertTrue((outcome as ResetOutcome.Completed).restarted)
        assertEquals(listOf("cancel", "stop", "wipe", "start"), hooks.log)
        assertEquals(1, hooks.cancels)
        assertEquals(1, hooks.stops)
        assertEquals(1, hooks.wipes)
        // The reset itself started the engine exactly once (on top of the pre-reset start).
        assertEquals(startsBeforeReset + 1, hooks.starts)
        assertEquals(LifecycleState.RUNNING, lifecycle.state.value)
    }

    @Test
    fun `reset without restart leaves the engine stopped`() = runTest {
        val hooks = FakeHooks()
        val lifecycle = MeshLifecycle(hooks)
        lifecycle.start()
        hooks.log.clear()
        val outcome = lifecycle.reset(restart = false)
        assertTrue(outcome is ResetOutcome.Completed)
        assertFalse((outcome as ResetOutcome.Completed).restarted)
        assertEquals(listOf("cancel", "stop", "wipe"), hooks.log)
        assertEquals(LifecycleState.STOPPED, lifecycle.state.value)
    }

    @Test
    fun `a concurrent second reset is rejected with a clear error`() = runTest {
        val gate = CompletableDeferred<Unit>()
        val hooks = FakeHooks(wipeGate = gate)
        val lifecycle = MeshLifecycle(hooks)

        val first = launch { lifecycle.reset(restart = true) }
        runCurrent() // first reset is now suspended inside wipeStores
        assertEquals(1, hooks.wipes)

        val second = lifecycle.reset(restart = true)
        assertTrue(second is ResetOutcome.Rejected)
        assertTrue((second as ResetOutcome.Rejected).message.contains("already running"))
        assertEquals(1, hooks.wipes)

        gate.complete(Unit)
        first.join()
        assertEquals(1, hooks.wipes)
        assertEquals(1, hooks.starts)
    }

    @Test
    fun `a start requested during a reset cannot run the engine a second time`() = runTest {
        val gate = CompletableDeferred<Unit>()
        val hooks = FakeHooks(wipeGate = gate)
        val lifecycle = MeshLifecycle(hooks)

        val reset = launch { lifecycle.reset(restart = true) }
        runCurrent()
        assertEquals(1, hooks.wipes)

        val startResult = async { lifecycle.start() }
        runCurrent()
        // The start is queued behind the reset, not executed concurrently.
        assertEquals(0, hooks.starts)

        gate.complete(Unit)
        reset.join()
        assertTrue(startResult.await())
        assertEquals(1, hooks.starts)
        assertEquals(LifecycleState.RUNNING, lifecycle.state.value)
    }

    @Test
    fun `a failed wipe is surfaced and never restarts the engine`() = runTest {
        val hooks = FakeHooks().apply { wipeError = IllegalStateException("disk full") }
        val lifecycle = MeshLifecycle(hooks)
        val outcome = lifecycle.reset(restart = true)
        assertTrue(outcome is ResetOutcome.Failed)
        assertTrue((outcome as ResetOutcome.Failed).message.contains("disk full"))
        assertTrue(hooks.errors.any { it.contains("disk full") })
        assertEquals(0, hooks.starts)
        assertEquals(LifecycleState.STOPPED, lifecycle.state.value)
    }

    @Test
    fun `a failed start leaves the lifecycle stopped so a later start can retry`() = runTest {
        val hooks = FakeHooks().apply { failStart = true }
        val lifecycle = MeshLifecycle(hooks)
        assertFalse(lifecycle.start())
        assertEquals(LifecycleState.STOPPED, lifecycle.state.value)
        hooks.failStart = false
        assertTrue(lifecycle.start())
        assertEquals(2, hooks.starts)
    }

    @Test
    fun `demo switch stops configures and starts exactly once`() = runTest {
        val hooks = FakeHooks()
        val lifecycle = MeshLifecycle(hooks)
        lifecycle.start()
        hooks.log.clear()
        val ok = lifecycle.reconfigure {
            hooks.log += "configure"
        }
        assertTrue(ok)
        assertEquals(listOf("cancel", "stop", "configure", "start"), hooks.log)
        assertEquals(2, hooks.starts)
    }

    @Test
    fun `reconfigure while stopped applies the mode without starting`() = runTest {
        val hooks = FakeHooks()
        val lifecycle = MeshLifecycle(hooks)
        assertTrue(lifecycle.reconfigure { hooks.log += "configure" })
        assertEquals(listOf("configure"), hooks.log)
        assertEquals(0, hooks.starts)
        assertEquals(LifecycleState.STOPPED, lifecycle.state.value)
    }
}
