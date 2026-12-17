package org.openmesh.android.data.transport

/**
 * Pure radio-choice rule for the BLE scan ([BleTransport] maps Android scan results to
 * [RadioCandidate] and applies it).
 *
 * With a repeater (RAK4631) standing next to a person's own T1000-E, the strongest signal is the
 * repeater's, and the phone used to attach to it instead of its own radio (seen twice on the
 * bench). The app therefore remembers the radio it last completed a handshake with (BLE address,
 * persisted in the app preferences) and prefers that radio when it is among the scan results;
 * otherwise the strongest RSSI wins, as before.
 */
data class RadioCandidate(
    /** BLE MAC address as Android reports it ("AA:BB:CC:DD:EE:FF"). */
    val address: String,
    /** Advertised or cached device name, if any. */
    val name: String?,
    /** Received signal strength in dBm (higher is stronger). */
    val rssi: Int,
)

enum class RadioPickReason { REMEMBERED, STRONGEST }

data class RadioPick(val candidate: RadioCandidate, val reason: RadioPickReason)

/**
 * Chooses the radio to connect to. Deterministic: the remembered radio wins whenever its address
 * is in the results (whatever its RSSI); otherwise the highest RSSI wins and equal RSSIs are
 * broken by address, so the result never depends on the order the stack reported the devices in.
 * Candidates with a blank address are never picked. Returns null when there is nothing to pick.
 */
fun pickRadio(results: List<RadioCandidate>, rememberedAddress: String?): RadioPick? {
    val candidates = results.filter { it.address.isNotBlank() }
    if (candidates.isEmpty()) return null
    if (rememberedAddress != null) {
        candidates.firstOrNull { it.address.equals(rememberedAddress, ignoreCase = true) }?.let {
            return RadioPick(it, RadioPickReason.REMEMBERED)
        }
    }
    val strongest = candidates.minWithOrNull(
        compareByDescending<RadioCandidate> { it.rssi }.thenBy { it.address.lowercase() },
    )
    return strongest?.let { RadioPick(it, RadioPickReason.STRONGEST) }
}
