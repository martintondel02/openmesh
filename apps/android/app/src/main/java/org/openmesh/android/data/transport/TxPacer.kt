package org.openmesh.android.data.transport

/**
 * TX pacing for the OMP frames the phone hands to its companion radio (F15 follow-up).
 *
 * The Rust core emits a long-text resource as one batch (a sealed manifest frame plus its first
 * chunk frames). Writing them to the radio back-to-back puts them on a half-duplex LoRa channel
 * within milliseconds: the receiving node relays the manifest right away and transmits over the
 * sender's next chunks, so the receiver only ever gets the manifest and the transfer never
 * completes. The bridge daemon solved the same problem with a per-frame pacer
 * (`crates/openmesh-bridge/src/transport/serial.rs`, `TX_MIN_GAP`, `MANIFEST_ACK_HOLD_*`,
 * `struct TxPacer`); on the 2026-12-17 bench the same 2.7 s gap delivered a 3-chunk long text
 * through a real receiver with no loss. This file mirrors that contract exactly.
 *
 * Rules (all in milliseconds of wall clock, measured from the instant a write *completed*):
 *  - the first frame after a (re)connect or a long idle period is written immediately;
 *  - every later frame waits at least [TX_MIN_GAP_MS] after the previous write;
 *  - after a resource manifest is written, no *resource* frame is written inside the receiver's
 *    post-manifest window-ACK quiet windows [MANIFEST_ACK_HOLD1_START_MS, MANIFEST_ACK_HOLD1_END_MS)
 *    and [MANIFEST_ACK_HOLD2_START_MS, MANIFEST_ACK_HOLD2_END_MS) relative to that manifest write
 *    (the receiver answers a manifest with a delayed ACK ~5 s later, and repeats it 5 s after that
 *    while chunks remain unacknowledged; a frame written then would collide with it).
 * ACK frames bypass the windows (they are small, direct and time-critical) but respect the gap; the
 * writer ([PacedFrameWriter]) applies that distinction, this class only answers the gate
 * questions.
 *
 * Pure Kotlin (no Android imports) with explicit `now` arguments so every rule is unit-tested on
 * the JVM with a virtual clock.
 */

/** OMP/1 header facts needed to peek at a sealed frame (docs/architecture/PROTOCOL.md §5). */
object OmpHeader {
    /** Fixed header length in bytes; the body (with its payload-flags byte) follows. */
    const val HEADER_LEN: Int = 22

    /** Frame type values in the low 5 bits of byte 0 (`version << 5 | type`). */
    const val TYPE_ANNOUNCE: Int = 0
    const val TYPE_DATA: Int = 1
    const val TYPE_ACK: Int = 2
    const val TYPE_RESOURCE: Int = 3

    /** Header flags in the low nibble of byte 1 (`ttl << 4 | flags`). */
    const val FLAG_ENCRYPTED: Int = 0x01
    const val FLAG_ACK_REQUESTED: Int = 0x02
    const val FLAG_PRIORITY: Int = 0x04

    /** Sealed-body payload flags (first body byte after the 22-byte header). */
    const val PAYLOAD_IDENTITY_INCLUDED: Int = 0x01
    const val PAYLOAD_IS_ACK: Int = 0x02
    const val PAYLOAD_IS_MANIFEST: Int = 0x04
    /** TTL a node gives the frames it originates (PROTOCOL.md §12); a relay copy carries one less. */
    const val DEFAULT_TTL: Int = 5
    const val ANNOUNCE_TTL: Int = 8
}

object TxPacing {
    /**
     * Minimum wall-clock spacing between two OMP frames written to the radio. The manifest stage
     * is about 2.2 s of air + relay/ACK burst; 2.7 s leaves ~0.5 s margin. MUST equal the bridge's
     * `TX_MIN_GAP`.
     */
    const val TX_MIN_GAP_MS: Long = 2700L

    /** First receiver window-ACK quiet window after a manifest write: [5.0 s, 6.8 s). */
    const val MANIFEST_ACK_HOLD1_START_MS: Long = 5000L
    const val MANIFEST_ACK_HOLD1_END_MS: Long = 6800L

    /** Second receiver window-ACK quiet window after a manifest write: [9.9 s, 11.9 s). */
    const val MANIFEST_ACK_HOLD2_START_MS: Long = 9900L
    const val MANIFEST_ACK_HOLD2_END_MS: Long = 11900L

    /** Quiet windows relative to a manifest write, as `start until end` (end exclusive). */
    val MANIFEST_ACK_HOLD_WINDOWS_MS: List<LongRange> = listOf(
        MANIFEST_ACK_HOLD1_START_MS until MANIFEST_ACK_HOLD1_END_MS,
        MANIFEST_ACK_HOLD2_START_MS until MANIFEST_ACK_HOLD2_END_MS,
    )

    /** A manifest older than this has no open window left and is forgotten. */
    const val MANIFEST_MEMORY_MS: Long = MANIFEST_ACK_HOLD2_END_MS

    /** At most this many recent manifest writes are remembered (bounds the bookkeeping only). */
    const val MAX_REMEMBERED_MANIFESTS: Int = 4
}

/**
 * Pacing gate for OMP frames written to the radio. Mirrors the bridge's `TxPacer`: [ready] answers
 * "may a frame be written now", [wrote] records a completed write. All arguments are wall-clock
 * milliseconds supplied by the caller, so tests drive a virtual clock.
 */
class TxPacer(private val gapMs: Long = TxPacing.TX_MIN_GAP_MS) {

    private var lastWriteMs: Long? = null
    private var lastWasRelay = false

    /** Manifest write times, oldest first. Each anchors the receiver window-ACK quiet windows. */
    private val manifestsMs = ArrayDeque<Long>()

    /** A fresh session (after a (re)connect or a long idle period): the next frame is immediate. */
    fun reset() {
        lastWriteMs = null
        lastWasRelay = false
        manifestsMs.clear()
    }

    /**
     * True when the previous write was a relay copy: the next relay copy then continues the run
     * without the gap (see [PacedFrameWriter]); the manifest quiet windows still apply to it.
     */
    fun continuesRelayRun(): Boolean = lastWasRelay

    /** True once at least [gapMs] has passed since the previous write completed. */
    fun gapOpen(nowMs: Long): Boolean {
        val last = lastWriteMs ?: return true
        return (nowMs - last).coerceAtLeast(0L) >= gapMs
    }

    /** True when [nowMs] falls inside a receiver post-manifest window-ACK quiet window. */
    fun inManifestAckWindow(nowMs: Long): Boolean = manifestsMs.any { written ->
        val since = (nowMs - written).coerceAtLeast(0L)
        TxPacing.MANIFEST_ACK_HOLD_WINDOWS_MS.any { since in it }
    }

    /**
     * Whether a *resource* frame may be written now: the gap since the previous write has elapsed
     * and the write does not land inside a quiet window. (ACK frames only need [gapOpen].)
     */
    fun ready(nowMs: Long): Boolean = gapOpen(nowMs) && !inManifestAckWindow(nowMs)

    /**
     * Earliest instant at or after [nowMs] at which a frame of the given kind could be written if
     * nothing else is written meanwhile, or null when such a frame can be written right now. The
     * writer sleeps until this instant instead of polling.
     */
    fun nextReadyMs(nowMs: Long, ack: Boolean): Long? {
        // A write is held while it lands inside any quiet window of any remembered manifest; the
        // earliest opening is the smallest window end that lies after the current candidate.
        var at = nowMs
        lastWriteMs?.let { last -> at = maxOf(at, last + gapMs) }
        if (ack) return if (at == nowMs) null else at
        if (at == nowMs && ready(nowMs)) return null
        while (true) {
            val nextEnd = windowEndHolding(at) ?: break
            at = nextEnd
        }
        return if (at == nowMs) null else at
    }

    /** The earliest end (exclusive) of a quiet window that holds [atMs], or null when none does. */
    private fun windowEndHolding(atMs: Long): Long? {
        var earliest: Long? = null
        for (window in TxPacing.MANIFEST_ACK_HOLD_WINDOWS_MS) {
            for (written in manifestsMs) {
                val since = (atMs - written).coerceAtLeast(0L)
                if (since in window) {
                    val end = written + window.last + 1L
                    if (earliest == null || end < earliest) earliest = end
                }
            }
        }
        return earliest
    }

    /**
     * Record that a frame write completed at [nowMs]; the next frame is gated from this instant.
     * [manifest] marks a resource manifest write, which arms the receiver's ACK quiet windows.
     */
    fun wrote(nowMs: Long, manifest: Boolean, relay: Boolean = false) {
        lastWriteMs = nowMs
        lastWasRelay = relay
        if (!manifest) return
        // Drop manifests whose windows have already closed, then remember this one.
        manifestsMs.removeAll { (nowMs - it).coerceAtLeast(0L) >= TxPacing.MANIFEST_MEMORY_MS }
        manifestsMs.addLast(nowMs)
        while (manifestsMs.size > TxPacing.MAX_REMEMBERED_MANIFESTS) manifestsMs.removeFirst()
    }
}

/**
 * Whether an encoded OMP frame is a resource manifest: a sealed `Data` frame whose sealed-body
 * payload-flags byte (the first body byte, right after the 22-byte header) carries
 * `PAYLOAD_IS_MANIFEST`. Only used to arm the receiver-ACK quiet window; the frame bytes are
 * neither modified nor otherwise interpreted.
 */
fun isManifestFrame(bytes: ByteArray): Boolean {
    if (bytes.size <= OmpHeader.HEADER_LEN) return false
    val type = bytes[0].toInt() and 0x1F
    val encrypted = (bytes[1].toInt() and OmpHeader.FLAG_ENCRYPTED) != 0
    return type == OmpHeader.TYPE_DATA && encrypted &&
        (bytes[OmpHeader.HEADER_LEN].toInt() and OmpHeader.PAYLOAD_IS_MANIFEST) != 0
}

/**
 * Whether an encoded OMP frame is an ACK: a dedicated Ack frame (type 2), any frame flagged
 * PRIORITY, or a sealed Data frame whose payload flags say ACK. ACKs are small, direct and
 * time-critical: the writer lets them past the manifest quiet windows (never past the gap).
 */
/**
 * A relay copy of another node's frame: managed flooding decrements the TTL, and a node never
 * originates a frame with a TTL below the defaults (5, or 8 for announces), so a lower TTL marks
 * a relay copy. Scheduling only; no wire-format meaning.
 */
fun isRelayFrame(bytes: ByteArray): Boolean {
    if (bytes.size < 2) return false
    val type = bytes[0].toInt() and 0x1F
    val ttl = (bytes[1].toInt() shr 4) and 0x0F
    return if (type == OmpHeader.TYPE_ANNOUNCE) ttl < OmpHeader.ANNOUNCE_TTL else ttl < OmpHeader.DEFAULT_TTL
}

fun isAckFrame(bytes: ByteArray): Boolean {
    if (bytes.size <= 1) return false
    if ((bytes[0].toInt() and 0x1F) == OmpHeader.TYPE_ACK) return true
    if ((bytes[1].toInt() and OmpHeader.FLAG_PRIORITY) != 0) return true
    return bytes.size > OmpHeader.HEADER_LEN &&
        (bytes[0].toInt() and 0x1F) == OmpHeader.TYPE_DATA &&
        (bytes[1].toInt() and OmpHeader.FLAG_ENCRYPTED) != 0 &&
        (bytes[OmpHeader.HEADER_LEN].toInt() and OmpHeader.PAYLOAD_IS_ACK) != 0
}
