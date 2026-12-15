package org.openmesh.android.data.repository

import kotlinx.coroutines.flow.MutableStateFlow
import kotlinx.coroutines.flow.StateFlow
import kotlinx.coroutines.flow.asStateFlow
import kotlinx.coroutines.sync.Mutex
import kotlinx.coroutines.sync.withLock
import java.util.concurrent.atomic.AtomicBoolean

/** Serialized lifecycle state for the engine + stores (ADR-0017 §2.5). */
enum class LifecycleState { STOPPED, STARTING, RUNNING, STOPPING, RESETTING }

sealed interface ResetOutcome {
    data class Completed(val restarted: Boolean) : ResetOutcome
    data class Rejected(val message: String) : ResetOutcome
    data class Failed(val message: String) : ResetOutcome
}

/**
 * Work performed by [MeshLifecycle]; the repository wires the real engine/Room/DataStore and JVM
 * tests wire fakes.
 */
interface LifecycleHooks {
    /** Construct/restore the engine. Returns false when start failed (error already surfaced). */
    suspend fun startEngine(): Boolean

    suspend fun stopEngine()

    /** Cancel tick/event/companion jobs; must be synchronous. */
    fun cancelJobs()

    /** Wipe Room, DataStore, identity, attachments and in-memory caches. */
    suspend fun wipeStores()

    /** Surface a visible error (reliable UI channel), never a silent log only. */
    fun onError(message: String) {}
}

/**
 * One mutex/state machine owns start, stop, reset and demo/config switches.
 *
 * * Every transition is serialized by [Mutex], so a start requested during a reset waits and then
 *   observes the post-reset state instead of starting a second engine.
 * * A reset is claimed atomically before it suspends, so a concurrent second reset is rejected
 *   immediately with [RESET_IN_PROGRESS] (never queued into a second wipe).
 * * Reset always cancels jobs, stops the engine, wipes stores, then starts the engine **exactly
 *   once** when [reset] is asked to restart.
 */
class MeshLifecycle(
    private val hooks: LifecycleHooks,
    private val mutex: Mutex = Mutex(),
) {
    private val _state = MutableStateFlow(LifecycleState.STOPPED)
    val state: StateFlow<LifecycleState> = _state.asStateFlow()

    private val resetClaimed = AtomicBoolean(false)

    val isActive: Boolean
        get() = _state.value == LifecycleState.STARTING || _state.value == LifecycleState.RUNNING

    /** Serialized start; idempotent while RUNNING. */
    suspend fun start(): Boolean = mutex.withLock {
        when (_state.value) {
            LifecycleState.RUNNING -> true
            // A queued start that finds the engine stopped after a reset starts it once below.
            LifecycleState.STOPPED -> startOnce()
            LifecycleState.STARTING, LifecycleState.STOPPING, LifecycleState.RESETTING -> false
        }
    }

    /** Serialized stop; idempotent while STOPPED. */
    suspend fun stop() = mutex.withLock {
        if (_state.value == LifecycleState.STOPPED) return@withLock
        _state.value = LifecycleState.STOPPING
        hooks.cancelJobs()
        runCatching { hooks.stopEngine() }.onFailure {
            hooks.onError("The protocol engine did not stop cleanly: ${it.message ?: "unknown error"}")
        }
        _state.value = LifecycleState.STOPPED
    }

    /**
     * Stop, apply a configuration change (e.g. demo-mode switch), then start again exactly once.
     * Returns true when the engine is running afterwards, or when it was not running before.
     */
    suspend fun reconfigure(configure: suspend () -> Unit): Boolean = mutex.withLock {
        if (_state.value == LifecycleState.RESETTING) return@withLock false
        val wasActive = _state.value == LifecycleState.RUNNING || _state.value == LifecycleState.STARTING
        if (wasActive) {
            _state.value = LifecycleState.STOPPING
            hooks.cancelJobs()
            runCatching { hooks.stopEngine() }.onFailure {
                hooks.onError("The protocol engine did not stop cleanly: ${it.message ?: "unknown error"}")
            }
        }
        runCatching { configure() }.onFailure {
            hooks.onError("Applying the new mode failed: ${it.message ?: "unknown error"}")
        }
        if (!wasActive) {
            _state.value = LifecycleState.STOPPED
            return@withLock true
        }
        return@withLock startOnce()
    }

    /**
     * Atomically claim a reset before suspending. Returns false (with a visible error) when another
     * reset already owns the claim.
     */
    fun claimReset(onRejected: (String) -> Unit = {}): Boolean {
        if (resetClaimed.compareAndSet(false, true)) return true
        onRejected(RESET_IN_PROGRESS)
        return false
    }

    /**
     * Perform a reset that was already claimed with [claimReset] (non-suspend callers launch this).
     * The claim is released when the reset finishes.
     */
    suspend fun performClaimedReset(restart: Boolean = true): ResetOutcome {
        if (!resetClaimed.get()) return ResetOutcome.Rejected(RESET_IN_PROGRESS)
        return runReset(restart)
    }

    /** Convenience claim+perform. */
    suspend fun reset(restart: Boolean = true): ResetOutcome {
        if (!claimReset()) return ResetOutcome.Rejected(RESET_IN_PROGRESS)
        return runReset(restart)
    }

    private suspend fun runReset(restart: Boolean): ResetOutcome {
        try {
            return mutex.withLock {
                _state.value = LifecycleState.RESETTING
                hooks.cancelJobs()
                runCatching { hooks.stopEngine() }.onFailure {
                    hooks.onError("The protocol engine did not stop before the reset: ${it.message ?: "unknown error"}")
                }
                try {
                    hooks.wipeStores()
                } catch (t: Throwable) {
                    _state.value = LifecycleState.STOPPED
                    val message = "Reset failed while wiping stored data: ${t.message ?: "unknown error"}"
                    hooks.onError(message)
                    return@withLock ResetOutcome.Failed(message)
                }
                if (!restart) {
                    _state.value = LifecycleState.STOPPED
                    return@withLock ResetOutcome.Completed(restarted = false)
                }
                val started = startOnce()
                ResetOutcome.Completed(restarted = started)
            }
        } finally {
            resetClaimed.set(false)
        }
    }

    /** Must be called while [mutex] is held. Invokes [LifecycleHooks.startEngine] exactly once. */
    private suspend fun startOnce(): Boolean {
        _state.value = LifecycleState.STARTING
        val started = runCatching { hooks.startEngine() }.getOrElse {
            hooks.onError("The protocol engine could not start: ${it.message ?: "unknown error"}")
            false
        }
        _state.value = if (started) LifecycleState.RUNNING else LifecycleState.STOPPED
        return started
    }

    companion object {
        const val RESET_IN_PROGRESS =
            "A reset is already running. Wait for it to finish before starting another."
    }
}
