package org.openmesh.android.data.transport

import org.junit.Assert.assertEquals
import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

/** A fault's first snackbar is immediate; repeats show at most once per 30 s. */
class RadioFaultSnackbarLimiterTest {

    @Test
    fun first_event_is_immediate_then_rate_limited_per_fault() {
        val limiter = RadioFaultSnackbarLimiter()
        val t0 = 1_000_000L
        assertTrue("first event immediately", limiter.due("receive", t0))
        // A storm of 50 events/s: none of the next 29.999 s is shown.
        repeat(1_500) { index -> assertFalse(limiter.due("receive", t0 + index * 20L)) }
        assertTrue("exactly 30 s later", limiter.due("receive", t0 + RadioAlerts.SNACKBAR_MIN_INTERVAL_MS))
        assertFalse(limiter.due("receive", t0 + RadioAlerts.SNACKBAR_MIN_INTERVAL_MS + 1))
    }

    @Test
    fun rate_limit_is_per_fault() {
        val limiter = RadioFaultSnackbarLimiter()
        assertTrue(limiter.due("receive", 1_000L))
        assertTrue("a different fault is shown right away", limiter.due("reinit_failed", 1_001L))
        assertFalse(limiter.due("receive", 2_000L))
    }

    @Test
    fun clear_resets_and_bookkeeping_is_bounded() {
        val limiter = RadioFaultSnackbarLimiter(maxKinds = 2)
        assertTrue(limiter.due("a", 1_000L))
        assertTrue(limiter.due("b", 1_000L))
        assertFalse(limiter.due("a", 2_000L))
        limiter.clear()
        assertTrue("after recovery the next event is immediate again", limiter.due("a", 2_000L))
        // A third distinct fault (beyond the bound) resets the bookkeeping instead of growing,
        // so the next event of an older fault is shown again.
        assertTrue(limiter.due("b", 2_500L))
        assertTrue(limiter.due("c", 3_000L))
        assertTrue(limiter.due("a", 3_001L))
        assertEquals("error", RadioAlerts.alertText(""))
        assertEquals("receive", RadioAlerts.alertText("receive"))
    }
}
