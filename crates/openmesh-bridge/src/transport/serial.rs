//! USB serial radio transport (opt-in via `--features real-serial`).
//!
//! On connect the transport auto-detects which link protocol the radio speaks
//! (`PROTOCOL.md` §13–14, `COMPANION-API.md`):
//!
//! * **Companion mode** — the transport sends a companion `Hello` and waits for `HelloAck`. This is
//!   what OpenMesh product firmware speaks on USB CDC: SLIP-framed `OM | type | len | CBOR | crc16`
//!   chunks, with OMP frames travelling inside companion `Tx`/`Rx` messages.
//! * **Raw mode fallback** — if no `HelloAck` arrives within [`HELLO_TIMEOUT`], the historical raw
//!   framing is kept (SLIP-delimited OMP frames) for dumb-modem firmware without the companion API.
//!
//! A companion radio only pushes `Rx`/`Event` messages to the host while it has seen a valid chunk
//! within the last 90 s (firmware `kCompanionTimeoutMs`), so companion mode sends a `Ping` every
//! [`PING_INTERVAL`]. The blocking serial IO runs on a dedicated OS thread and exchanges frames
//! with the async side over channels.
//!
//! If the link drops (radio reset/reflash, USB re-enumeration, cable pull), the worker logs a
//! warning, reopens the port with bounded exponential backoff ([`RECONNECT_MIN`] →
//! [`RECONNECT_MAX`]) and re-runs the handshake. Shutdown stays responsive while waiting.
//!
//! **Writes are not link health.** A USB CDC write can block for the duration of the radio's
//! LoRa transmission (and the EU868 duty cycle): that is normal backpressure, not a dead link.
//! Frames are written with a generous [`WRITE_TIMEOUT`]; a timeout is retried a bounded number
//! of times and then the frame is dropped (OMP tolerates loss). Only read errors, EOF and a
//! failed reopen trigger the reconnect path.

use std::io::Read;
use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{Context, Result};
use serialport::SerialPort;
use tokio::sync::{mpsc, watch};

use openmesh_core::companion::{self, CompanionMsg};
use openmesh_core::{HEADER_LEN, LinkId, LinkInfo, MTU};

use super::{Inbound, LinkStats, RadioState, TransportFrame, TransportHandle, make_link_stats};

/// SLIP end-of-frame delimiter.
pub const SLIP_END: u8 = 0xC0;
/// SLIP escape byte.
pub const SLIP_ESC: u8 = 0xDB;
/// Escaped `0xC0`.
pub const SLIP_ESC_END: u8 = 0xDC;
/// Escaped `0xDB`.
pub const SLIP_ESC_ESC: u8 = 0xDD;

/// How long the handshake waits for a companion `HelloAck` before falling back to raw framing.
pub const HELLO_TIMEOUT: Duration = Duration::from_secs(2);
/// Companion keepalive interval; must stay well below the firmware's 90 s companion timeout.
pub const PING_INTERVAL: Duration = Duration::from_secs(20);
/// Minimum wall-clock spacing between two OMP frames handed to the radio in one serial session.
///
/// Why this exists (F15, measured on the RAK4631 + T1000-E + Android bench, 2026-12-16): the radio
/// is one half-duplex transceiver shared with a nearby phone over managed flooding. After a
/// bridge frame ends on air (0.52–0.59 s for the 198–229 B manifest/chunk frames at MEDIUM_FAST),
/// the phone ACKs and relays it and the T1000-E relays it once: a TX burst of roughly 1.5–1.6 s
/// (phone ACK 0.40–0.57 s + phone relay 0.52–0.57 s + T1000-E's own relay 0.52–0.57 s, starting
/// ~0.1 s after the frame ends). A bridge that wrote the next frame to the radio immediately — the
/// core emits a resource manifest and the first chunk batch in one `Processed` — lost it: the
/// T1000-E was still transmitting the relay/ACK burst and could not receive the next chunk, while
/// the RAK was still transmitting chunks and could not hear the ACK. No progress was ever
/// acknowledged and the resource failed after its retries.
///
/// Budget (airtime from `lora_airtime_ms(MEDIUM_FAST, …)`): the manifest stage is about 0.57 s
/// air + 0.1 s + 1.6 s burst ≈ 2.2 s, and the chunk stage about 0.55 s air + 0.1 s + 1.0 s
/// (ACK + phone relay) ≈ 1.6 s.
/// With this 2.7 s gap there is ~0.5 s margin over the worst case. The first chunk batch after a
/// manifest additionally avoids the receiver's 5 s end-of-burst ACK window (see
/// [`MANIFEST_ACK_HOLD_START`]): with both in place the 2-chunk long text completes ≈8.2 s after
/// its manifest write, the 4-chunk flow-C page manifest resolves ≈18.7 s after the phone's request
/// (inside its 20 s waiter, ~1.3 s margin) and the block stage ≈13.6 s after the block request.
/// It is not a duty-cycle limiter: the engine still paces resource batches
/// (`resource_pace_interval_ms`) and the radio owns its own airtime budget. Companion keepalive
/// `Ping`s are not gated: they are radio-level messages and never transmit on air.
pub const TX_MIN_GAP: Duration = Duration::from_millis(2700);
/// Start of the receiver's post-manifest window-ACK quiet window, measured from the manifest write.
///
/// The phone answers a resource manifest with an "end of burst" window ACK
/// `RESOURCE_ACK_DELAY_MS` (5 s) after the manifest *reaches* it (`tick_incoming_resources`;
/// `last_ack_ms` is the manifest RX time), and that ACK's transmission occupies the air for
/// about 0.40–0.57 s. Measured on the bench (2026-12-16, s3), the ACK airs roughly 5.6–5.95 s
/// after the manifest write and ends 6.20–6.50 s after it (page 146 B ACK: 6.20 s; channel
/// long-text 218 B ACK: 6.22 s; worst case with manifest write→RX ≤ 0.9 s: ≈ 6.5 s), while
/// the second chunk of the first batch is written 5.4 s after the manifest. That collision
/// lost chunk 1 *and* the ACK on the long-text first attempt (20:45:06.36 vs ACK TX
/// 20:45:06.61) and on the flow-C page manifest (20:46:44.10 vs ACK TX 20:46:44.50).
///
/// The pacer therefore holds any frame whose write would fall in this window until the window
/// closes ([`MANIFEST_ACK_HOLD_END`]). The window starts at 5.0 s rather than 5.2 s: a frame
/// written at 5.1 s would still be on the air when the receiver's ACK starts at ~5.6 s.
///
/// Receiver-policy note: both hold windows (this one and [`MANIFEST_ACK_HOLD2_START`]) are tuned
/// for that delayed window ACK, i.e. for receivers built before the core ACK-policy change
/// (`RESOURCE_ACK_EVERY = 2` plus a delayed ack measured from the last chunk instead of the last
/// ack) — including the phone APKs currently in the field. A receiver built with the new policy
/// acks a two-chunk batch right after its second chunk and no longer sends the manifest+5 s ack,
/// so for such peers this window only delays the held frame; the holds stay as a safety net for
/// older receivers until the phone APK ships the new core.
pub const MANIFEST_ACK_HOLD_START: Duration = Duration::from_millis(5000);
/// End of the receiver's post-manifest window-ACK quiet window (see [`MANIFEST_ACK_HOLD_START`]).
///
/// A held frame is written at manifest write + 6.8 s, which clears the ACK's worst-case air end
/// (~+6.5 s) with ~0.3 s margin and keeps the page manifest inside the phone's 20 s waiter.
pub const MANIFEST_ACK_HOLD_END: Duration = Duration::from_millis(6800);
/// Start of the receiver's *second* post-manifest window-ACK quiet window.
///
/// While chunks remain unacknowledged the phone's delayed window ACK repeats `RESOURCE_ACK_DELAY_MS`
/// (5 s) after its previous window ACK, so after a manifest at T a second ACK can be on the air
/// around T+10.6…T+11.8: ACK#2 TX = manifest RX (T+0.64…0.93) + two 5.0–5.25 s tick delays, air
/// 0.40 s. Measured on the bench (2026-12-16, s3 hold run, page root): ACK#2 TX T+11.05, air ended
/// T+11.45, bridge accepted T+11.59; the paced chunk2 is written at T+9.52…T+10.52, i.e. right on
/// top of it. The pacer holds any frame whose write would fall in this window until
/// [`MANIFEST_ACK_HOLD2_END`]; a frame written before T+9.9 s ends by T+10.45 s, before the earliest
/// second ACK (T+10.64 s).
pub const MANIFEST_ACK_HOLD2_START: Duration = Duration::from_millis(9900);
/// End of the receiver's second post-manifest window-ACK quiet window (see
/// [`MANIFEST_ACK_HOLD2_START`]).
///
/// A held frame is written at manifest write + 11.9 s, after the measured ACK#2 air end
/// (T+11.45 s) and the worst-case bound (T+11.83 s, leaving ~0.07–0.45 s margin).
pub const MANIFEST_ACK_HOLD2_END: Duration = Duration::from_millis(11900);
/// Quiet windows, relative to a manifest write, during which the receiver's delayed window ACKs
/// may be on the air; `TxPacer` holds frames whose write would fall inside one (see
/// [`MANIFEST_ACK_HOLD_START`] and [`MANIFEST_ACK_HOLD2_START`]).
const MANIFEST_ACK_HOLD_WINDOWS: [(Duration, Duration); 2] = [
    (MANIFEST_ACK_HOLD_START, MANIFEST_ACK_HOLD_END),
    (MANIFEST_ACK_HOLD2_START, MANIFEST_ACK_HOLD2_END),
];
/// First delay before reopening a lost serial link; doubles on every consecutive failure.
pub const RECONNECT_MIN: Duration = Duration::from_millis(250);
/// Upper bound for the reconnect backoff.
pub const RECONNECT_MAX: Duration = Duration::from_secs(5);
/// How often the reconnect wait checks for shutdown.
const SHUTDOWN_POLL: Duration = Duration::from_millis(25);
/// Serial write timeout: a write may block while the radio transmits a frame over LoRa, so this
/// must absorb radio-busy backpressure (EU868 airtime for one frame is ~1 s). Reads keep the
/// short [`READ_TIMEOUT`] because it is restored after every write.
const WRITE_TIMEOUT: Duration = Duration::from_secs(3);
/// Maximum write attempts for one frame when the radio is busy (initial attempt + one retry).
const WRITE_MAX_ATTEMPTS: u32 = 2;
/// Delay between write retries while the radio drains its transmit queue.
const WRITE_RETRY_DELAY: Duration = Duration::from_millis(250);
/// Companion protocol version understood by the bridge (`COMPANION-API.md` §3).
const COMPANION_PROTO: u8 = 1;
/// Blocking read timeout: bounds shutdown latency and keeps the IO loop responsive.
const READ_TIMEOUT: Duration = Duration::from_millis(50);
/// Largest partial SLIP stream buffered before resynchronising (a companion chunk is ≤ 1 KiB).
const MAX_SLIP_BUFFER: usize = 64 * 1024;
/// Outbound frame queue per transport.
const OUTBOUND_QUEUE: usize = 64;

/// Frame a payload with SLIP delimiters.
pub fn slip_encode(payload: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(payload.len() + 2);
    out.push(SLIP_END);
    for &byte in payload {
        match byte {
            SLIP_END => out.extend_from_slice(&[SLIP_ESC, SLIP_ESC_END]),
            SLIP_ESC => out.extend_from_slice(&[SLIP_ESC, SLIP_ESC_ESC]),
            other => out.push(other),
        }
    }
    out.push(SLIP_END);
    out
}

/// Streaming SLIP decoder tolerant of noise and split reads.
///
/// Bytes before the first `0xC0` delimiter are treated as line noise and discarded, exactly like
/// the firmware's companion link parser. Used by the raw fallback mode; companion mode uses
/// [`CompanionDecoder`] because its chunks carry their own length and CRC.
#[derive(Debug, Default, Clone)]
pub struct SlipDecoder {
    buf: Vec<u8>,
    pending_escape: bool,
    synced: bool,
}

impl SlipDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Push raw bytes, returning any completed payloads.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<Vec<u8>> {
        let mut frames = Vec::new();
        for &byte in bytes {
            if self.pending_escape {
                self.pending_escape = false;
                match byte {
                    SLIP_ESC_END => self.buf.push(SLIP_END),
                    SLIP_ESC_ESC => self.buf.push(SLIP_ESC),
                    _ => {
                        // Malformed escape: drop the partial frame rather than propagate junk.
                        self.buf.clear();
                        self.synced = false;
                    }
                }
                continue;
            }
            match byte {
                SLIP_END => {
                    if !self.buf.is_empty() {
                        frames.push(std::mem::take(&mut self.buf));
                    }
                    self.buf.clear();
                    self.synced = true;
                }
                SLIP_ESC => {
                    if self.synced {
                        self.pending_escape = true;
                    }
                }
                other => {
                    if !self.synced {
                        continue;
                    }
                    if self.buf.len() >= MAX_SLIP_BUFFER {
                        // A raw SLIP stream with no delimiter must not grow memory without bound.
                        tracing::warn!(
                            limit = MAX_SLIP_BUFFER,
                            "raw SLIP frame exceeded the buffer cap; resynchronising"
                        );
                        self.buf.clear();
                        self.synced = false;
                        continue;
                    }
                    self.buf.push(other);
                }
            }
        }
        frames
    }
}

/// Serial transport configuration.
#[derive(Clone, Debug)]
pub struct SerialConfig {
    pub port: String,
    pub baud: u32,
    /// LoRa region configured for the bridge, compared against the radio's `HelloAck` (informational
    /// only: the firmware owns the PHY configuration and is never reconfigured by the transport).
    pub region: String,
    /// LoRa profile configured for the bridge, compared against the radio's `HelloAck`.
    pub profile: String,
    /// Minimum spacing between OMP frames written to the radio ([`TX_MIN_GAP`] in production).
    /// The bridge CLI's `--serial-tx-gap` overrides it for bench diagnostics only: `0` makes the
    /// bridge hand a whole resource batch to the radio back-to-back, the way a companion app on an
    /// old build does, which reproduces the F15/F20 relay collision on a receiver under test.
    pub tx_min_gap: Duration,
}

impl Default for SerialConfig {
    fn default() -> Self {
        Self {
            port: "/dev/ttyACM0".to_string(),
            baud: 115_200,
            region: "EU868".to_string(),
            profile: "MEDIUM_FAST".to_string(),
            tx_min_gap: TX_MIN_GAP,
        }
    }
}

/// Facts reported by the radio in a companion `HelloAck` (`COMPANION-API.md` §3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CompanionInfo {
    /// Companion protocol version implemented by the radio.
    pub proto: u8,
    /// Radio firmware version string.
    pub fw_version: String,
    /// Radio node id (its own standalone identity, not the bridge's).
    pub node_id: [u8; 8],
    /// Largest OMP frame the radio accepts in a companion `Tx` message.
    pub max_frame: u16,
    /// Radio capability bitflags.
    pub caps: u16,
    /// Regulatory region the radio is tuned to.
    pub region: String,
    /// LoRa profile the radio is tuned to.
    pub profile: String,
}

/// Streaming decoder for SLIP-framed companion chunks.
///
/// Handles split reads, noise before/around frames and bad frames: a malformed chunk is dropped and
/// the stream resynchronises on the next delimiter instead of stalling.
#[derive(Debug, Default)]
pub struct CompanionDecoder {
    buf: Vec<u8>,
}

impl CompanionDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    /// Append `bytes` and return every complete companion message they finished.
    pub fn push(&mut self, bytes: &[u8]) -> Vec<CompanionMsg> {
        self.buf.extend_from_slice(bytes);
        let mut messages = Vec::new();
        loop {
            match companion::decode_slip(&self.buf) {
                Ok((msg, consumed)) => {
                    self.buf.drain(..consumed);
                    messages.push(msg);
                }
                Err(openmesh_core::Error::BufferTooSmall { .. }) => {
                    // A malformed frame (e.g. a dangling escape before the closing delimiter) can
                    // also report BufferTooSmall even though a complete frame is buffered.
                    if self.has_complete_frame() {
                        tracing::debug!("dropping malformed companion frame");
                        self.resync();
                        continue;
                    }
                    break;
                }
                Err(err) => {
                    tracing::debug!(error = %err, "dropping malformed companion frame");
                    self.resync();
                }
            }
        }
        if self.buf.len() > MAX_SLIP_BUFFER {
            tracing::warn!(
                len = self.buf.len(),
                "companion stream buffer overflow; resynchronising"
            );
            self.buf.clear();
        }
        messages
    }

    /// Take the bytes that are buffered but not yet decoded (used when falling back to raw mode).
    pub fn take_buffered(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buf)
    }

    fn has_complete_frame(&self) -> bool {
        self.buf
            .iter()
            .filter(|byte| **byte == companion::SLIP_END)
            .count()
            >= 2
    }

    /// Drop through the closing delimiter of the malformed frame that starts the buffer.
    fn resync(&mut self) {
        let Some(first) = self
            .buf
            .iter()
            .position(|byte| *byte == companion::SLIP_END)
        else {
            self.buf.clear();
            return;
        };
        match self.buf[first + 1..]
            .iter()
            .position(|byte| *byte == companion::SLIP_END)
        {
            Some(relative) => {
                let end = first + 1 + relative;
                self.buf.drain(..=end);
            }
            None => {
                // Incomplete frame: keep it, discard noise that precedes the opening delimiter.
                self.buf.drain(..first);
            }
        }
    }
}

/// `Hello` sent when probing for a companion radio.
fn hello_message() -> CompanionMsg {
    CompanionMsg::Hello {
        proto: COMPANION_PROTO,
        app_version: format!("openmesh-bridge/{}", openmesh_core::CRATE_VERSION),
        wants_events: true,
    }
}

/// Encode one outgoing OMP frame as a SLIP-framed companion `Tx` message.
fn encode_companion_tx(frame: &[u8]) -> openmesh_core::Result<Vec<u8>> {
    companion::encode_slip(&CompanionMsg::Tx {
        frame: frame.to_vec(),
    })
}

/// Encode a companion keepalive `Ping`.
fn encode_companion_ping(nonce: u32) -> openmesh_core::Result<Vec<u8>> {
    companion::encode_slip(&CompanionMsg::Ping { nonce })
}

/// Extract the handshake facts from a radio → app `HelloAck`; `None` for other messages.
fn companion_info(msg: &CompanionMsg) -> Option<CompanionInfo> {
    match msg {
        CompanionMsg::HelloAck {
            proto,
            fw_version,
            node_id,
            max_frame,
            caps,
            region,
            profile,
        } => Some(CompanionInfo {
            proto: *proto,
            fw_version: fw_version.clone(),
            node_id: *node_id,
            max_frame: *max_frame,
            caps: *caps,
            region: region.clone(),
            profile: profile.clone(),
        }),
        _ => None,
    }
}

/// Map a radio → app `Rx` message to engine input; `None` for other messages and invalid frames.
fn rx_to_inbound(msg: &CompanionMsg, link: LinkId) -> Option<Inbound> {
    let CompanionMsg::Rx {
        frame, rssi, snr, ..
    } = msg
    else {
        return None;
    };
    if frame.len() < HEADER_LEN || frame.len() > MTU {
        return None;
    }
    Some(Inbound {
        bytes: frame.clone(),
        link: Some(LinkInfo {
            link,
            peer: None,
            rssi: Some(*rssi),
            // The companion wire format carries SNR in quarter-dB units (PROTOCOL.md §13).
            snr: Some(*snr as f32 / 4.0),
        }),
    })
}

/// Log the detected radio and warn when its PHY settings diverge from the bridge configuration.
fn log_companion_ready(info: &CompanionInfo, config: &SerialConfig) {
    tracing::info!(
        port = %config.port,
        proto = info.proto,
        fw_version = %info.fw_version,
        node_id = %hex::encode(info.node_id),
        max_frame = info.max_frame,
        caps = info.caps,
        region = %info.region,
        profile = %info.profile,
        "serial radio companion handshake complete (HelloAck)"
    );
    if info.proto != COMPANION_PROTO {
        tracing::warn!(
            radio_proto = info.proto,
            bridge_proto = COMPANION_PROTO,
            "companion protocol version mismatch; continuing best-effort"
        );
    }
    if !info.region.eq_ignore_ascii_case(&config.region) {
        tracing::warn!(
            bridge_region = %config.region,
            radio_region = %info.region,
            "radio region differs from the bridge configuration; not reconfiguring the radio"
        );
    }
    if !info.profile.eq_ignore_ascii_case(&config.profile) {
        tracing::warn!(
            bridge_profile = %config.profile,
            radio_profile = %info.profile,
            "radio profile differs from the bridge configuration; not reconfiguring the radio"
        );
    }
    if usize::from(info.max_frame) < MTU {
        tracing::warn!(
            max_frame = info.max_frame,
            mtu = MTU,
            "radio accepts smaller frames than the OMP MTU; oversized frames will be dropped"
        );
    }
}

/// Send a companion `Hello` and wait up to [`HELLO_TIMEOUT`] for `HelloAck`.
///
/// `Ok(Some(..))` — companion radio detected (facts + any messages that arrived after the ack in
/// the same read). `Ok(None)` — the radio did not answer, so raw-frame mode is the fallback.
/// `Err(reason)` — the port itself failed (EOF/read/write error); the caller must reconnect.
fn detect_companion(
    port: &mut dyn SerialPort,
    decoder: &mut CompanionDecoder,
    config: &SerialConfig,
) -> Result<Option<(CompanionInfo, Vec<CompanionMsg>)>, &'static str> {
    let hello = match companion::encode_slip(&hello_message()) {
        Ok(bytes) => bytes,
        Err(err) => {
            tracing::warn!(error = %err, "failed to encode companion Hello");
            return Err("failed to encode companion Hello");
        }
    };
    let (hello_result, _) = write_frame_bytes(port, &hello, WRITE_TIMEOUT);
    if let Err(err) = hello_result {
        tracing::warn!(error = %err, port = %config.port, "failed to send companion Hello");
        return Err("serial write failed during companion handshake");
    }
    if let Err(err) = port.flush() {
        tracing::debug!(error = %err, "serial flush after companion Hello failed");
    }
    let deadline = Instant::now() + HELLO_TIMEOUT;
    let mut read_buf = [0u8; 256];
    loop {
        if Instant::now() >= deadline {
            tracing::warn!(
                port = %config.port,
                "radio did not answer companion Hello; raw serial mode may be unsupported by this firmware"
            );
            return Ok(None);
        }
        match port.read(&mut read_buf) {
            Ok(n) if n > 0 => {
                let mut messages = decoder.push(&read_buf[..n]);
                if let Some((index, info)) = messages
                    .iter()
                    .enumerate()
                    .find_map(|(index, msg)| companion_info(msg).map(|info| (index, info)))
                {
                    let remaining = messages.split_off(index + 1);
                    messages.truncate(index);
                    for msg in &messages {
                        tracing::debug!(message = ?msg, "companion message before HelloAck");
                    }
                    return Ok(Some((info, remaining)));
                }
                for msg in &messages {
                    tracing::debug!(message = ?msg, "companion message before HelloAck");
                }
            }
            Ok(_) => {
                tracing::warn!(port = %config.port, "serial link closed (EOF) during companion handshake");
                return Err("serial link closed (EOF)");
            }
            Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {}
            Err(err) => {
                tracing::warn!(error = %err, "serial read failed during companion handshake");
                return Err("serial read failed during companion handshake");
            }
        }
    }
}

/// Outcome of one connected session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkOutcome {
    /// Shutdown was requested; stop without reconnecting.
    Shutdown,
    /// The link failed (EOF, read/write error); reopen the port and re-run detection.
    Disconnected(&'static str),
}

/// Double the reconnect backoff, capped at [`RECONNECT_MAX`].
fn grow_backoff(current: Duration) -> Duration {
    (current.saturating_mul(2)).min(RECONNECT_MAX)
}

/// Open the configured serial port (USB CDC ignores the baud rate).
fn open_serial(config: &SerialConfig) -> Result<Box<dyn SerialPort>> {
    serialport::new(&config.port, config.baud)
        .timeout(READ_TIMEOUT)
        .open()
        .with_context(|| format!("opening serial port {}", config.port))
}

/// Write all of `bytes` with `timeout`, restoring the port's previous (read) timeout afterwards.
///
/// Returns the I/O result plus how many bytes were written, so the caller can distinguish a
/// zero-progress timeout (safe to retry) from a partial frame (must be dropped: retrying would
/// duplicate the prefix on the wire).
fn write_frame_bytes(
    port: &mut dyn SerialPort,
    bytes: &[u8],
    timeout: Duration,
) -> (std::io::Result<()>, usize) {
    let previous = port.timeout();
    let _ = port.set_timeout(timeout);
    let mut written = 0usize;
    let result = loop {
        if written >= bytes.len() {
            break Ok(());
        }
        match port.write(&bytes[written..]) {
            Ok(0) => {
                break Err(std::io::Error::new(
                    std::io::ErrorKind::WriteZero,
                    "serial write returned 0 bytes",
                ));
            }
            Ok(n) => written += n,
            Err(err) if err.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(err) => break Err(err),
        }
    };
    let _ = port.set_timeout(previous);
    (result, written)
}

/// Whether an encoded OMP frame is a resource manifest: a sealed `Data` frame whose sealed-body
/// `payload_flags` byte (the first body byte, right after the 22-byte header) carries
/// `PAYLOAD_IS_MANIFEST` (PROTOCOL.md §5). Only used to arm the receiver-ACK quiet window; the
/// frame bytes are neither modified nor otherwise interpreted here.
fn is_manifest_frame(bytes: &[u8]) -> bool {
    let Some(head) = bytes.get(..HEADER_LEN + 1) else {
        return false;
    };
    let frame_type = head[0] & 0x1F;
    let encrypted = (head[1] & openmesh_core::wire::Flags::ENCRYPTED) != 0;
    frame_type == openmesh_core::wire::FrameType::Data as u8
        && encrypted
        && (head[HEADER_LEN] & openmesh_core::engine::PAYLOAD_IS_MANIFEST) != 0
}

/// Pacing gate for the OMP frames a serial session hands to the radio (see [`TX_MIN_GAP`]).
///
/// The first frame after a (re)connect or a long idle period is written immediately; every later
/// frame waits until at least `gap` has passed since the previous write *completed*, and no frame
/// is written inside the receiver's post-manifest window-ACK quiet window
/// ([`MANIFEST_ACK_HOLD_START`]…[`MANIFEST_ACK_HOLD_END`]). The session loop keeps at most one
/// frame pending while the gate is closed and the blocking port read wakes it every
/// [`READ_TIMEOUT`], so waiting for the gate is a sleep, not a busy-spin; the gate opens within
/// one read timeout of its deadline.
struct TxPacer {
    gap: Duration,
    last_write: Option<Instant>,
    /// Whether the last written frame was a relay copy: the next relay copy then continues the
    /// run without waiting for the gap (see [`TxPacer::ready_for`]).
    last_was_relay: bool,
    /// Manifest write times (oldest first). Each anchors a receiver window-ACK quiet window.
    manifests: Vec<Instant>,
}

impl TxPacer {
    fn new(gap: Duration) -> Self {
        Self {
            gap,
            last_write: None,
            last_was_relay: false,
            manifests: Vec::new(),
        }
    }

    /// Whether a frame may be written now: the gap since the previous write has elapsed and the
    /// write does not land inside a receiver post-manifest window-ACK quiet window. A fresh
    /// session (or an idle link whose previous write is older than `gap`) is ready; immediately
    /// after a write it is not.
    fn ready(&self, now: Instant) -> bool {
        self.ready_for(now, false)
    }
    /// [`Self::ready`] for a frame that may be a relay copy. The gap exists for frames that make
    /// a receiver answer (it leaves the reply/ACK burst room); relay copies released together
    /// after a sender's burst (the engine's relay hold) go out back-to-back instead, so they
    /// cannot drift onto the sender's next frames one gap at a time. The quiet windows still
    /// apply to them.
    fn ready_for(&self, now: Instant, relay: bool) -> bool {
        (relay && self.last_was_relay
            || self
                .last_write
                .is_none_or(|last| now.saturating_duration_since(last) >= self.gap))
            && !self.in_manifest_ack_window(now)
    }
    fn in_manifest_ack_window(&self, now: Instant) -> bool {
        self.manifests.iter().any(|written| {
            let since = now.saturating_duration_since(*written);
            MANIFEST_ACK_HOLD_WINDOWS
                .iter()
                .any(|(start, end)| (*start..*end).contains(&since))
        })
    }

    /// Record that a frame write completed at `now`; gates the next frame from this instant.
    fn wrote(&mut self, now: Instant, manifest: bool) {
        self.wrote_frame(now, manifest, false);
    }
    fn wrote_frame(&mut self, now: Instant, manifest: bool, relay: bool) {
        self.last_write = Some(now);
        self.last_was_relay = relay;
        if manifest {
            // Drop manifests whose windows have already closed, then remember this one. More than
            // a couple of manifests inside one 11.9 s span is not expected; the cap only bounds
            // the bookkeeping if that ever happens.
            self.manifests
                .retain(|written| now.saturating_duration_since(*written) < MANIFEST_ACK_HOLD2_END);
            self.manifests.push(now);
            if self.manifests.len() > 4 {
                self.manifests.remove(0);
            }
        }
    }
}

/// Owns the `--serial` link: opens the port, detects the protocol and reconnects when it drops.
struct SerialWorker {
    config: SerialConfig,
    link: LinkId,
    inbound: mpsc::Sender<Inbound>,
    outbound: mpsc::Receiver<TransportFrame>,
    shutdown: watch::Receiver<bool>,
    stats: Arc<LinkStats>,
    /// Minimum spacing between OMP frames written to the radio; [`TX_MIN_GAP`] in production.
    tx_min_gap: Duration,
    /// Current reconnect delay; reset to [`RECONNECT_MIN`] whenever a session attaches.
    backoff: Duration,
}

impl SerialWorker {
    /// Run until shutdown, reconnecting with bounded backoff whenever the radio link fails.
    fn run(mut self, first_port: Box<dyn SerialPort>) {
        let mut next_port = Some(first_port);
        loop {
            if *self.shutdown.borrow() {
                break;
            }
            let port = match next_port.take() {
                Some(port) => port,
                None => match open_serial(&self.config) {
                    Ok(port) => port,
                    Err(err) => {
                        // Still between sessions: expose the retry state to the API.
                        self.stats.set_state(RadioState::Reconnecting);
                        tracing::warn!(
                            error = %err,
                            port = %self.config.port,
                            retry_in_ms = self.backoff.as_millis(),
                            "serial radio unavailable; retrying"
                        );
                        if !self.wait_for_shutdown(self.backoff) {
                            break;
                        }
                        self.backoff = grow_backoff(self.backoff);
                        continue;
                    }
                },
            };
            match self.run_session(port) {
                LinkOutcome::Shutdown => break,
                LinkOutcome::Disconnected(reason) => {
                    self.stats.set_state(RadioState::Reconnecting);
                    let attempts = self.stats.note_reconnect();
                    tracing::warn!(
                        port = %self.config.port,
                        reason,
                        attempts,
                        retry_in_ms = self.backoff.as_millis(),
                        "serial radio link lost; reconnecting"
                    );
                    if !self.wait_for_shutdown(self.backoff) {
                        break;
                    }
                    self.backoff = grow_backoff(self.backoff);
                }
            }
        }
        self.stats.set_state(RadioState::Stopped);
        tracing::info!(port = %self.config.port, "serial transport stopped");
    }

    /// Detect the radio protocol on a freshly opened port, then pump frames until it fails.
    fn run_session(&mut self, mut port: Box<dyn SerialPort>) -> LinkOutcome {
        let _ = port.set_timeout(READ_TIMEOUT);
        let mut decoder = CompanionDecoder::new();
        match detect_companion(&mut *port, &mut decoder, &self.config) {
            Ok(Some((info, pending))) => {
                log_companion_ready(&info, &self.config);
                self.backoff = RECONNECT_MIN;
                self.stats.set_state(RadioState::Connected);
                self.stats.set_reconnect_attempts(0);
                self.run_companion(port, &info, pending, decoder)
            }
            Ok(None) => {
                self.backoff = RECONNECT_MIN;
                self.stats.set_state(RadioState::Connected);
                self.stats.set_reconnect_attempts(0);
                let buffered = decoder.take_buffered();
                self.run_raw(port, buffered)
            }
            Err(reason) => LinkOutcome::Disconnected(reason),
        }
    }

    /// Wait for `delay`, returning `false` when shutdown was requested first.
    fn wait_for_shutdown(&self, delay: Duration) -> bool {
        let deadline = Instant::now() + delay;
        loop {
            if *self.shutdown.borrow() {
                return false;
            }
            let now = Instant::now();
            if now >= deadline {
                return true;
            }
            std::thread::sleep(SHUTDOWN_POLL.min(deadline - now));
        }
    }

    /// Write one SLIP-framed chunk, tolerating radio-busy backpressure.
    ///
    /// Returns `false` when the frame was dropped. Write failures never tear the link down: real
    /// link loss is detected by the read path. A zero-progress timeout (the radio is draining its
    /// transmit queue) is retried once within [`WRITE_MAX_ATTEMPTS`]; a partially written frame is
    /// dropped instead of retried so the wire never carries a duplicated prefix.
    fn write_frame(&mut self, port: &mut dyn SerialPort, bytes: &[u8]) -> bool {
        for attempt in 1..=WRITE_MAX_ATTEMPTS {
            let (result, written) = write_frame_bytes(port, bytes, WRITE_TIMEOUT);
            match result {
                Ok(()) => return true,
                Err(err) if written > 0 => {
                    tracing::warn!(
                        error = %err,
                        written,
                        len = bytes.len(),
                        "serial write stopped partway; dropping frame (radio backpressure)"
                    );
                    return false;
                }
                Err(err) => {
                    let transient = matches!(
                        err.kind(),
                        std::io::ErrorKind::TimedOut
                            | std::io::ErrorKind::WouldBlock
                            | std::io::ErrorKind::Interrupted
                    );
                    if !transient {
                        tracing::warn!(
                            error = %err,
                            "serial write failed; dropping frame (the read path detects real link loss)"
                        );
                        return false;
                    }
                    tracing::warn!(
                        error = %err,
                        attempt,
                        max_attempts = WRITE_MAX_ATTEMPTS,
                        "serial write timed out (radio busy); retrying frame"
                    );
                    if attempt < WRITE_MAX_ATTEMPTS && !self.wait_for_shutdown(WRITE_RETRY_DELAY) {
                        return false;
                    }
                }
            }
        }
        tracing::warn!(
            len = bytes.len(),
            "dropping frame after repeated write backpressure; link stays up"
        );
        false
    }

    /// Companion mode: `Tx` out, `Rx`/`Event` in, `Ping` keepalive.
    fn run_companion(
        &mut self,
        mut port: Box<dyn SerialPort>,
        info: &CompanionInfo,
        pending: Vec<CompanionMsg>,
        mut decoder: CompanionDecoder,
    ) -> LinkOutcome {
        let max_frame = usize::from(info.max_frame).min(MTU);
        for msg in pending {
            if !self.handle_companion_message(&msg) {
                return LinkOutcome::Shutdown;
            }
        }
        let mut read_buf = [0u8; 512];
        let mut last_ping = Instant::now();
        let mut nonce: u32 = 0;
        let mut pacer = TxPacer::new(self.tx_min_gap);
        // At most one frame is held here while the pacing gate is closed; the rest stay queued in
        // `outbound` (bounded channel) until the gate opens.
        let mut pending: Option<TransportFrame> = None;
        loop {
            if *self.shutdown.borrow() {
                return LinkOutcome::Shutdown;
            }
            // Write as many frames as the pacing gate allows right now. In production that is at
            // most one per loop iteration; the blocking read below sleeps until the gate opens
            // (or until the radio sends something). A zero test gap drains the whole queue here,
            // matching the unpaced behaviour the write-backpressure test relies on.
            loop {
                if pending.is_none() {
                    while let Ok(frame) = self.outbound.try_recv() {
                        if frame.link.is_some_and(|preferred| preferred != self.link) {
                            continue;
                        }
                        if frame.bytes.len() > max_frame {
                            tracing::warn!(
                                len = frame.bytes.len(),
                                max_frame = info.max_frame,
                                "dropping OMP frame larger than the radio max_frame"
                            );
                            continue;
                        }
                        pending = Some(frame);
                        break;
                    }
                }
                let Some(frame) = pending.as_ref() else {
                    break;
                };
                if !pacer.ready_for(Instant::now(), frame.relay) {
                    break;
                }
                let Some(frame) = pending.take() else {
                    break;
                };
                let manifest = is_manifest_frame(&frame.bytes);
                match encode_companion_tx(&frame.bytes) {
                    Ok(bytes) => {
                        self.stats.record_tx();
                        // A write failure is radio backpressure, not link loss: drop the frame
                        // (OMP tolerates loss) and keep the session up.
                        let _ = self.write_frame(&mut *port, &bytes);
                        // Header metadata only (no body), for the bench TX timeline: the matching
                        // line for frames coming from the radio is "radio frame received".
                        match openmesh_core::wire::Frame::decode(&frame.bytes) {
                            Ok(decoded) => tracing::debug!(
                                bytes = frame.bytes.len(),
                                kind = ?decoded.typ,
                                src = %decoded.src,
                                dst = %decoded.dst,
                                seq = decoded.seq,
                                ttl = decoded.ttl,
                                "radio frame written"
                            ),
                            Err(_) => tracing::debug!(
                                bytes = frame.bytes.len(),
                                "radio frame written (undecodable header)"
                            ),
                        }
                        // F15: gate the next frame from when this write *completed* — the radio
                        // may have blocked on its own transmission, and the receiver's relay+ACK
                        // burst starts when the frame finishes on air. A manifest also arms the
                        // receiver's delayed window-ACK quiet window (see
                        // [`MANIFEST_ACK_HOLD_START`]), which holds the next chunk batch's frames.
                        pacer.wrote_frame(Instant::now(), manifest, frame.relay);
                    }
                    Err(err) => tracing::warn!(error = %err, "failed to encode companion Tx"),
                }
            }
            // The keepalive is not an OMP frame (it never transmits on air), so it is neither
            // paced nor able to be starved by a long resource burst: it stays on its 20 s timer.
            if last_ping.elapsed() >= PING_INTERVAL {
                last_ping = Instant::now();
                nonce = nonce.wrapping_add(1);
                match encode_companion_ping(nonce) {
                    Ok(bytes) => {
                        // A lost keepalive is harmless: the next one is 20 s away.
                        let _ = self.write_frame(&mut *port, &bytes);
                    }
                    Err(err) => tracing::warn!(error = %err, "failed to encode companion Ping"),
                }
            }
            match port.read(&mut read_buf) {
                Ok(n) if n > 0 => {
                    for msg in decoder.push(&read_buf[..n]) {
                        if !self.handle_companion_message(&msg) {
                            return LinkOutcome::Shutdown;
                        }
                    }
                }
                Ok(_) => {
                    tracing::warn!(port = %self.config.port, "serial link closed (EOF)");
                    return LinkOutcome::Disconnected("serial link closed (EOF)");
                }
                Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {}
                Err(err) => {
                    tracing::warn!(error = %err, "serial read failed");
                    return LinkOutcome::Disconnected("serial read failed");
                }
            }
        }
    }

    /// Handle one decoded companion message. Returns `false` when the engine side is gone.
    fn handle_companion_message(&mut self, msg: &CompanionMsg) -> bool {
        match msg {
            CompanionMsg::Rx { .. } => {
                let Some(inbound) = rx_to_inbound(msg, self.link) else {
                    tracing::debug!("dropping companion Rx with an invalid OMP frame size");
                    return true;
                };
                self.stats.record_rx(
                    inbound.link.as_ref().and_then(|info| info.rssi),
                    inbound.link.as_ref().and_then(|info| info.snr),
                );
                self.inbound.blocking_send(inbound).is_ok()
            }
            CompanionMsg::Event { kind, detail } => {
                tracing::info!(kind = %kind, detail = %detail, "serial radio event");
                true
            }
            CompanionMsg::HelloAck { fw_version, .. } => {
                tracing::info!(fw_version = %fw_version, "serial radio sent another companion HelloAck");
                true
            }
            CompanionMsg::Pong { nonce } => {
                tracing::debug!(nonce, "companion keepalive answered");
                true
            }
            other => {
                tracing::debug!(message = ?other, "ignoring companion message");
                true
            }
        }
    }

    /// Raw fallback mode: SLIP-delimited OMP frames in both directions.
    fn run_raw(&mut self, mut port: Box<dyn SerialPort>, buffered: Vec<u8>) -> LinkOutcome {
        tracing::info!(
            port = %self.config.port,
            "serial radio using raw OMP frame mode (no companion HelloAck)"
        );
        let mut decoder = SlipDecoder::new();
        let mut read_buf = [0u8; 512];
        for frame in decoder.push(&buffered) {
            if !self.accept_raw_frame(frame) {
                return LinkOutcome::Shutdown;
            }
        }
        let mut pacer = TxPacer::new(self.tx_min_gap);
        // Same one-frame pacing gate as companion mode: raw frames also go on air through the
        // same half-duplex radio, so consecutive writes keep [`TX_MIN_GAP`] apart.
        let mut pending: Option<TransportFrame> = None;
        loop {
            if *self.shutdown.borrow() {
                return LinkOutcome::Shutdown;
            }
            loop {
                if pending.is_none() {
                    while let Ok(frame) = self.outbound.try_recv() {
                        if frame.link.is_some_and(|preferred| preferred != self.link) {
                            continue;
                        }
                        pending = Some(frame);
                        break;
                    }
                }
                if !pacer.ready(Instant::now()) {
                    break;
                }
                let Some(frame) = pending.take() else {
                    break;
                };
                let manifest = is_manifest_frame(&frame.bytes);
                self.stats.record_tx();
                // A write failure is radio backpressure, not link loss: drop the frame and keep
                // the session (read errors/EOF handle real disconnects).
                let _ = self.write_frame(&mut *port, &slip_encode(&frame.bytes));
                pacer.wrote(Instant::now(), manifest);
            }
            match port.read(&mut read_buf) {
                Ok(n) if n > 0 => {
                    for frame in decoder.push(&read_buf[..n]) {
                        if !self.accept_raw_frame(frame) {
                            return LinkOutcome::Shutdown;
                        }
                    }
                }
                Ok(_) => {
                    tracing::warn!(port = %self.config.port, "serial link closed (EOF)");
                    return LinkOutcome::Disconnected("serial link closed (EOF)");
                }
                Err(err) if err.kind() == std::io::ErrorKind::TimedOut => {}
                Err(err) => {
                    tracing::warn!(error = %err, "serial read failed");
                    return LinkOutcome::Disconnected("serial read failed");
                }
            }
        }
    }

    /// Feed one raw-mode frame to the engine. Returns `false` when the engine side is gone.
    fn accept_raw_frame(&mut self, frame: Vec<u8>) -> bool {
        if frame.len() < HEADER_LEN || frame.len() > MTU {
            return true;
        }
        self.stats.record_rx(None, None);
        let msg = Inbound {
            bytes: frame,
            link: Some(LinkInfo {
                link: self.link,
                peer: None,
                rssi: None,
                snr: None,
            }),
        };
        self.inbound.blocking_send(msg).is_ok()
    }
}

/// Open `path` and start the serial transport thread.
pub fn spawn(
    config: SerialConfig,
    link: LinkId,
    inbound: mpsc::Sender<Inbound>,
    shutdown: watch::Receiver<bool>,
) -> Result<TransportHandle> {
    let tx_min_gap = config.tx_min_gap;
    spawn_with_tx_gap(config, link, inbound, shutdown, tx_min_gap)
}

/// [`spawn`] with an explicit outbound frame gap, overriding `SerialConfig::tx_min_gap`.
///
/// Production uses [`TX_MIN_GAP`] through `spawn`; the write-backpressure test passes zero so it
/// can fill the PTY buffer quickly (it exercises the backpressure path, not the pacing gate).
fn spawn_with_tx_gap(
    config: SerialConfig,
    link: LinkId,
    inbound: mpsc::Sender<Inbound>,
    shutdown: watch::Receiver<bool>,
    tx_min_gap: Duration,
) -> Result<TransportHandle> {
    let port = open_serial(&config)?;
    let (tx, outbound) = mpsc::channel::<TransportFrame>(OUTBOUND_QUEUE);
    let stats = make_link_stats();
    // Exposed as `status.radio.state`/`hello.radios[].state`: the tty is open but the companion
    // handshake has not finished yet.
    stats.set_state(RadioState::Connecting);
    let stats_task = stats.clone();
    let label = format!("Serial {} @{}", config.port, config.baud);
    std::thread::Builder::new()
        .name("openmesh-serial".into())
        .spawn(move || {
            let worker = SerialWorker {
                config,
                link,
                inbound,
                outbound,
                shutdown,
                stats: stats_task,
                tx_min_gap,
                backoff: RECONNECT_MIN,
            };
            worker.run(port);
        })
        .context("spawning serial reader thread")?;
    Ok(TransportHandle {
        id: link,
        kind: "serial",
        label,
        tx,
        stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hello_ack() -> CompanionMsg {
        CompanionMsg::HelloAck {
            proto: COMPANION_PROTO,
            fw_version: "0.7.1".to_string(),
            node_id: [0x68, 0x5a, 0x7e, 0xda, 0x39, 0xa2, 0xad, 0x9c],
            max_frame: 240,
            caps: 615,
            region: "EU868".to_string(),
            profile: "MEDIUM_FAST".to_string(),
        }
    }

    fn rx_message(frame: Vec<u8>) -> CompanionMsg {
        CompanionMsg::Rx {
            frame,
            rssi: -71,
            snr: 16,
            link: "lora".to_string(),
            at_ms: 42,
        }
    }

    fn encoded(msg: &CompanionMsg) -> Vec<u8> {
        companion::encode_slip(msg).expect("encode companion message")
    }

    // --- existing raw-frame SLIP tests -------------------------------------------------------

    #[test]
    fn raw_slip_buffer_is_bounded_and_recovers() {
        let mut decoder = SlipDecoder::new();
        // Sync on a delimiter first, then stream bytes without one.
        decoder.push(&[SLIP_END]);
        let flood = vec![0x42u8; MAX_SLIP_BUFFER + 1024];
        assert!(decoder.push(&flood).is_empty());
        assert_eq!(
            decoder.buf.len(),
            0,
            "overflowing partial frame must be dropped"
        );
        // A following valid frame resynchronises and decodes normally.
        let payload = vec![1u8, 2, 3];
        let frames = decoder.push(&slip_encode(&payload));
        assert_eq!(frames, vec![payload]);
    }

    #[test]
    fn slip_roundtrip_escapes_special_bytes() {
        let payload = vec![0x01, SLIP_END, 0x02, SLIP_ESC, 0x03];
        let encoded = slip_encode(&payload);
        assert_eq!(encoded.first(), Some(&SLIP_END));
        assert_eq!(encoded.last(), Some(&SLIP_END));
        let mut decoder = SlipDecoder::new();
        let frames = decoder.push(&encoded);
        assert_eq!(frames, vec![payload]);
    }

    #[test]
    fn slip_decoder_handles_split_and_noise() {
        let payload = vec![9u8; 40];
        let encoded = slip_encode(&payload);
        let mut decoder = SlipDecoder::new();
        let mut frames = Vec::new();
        // Leading noise before the first delimiter is ignored by the frame sync.
        frames.extend(decoder.push(&[0, 7, 9]));
        for chunk in encoded.chunks(3) {
            frames.extend(decoder.push(chunk));
        }
        assert_eq!(frames, vec![payload]);
    }

    #[test]
    fn slip_decoder_skips_empty_frames() {
        let mut decoder = SlipDecoder::new();
        assert!(decoder.push(&[SLIP_END, SLIP_END, SLIP_END]).is_empty());
    }

    #[test]
    fn malformed_escape_drops_frame() {
        let mut decoder = SlipDecoder::new();
        decoder.push(&[0x11, SLIP_ESC, 0x42]);
        let frames = decoder.push(&[SLIP_END]);
        assert!(frames.is_empty());
        assert_eq!(decoder.push(&slip_encode(b"ok")), vec![b"ok".to_vec()]);
    }

    // --- companion-mode codec + mapping tests -----------------------------------------------

    #[test]
    fn companion_hello_is_wire_compatible() {
        let wire = encoded(&hello_message());
        let (msg, consumed) = companion::decode_slip(&wire).expect("Hello decodes");
        assert_eq!(consumed, wire.len());
        match msg {
            CompanionMsg::Hello {
                proto,
                app_version,
                wants_events,
            } => {
                assert_eq!(proto, COMPANION_PROTO);
                assert!(
                    app_version.starts_with("openmesh-bridge/"),
                    "unexpected app_version {app_version}"
                );
                assert!(wants_events);
            }
            other => panic!("expected Hello, got {other:?}"),
        }
    }

    #[test]
    fn companion_decoder_reassembles_split_frames_and_noise() {
        let frame = vec![0x42u8; 40];
        let wire = encoded(&rx_message(frame.clone()));
        let mut decoder = CompanionDecoder::new();
        let mut messages = Vec::new();
        // Line noise before the frame plus deliberately split reads.
        messages.extend(decoder.push(&[0x00, 0x11, 0x22]));
        for chunk in wire.chunks(3) {
            messages.extend(decoder.push(chunk));
        }
        assert_eq!(messages.len(), 1);
        let inbound = rx_to_inbound(&messages[0], 7).expect("Rx maps to engine input");
        assert_eq!(inbound.bytes, frame);
        let info = inbound.link.expect("link info");
        assert_eq!(info.link, 7);
        assert_eq!(info.rssi, Some(-71));
        assert_eq!(info.snr, Some(4.0));
    }

    #[test]
    fn companion_hello_ack_is_classified() {
        let wire = encoded(&hello_ack());
        let mut decoder = CompanionDecoder::new();
        let messages = decoder.push(&wire);
        let info = companion_info(&messages[0]).expect("HelloAck classified");
        assert_eq!(
            info,
            CompanionInfo {
                proto: 1,
                fw_version: "0.7.1".to_string(),
                node_id: [0x68, 0x5a, 0x7e, 0xda, 0x39, 0xa2, 0xad, 0x9c],
                max_frame: 240,
                caps: 615,
                region: "EU868".to_string(),
                profile: "MEDIUM_FAST".to_string(),
            }
        );
        assert_eq!(hex::encode(info.node_id), "685a7eda39a2ad9c");
    }

    #[test]
    fn companion_tx_roundtrips_omp_frame() {
        // 0xC0/0xDB bytes must survive the SLIP escaping.
        let frame = vec![0xAA, SLIP_END, SLIP_ESC, 0x00, 0x7F];
        let wire = encode_companion_tx(&frame).expect("Tx encodes");
        let (msg, consumed) = companion::decode_slip(&wire).expect("Tx decodes");
        assert_eq!(consumed, wire.len());
        match msg {
            CompanionMsg::Tx { frame: decoded } => assert_eq!(decoded, frame),
            other => panic!("expected Tx, got {other:?}"),
        }
    }

    #[test]
    fn companion_ping_roundtrips() {
        let wire = encode_companion_ping(0xDEAD_BEEF).expect("Ping encodes");
        let (msg, consumed) = companion::decode_slip(&wire).expect("Ping decodes");
        assert_eq!(consumed, wire.len());
        assert_eq!(msg, CompanionMsg::Ping { nonce: 0xDEAD_BEEF });
    }

    #[test]
    fn companion_decoder_resyncs_after_bad_frame() {
        // A complete frame with a flipped CRC is dropped; the next good frame still decodes.
        let mut bad_chunk = companion::encode(&hello_ack()).expect("chunk encodes");
        let last = bad_chunk.len() - 1;
        bad_chunk[last] ^= 0xFF;
        let mut stream = slip_encode(&bad_chunk);
        stream.extend_from_slice(&encoded(&hello_ack()));
        let mut decoder = CompanionDecoder::new();
        let messages = decoder.push(&stream);
        assert_eq!(messages.len(), 1, "bad frame dropped, good frame decoded");
        assert!(companion_info(&messages[0]).is_some());
    }

    #[test]
    fn companion_rx_rejects_invalid_frame_size() {
        // A frame shorter than the fixed OMP header is malformed and is not forwarded.
        let msg = rx_message(vec![0x01, 0x02]);
        assert!(rx_to_inbound(&msg, 1).is_none());
        // Non-Rx messages never become engine input.
        assert!(rx_to_inbound(&hello_ack(), 1).is_none());
    }

    #[test]
    fn companion_info_ignores_other_messages() {
        assert!(companion_info(&CompanionMsg::Ping { nonce: 1 }).is_none());
        assert!(companion_info(&rx_message(vec![0u8; HEADER_LEN])).is_none());
    }

    // --- reconnect backoff unit tests ------------------------------------------------------

    #[test]
    fn reconnect_backoff_doubles_and_caps() {
        let mut delay = RECONNECT_MIN;
        assert_eq!(delay, Duration::from_millis(250));
        for expected in [
            Duration::from_millis(500),
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4),
            RECONNECT_MAX,
            RECONNECT_MAX,
        ] {
            delay = grow_backoff(delay);
            assert_eq!(delay, expected);
        }
    }

    /// F15 pacing gate: the first frame of a session (or after an idle link) is immediate; every
    /// later frame waits until at least the gap has passed since the previous write completed.
    #[test]
    fn tx_pacer_gates_later_frames_but_not_the_first() {
        let t0 = Instant::now();
        let mut pacer = TxPacer::new(TX_MIN_GAP);
        assert!(
            pacer.ready(t0),
            "first frame after connect/idle is immediate"
        );
        assert!(
            TxPacer::new(TX_MIN_GAP).ready(t0),
            "a fresh session (e.g. after a reconnect) starts un-gated"
        );

        pacer.wrote(t0, false);
        assert!(!pacer.ready(t0), "no second frame at the same instant");
        assert!(
            !pacer.ready(t0 + TX_MIN_GAP - Duration::from_millis(1)),
            "one millisecond short of the gap must still wait"
        );
        assert!(
            pacer.ready(t0 + TX_MIN_GAP),
            "the gate opens exactly TX_MIN_GAP after the previous write"
        );

        // The gate is measured from the last write, not from the first: with the gap open, a
        // write at t0+gap closes it again for another full gap.
        pacer.wrote(t0 + TX_MIN_GAP, false);
        assert!(!pacer.ready(t0 + TX_MIN_GAP + Duration::from_millis(2699)));
        assert!(pacer.ready(t0 + TX_MIN_GAP + TX_MIN_GAP));
        // A long idle period only makes the gate more open (the next frame is immediate).
        assert!(pacer.ready(t0 + Duration::from_secs(600)));

        // Guard the production value: the measured manifest stage (air + relay/ACK burst) is
        // ~2.2 s, so a value below 2.5 s would silently reintroduce the F15 collision on hardware.
        assert!(
            TX_MIN_GAP >= Duration::from_millis(2500),
            "TX_MIN_GAP must cover the ~2.2 s manifest stage (air + relay/ACK burst)"
        );
    }

    /// F15 follow-up: after a manifest is written the pacer keeps the air clear during the
    /// receiver's 5 s delayed window-ACK window, so the second chunk of the first batch waits
    /// until manifest + 6.8 s instead of colliding with the ACK at manifest + 5.4 s.
    #[test]
    fn tx_pacer_holds_frames_out_of_the_receiver_ack_window() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;

        // A manifest written at t0 arms the window; chunk0 at +2.7 is allowed, chunk1 (due at
        // +5.4) is held, and the gate reopens at +6.8.
        let mut pacer = TxPacer::new(TX_MIN_GAP);
        pacer.wrote(t0, true);
        assert!(!pacer.ready(t0 + ms(2699)), "gap still closed at +2.699 s");
        assert!(pacer.ready(t0 + TX_MIN_GAP), "chunk0 at +2.7 s is allowed");
        pacer.wrote(t0 + TX_MIN_GAP, false);
        assert!(
            !pacer.ready(t0 + TX_MIN_GAP + TX_MIN_GAP),
            "chunk1 due at +5.4 s is held out of the receiver's ACK window"
        );
        assert!(
            !pacer.ready(t0 + MANIFEST_ACK_HOLD_START),
            "the hold starts at manifest+5.0 s"
        );
        assert!(
            !pacer.ready(t0 + MANIFEST_ACK_HOLD_END - ms(1)),
            "one millisecond before the window closes must still wait"
        );
        assert!(
            pacer.ready(t0 + MANIFEST_ACK_HOLD_END),
            "the held frame goes out at manifest+6.8 s (gap since chunk0 is 4.1 s)"
        );
        pacer.wrote(t0 + MANIFEST_ACK_HOLD_END, false);
        assert!(
            pacer.ready(t0 + MANIFEST_ACK_HOLD_END + TX_MIN_GAP),
            "normal pacing resumes after the held frame"
        );

        // A frame that would be written just before the window (5.1 s after the manifest) is
        // still held: its airtime would overlap the ACK starting at ~5.6 s.
        let mut early = TxPacer::new(TX_MIN_GAP);
        early.wrote(t0, true);
        assert!(
            early.ready(t0 + ms(4900)),
            "a frame due at +4.9 s is before the window"
        );
        assert!(
            !early.ready(t0 + ms(5100)),
            "a frame due at +5.1 s is held (airtime overlaps the ACK)"
        );

        // Non-manifest frames never arm the window (e.g. a short channel text at +5.4 s).
        let mut plain = TxPacer::new(TX_MIN_GAP);
        plain.wrote(t0, false);
        assert!(plain.ready(t0 + ms(5400)), "only manifests arm the window");

        // Two manifests 2.7 s apart keep both windows: the first closes at +6.8, the second at
        // +9.5, so a frame at +8.0 s waits for the second window.
        let mut two = TxPacer::new(TX_MIN_GAP);
        two.wrote(t0, true);
        two.wrote(t0 + TX_MIN_GAP, true);
        assert!(!two.ready(t0 + ms(5400)), "first window");
        assert!(two.ready(t0 + ms(7000)), "between the two windows");
        assert!(
            !two.ready(t0 + ms(8000)),
            "second window from the second manifest"
        );
        assert!(two.ready(t0 + ms(9600)), "second window closed at +9.5 s");

        // The production window must end strictly after the worst measured ACK air end
        // (manifest write + ~6.2 s observed, ~6.5 s bound) and keep the page inside the waiter.
        assert!(MANIFEST_ACK_HOLD_END >= ms(6600));
        assert!(MANIFEST_ACK_HOLD_START >= ms(5000));
        assert!(MANIFEST_ACK_HOLD_START < MANIFEST_ACK_HOLD_END);
    }

    /// The receiver's delayed window ACK repeats 5 s after the previous one, so the pacer keeps a
    /// second quiet window at manifest + [9.9, 11.9] s for the paced chunk batch (page root).
    #[test]
    fn tx_pacer_holds_second_receiver_ack_window() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;

        let mut pacer = TxPacer::new(TX_MIN_GAP);
        pacer.wrote(t0, true);
        // A frame after the first window but before the second (e.g. the held chunk at +6.8 s,
        // then the next one 2.7 s later at +9.5 s) is allowed.
        assert!(pacer.ready(t0 + ms(7200)));
        assert!(
            pacer.ready(t0 + ms(9500)),
            "a frame at manifest+9.5 s is before the second window"
        );
        pacer.wrote(t0 + ms(7200), false);
        // A frame due at +9.9 s (gap 2.7 s) is held: the second ACK can start at ~+10.64 s.
        assert!(
            !pacer.ready(t0 + MANIFEST_ACK_HOLD2_START),
            "the second hold window starts at manifest+9.9 s"
        );
        assert!(
            !pacer.ready(t0 + MANIFEST_ACK_HOLD2_END - ms(1)),
            "one millisecond before the second window closes must still wait"
        );
        assert!(
            pacer.ready(t0 + MANIFEST_ACK_HOLD2_END),
            "the held frame goes out at manifest+11.9 s (gap since +7.2 s is 4.7 s)"
        );
        pacer.wrote(t0 + MANIFEST_ACK_HOLD2_END, false);
        assert!(!pacer.ready(t0 + MANIFEST_ACK_HOLD2_END + ms(2699)));
        assert!(pacer.ready(t0 + MANIFEST_ACK_HOLD2_END + TX_MIN_GAP));

        // A frame due just before the second window (e.g. at +9.8 s) is allowed: it ends by
        // +10.35 s, before the earliest second ACK (+10.64 s).
        let mut early = TxPacer::new(TX_MIN_GAP);
        early.wrote(t0, true);
        early.wrote(t0 + ms(7100), false);
        assert!(early.ready(t0 + ms(9800)));

        // Non-manifest frames never arm either window (a short text at +5.4 s or +10.0 s).
        let mut plain = TxPacer::new(TX_MIN_GAP);
        plain.wrote(t0, false);
        assert!(plain.ready(t0 + ms(5400)));
        assert!(plain.ready(t0 + ms(10000)));
        assert!(plain.ready(t0 + ms(11900)));

        // Ordering guards: both windows sit inside the 20 s page waiter budget, and the second
        // window must end after the measured worst-case ACK#2 air end (manifest + 11.83 s).
        assert!(MANIFEST_ACK_HOLD2_START > MANIFEST_ACK_HOLD_END);
        assert!(MANIFEST_ACK_HOLD2_END >= ms(11830));
        assert!(MANIFEST_ACK_HOLD2_END < ms(12500));
    }

    /// The manifest peek: only a sealed `Data` frame with `PAYLOAD_IS_MANIFEST` is a manifest;
    /// chunks (`Resource`), ACKs, plaintext frames and short buffers are not.
    #[test]
    fn relay_copies_continue_a_relay_run_without_waiting_for_the_gap() {
        let t0 = Instant::now();
        let mut pacer = TxPacer::new(TX_MIN_GAP);
        // The first relay copy waits like any frame once the gap has closed.
        pacer.wrote_frame(t0, false, false);
        assert!(!pacer.ready_for(t0 + Duration::from_millis(1_000), true));
        assert!(pacer.ready_for(t0 + TX_MIN_GAP, true));
        // A relay copy that follows a relay copy goes out at once: the engine releases a
        // burst's held copies together and they must not drift onto the sender's next frames.
        pacer.wrote_frame(t0 + TX_MIN_GAP, false, true);
        assert!(pacer.ready_for(t0 + TX_MIN_GAP + Duration::from_millis(1), true));
        assert!(
            !pacer.ready(t0 + TX_MIN_GAP + Duration::from_millis(1)),
            "a non-relay frame still waits"
        );
        pacer.wrote_frame(t0 + TX_MIN_GAP + Duration::from_millis(1), false, false);
        assert!(
            !pacer.ready_for(t0 + TX_MIN_GAP + Duration::from_millis(2), true),
            "the run ended"
        );
        // The manifest quiet windows still hold relay copies.
        let mut windows = TxPacer::new(TX_MIN_GAP);
        windows.wrote_frame(t0, true, true);
        windows.wrote_frame(t0 + Duration::from_millis(5_100), false, true);
        assert!(!windows.ready_for(t0 + Duration::from_millis(5_200), true));
        assert!(windows.ready_for(t0 + MANIFEST_ACK_HOLD_END, true));
    }

    #[test]
    fn is_manifest_frame_peeks_at_the_sealed_body_flags() {
        let mut manifest = vec![0u8; 198];
        manifest[0] = (1 << 5) | openmesh_core::wire::FrameType::Data as u8;
        manifest[1] = openmesh_core::wire::Flags::ENCRYPTED;
        manifest[HEADER_LEN] = openmesh_core::engine::PAYLOAD_IS_MANIFEST;
        assert!(is_manifest_frame(&manifest));

        // Identity hint + manifest: both payload flags set.
        manifest[HEADER_LEN] = openmesh_core::engine::PAYLOAD_IS_MANIFEST
            | openmesh_core::engine::PAYLOAD_IDENTITY_INCLUDED;
        assert!(is_manifest_frame(&manifest));

        // A chunk is a Resource frame and must never arm the window.
        let mut chunk = manifest.clone();
        chunk[0] = (1 << 5) | openmesh_core::wire::FrameType::Resource as u8;
        chunk[HEADER_LEN] = 0;
        assert!(!is_manifest_frame(&chunk));

        // A plaintext Data frame (no ENCRYPTED flag) is never a manifest, even if the byte at the
        // payload-flag offset happens to have bit 2 set.
        let mut plain = manifest.clone();
        plain[1] = 0;
        assert!(!is_manifest_frame(&plain));

        // A Data frame with other payload flags only.
        let mut ack = manifest.clone();
        ack[HEADER_LEN] = openmesh_core::engine::PAYLOAD_IS_ACK;
        assert!(!is_manifest_frame(&ack));

        // Too short to hold the header + payload flags.
        assert!(!is_manifest_frame(&manifest[..HEADER_LEN]));
    }

    // --- PTY fake-radio integration tests (unix only, no hardware) -------------------------

    /// A fake OpenMesh radio on the master side of a PTY pair.
    #[cfg(unix)]
    struct FakeRadio {
        port: serialport::TTYPort,
        buf: Vec<u8>,
        read_buf: [u8; 512],
    }

    #[cfg(unix)]
    impl FakeRadio {
        fn new(mut port: serialport::TTYPort) -> Self {
            port.set_timeout(READ_TIMEOUT).expect("radio timeout");
            Self {
                port,
                buf: Vec::new(),
                read_buf: [0u8; 512],
            }
        }

        /// Drain the radio end and decode every complete companion frame.
        fn pump(&mut self) -> Vec<CompanionMsg> {
            if let Ok(n) = self.port.read(&mut self.read_buf) {
                if n > 0 {
                    self.buf.extend_from_slice(&self.read_buf[..n]);
                }
            }
            let mut messages = Vec::new();
            loop {
                match companion::decode_slip(&self.buf) {
                    Ok((msg, consumed)) => {
                        self.buf.drain(..consumed);
                        messages.push(msg);
                    }
                    Err(openmesh_core::Error::BufferTooSmall { .. }) => break,
                    Err(_) => {
                        // Keep the fake radio simple: drop unparsable bytes and resync.
                        self.buf.clear();
                        break;
                    }
                }
            }
            messages
        }

        fn wait_for(
            &mut self,
            timeout: Duration,
            predicate: impl Fn(&CompanionMsg) -> bool,
        ) -> Option<CompanionMsg> {
            let deadline = Instant::now() + timeout;
            loop {
                for msg in self.pump() {
                    if predicate(&msg) {
                        return Some(msg);
                    }
                }
                if Instant::now() >= deadline {
                    return None;
                }
                std::thread::sleep(Duration::from_millis(5));
            }
        }

        fn write_msg(&mut self, msg: &CompanionMsg) {
            std::io::Write::write_all(&mut self.port, &encoded(msg)).expect("write to bridge");
        }
    }

    /// Create (or replace) a symlink that points at a fake radio's PTY slave path.
    #[cfg(unix)]
    fn point_symlink_at(dir: &tempfile::TempDir, target: &str) -> std::path::PathBuf {
        let link = dir.path().join("radio");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(target, &link).expect("create pty symlink");
        link
    }

    #[cfg(unix)]
    fn pty_config(link_path: &std::path::Path) -> SerialConfig {
        SerialConfig {
            port: link_path.display().to_string(),
            baud: 115_200,
            region: "EU868".to_string(),
            profile: "MEDIUM_FAST".to_string(),
            tx_min_gap: TX_MIN_GAP,
        }
    }

    #[cfg(unix)]
    fn wait_for_inbound(rx: &mut mpsc::Receiver<Inbound>, timeout: Duration) -> Option<Inbound> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Ok(inbound) = rx.try_recv() {
                return Some(inbound);
            }
            if Instant::now() >= deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Block until the serial worker thread has exited (it holds the only extra stats `Arc`).
    #[cfg(unix)]
    fn wait_for_worker_exit(handle: &TransportHandle) {
        let deadline = Instant::now() + Duration::from_secs(2);
        while Arc::strong_count(&handle.stats) > 1 {
            assert!(Instant::now() < deadline, "serial worker did not stop");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// Block until the radio link state reaches `expected` (used by the state-transition tests).
    #[cfg(unix)]
    fn wait_for_radio_state(
        handle: &TransportHandle,
        expected: RadioState,
        timeout: Duration,
    ) -> bool {
        let deadline = Instant::now() + timeout;
        loop {
            if handle.stats.state() == expected {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Drive one complete companion session: Hello -> HelloAck -> Tx -> Rx.
    ///
    /// `expected_before_ack` is the radio link state while the bridge waits for the handshake:
    /// `Connecting` on first attach, `Reconnecting` after a recovered link loss.
    #[cfg(unix)]
    fn run_session_round_trip(
        radio: &mut FakeRadio,
        handle: &TransportHandle,
        inbound_rx: &mut mpsc::Receiver<Inbound>,
        label: &str,
        expected_before_ack: RadioState,
    ) {
        radio
            .wait_for(Duration::from_secs(5), |msg| {
                matches!(msg, CompanionMsg::Hello { proto: 1, .. })
            })
            .unwrap_or_else(|| panic!("{label}: bridge sent companion Hello"));
        assert!(
            wait_for_radio_state(handle, expected_before_ack, Duration::from_secs(2)),
            "{label}: expected state {:?}, got {:?} before HelloAck",
            expected_before_ack,
            handle.stats.state()
        );
        radio.write_msg(&hello_ack());
        assert!(
            wait_for_radio_state(handle, RadioState::Connected, Duration::from_secs(2)),
            "{label}: link did not become Connected after HelloAck (got {:?})",
            handle.stats.state()
        );
        // Give the worker a moment to leave the handshake loop and enter companion mode.
        std::thread::sleep(Duration::from_millis(100));

        let frame = vec![0x42u8; 40];
        handle.send(&TransportFrame {
            relay: false,
            bytes: frame.clone(),
            mode: openmesh_core::SendMode::Flood,
            link: None,
            exclude: None,
        });
        let sent = radio
            .wait_for(Duration::from_secs(5), |msg| {
                matches!(msg, CompanionMsg::Tx { .. })
            })
            .unwrap_or_else(|| panic!("{label}: bridge sent companion Tx"));
        match sent {
            CompanionMsg::Tx { frame: decoded } => assert_eq!(decoded, frame, "{label}"),
            other => panic!("{label}: expected Tx, got {other:?}"),
        }

        let rx_frame = vec![0x33u8; 40];
        radio.write_msg(&rx_message(rx_frame.clone()));
        let inbound = wait_for_inbound(inbound_rx, Duration::from_secs(5))
            .unwrap_or_else(|| panic!("{label}: bridge forwarded companion Rx"));
        assert_eq!(inbound.bytes, rx_frame, "{label}");
        let info = inbound.link.expect("link info");
        assert_eq!(info.link, 9);
        assert_eq!(info.rssi, Some(-71));
        assert_eq!(info.snr, Some(4.0));
    }

    #[cfg(unix)]
    #[test]
    fn companion_mode_round_trip_over_pty() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let (radio_port, slave) = serialport::TTYPort::pair().expect("create pty pair");
        let link_path = point_symlink_at(&dir, &slave.name().expect("slave pty path"));
        drop(slave);

        let (inbound_tx, mut inbound_rx) = mpsc::channel::<Inbound>(8);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle = spawn(pty_config(&link_path), 9, inbound_tx, shutdown_rx)
            .expect("spawn serial transport");
        let mut radio = FakeRadio::new(radio_port);

        run_session_round_trip(
            &mut radio,
            &handle,
            &mut inbound_rx,
            "initial",
            RadioState::Connecting,
        );
        // The 20 s keepalive does not fire in this short test; Tx/Rx mapping is already covered.
        assert_eq!(handle.stats.rx(), 1);
        assert_eq!(handle.stats.tx(), 1);
        assert_eq!(handle.stats.state(), RadioState::Connected);
        assert_eq!(handle.stats.reconnect_attempts(), 0);

        shutdown_tx.send(true).expect("request shutdown");
        wait_for_worker_exit(&handle);
        assert_eq!(handle.stats.state(), RadioState::Stopped);
    }

    /// F15 regression: a burst of frames queued by the engine (resource manifest + first chunk
    /// batch) must leave the bridge one [`TX_MIN_GAP`] apart, so the receiver's relay/ACK burst
    /// finishes before the next frame reaches the air; only the first frame after idle is
    /// immediate. The radio here is a PTY fake, so this checks the bridge-side pacing only.
    #[cfg(unix)]
    #[test]
    fn companion_tx_frames_are_spaced_by_tx_min_gap() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let (radio_port, slave) = serialport::TTYPort::pair().expect("create pty pair");
        let link_path = point_symlink_at(&dir, &slave.name().expect("slave pty path"));
        drop(slave);

        let (inbound_tx, _inbound_rx) = mpsc::channel::<Inbound>(8);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle = spawn(pty_config(&link_path), 9, inbound_tx, shutdown_rx)
            .expect("spawn serial transport");
        let mut radio = FakeRadio::new(radio_port);
        // Sample the fake radio quickly so arrival timestamps are not blurred by READ_TIMEOUT.
        radio
            .port
            .set_timeout(Duration::from_millis(5))
            .expect("radio timeout");

        radio
            .wait_for(Duration::from_secs(5), |msg| {
                matches!(msg, CompanionMsg::Hello { proto: 1, .. })
            })
            .expect("bridge sent companion Hello");
        radio.write_msg(&hello_ack());
        assert!(
            wait_for_radio_state(&handle, RadioState::Connected, Duration::from_secs(2)),
            "link did not become Connected after HelloAck"
        );
        // Give the worker a moment to leave the handshake loop and enter companion mode.
        std::thread::sleep(Duration::from_millis(100));

        // Three frames queued in one burst: the shape of a long-text/page resource (manifest plus
        // the first paced chunk batch) that the core emits in a single `Processed`.
        let frames: Vec<Vec<u8>> = vec![vec![0x11u8; 200], vec![0x22u8; 210], vec![0x33u8; 120]];
        let queued_at = Instant::now();
        for bytes in &frames {
            handle.send(&TransportFrame {
                relay: false,
                bytes: bytes.clone(),
                mode: openmesh_core::SendMode::Flood,
                link: None,
                exclude: None,
            });
        }

        let mut arrivals: Vec<(Vec<u8>, Instant)> = Vec::new();
        let drain_deadline = queued_at + Duration::from_secs(15);
        while arrivals.len() < frames.len() && Instant::now() < drain_deadline {
            for msg in radio.pump() {
                if let CompanionMsg::Tx { frame } = msg {
                    arrivals.push((frame, Instant::now()));
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            arrivals.len(),
            frames.len(),
            "all three queued frames must be written to the radio"
        );
        for (index, (got, _)) in arrivals.iter().enumerate() {
            assert_eq!(got, &frames[index], "frame {index} arrives in order");
        }

        // First frame after idle: immediate (one read-timeout cadence at most).
        let first_delay = arrivals[0].1.saturating_duration_since(queued_at);
        assert!(
            first_delay < Duration::from_secs(1),
            "first frame after idle must be immediate, took {first_delay:?}"
        );
        // Later frames: at least TX_MIN_GAP after the previous write. The lower bound allows for
        // PTY/scheduling jitter in the arrival timestamps; the upper bound catches a stalled loop.
        for (index, pair) in arrivals.windows(2).enumerate() {
            let gap = pair[1].1.saturating_duration_since(pair[0].1);
            assert!(
                gap >= TX_MIN_GAP - Duration::from_millis(150),
                "frame {} arrived {gap:?} after frame {index}: closer than TX_MIN_GAP {TX_MIN_GAP:?}",
                index + 1
            );
            assert!(
                gap <= TX_MIN_GAP + Duration::from_secs(1),
                "frame {} arrived {gap:?} after frame {index}: pacing stalled",
                index + 1
            );
        }
        // The third frame is ~2 gaps after the first (not one).
        let span = arrivals[2].1.saturating_duration_since(arrivals[0].1);
        assert!(
            span >= TX_MIN_GAP + TX_MIN_GAP - Duration::from_millis(250),
            "first-to-third span {span:?} must cover two gaps"
        );

        shutdown_tx.send(true).expect("request shutdown");
        wait_for_worker_exit(&handle);
    }

    /// F15 follow-up regression: a manifest followed by its first chunk batch must keep the
    /// receiver's post-manifest ACK window clear — manifest immediate, chunk0 at +2.7 s, chunk1
    /// held to manifest+6.8 s instead of +5.4 s, so the phone's 5 s delayed window ACK can air
    /// without colliding with chunk1 (the s3 long-text/page first-batch failure). PTY fake radio,
    /// so this checks the bridge-side pacing only.
    #[cfg(unix)]
    #[test]
    fn companion_tx_holds_chunk_batch_out_of_the_post_manifest_ack_window() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let (radio_port, slave) = serialport::TTYPort::pair().expect("create pty pair");
        let link_path = point_symlink_at(&dir, &slave.name().expect("slave pty path"));
        drop(slave);

        let (inbound_tx, _inbound_rx) = mpsc::channel::<Inbound>(8);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle = spawn(pty_config(&link_path), 9, inbound_tx, shutdown_rx)
            .expect("spawn serial transport");
        let mut radio = FakeRadio::new(radio_port);
        // Sample the fake radio quickly so arrival timestamps are not blurred by READ_TIMEOUT.
        radio
            .port
            .set_timeout(Duration::from_millis(5))
            .expect("radio timeout");

        radio
            .wait_for(Duration::from_secs(5), |msg| {
                matches!(msg, CompanionMsg::Hello { proto: 1, .. })
            })
            .expect("bridge sent companion Hello");
        radio.write_msg(&hello_ack());
        assert!(
            wait_for_radio_state(&handle, RadioState::Connected, Duration::from_secs(2)),
            "link did not become Connected after HelloAck"
        );
        // Give the worker a moment to leave the handshake loop and enter companion mode.
        std::thread::sleep(Duration::from_millis(100));

        // A sealed Data manifest (OMP header + payload_flags with PAYLOAD_IS_MANIFEST) followed by
        // the two Resource chunks of the first batch, queued in one burst like the core's
        // `start_resource_with_key` emits them.
        let mut manifest = vec![0x41u8; 198];
        manifest[0] = (1 << 5) | openmesh_core::wire::FrameType::Data as u8;
        manifest[1] = openmesh_core::wire::Flags::ENCRYPTED;
        manifest[HEADER_LEN] = openmesh_core::engine::PAYLOAD_IS_MANIFEST;
        let mut chunk0 = vec![0x42u8; 213];
        chunk0[0] = (1 << 5) | openmesh_core::wire::FrameType::Resource as u8;
        chunk0[1] = openmesh_core::wire::Flags::ENCRYPTED;
        chunk0[HEADER_LEN] = 0;
        let mut chunk1 = vec![0x43u8; 207];
        chunk1[0] = (1 << 5) | openmesh_core::wire::FrameType::Resource as u8;
        chunk1[1] = openmesh_core::wire::Flags::ENCRYPTED;
        chunk1[HEADER_LEN] = 0;
        let frames = vec![manifest, chunk0, chunk1];

        let queued_at = Instant::now();
        for bytes in &frames {
            handle.send(&TransportFrame {
                relay: false,
                bytes: bytes.clone(),
                mode: openmesh_core::SendMode::Flood,
                link: None,
                exclude: None,
            });
        }

        let mut arrivals: Vec<(Vec<u8>, Instant)> = Vec::new();
        let drain_deadline = queued_at + Duration::from_secs(12);
        while arrivals.len() < frames.len() && Instant::now() < drain_deadline {
            for msg in radio.pump() {
                if let CompanionMsg::Tx { frame } = msg {
                    arrivals.push((frame, Instant::now()));
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(
            arrivals.len(),
            frames.len(),
            "manifest and both chunks must be written to the radio"
        );
        for (index, (got, _)) in arrivals.iter().enumerate() {
            assert_eq!(got, &frames[index], "frame {index} arrives in order");
        }

        // First frame (the manifest) after idle: immediate.
        let first_delay = arrivals[0].1.saturating_duration_since(queued_at);
        assert!(
            first_delay < Duration::from_secs(1),
            "manifest after idle must be immediate, took {first_delay:?}"
        );
        // chunk0: the normal 2.7 s gap after the manifest.
        let chunk0_gap = arrivals[1].1.saturating_duration_since(arrivals[0].1);
        assert!(
            chunk0_gap >= TX_MIN_GAP - Duration::from_millis(150),
            "chunk0 came {chunk0_gap:?} after the manifest, closer than TX_MIN_GAP"
        );
        assert!(
            chunk0_gap <= TX_MIN_GAP + Duration::from_secs(1),
            "chunk0 pacing stalled: {chunk0_gap:?}"
        );
        // chunk1: held until manifest+6.8 s, i.e. ~4.1 s after chunk0 rather than ~2.7 s, and
        // definitely not in the receiver's ACK window that opens at manifest+5.0 s.
        let chunk1_gap = arrivals[2].1.saturating_duration_since(arrivals[1].1);
        assert!(
            chunk1_gap >= MANIFEST_ACK_HOLD_END - TX_MIN_GAP - Duration::from_millis(150),
            "chunk1 came {chunk1_gap:?} after chunk0: it was not held out of the ACK window"
        );
        assert!(
            chunk1_gap <= MANIFEST_ACK_HOLD_END - TX_MIN_GAP + Duration::from_secs(1),
            "chunk1 pacing stalled: {chunk1_gap:?}"
        );
        let span = arrivals[2].1.saturating_duration_since(queued_at);
        assert!(
            span >= MANIFEST_ACK_HOLD_END - Duration::from_millis(200),
            "chunk1 arrived at manifest+{span:?}, before the ACK window closed"
        );
        assert!(
            span <= MANIFEST_ACK_HOLD_END + Duration::from_secs(2),
            "manifest batch pacing stalled: {span:?}"
        );

        shutdown_tx.send(true).expect("request shutdown");
        wait_for_worker_exit(&handle);
    }

    /// F15 follow-up regression: the receiver's delayed window ACK repeats 5 s after the previous
    /// one, so a frame that would be written inside the second ACK window (manifest + [9.9, 11.9] s
    /// — e.g. the paced chunk batch of the page root) is held until that window closes. PTY fake
    /// radio, so this checks the bridge-side pacing only.
    #[cfg(unix)]
    #[test]
    fn companion_tx_holds_second_receiver_ack_window() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let (radio_port, slave) = serialport::TTYPort::pair().expect("create pty pair");
        let link_path = point_symlink_at(&dir, &slave.name().expect("slave pty path"));
        drop(slave);

        let (inbound_tx, _inbound_rx) = mpsc::channel::<Inbound>(8);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle = spawn(pty_config(&link_path), 9, inbound_tx, shutdown_rx)
            .expect("spawn serial transport");
        let mut radio = FakeRadio::new(radio_port);
        // Sample the fake radio quickly so arrival timestamps are not blurred by READ_TIMEOUT.
        radio
            .port
            .set_timeout(Duration::from_millis(5))
            .expect("radio timeout");

        radio
            .wait_for(Duration::from_secs(5), |msg| {
                matches!(msg, CompanionMsg::Hello { proto: 1, .. })
            })
            .expect("bridge sent companion Hello");
        radio.write_msg(&hello_ack());
        assert!(
            wait_for_radio_state(&handle, RadioState::Connected, Duration::from_secs(2)),
            "link did not become Connected after HelloAck"
        );
        // Give the worker a moment to leave the handshake loop and enter companion mode.
        std::thread::sleep(Duration::from_millis(100));

        let mut manifest = vec![0x41u8; 198];
        manifest[0] = (1 << 5) | openmesh_core::wire::FrameType::Data as u8;
        manifest[1] = openmesh_core::wire::Flags::ENCRYPTED;
        manifest[HEADER_LEN] = openmesh_core::engine::PAYLOAD_IS_MANIFEST;
        let mut chunk0 = vec![0x42u8; 213];
        chunk0[0] = (1 << 5) | openmesh_core::wire::FrameType::Resource as u8;
        chunk0[1] = openmesh_core::wire::Flags::ENCRYPTED;
        chunk0[HEADER_LEN] = 0;
        let mut chunk1 = vec![0x43u8; 207];
        chunk1[0] = (1 << 5) | openmesh_core::wire::FrameType::Resource as u8;
        chunk1[1] = openmesh_core::wire::Flags::ENCRYPTED;
        chunk1[HEADER_LEN] = 0;

        let queued_at = Instant::now();
        for bytes in [&manifest, &chunk0, &chunk1] {
            handle.send(&TransportFrame {
                relay: false,
                bytes: bytes.clone(),
                mode: openmesh_core::SendMode::Flood,
                link: None,
                exclude: None,
            });
        }
        let mut arrivals: Vec<(Vec<u8>, Instant)> = Vec::new();
        let first_batch_deadline = queued_at + Duration::from_secs(10);
        while arrivals.len() < 3 && Instant::now() < first_batch_deadline {
            for msg in radio.pump() {
                if let CompanionMsg::Tx { frame } = msg {
                    arrivals.push((frame, Instant::now()));
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        assert_eq!(arrivals.len(), 3, "manifest + first batch must be written");
        for (index, expected) in [&manifest, &chunk0, &chunk1].iter().enumerate() {
            assert_eq!(
                &arrivals[index].0, *expected,
                "frame {index} arrives in order"
            );
        }
        let chunk0_gap = arrivals[1].1.saturating_duration_since(arrivals[0].1);
        assert!(
            chunk0_gap >= TX_MIN_GAP - Duration::from_millis(150),
            "chunk0 came {chunk0_gap:?} after the manifest, closer than TX_MIN_GAP"
        );
        let chunk1_gap = arrivals[2].1.saturating_duration_since(arrivals[1].1);
        assert!(
            chunk1_gap >= MANIFEST_ACK_HOLD_END - TX_MIN_GAP - Duration::from_millis(150),
            "chunk1 came {chunk1_gap:?} after chunk0: it was not held out of the ACK window"
        );

        // The paced-batch shape: the next chunk arrives 10.0 s after the manifest, i.e. inside the
        // second receiver-ACK window [9.9, 11.9] s, and must wait for the window to close.
        let target = queued_at + MANIFEST_ACK_HOLD2_START + Duration::from_millis(100);
        if let Some(wait) = target.checked_duration_since(Instant::now()) {
            std::thread::sleep(wait);
        }
        let mut chunk2 = vec![0x44u8; 213];
        chunk2[0] = (1 << 5) | openmesh_core::wire::FrameType::Resource as u8;
        chunk2[1] = openmesh_core::wire::Flags::ENCRYPTED;
        chunk2[HEADER_LEN] = 0;
        let sent_at = Instant::now();
        handle.send(&TransportFrame {
            relay: false,
            bytes: chunk2.clone(),
            mode: openmesh_core::SendMode::Flood,
            link: None,
            exclude: None,
        });
        let mut held: Option<Instant> = None;
        let drain_deadline = queued_at + Duration::from_secs(16);
        while held.is_none() && Instant::now() < drain_deadline {
            for msg in radio.pump() {
                if let CompanionMsg::Tx { frame } = msg {
                    assert_eq!(
                        frame, chunk2,
                        "only the held chunk should still be outstanding"
                    );
                    held = Some(Instant::now());
                }
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        let held = held.expect("the chunk sent inside the second ACK window must be written later");
        let since_queue = held.saturating_duration_since(queued_at);
        assert!(
            since_queue >= MANIFEST_ACK_HOLD2_END - Duration::from_millis(250),
            "chunk2 arrived at queued+{since_queue:?}, before the second ACK window closed"
        );
        assert!(
            since_queue <= MANIFEST_ACK_HOLD2_END + Duration::from_secs(2),
            "second-window hold stalled: {since_queue:?}"
        );
        let waited = held.saturating_duration_since(sent_at);
        assert!(
            waited >= Duration::from_millis(1500),
            "chunk2 should have waited for the second window, not gone out immediately (waited {waited:?})"
        );

        shutdown_tx.send(true).expect("request shutdown");
        wait_for_worker_exit(&handle);
    }

    #[cfg(unix)]
    #[test]
    fn serial_transport_reconnects_after_disconnect() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let (radio1_port, slave1) = serialport::TTYPort::pair().expect("create pty pair 1");
        let link_path = point_symlink_at(&dir, &slave1.name().expect("slave 1 path"));
        drop(slave1);

        let (inbound_tx, mut inbound_rx) = mpsc::channel::<Inbound>(8);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle = spawn(pty_config(&link_path), 9, inbound_tx, shutdown_rx)
            .expect("spawn serial transport");
        let mut radio1 = FakeRadio::new(radio1_port);

        run_session_round_trip(
            &mut radio1,
            &handle,
            &mut inbound_rx,
            "before reconnect",
            RadioState::Connecting,
        );
        assert_eq!(handle.stats.rx(), 1);
        assert_eq!(handle.stats.state(), RadioState::Connected);

        // "Unplug" the radio: closing the PTY master gives the worker EOF/error, so it must switch
        // to Reconnecting and count one reconnect attempt while it reopens the path with backoff.
        drop(radio1);
        assert!(
            wait_for_radio_state(&handle, RadioState::Reconnecting, Duration::from_secs(3)),
            "loss must set state Reconnecting (got {:?})",
            handle.stats.state()
        );
        assert!(
            handle.stats.reconnect_attempts() >= 1,
            "a lost link must bump reconnect_attempts"
        );

        // Point the path at a second fake radio; the worker reopens, re-handshakes and reattaches.
        let (radio2_port, slave2) = serialport::TTYPort::pair().expect("create pty pair 2");
        point_symlink_at(&dir, &slave2.name().expect("slave 2 path"));
        drop(slave2);

        let mut radio2 = FakeRadio::new(radio2_port);
        run_session_round_trip(
            &mut radio2,
            &handle,
            &mut inbound_rx,
            "after reconnect",
            RadioState::Reconnecting,
        );
        assert_eq!(
            handle.stats.rx(),
            2,
            "both sessions delivered one Rx frame each"
        );
        assert_eq!(
            handle.stats.reconnect_attempts(),
            0,
            "attempts reset on attach"
        );

        shutdown_tx.send(true).expect("request shutdown");
        wait_for_worker_exit(&handle);
        assert_eq!(handle.stats.state(), RadioState::Stopped);
    }

    /// A write that blocks because the radio is busy must not be treated as a dead link: the
    /// session must survive (no reconnect handshake) and keep forwarding inbound frames.
    #[cfg(unix)]
    #[test]
    fn write_backpressure_keeps_the_link_up() {
        let dir = tempfile::TempDir::new().expect("temp dir");
        let (radio_port, slave) = serialport::TTYPort::pair().expect("create pty pair");
        let link_path = point_symlink_at(&dir, &slave.name().expect("slave pty path"));
        drop(slave);

        let (inbound_tx, mut inbound_rx) = mpsc::channel::<Inbound>(8);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        // This test is about write backpressure, not the F15 pacing gate: with the production
        // TX_MIN_GAP, filling the PTY would take minutes. Zero gap restores the unpaced drain.
        let handle = spawn_with_tx_gap(
            pty_config(&link_path),
            9,
            inbound_tx,
            shutdown_rx,
            Duration::ZERO,
        )
        .expect("spawn serial transport");
        let mut radio = FakeRadio::new(radio_port);

        radio
            .wait_for(Duration::from_secs(5), |msg| {
                matches!(msg, CompanionMsg::Hello { proto: 1, .. })
            })
            .expect("bridge sent companion Hello");
        radio.write_msg(&hello_ack());
        std::thread::sleep(Duration::from_millis(100));

        // Queue enough max-size frames to fill the ~12 KiB PTY buffer, then let the fake radio
        // "transmit" (not read) for longer than the write timeout + retry delay.
        for _ in 0..OUTBOUND_QUEUE {
            handle.send(&TransportFrame {
                relay: false,
                bytes: vec![0x5A; MTU],
                mode: openmesh_core::SendMode::Flood,
                link: None,
                exclude: None,
            });
        }
        std::thread::sleep(WRITE_TIMEOUT + WRITE_RETRY_DELAY + Duration::from_millis(500));

        // Once the radio drains its buffer every frame arrives and there is no second Hello.
        let mut frames = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(10);
        while Instant::now() < deadline {
            frames.extend(radio.pump());
            if frames
                .iter()
                .filter(|msg| matches!(msg, CompanionMsg::Tx { .. }))
                .count()
                >= OUTBOUND_QUEUE
            {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(
            wait_for_radio_state(&handle, RadioState::Connected, Duration::from_secs(2)),
            "write backpressure must leave the link Connected (got {:?})",
            handle.stats.state()
        );
        assert_eq!(
            handle.stats.reconnect_attempts(),
            0,
            "write backpressure must not count a reconnect"
        );
        let tx_count = frames
            .iter()
            .filter(|msg| matches!(msg, CompanionMsg::Tx { .. }))
            .count();
        assert!(
            tx_count > OUTBOUND_QUEUE / 2,
            "expected most queued frames after backpressure, got {tx_count}"
        );
        assert!(
            !frames
                .iter()
                .any(|msg| matches!(msg, CompanionMsg::Hello { .. })),
            "write backpressure must not trigger a reconnect"
        );

        // The session is still alive: inbound frames still reach the engine.
        let rx_frame = vec![0x44u8; 40];
        radio.write_msg(&rx_message(rx_frame.clone()));
        let inbound = wait_for_inbound(&mut inbound_rx, Duration::from_secs(5))
            .expect("session alive after write backpressure");
        assert_eq!(inbound.bytes, rx_frame);
        assert_eq!(handle.stats.rx(), 1);

        shutdown_tx.send(true).expect("request shutdown");
        wait_for_worker_exit(&handle);
    }
}
