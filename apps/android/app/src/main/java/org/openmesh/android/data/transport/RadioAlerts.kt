package org.openmesh.android.data.transport

/**
 * Radio fault bookkeeping for companion `radio_error` / `radio_recovered` events (firmware F19).
 *
 * A failing radio can emit one event per fault (new firmware) or dozens per second (old firmware,
 * ~45–50 events/s on the bench). The state lives in [org.openmesh.android.data.model.RadioStatus]
 * and is shown as a persistent card; the snackbar is rate-limited so a storm cannot flood the user.
 * Pure Kotlin so both rules are unit-tested on the JVM.
 */
object RadioAlerts {
    /** At most one snackbar per fault detail in this window; the first event is immediate. */
    const val SNACKBAR_MIN_INTERVAL_MS: Long = 30_000L

    /** Placeholder when a `radio_error` arrives without a detail. */
    const val UNKNOWN_DETAIL: String = "error"

    /** Detail text shown for a `radio_error` with an empty detail. */
    fun alertText(detail: String): String = detail.ifBlank { UNKNOWN_DETAIL }
}

/**
 * Snackbar rate limiter keyed by fault detail: a fault's first event shows immediately, a repeat of
 * the same fault shows at most once per [minIntervalMs]. Bounded: the oldest bookkeeping is reset
 * when more than [maxKinds] distinct faults are tracked. Not thread-safe; callers serialize.
 */
class RadioFaultSnackbarLimiter(
    private val minIntervalMs: Long = RadioAlerts.SNACKBAR_MIN_INTERVAL_MS,
    private val maxKinds: Int = 16,
) {
    private val lastShownMs = HashMap<String, Long>()

    /** True when the snackbar for [alert] should be shown now (and records that it was). */
    fun due(alert: String, nowMs: Long): Boolean {
        val last = lastShownMs[alert]
        val show = last == null || nowMs - last >= minIntervalMs
        if (show) {
            // Bound the bookkeeping only when a new fault kind arrives; a known fault keeps its stamp.
            if (alert !in lastShownMs && lastShownMs.size >= maxKinds) lastShownMs.clear()
            lastShownMs[alert] = nowMs
        }
        return show
    }

    /** Forget every fault (recovery or a fresh READY link). */
    fun clear() = lastShownMs.clear()
}
