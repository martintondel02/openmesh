package org.openmesh.android.data.transport

import org.junit.Assert.assertEquals
import org.junit.Assert.assertNull
import org.junit.Assert.assertTrue
import org.junit.Test

/** JVM tests for [pickRadio]: the remembered radio beats the strongest signal when present. */
class RadioPickerTest {

    private fun scan() = listOf(
        RadioCandidate(address = "C8:65:0B:11:22:33", name = "OpenMesh RAK", rssi = -41),
        RadioCandidate(address = "D4:11:22:33:44:55", name = "OpenMesh T1000-E", rssi = -78),
        RadioCandidate(address = "AA:BB:CC:DD:EE:FF", name = "OpenMesh T1000-E", rssi = -60),
    )

    @Test
    fun remembered_radio_present_wins_even_with_weaker_rssi() {
        val pick = pickRadio(scan(), "D4:11:22:33:44:55")!!
        assertEquals("D4:11:22:33:44:55", pick.candidate.address)
        assertEquals(RadioPickReason.REMEMBERED, pick.reason)
    }

    @Test
    fun remembered_address_match_ignores_case() {
        val pick = pickRadio(scan(), "d4:11:22:33:44:55")!!
        assertEquals("D4:11:22:33:44:55", pick.candidate.address)
        assertEquals(RadioPickReason.REMEMBERED, pick.reason)
    }

    @Test
    fun remembered_radio_absent_falls_back_to_strongest_rssi() {
        val pick = pickRadio(scan(), "00:11:22:33:44:55")!!
        assertEquals("C8:65:0B:11:22:33", pick.candidate.address)
        assertEquals(-41, pick.candidate.rssi)
        assertEquals(RadioPickReason.STRONGEST, pick.reason)
    }

    @Test
    fun no_remembered_radio_picks_strongest() {
        val pick = pickRadio(scan(), null)!!
        assertEquals("C8:65:0B:11:22:33", pick.candidate.address)
        assertEquals(RadioPickReason.STRONGEST, pick.reason)
    }

    @Test
    fun ties_are_deterministic_regardless_of_report_order() {
        val a = RadioCandidate("AA:AA:AA:AA:AA:AA", "a", -60)
        val b = RadioCandidate("BB:BB:BB:BB:BB:BB", "b", -60)
        val c = RadioCandidate("CC:CC:CC:CC:CC:CC", "c", -61)
        val forward = pickRadio(listOf(a, b, c), null)!!
        val backward = pickRadio(listOf(c, b, a), null)!!
        assertEquals(forward.candidate.address, backward.candidate.address)
        assertEquals("AA:AA:AA:AA:AA:AA", forward.candidate.address)
    }

    @Test
    fun blank_addresses_are_never_picked_and_empty_scan_is_null() {
        assertNull(pickRadio(emptyList(), "AA:BB:CC:DD:EE:FF"))
        assertNull(pickRadio(listOf(RadioCandidate("", null, -10)), null))
        assertNull(pickRadio(listOf(RadioCandidate(" ", "x", -10), RadioCandidate("", null, -5)), " "))
    }
}
