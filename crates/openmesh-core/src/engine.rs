//! The host-side mesh engine: a deterministic, IO-free state machine.
//!
//! The engine owns all protocol logic (announces, encryption, deduplication, flooding,
//! acknowledgements, resource transfer ARQ, store-and-forward, node bookkeeping) and is driven
//! by its embedder:
//!
//! 1. Transport bytes arrive → [`Engine::ingest`] → [`Processed`]
//! 2. Application action (send message, share position, ...) → [`Processed`]
//! 3. Timers → [`Engine::tick`] → [`Processed`]
//!
//! The engine never performs IO, blocking or wall-clock reads; the embedder supplies
//! `now_ms` and delivers [`Outbound`] frames to interfaces. This makes the full protocol
//! trivially testable and lets the simulator run thousands of virtual nodes in one process.
//!
//! # Wire invariants implemented here
//!
//! * Frame AEAD associated data is [`Frame::aad`]: the header with the TTL nibble cleared, so
//!   flooding relays can decrement TTL without breaking the tag.
//! * Sealed bodies are `payload_flags(1) || msg_ref(4 BE) || [identity(72)] || nonce_prefix(12) ||
//!   ct || tag` (PROTOCOL.md §5). `msg_ref` is the only clear-text application metadata and is
//!   what store-and-forward relays index envelopes by.
//! * Announces use the compact binary layout of [`Announce::encode_wire`] and are never stored.
//! * `StoreOffer`/`StoreWant` bodies are **clear-text CBOR** (no AEAD, no `msg_ref` header): a
//!   relay may not have the addressee's key material, and `msg_ref` is already clear in the
//!   stored envelopes it refers to.
//! * Store-and-forward relays keep original frame bytes and replay them verbatim with the TTL
//!   reset to [`DEFAULT_TTL`]; the addressee deduplicates by `(src, msg_ref)`.

use std::collections::{HashMap, HashSet};

use sha2::{Digest, Sha256};

use crate::crypto::{ChannelKey, Identity, PublicIdentity, SEAL_OVERHEAD};
use crate::error::{Error, Result};
use crate::resource::{
    DEFAULT_CHUNK_BYTES, MAX_CHUNK_BYTES, MAX_RETRIES as MAX_RESOURCE_RETRIES, ResourceReceiver,
    ResourceSender, ack_bitmap, chunk_count, fresh_random_resource_id, resource_aad,
};
use crate::routing::DedupCache;
use crate::services::{
    Ack, AckKind, Announce, AppMessage, MessageKind, NodeClass, Position, ResourceKind,
    ResourceManifest, StoreOffer, StoreWant, Telemetry, announce_signature_payload, cbor_bytes,
    cbor_from_bytes, group_signature_payload,
};
use crate::store::{StoreQueue, StoredEnvelope};
use crate::wire::{Flags, Frame, FrameType, MAX_BODY, NodeId};

// ---------------------------------------------------------------------------------------------
// Timing and sizing constants (PROTOCOL.md §12)
// ---------------------------------------------------------------------------------------------

/// Client re-announce interval.
pub const ANNOUNCE_INTERVAL_CLIENT_MS: u64 = 1_800_000;
/// Repeater/gateway re-announce interval.
pub const ANNOUNCE_INTERVAL_RELAY_MS: u64 = 3_600_000;
/// Minimum spacing between announces.
pub const ANNOUNCE_MIN_INTERVAL_MS: u64 = 300_000;
/// Duplicate-suppression window.
pub const DEDUP_TTL_MS: u64 = 1_800_000;
/// Duplicate-suppression cache capacity (entries).
pub const DEDUP_CAPACITY: usize = 4096;
/// Retry delay for unacknowledged direct messages.
pub const ACK_TIMEOUT_MS: u64 = 8_000;
/// Maximum number of retransmissions of an unacknowledged message.
pub const MAX_MSG_RETRIES: u8 = 3;
/// Resource selective-repeat window.
///
/// Must stay <= 32: the receiver's window ack carries one `u32` bitmap. A small window (the
/// original 8) makes progress gated by every ack round-trip; under duty-cycle pacing one
/// round-trip can take tens of seconds, so the sender now streams up to this many chunks before
/// it needs an ack.
pub const RESOURCE_WINDOW: u16 = 24;
/// Base resource retransmission timeout.
pub const RESOURCE_RTO_MS: u64 = 3_000;
/// Give up on an outgoing resource after this long without acknowledged chunk progress.
///
/// Under duty-cycle pacing a single window can take tens of seconds of wall time before its ack
/// arrives; the old fixed "6 retries x 3 s" budget abandoned such transfers before the first ack.
pub const RESOURCE_RETRY_BUDGET_MS: u64 = 900_000;
/// Cap for the exponential retry backoff, so a lost link is probed occasionally without flooding.
pub const RESOURCE_MAX_RETRY_BACKOFF_MS: u64 = 60_000;
/// Chunks released per engine tick / ack. A duty-cycle-paced companion TX path drops a whole
/// window emitted in one burst, so chunks leave the engine a couple at a time instead.
pub const RESOURCE_TX_BATCH: u16 = 2;
/// Minimum wall time between paced chunk releases. Engine tick rates differ per embedder (the
/// bridge ticks at 1 Hz, the Android companion at 4 Hz); pacing by time keeps the offered frame
/// rate at ~2 chunks/s everywhere so a duty-cycle-paced radio's outbox/companion FIFO is not
/// overrun by a fast-ticking sender.
pub const RESOURCE_PACE_INTERVAL_MS: u64 = 1_000;
/// Maximum resource retransmissions between progress (hard safety ceiling; the time budget is the
/// primary give-up condition).
pub const RESOURCE_MAX_RETRIES: u8 = MAX_RESOURCE_RETRIES;
/// Default total copies of a short channel text message (first immediate + repeats).
pub const CHANNEL_TEXT_REPEATS: u8 = 3;
/// Base spacing between channel-text copies (copy 2 after ~1x, copy 3 after ~2x this interval).
pub const CHANNEL_TEXT_SPACING_MS: u64 = 900;
/// Randomised jitter added to each channel-text repeat delay (0..=jitter ms).
pub const CHANNEL_TEXT_JITTER_MS: u64 = 600;
/// Companion-radio resource retry cap: consecutive no-progress retries before abandoning media.
pub const COMPANION_RESOURCE_RETRY_CAP: u8 = 6;
/// Companion-radio no-progress budget before abandoning media (vs the 15-minute best-effort
/// default for non-companion links).
pub const COMPANION_RESOURCE_RETRY_BUDGET_MS: u64 = 120_000;
/// Maximum exponential retry backoff for a companion-radio media transfer.
pub const COMPANION_RESOURCE_MAX_RETRY_BACKOFF_MS: u64 = 20_000;
/// How long a completed resource stays cached to answer duplicate acks.
pub const RESOURCE_KEEP_MS: u64 = 600_000;
/// Minimum spacing between store offers to one peer.
pub const STORE_OFFER_INTERVAL_MS: u64 = 300_000;
/// Default store-and-forward retention.
pub const STORE_TTL_MS: u64 = 259_200_000;
/// Node bookkeeping expiry.
pub const PEER_EXPIRY_MS: u64 = 86_400_000;
/// Default hop budget for originated client frames.
pub const DEFAULT_TTL: u8 = 5;
/// Hop budget for announces.
pub const ANNOUNCE_TTL: u8 = 8;
/// Origination rate limit per minute (PROTOCOL.md §11).
pub const MAX_ORIGINATE_PER_MIN: u32 = 60;
/// Maximum number of ids in one store offer.
pub const MAX_STORE_OFFER_IDS: usize = 16;
/// Application-level `(src, msg_id)` dedup memory (24 h, as recommended by §17).
pub const SEEN_MSG_TTL_MS: u64 = 86_400_000;
/// Current message-id derivation epoch.
///
/// Message ids are `SHA-256("openmesh/v1/msg-id" || epoch || seed || counter)[0..4]`; bumping the
/// epoch moves the id space so a snapshot that never persisted its counter (legacy) cannot collide
/// with ids derived by the current engine. This is not a wire change: `msg_id` remains an opaque u32.
pub const MSG_ID_EPOCH: u32 = 1;
/// Counter floor applied when importing a legacy snapshot without a persisted message-id counter.
///
/// Old engines derived ids from counters `1..N`; starting fresh imports at a high counter value
/// (combined with the epoch) guarantees the new ids cannot repeat any previously issued id.
pub const LEGACY_MSG_COUNTER_START: u32 = 0x8000_0000;
/// Capacity of the application-level dedup map.
pub const SEEN_MSG_CAPACITY: usize = 4096;
/// Default resource chunk size.
pub const CHUNK_BYTES: u16 = DEFAULT_CHUNK_BYTES;
/// Hard receiver cap on a resource blob (memory protection; the size policy is enforced by the
/// embedder using [`crate::util::max_attachment_bytes`]).
pub const MAX_RESOURCE_BYTES: u32 = 256 * 1024;
/// How recently a destination must have been heard to be considered reachable (a relay then
/// does not need to store envelopes for it).
pub const STORE_PEER_REACHABLE_MS: u64 = 300_000;
/// Minimum interval between duplicate delivery acks for the same message id.
pub const RE_ACK_MIN_INTERVAL_MS: u64 = 2_000;
/// A receiver acknowledges a partial window after this much quiet time ("end of burst"):
/// no new chunk for this long while chunks are still unacknowledged. Measured from the last
/// chunk that arrived, not from the last ack — a paced sender's next frame resets the window.
pub const RESOURCE_ACK_DELAY_MS: u64 = 5_000;
/// Receiver sends a window ack after this many new chunks.
///
/// Two matches the paced batch size (`RESOURCE_TX_BATCH`): the receiver acks each batch right
/// after its second chunk arrives — in the gap the sender's pacing leaves after the frame — so no
/// wall-clock delayed ack has to land between a sender's frames (F15). For a 2-chunk resource the
/// final chunk completes the transfer, so the ack count is unchanged.
pub const RESOURCE_ACK_EVERY: u16 = 2;
/// Maximum lifetime of an outgoing resource before it is abandoned.
pub const RESOURCE_TRANSFER_TIMEOUT_MS: u64 = 2 * RESOURCE_KEEP_MS;
/// Maximum number of partial incoming resources retained at once.
///
/// Partially received resources are unbounded remote state otherwise: a peer can announce many
/// transfers and never finish them, each reserving up to [`MAX_RESOURCE_BYTES`].
pub const MAX_INCOMING_RESOURCES: usize = 64;
/// Maximum aggregate sealed bytes across all partial incoming resources.
pub const MAX_INCOMING_BYTES: u64 = 4 * 1024 * 1024;
/// Idle deadline after which a partial incoming transfer is dropped (no chunk/ack activity).
pub const INCOMING_RESOURCE_IDLE_MS: u64 = RESOURCE_TRANSFER_TIMEOUT_MS;
/// Minimum interval between identity probes to the same unknown channel sender.
///
/// Channel frames cannot carry the 72-byte identity hint (`GroupMessage` already carries an
/// 8-byte sender and a 64-byte signature), so a receiver that missed the sender's announce asks
/// it to announce with a direct `Probe` (PROTOCOL.md §6.2 allows an announce in reply to an
/// explicit probe). The request is rate-limited per peer so retries do not become a probe storm.
pub const IDENTITY_PROBE_INTERVAL_MS: u64 = 30_000;
/// Spacing between the probes of a first-contact burst (F16).
///
/// A first-contact Probe can be lost when it collides with the sender's own channel-text repeat
/// burst (the copies are 0.9–1.5 s apart, so the burst occupies the air for ~2.4–3 s). While the
/// peer stays unknown the engine probes again on this interval — the engine timer drives the
/// retry even without a new frame from the peer — instead of leaving the peer unverifiable for
/// [`IDENTITY_PROBE_INTERVAL_MS`].
pub const IDENTITY_PROBE_RETRY_MS: u64 = 4_000;
/// Maximum probes in one first-contact burst; after the burst the 30 s interval applies again.
///
/// This keeps the retry bounded: at most this many probes per unknown peer per ~30 s, and a new
/// burst only starts from a fresh unknown-signer frame once 30 s have passed since the last probe.
pub const IDENTITY_PROBE_MAX_ATTEMPTS: u8 = 4;
/// Maximum number of completed channel long texts retained while waiting for the sender identity.
pub const MAX_PENDING_CHANNEL_GROUPS: usize = 16;
/// How long a node holds the relay copies of a sender's frames after receiving a sealed resource
/// manifest from it (the relay hold).
///
/// The hold must outlast the sender's next frame when the sender already paces its frames: with
/// the 2.7 s gap the first chunk is on air 2.7–3.3 s after the manifest was written, and a
/// 2 s hold released on a 1 Hz tick let the relay copy go out right on top of it (measured on the
/// 2026-12-17 two-board soak: the receiver lost chunk 0 of every second long text and needed the
/// sender's 12 s repair). The manifest-armed ACK windows of a pacing transport keep the copies
/// that follow clear of the second chunk and of the next batch.
///
/// A sender hands its manifest and the first chunk batch to the radio together (PROTOCOL.md
/// §10), so they follow each other back-to-back on the half-duplex channel. A relay that
/// rebroadcast the manifest at once was transmitting over the sender's next chunks: measured on
/// the 2026-12-17 bench, the RAK4631 missed chunks 0 and 1 of an unpaced three-frame burst from the
/// T1000-E, and a phone's long texts never reached the bridge beyond the manifest. Holding the
/// copies until the burst has passed costs no airtime and changes no frame; only senders that
/// already space their frames wait up to one hold per resource for their relays.
pub const RELAY_HOLD_MS: u64 = 3_500;
/// Upper bound of one sender's relay hold however long its burst continues.
///
/// Every held frame extends the hold by [`RELAY_HOLD_MS`], so a burst still arriving when the
/// first hold would expire stays covered, while a sender streaming without pause cannot keep its
/// relays held for longer than this since its last manifest.
pub const RELAY_HOLD_MAX_MS: u64 = 8_000;
/// Maximum relay copies held by the relay hold at once; the oldest are dropped first.
pub const MAX_HELD_RELAYS: usize = 64;
/// Maximum senders with a relay hold at once; the earliest to lapse are dropped first.
pub const MAX_RELAY_HOLD_SENDERS: usize = 256;

/// `payload_flags` bit 0: the body carries the sender's 72-byte public identity.
pub const PAYLOAD_IDENTITY_INCLUDED: u8 = 0x01;
/// `payload_flags` bit 1: the plaintext is a CBOR [`Ack`].
pub const PAYLOAD_IS_ACK: u8 = 0x02;
/// `payload_flags` bit 2: the plaintext is a CBOR [`ResourceManifest`].
pub const PAYLOAD_IS_MANIFEST: u8 = 0x04;
/// Mask of defined `payload_flags` bits; anything else is a protocol error.
pub const PAYLOAD_FLAGS_MASK: u8 = 0x07;

/// How long a short channel text from a sender whose identity is not yet known is kept, in the
/// expectation that the sender's announce (the answer to our identity probe) arrives meanwhile.
///
/// Without this the first message of a first contact was lost: its signature could not be
/// verified, the probe asked for the announce, and only the *next* message surfaced (F16). The
/// frame is already decrypted and authenticated by the channel key, so it is the Ed25519 key
/// that is missing; one announce round trip (bounded by the probe burst) resolves it.
pub const PENDING_CHANNEL_TEXT_TTL_MS: u64 = IDENTITY_PROBE_INTERVAL_MS;
/// Maximum short channel texts kept while waiting for a sender identity.
pub const MAX_PENDING_CHANNEL_TEXTS: usize = 32;

/// Opaque identifier for a local transport interface (USB, BLE, UDP socket, simulator link, ...).
pub type LinkId = u16;

/// Key of the completed-resource cache.
type ResourceKey = (NodeId, u32);
/// Key of application-message bookkeeping: `(sender, msg_id)` (ADR-0015 §2.2).
///
/// `msg_id` is only unique per sender, so a bare id is ambiguous. Locally-originated messages use
/// this node's id as the sender; inbound dedup uses the authenticated frame source.
type MessageKey = (NodeId, u32);
/// Cache entry: `(completed_at_ms, channel, manifest)`; channel distinguishes identical ids/manifests.
type CompletedResource = (u64, Option<NodeId>, ResourceManifest);

/// Metadata about the interface a frame arrived on.
#[derive(Clone, Debug, Default)]
pub struct LinkInfo {
    /// Embedder link identifier.
    pub link: LinkId,
    /// Peer node id when the link is point-to-point (USB/BLE/TCP). `None` for broadcast media.
    pub peer: Option<NodeId>,
    /// Received signal strength in dBm, when known.
    pub rssi: Option<i16>,
    /// Signal-to-noise ratio in dB, when known.
    pub snr: Option<f32>,
}

/// What a node does for the mesh.
#[derive(Clone, Debug, PartialEq)]
pub enum Role {
    /// End-user node: sends and receives its own traffic, forwards frames, never stores for
    /// other nodes.
    Client,
    /// Infrastructure node: floods frames and may store envelopes for offline peers.
    Relay(RelayConfig),
}

/// Store-and-forward configuration for [`Role::Relay`].
#[derive(Clone, Debug, PartialEq)]
pub struct RelayConfig {
    /// Maximum number of logical envelopes retained for other nodes.
    pub store_capacity: usize,
    /// How long an envelope is retained before eviction.
    pub store_ttl_ms: u64,
    /// Flood budget: maximum frames this relay injects per minute.
    pub max_frames_per_min: u32,
}

impl Default for RelayConfig {
    fn default() -> Self {
        Self {
            store_capacity: 64,
            store_ttl_ms: STORE_TTL_MS,
            max_frames_per_min: 120,
        }
    }
}

/// Engine configuration: the identity is passed separately to [`Engine::new`].
#[derive(Clone, Debug)]
pub struct EngineConfig {
    /// Advertised role class.
    pub class: NodeClass,
    /// Display name used in announces (truncated to 32 bytes).
    pub name: String,
    /// Capability bitflags advertised in announces.
    pub caps: u16,
    /// How often the node re-announces itself.
    pub announce_interval_ms: u64,
    /// Default hop budget for originated frames.
    pub default_ttl: u8,
    /// What the node does for the mesh.
    pub role: Role,
    /// Whether to accept and decrypt group (channel) traffic.
    pub accept_channels: bool,
    /// Regulatory override (duty cycle / TX power / frequency). Defaults to disabled; the engine
    /// only exposes the effective duty-cycle policy, radio power and frequency are applied by
    /// the embedder (docs/design/regulatory-and-regions.md §2).
    pub regulatory: crate::regulatory::RegulatoryOverride,
    /// Total copies of a short channel text message (including the immediate first copy).
    /// Used clamped to `1..=5`; default [`CHANNEL_TEXT_REPEATS`].
    pub channel_text_repeats: u8,
    /// Base spacing between channel-text copies in milliseconds.
    pub channel_text_spacing_ms: u64,
    /// Randomised jitter (0..=ms) added to each channel-text repeat delay.
    pub channel_text_jitter_ms: u64,
    /// True when the embedder sends through a companion radio (BLE/USB) with a shallow TX queue.
    /// Enables the short companion retry cap/budget so failed media retries cannot starve text.
    pub companion_attached: bool,
    /// Consecutive no-progress resource retries before abandoning media in companion mode.
    pub companion_resource_retry_cap: u8,
}

impl EngineConfig {
    /// Configuration for an end-user client node.
    pub fn client(name: impl Into<String>) -> Self {
        Self {
            class: NodeClass::Client,
            name: name.into(),
            caps: crate::services::caps::RELAY,
            announce_interval_ms: ANNOUNCE_INTERVAL_CLIENT_MS,
            default_ttl: DEFAULT_TTL,
            role: Role::Client,
            accept_channels: true,
            regulatory: crate::regulatory::RegulatoryOverride::default(),
            channel_text_repeats: CHANNEL_TEXT_REPEATS,
            channel_text_spacing_ms: CHANNEL_TEXT_SPACING_MS,
            channel_text_jitter_ms: CHANNEL_TEXT_JITTER_MS,
            companion_attached: false,
            companion_resource_retry_cap: COMPANION_RESOURCE_RETRY_CAP,
        }
    }

    /// Configuration for a store-and-forward repeater.
    pub fn repeater(name: impl Into<String>) -> Self {
        Self {
            class: NodeClass::Repeater,
            name: name.into(),
            caps: crate::services::caps::RELAY | crate::services::caps::STORE,
            announce_interval_ms: ANNOUNCE_INTERVAL_RELAY_MS,
            default_ttl: DEFAULT_TTL,
            role: Role::Relay(RelayConfig::default()),
            accept_channels: false,
            regulatory: crate::regulatory::RegulatoryOverride::default(),
            channel_text_repeats: CHANNEL_TEXT_REPEATS,
            channel_text_spacing_ms: CHANNEL_TEXT_SPACING_MS,
            channel_text_jitter_ms: CHANNEL_TEXT_JITTER_MS,
            companion_attached: false,
            companion_resource_retry_cap: COMPANION_RESOURCE_RETRY_CAP,
        }
    }

    /// Effective duty-cycle budget in percent for `region`, honouring the configured regulatory
    /// override (`None` for regions with only fair-use rules).
    ///
    /// This is the value the embedder's airtime budget should use; it does not affect the wire
    /// protocol.
    pub fn effective_duty_pct(&self, region: &crate::util::Region) -> Option<u8> {
        crate::regulatory::effective_duty_pct(region, &self.regulatory)
    }
}

/// Destination of an application message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// End-to-end encrypted direct message to one node.
    Direct(NodeId),
    /// Symmetric channel message (group chat, position to a status channel, ...).
    Channel(NodeId),
}

impl Target {
    /// The on-air destination address.
    pub fn address(self) -> NodeId {
        match self {
            Self::Direct(id) | Self::Channel(id) => id,
        }
    }
}

/// How the embedder should transmit an outbound frame.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendMode {
    /// Broadcast on all interfaces.
    Flood,
    /// Point-to-point if the neighbor link exists, otherwise fall back to flooding.
    Direct(NodeId),
}

/// A frame the embedder should transmit.
#[derive(Clone, Debug)]
pub struct Outbound {
    /// Frame to put on the air (encode with [`Frame::encode`]).
    pub frame: Frame,
    /// Preferred transmission mode.
    pub mode: SendMode,
    /// Preferred interface when the frame is a link-bound reply.
    pub link: Option<LinkId>,
}

/// Result of processing: events for the application plus frames to transmit.
#[derive(Clone, Debug, Default)]
pub struct Processed {
    /// Events the application should surface.
    pub events: Vec<Event>,
    /// Frames the embedder should transmit.
    pub outbound: Vec<Outbound>,
}

impl Processed {
    /// Whether there is nothing to do.
    pub fn is_empty(&self) -> bool {
        self.events.is_empty() && self.outbound.is_empty()
    }

    /// Absorb another processing result into this one (events then outbound).
    pub fn merge(&mut self, other: Processed) {
        self.events.extend(other.events);
        self.outbound.extend(other.outbound);
    }

    /// Add an event.
    pub fn with_event(mut self, event: Event) -> Self {
        self.events.push(event);
        self
    }

    /// Add an outbound frame.
    pub fn with_frame(mut self, frame: Frame, mode: SendMode) -> Self {
        self.outbound.push(Outbound {
            frame,
            mode,
            link: None,
        });
        self
    }

    /// A result containing only one event.
    pub fn event(event: Event) -> Self {
        Self {
            events: vec![event],
            outbound: Vec::new(),
        }
    }

    /// A result containing only one frame.
    pub fn frame(frame: Frame, mode: SendMode) -> Self {
        Self {
            events: Vec::new(),
            outbound: vec![Outbound {
                frame,
                mode,
                link: None,
            }],
        }
    }
}

/// A direct message that was received and decrypted.
#[derive(Clone, Debug)]
pub struct ReceivedMessage {
    /// Sender node id (authenticated by the AEAD key and, when present, by the identity hint).
    pub from: NodeId,
    /// Decrypted application message.
    pub message: AppMessage,
    /// Link metadata of the frame that carried it.
    pub link: LinkInfo,
    /// True when the envelope was replayed by a relay store. v1 has no on-wire marker for this
    /// (store replay is signalled out-of-band by the offer/want handshake); always `false`.
    pub via_store: bool,
}

/// A channel/group message that was received, decrypted and signature-verified.
#[derive(Clone, Debug)]
pub struct ReceivedGroupMessage {
    /// Channel address the message was sent to.
    pub channel: NodeId,
    /// Sender node id (verified through the Ed25519 signature over the group payload).
    pub sender: NodeId,
    /// Decrypted application message.
    pub message: AppMessage,
    /// Link metadata of the frame that carried it.
    pub link: LinkInfo,
}

/// Something the application should know about.
#[derive(Clone, Debug)]
pub enum Event {
    /// A direct message was received and decrypted.
    Message(ReceivedMessage),
    /// A channel/group message was received, decrypted and signature-verified.
    GroupMessage(ReceivedGroupMessage),
    /// An acknowledgement for one of our direct messages arrived.
    Ack {
        /// Peer that sent the acknowledgement.
        from: NodeId,
        /// Acknowledgement body.
        ack: Ack,
    },
    /// A position report was received (direct or channel). Also emitted alongside the
    /// corresponding [`Event::Message`]/[`Event::GroupMessage`] for convenience.
    Position {
        /// Reporting node.
        from: NodeId,
        /// Channel address when the report came over a channel.
        channel: Option<NodeId>,
        /// Position fix.
        position: Position,
    },
    /// An infrastructure node reported telemetry.
    Telemetry {
        /// Reporting node.
        from: NodeId,
        /// Telemetry sample.
        telemetry: Telemetry,
    },
    /// A node was discovered or its announce changed.
    NodeSeen(NodeInfo),
    /// A relay holds envelopes addressed to us.
    StoreOffer {
        /// Relay node id.
        from: NodeId,
        /// Clear-text `msg_ref`s offered.
        ids: Vec<u32>,
    },
    /// A relay accepted an envelope for later delivery. v1 has no on-wire confirmation for a
    /// relay's store; reserved for future use.
    StoreAccepted {
        /// Message id.
        msg_id: u32,
        /// Relay that accepted it.
        relay: NodeId,
    },
    /// Progress of an incoming or outgoing resource transfer.
    ResourceProgress {
        /// Peer the transfer is with.
        peer: NodeId,
        /// Resource id.
        res_id: u32,
        /// Chunks received (incoming) or acknowledged (outgoing).
        received: u16,
        /// Total chunks.
        total: u16,
    },
    /// A resource transfer completed, verified and decrypted.
    ResourceReceived {
        /// Sender node id.
        peer: NodeId,
        /// Channel address when the resource was addressed to a channel.
        channel: Option<NodeId>,
        /// Manifest that described the transfer.
        manifest: ResourceManifest,
        /// Plaintext payload (attachment bytes, or CBOR for long text / history).
        data: Vec<u8>,
    },
    /// One of our outgoing resource transfers was fully acknowledged.
    ResourceSent {
        /// Peer that completed the transfer.
        peer: NodeId,
        /// Resource id.
        res_id: u32,
    },
    /// A locally-originated message/resource transfer was cancelled by the embedder.
    ///
    /// Nothing is emitted on air for a cancellation: the sender simply stops releasing chunks and
    /// retransmissions. The message id stays used (ids are never reissued), so it is safe to keep
    /// the local row in a terminal `cancelled` state.
    MessageCancelled {
        /// Message whose transfer was cancelled.
        msg_id: u32,
        /// Outgoing resource ids that were removed (empty when only a pending ack message was
        /// cancelled).
        res_ids: Vec<u32>,
    },
    /// Non-fatal protocol problem worth surfacing in logs/UI.
    Error(String),
}

/// Live view of a known node.
#[derive(Clone, Debug)]
pub struct NodeInfo {
    /// Node address.
    pub node_id: NodeId,
    /// Full public identity (self-certified against `node_id`).
    pub ident: PublicIdentity,
    /// Display name from the last announce (or a hex id before one is heard).
    pub name: String,
    /// Advertised role class.
    pub class: NodeClass,
    /// Advertised capability bitflags.
    pub caps: u16,
    /// Hop count of the last announce (`ANNOUNCE_TTL - received_ttl`).
    pub hops: u8,
    /// Last time this node was heard, in embedder time.
    pub last_seen_ms: u64,
    /// Last observed RSSI in dBm.
    pub rssi: Option<i16>,
    /// Last observed SNR in dB.
    pub snr: Option<f32>,
    /// Last position reported by this node.
    pub last_position: Option<Position>,
    /// Last battery percentage reported via telemetry.
    pub battery_pct: Option<u8>,
    /// Whether the user marked this node as a contact.
    pub is_contact: bool,
}

/// Engine counters for the bridge status panel and the simulator.
#[derive(Clone, Debug, Default)]
pub struct Stats {
    /// Frames emitted for transmission.
    pub tx_frames: u64,
    /// Frames received and processed.
    pub rx_frames: u64,
    /// Frames re-broadcast for other nodes.
    pub forwarded_frames: u64,
    /// Frames dropped (malformed, invalid signature, unknown sender, exhausted TTL, ...).
    pub dropped_frames: u64,
    /// Duplicate frames suppressed by the dedup cache.
    pub dedup_hits: u64,
    /// ACK frames decrypted and accepted for processing.
    pub acks_rx: u64,
    /// Accepted `resource_window` ACKs (the media flow-control acknowledgements).
    pub window_acks_rx: u64,
    /// Logical envelopes currently held in the store queue.
    pub stored_envelopes: usize,
    /// Known nodes in the peer book.
    pub known_nodes: usize,
    /// Joined channels.
    pub channels: usize,
    /// Best-effort on-air time of frames emitted by this engine (at the default profile).
    pub airtime_tx_ms: u64,
}

/// Serializable subset of engine state, persisted by the embedder.
#[derive(Clone, Debug, Default)]
pub struct StateSnapshot {
    /// Contacts with their user-assigned labels.
    pub contacts: Vec<(PublicIdentity, Option<String>)>,
    /// Joined channels as `(channel_id, name, psk)`.
    pub channels: Vec<(NodeId, String, [u8; 32])>,
    /// Last transmitted per-sender sequence number.
    pub last_seq: u32,
    /// Monotonic message-id allocation counter (persisted so a restart never reuses an id).
    ///
    /// `0` means "legacy snapshot written before the counter was persisted"; import applies
    /// [`LEGACY_MSG_COUNTER_START`] so ids from old app versions cannot be re-derived.
    pub msg_counter: u32,
    /// Message-id derivation epoch. Snapshots from older app versions default to `0` (legacy);
    /// current engines use [`MSG_ID_EPOCH`]. Bumping the epoch changes the derived id space without
    /// changing the wire format (`msg_id` stays an opaque u32).
    pub msg_id_epoch: u32,
}

/// The mesh protocol state machine.
pub struct Engine {
    identity: Identity,
    config: EngineConfig,
    now_ms: u64,
    seq: u32,
    msg_counter: u32,
    /// Message-id derivation epoch (see [`MSG_ID_EPOCH`]).
    msg_id_epoch: u32,
    peers: HashMap<NodeId, PeerEntry>,
    contacts: HashMap<NodeId, Option<String>>,
    channels: HashMap<NodeId, ChannelEntry>,
    dedup: DedupCache,
    stats: Stats,
    heard_at: HashMap<NodeId, u64>,
    peer_knows_us: HashSet<NodeId>,
    ack_sent_at: HashMap<(NodeId, u32), u64>,
    /// Outgoing messages awaiting a delivery ack, keyed by `(sender, msg_id)`.
    ///
    /// Outbound entries always use the local node id as the sender, so their ids stay local-only
    /// and cannot be confused with an inbound message that happens to share the id (ADR-0015).
    pending_msgs: HashMap<MessageKey, PendingMessage>,
    /// Original direct recipients retained briefly after delivery so read receipts can be bound.
    ack_recipients: HashMap<u32, (NodeId, u64)>,
    outgoing: HashMap<u32, OutgoingResource>,
    incoming: HashMap<ResourceKey, IncomingResource>,
    completed: HashMap<ResourceKey, CompletedResource>,
    seen_msgs: HashMap<(NodeId, u32), u64>,
    seen_refs: HashMap<u32, u64>,
    store: StoreQueue,
    store_offer_at: HashMap<NodeId, u64>,
    /// Per-peer rotation cursor so store offers eventually cover every envelope, not just the
    /// first [`MAX_STORE_OFFER_IDS`] in insertion order.
    store_offer_cursor: HashMap<NodeId, usize>,
    last_announce_ms: u64,
    orig_window_start_ms: u64,
    orig_count: u32,
    /// Wall-clock interval between paced resource chunk batches (duty-aware hint).
    resource_pace_interval_ms: u64,
    /// Short channel texts whose sender identity is not yet known, keyed by `(sender, msg id)`;
    /// delivered when the sender's identity is learned (F16).
    pending_channel_texts: HashMap<(NodeId, u32), PendingChannelText>,
    /// Scheduled duplicate transmissions of recent short channel text messages.
    channel_repeats: Vec<PendingChannelRepeat>,
    /// Identity-probe retry state for unknown channel senders, keyed by peer (F16).
    identity_probes: HashMap<NodeId, IdentityProbe>,
    /// Completed channel long texts waiting for the sender's identity before they can be
    /// signature-verified and surfaced, keyed by `(sender, msg_id)`.
    pending_channel_groups: HashMap<(NodeId, u32), PendingChannelGroup>,
    /// Relay-hold state per sender whose resource burst is being received (see [`RELAY_HOLD_MS`]).
    relay_hold_until: HashMap<NodeId, RelayHold>,
    /// Relay copies waiting for their sender's relay hold to lapse, oldest first.
    held_relays: Vec<HeldRelay>,
}

/// A channel-text frame scheduled for duplicate transmission on a later tick.
#[derive(Debug)]
struct PendingChannelRepeat {
    frame: Frame,
    due_ms: u64,
}

/// A short channel text kept until its sender's identity is known (see
/// [`PENDING_CHANNEL_TEXT_TTL_MS`]).
#[derive(Debug)]
struct PendingChannelText {
    channel: NodeId,
    msg_ref: u32,
    group: crate::services::GroupMessage,
    link: LinkInfo,
    received_ms: u64,
}

/// Identity-probe retry state for one unknown channel sender (see [`IDENTITY_PROBE_RETRY_MS`]).
#[derive(Clone, Debug)]
struct IdentityProbe {
    /// Time the most recent probe was emitted (`now_ms` of the engine).
    last_sent_ms: u64,
    /// Probes sent in the current burst, capped at [`IDENTITY_PROBE_MAX_ATTEMPTS`].
    attempts: u8,
}

/// Relay-hold state for one sender (see [`RELAY_HOLD_MS`]).
#[derive(Clone, Copy, Debug)]
struct RelayHold {
    /// When the hold was armed by the sender's most recent resource manifest.
    armed_ms: u64,
    /// When relay copies of this sender's frames may be transmitted again.
    until_ms: u64,
}

/// A relay copy waiting for its sender's relay hold to lapse (see [`RELAY_HOLD_MS`]).
#[derive(Debug)]
struct HeldRelay {
    src: NodeId,
    frame: Frame,
    mode: SendMode,
}

/// A completed channel long-text resource whose `GroupMessage` could not be verified yet because
/// the sender is not in the peer book (see [`Engine::on_peer_identity_learned`]).
#[derive(Debug)]
struct PendingChannelGroup {
    channel: NodeId,
    manifest: ResourceManifest,
    data: Vec<u8>,
    completed_ms: u64,
}

#[derive(Clone, Debug)]
pub(crate) struct PeerEntry {
    pub(crate) info: NodeInfo,
    pub(crate) last_announce_ms: u64,
    pub(crate) announce_seen: bool,
}

#[derive(Clone, Debug)]
struct ChannelEntry {
    name: String,
    key: ChannelKey,
    psk: [u8; 32],
}

#[derive(Clone, Debug)]
struct PendingMessage {
    peer: PublicIdentity,
    plaintext: Vec<u8>,
    include_identity: bool,
    attempts: u8,
    last_tx_ms: u64,
}

#[derive(Clone, Debug)]
enum TransferKey {
    Peer(PublicIdentity),
    Channel { id: NodeId, key: ChannelKey },
}

impl TransferKey {
    fn address(&self) -> NodeId {
        match self {
            Self::Peer(ident) => ident.node_id,
            Self::Channel { id, .. } => *id,
        }
    }

    fn peer(&self) -> Option<PublicIdentity> {
        match self {
            Self::Peer(ident) => Some(*ident),
            Self::Channel { .. } => None,
        }
    }
}

#[derive(Debug)]
struct OutgoingResource {
    /// Node that originated the message/resource (always this engine for outgoing transfers).
    ///
    /// Kept explicitly so cancellation and attachment ownership are scoped to the addressed
    /// sender instead of trusting a globally unique `msg_id` (ADR-0015 §2.2).
    owner: NodeId,
    msg_id: u32,
    target: Target,
    key: TransferKey,
    manifest: ResourceManifest,
    manifest_plaintext: Vec<u8>,
    blob: Vec<u8>,
    sender: ResourceSender,
    started_ms: u64,
    /// Wall time of the last paced chunk release (rate-limits `RESOURCE_TX_BATCH` per interval).
    paced_ms: u64,
    /// Whether the peer has acknowledged this resource at least once (any `resource_window` ACK).
    ///
    /// A window ACK with `next_expected = 0`/empty bitmap while no chunk is acked means the peer has
    /// the manifest but none of our payload chunks: typically the initial paced batch was lost. The
    /// sender then retransmits those sent-but-unacked chunks before releasing more never-sent ones,
    /// otherwise a manifest-only ACK can keep being answered with only later chunks the receiver
    /// cannot use yet.
    ack_seen: bool,
}

#[derive(Clone, Debug)]
struct OutgoingSnapshot {
    msg_id: u32,
    target: Target,
    key: TransferKey,
    manifest_plaintext: Vec<u8>,
    pending: Vec<u16>,
    include_identity: bool,
    started_ms: u64,
    deadline_ms: u64,
    /// Wall time of the last paced emission (normal or retry), used to keep retries paced too.
    paced_ms: u64,
    /// Acknowledged chunks when the snapshot was taken (manifest repair policy).
    acked_count: u16,
    /// Retries since the last acknowledged progress (manifest repair cadence).
    retries: u8,
}

#[derive(Debug)]
struct IncomingResource {
    peer: NodeId,
    channel: Option<NodeId>,
    manifest: ResourceManifest,
    receiver: ResourceReceiver,
    key: TransferKey,
    dirty: bool,
    last_ack_ms: u64,
    /// Last chunk/ack activity; a partial transfer idle past [`INCOMING_RESOURCE_IDLE_MS`] is
    /// dropped so abandoned transfers cannot accumulate forever.
    last_activity_ms: u64,
    progress_reported: u16,
    chunks_since_ack: u16,
}

// ---------------------------------------------------------------------------------------------
// Body layout helpers (PROTOCOL.md §5, §9.2)
// ---------------------------------------------------------------------------------------------

/// Build a sealed body: `payload_flags || msg_ref || [identity] || nonce_prefix || ct || tag`.
pub fn sealed_body(
    payload_flags: u8,
    msg_ref: u32,
    identity: Option<&PublicIdentity>,
    sealed: &[u8],
) -> Vec<u8> {
    let mut body = Vec::with_capacity(5 + identity.map_or(0, |_| 72) + sealed.len());
    body.push(payload_flags);
    body.extend_from_slice(&msg_ref.to_be_bytes());
    if let Some(ident) = identity {
        body.extend_from_slice(&ident.to_bytes());
    }
    body.extend_from_slice(sealed);
    body
}

/// Split a sealed body into `(payload_flags, msg_ref, identity_hint, sealed)`.
///
/// Validates the payload flag bits and the identity hint length; the sealed remainder still
/// needs AEAD verification by the caller.
pub fn parse_sealed_body(body: &[u8]) -> Result<(u8, u32, Option<PublicIdentity>, &[u8])> {
    if body.len() < 5 {
        return Err(Error::BufferTooSmall {
            need: 5,
            have: body.len(),
        });
    }
    let payload_flags = body[0];
    if payload_flags & !PAYLOAD_FLAGS_MASK != 0 {
        return Err(Error::Malformed("unknown payload flags"));
    }
    let msg_ref = u32::from_be_bytes([body[1], body[2], body[3], body[4]]);
    let mut rest = &body[5..];
    let mut identity = None;
    if payload_flags & PAYLOAD_IDENTITY_INCLUDED != 0 {
        const LEN: usize = crate::crypto::PUBLIC_IDENTITY_LEN;
        if rest.len() < LEN {
            return Err(Error::BufferTooSmall {
                need: 5 + LEN,
                have: body.len(),
            });
        }
        identity = Some(PublicIdentity::from_bytes(&rest[..LEN])?);
        rest = &rest[LEN..];
    }
    Ok((payload_flags, msg_ref, identity, rest))
}

/// Build a `Resource` frame body: `flags(0) || msg_ref || res_id || chunk_index || slice`.
pub fn chunk_body(msg_ref: u32, res_id: u32, index: u16, slice: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(11 + slice.len());
    body.push(0);
    body.extend_from_slice(&msg_ref.to_be_bytes());
    body.extend_from_slice(&res_id.to_be_bytes());
    body.extend_from_slice(&index.to_be_bytes());
    body.extend_from_slice(slice);
    body
}

/// Parse a `Resource` frame body into `(msg_ref, res_id, chunk_index, slice)`.
pub fn parse_chunk_body(body: &[u8]) -> Result<(u32, u32, u16, &[u8])> {
    if body.len() < 11 {
        return Err(Error::BufferTooSmall {
            need: 11,
            have: body.len(),
        });
    }
    if body[0] != 0 {
        return Err(Error::Malformed("resource payload_flags must be zero"));
    }
    let msg_ref = u32::from_be_bytes([body[1], body[2], body[3], body[4]]);
    let res_id = u32::from_be_bytes([body[5], body[6], body[7], body[8]]);
    let index = u16::from_be_bytes([body[9], body[10]]);
    Ok((msg_ref, res_id, index, &body[11..]))
}

/// Origination hop budget for a frame type (announces start at [`ANNOUNCE_TTL`], everything
/// else at [`DEFAULT_TTL`]).
pub fn origin_ttl(typ: FrameType) -> u8 {
    if typ == FrameType::Announce {
        ANNOUNCE_TTL
    } else {
        DEFAULT_TTL
    }
}

/// Truncate a UTF-8 string to at most `max` bytes without splitting a character.
fn truncate_utf8(value: &str, max: usize) -> String {
    if value.len() <= max {
        return value.to_string();
    }
    let mut end = max;
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    value[..end].to_string()
}

impl Engine {
    /// Create an engine for the given identity.
    pub fn new(identity: Identity, config: EngineConfig) -> Self {
        let (capacity, ttl) = match &config.role {
            Role::Relay(relay) => (relay.store_capacity, relay.store_ttl_ms),
            Role::Client => (0, STORE_TTL_MS),
        };
        Self {
            identity,
            config,
            now_ms: 0,
            seq: 0,
            msg_counter: 0,
            msg_id_epoch: MSG_ID_EPOCH,
            peers: HashMap::new(),
            contacts: HashMap::new(),
            channels: HashMap::new(),
            dedup: DedupCache::new(DEDUP_CAPACITY, DEDUP_TTL_MS),
            stats: Stats::default(),
            heard_at: HashMap::new(),
            peer_knows_us: HashSet::new(),
            ack_sent_at: HashMap::new(),
            pending_msgs: HashMap::new(),
            ack_recipients: HashMap::new(),
            outgoing: HashMap::new(),
            incoming: HashMap::new(),
            completed: HashMap::new(),
            seen_msgs: HashMap::new(),
            seen_refs: HashMap::new(),
            store: StoreQueue::new(capacity, ttl),
            store_offer_at: HashMap::new(),
            store_offer_cursor: HashMap::new(),
            // `u64::MAX` means "never announced": the first tick emits the startup announce.
            last_announce_ms: u64::MAX,
            orig_window_start_ms: 0,
            orig_count: 0,
            resource_pace_interval_ms: RESOURCE_PACE_INTERVAL_MS,
            pending_channel_texts: HashMap::new(),
            channel_repeats: Vec::new(),
            identity_probes: HashMap::new(),
            pending_channel_groups: HashMap::new(),
            relay_hold_until: HashMap::new(),
            held_relays: Vec::new(),
        }
    }

    /// The engine's secret identity.
    pub fn identity(&self) -> &Identity {
        &self.identity
    }

    /// This node's address.
    pub fn node_id(&self) -> NodeId {
        self.identity.node_id()
    }

    /// This node's full public identity.
    pub fn public_identity(&self) -> PublicIdentity {
        self.identity.public()
    }

    /// Current configuration.
    pub fn config(&self) -> &EngineConfig {
        &self.config
    }

    /// Replace configuration (e.g. role switch from the UI). Identity is preserved.
    pub fn set_config(&mut self, config: EngineConfig) {
        let new_ttl = match &config.role {
            Role::Relay(relay) => relay.store_ttl_ms,
            Role::Client => STORE_TTL_MS,
        };
        let old_ttl = match &self.config.role {
            Role::Relay(relay) => relay.store_ttl_ms,
            Role::Client => STORE_TTL_MS,
        };
        let capacity = Self::store_capacity(&config.role);
        if self.config.role != config.role || old_ttl != new_ttl {
            self.store = StoreQueue::new(capacity, new_ttl);
        }
        self.config = config;
    }

    /// Wall-clock interval between paced resource chunk batches.
    ///
    /// Defaults to [`RESOURCE_PACE_INTERVAL_MS`]; embedders should set a duty-aware hint derived
    /// from the active LoRa profile and region duty cycle (see
    /// [`crate::util::resource_pace_interval_ms`]). The engine releases at most
    /// [`RESOURCE_TX_BATCH`] chunks per interval on both tick- and ack-driven paths.
    pub fn resource_pace_interval_ms(&self) -> u64 {
        self.resource_pace_interval_ms
    }

    /// Apply a duty-aware resource chunk pacing hint (clamped to at least 1 ms).
    pub fn set_resource_pace_interval_ms(&mut self, interval_ms: u64) {
        self.resource_pace_interval_ms = interval_ms.max(1);
    }

    fn store_capacity(role: &Role) -> usize {
        match role {
            Role::Relay(relay) => relay.store_capacity,
            Role::Client => 0,
        }
    }

    // -----------------------------------------------------------------------------------------
    // Input path
    // -----------------------------------------------------------------------------------------

    /// Parse and process a raw transport payload.
    ///
    /// Malformed frames are counted as dropped and never panic.
    pub fn ingest(&mut self, bytes: &[u8], link: Option<LinkInfo>, now_ms: u64) -> Processed {
        self.now_ms = now_ms;
        match Frame::decode(bytes) {
            Ok(frame) => {
                // Timestamped, per-frame debug line: correlates with firmware `txfail ... seq=` /
                // `acktx` diag entries and with the bridge's pre-engine `radio frame received` line.
                tracing::debug!(
                    bytes = bytes.len(),
                    kind = ?frame.typ,
                    src = %frame.src,
                    dst = %frame.dst,
                    seq = frame.seq,
                    ttl = frame.ttl,
                    "radio frame decoded"
                );
                self.on_frame(frame, link, now_ms)
            }
            Err(_) => {
                self.stats.dropped_frames += 1;
                tracing::debug!(
                    bytes = bytes.len(),
                    "dropped malformed radio frame (framing/MTU decode failed)"
                );
                Processed::default()
            }
        }
    }

    /// Process an already-decoded frame.
    ///
    /// Responsibilities: deduplicate, learn about the sender, decrypt our own traffic, deliver
    /// events, generate acknowledgements, store envelopes for other nodes when acting as a
    /// relay, and flood when the TTL allows.
    pub fn on_frame(&mut self, frame: Frame, link: Option<LinkInfo>, now_ms: u64) -> Processed {
        self.now_ms = now_ms;
        let mut out = Processed::default();
        let me = self.node_id();

        // Own frames echoed back by relays are normal in a flood mesh, and frames from the
        // reserved zero address are meaningless: ignore both without counting a protocol drop.
        if frame.src == me || frame.src.is_zero() {
            return out;
        }
        // Header flag bit 3 is reserved and MUST be zero (PROTOCOL.md §4.1, §16).
        if frame.flags.contains(Flags::RESERVED_BIT3) {
            self.stats.dropped_frames += 1;
            return out;
        }

        let to_me = frame.dst == me;
        let to_channel = self.config.accept_channels && self.channels.contains_key(&frame.dst);
        let broadcast = frame.is_broadcast();
        let for_us = to_me || to_channel || broadcast || frame.typ == FrameType::Announce;

        // Frames we can neither deliver nor forward are dropped (PROTOCOL.md §11).
        if !for_us && (frame.ttl == 0 || !frame.typ.is_floodable()) {
            self.stats.dropped_frames += 1;
            return out;
        }
        if frame.typ == FrameType::Admin && !to_me {
            self.stats.dropped_frames += 1;
            return out;
        }
        self.stats.rx_frames += 1;

        // Duplicate suppression by (src, seq).
        if !self.dedup.check_and_insert(frame.src, frame.seq, now_ms) {
            self.stats.dedup_hits += 1;
            tracing::debug!(
                src = %frame.src,
                seq = frame.seq,
                kind = ?frame.typ,
                dst = %frame.dst,
                "duplicate frame suppressed"
            );
            self.maybe_reack_duplicate(&frame, now_ms, &mut out);
            return out;
        }

        // A sealed resource manifest starts (or restarts) the relay hold for this sender: its
        // manifest and first chunk batch are on air back-to-back, and our relay copy of one
        // would be transmitted over the next (see [`RELAY_HOLD_MS`]).
        if is_sealed_manifest(&frame) {
            self.relay_hold_until.insert(
                frame.src,
                RelayHold {
                    armed_ms: now_ms,
                    until_ms: now_ms.saturating_add(RELAY_HOLD_MS),
                },
            );
        }

        let direct_heard = self.note_heard(&frame, link.as_ref(), now_ms);
        self.learn_link_stats(&frame, link.as_ref(), now_ms);

        let mut allow_relay = true;
        match frame.typ {
            FrameType::Announce => {
                allow_relay = self.process_announce(&frame, link.as_ref(), now_ms, &mut out);
            }
            FrameType::Data => {
                if to_me {
                    self.process_direct_data(&frame, link.as_ref(), now_ms, &mut out);
                } else if to_channel {
                    self.process_channel_data(&frame, link.as_ref(), now_ms, &mut out);
                }
            }
            FrameType::Ack => {
                if to_me {
                    self.process_ack(&frame, now_ms, &mut out);
                }
            }
            FrameType::Resource => {
                if to_me || to_channel {
                    self.process_incoming_chunk(&frame, now_ms, &mut out);
                }
            }
            FrameType::StoreOffer => {
                if to_me {
                    self.process_store_offer(&frame, &mut out);
                }
            }
            FrameType::StoreWant => {
                if to_me {
                    self.process_store_want(&frame, &mut out);
                }
            }
            FrameType::Probe => {
                // An explicit probe addressed to us allows an immediate announce
                // (PROTOCOL.md §6.2 exception).
                if to_me {
                    if let Ok(announce) = self.announce(now_ms) {
                        out.merge(announce);
                    }
                }
            }
            FrameType::ProbeResponse
            | FrameType::RouteRequest
            | FrameType::RouteResponse
            | FrameType::Admin => {}
        }

        // Store-and-forward retention for absent addressees (relays only).
        if !to_me && !to_channel && !broadcast && frame.typ.is_storable() {
            self.maybe_store(&frame, now_ms);
        }

        // Managed flooding: rebroadcast with a decremented TTL, body and flags untouched. While
        // the sender's resource burst is on air the copy waits in the relay hold instead.
        if allow_relay && frame.ttl > 0 && frame.typ.is_floodable() {
            if let Some(relay) = frame.relay_copy() {
                let mode = self.relay_mode(&frame);
                if self.relay_hold_active(&frame, now_ms) {
                    if self.held_relays.len() >= MAX_HELD_RELAYS {
                        self.held_relays.remove(0);
                    }
                    self.held_relays.push(HeldRelay {
                        src: frame.src,
                        frame: relay,
                        mode,
                    });
                } else {
                    self.stats.forwarded_frames += 1;
                    self.emit_frame(&mut out, relay, mode);
                }
            }
        }

        // Store-and-forward: a relay that holds envelopes for a freshly heard addressee offers
        // them (rate-limited per peer).
        if direct_heard {
            self.maybe_offer_store(frame.src, now_ms, &mut out);
        }

        out
    }

    // -----------------------------------------------------------------------------------------
    // Announce
    // -----------------------------------------------------------------------------------------

    /// Build, sign and emit an announce (PROTOCOL.md §6).
    pub fn announce(&mut self, now_ms: u64) -> Result<Processed> {
        self.now_ms = now_ms;
        let announce = Announce {
            version: crate::wire::PROTO_VERSION,
            class: self.config.class,
            caps: self.config.caps,
            name: truncate_utf8(&self.config.name, crate::services::ANNOUNCE_NAME_MAX),
            hops: 0,
            timestamp_ms: now_ms,
            interval_s: (self.config.announce_interval_ms / 1000).min(u16::MAX as u64) as u16,
            ident: self.public_identity(),
        };
        let unsigned = announce.encode_wire()?;
        let seq = self.next_seq();
        let payload = announce_signature_payload(&self.node_id(), seq, &unsigned);
        let signature = self.identity.sign(&payload);
        let body = announce.encode_signed(&signature)?;
        let frame = Frame {
            typ: FrameType::Announce,
            flags: Flags::empty(),
            ttl: ANNOUNCE_TTL,
            src: self.node_id(),
            dst: crate::wire::BROADCAST,
            seq,
            body,
        };
        let mut out = Processed::default();
        self.emit_frame(&mut out, frame, SendMode::Flood);
        self.last_announce_ms = now_ms;
        Ok(out)
    }

    /// Verify and learn from a received announce. Returns whether the frame may be relayed.
    fn process_announce(
        &mut self,
        frame: &Frame,
        link: Option<&LinkInfo>,
        now_ms: u64,
        out: &mut Processed,
    ) -> bool {
        if !frame.src.is_unicast() {
            out.events
                .push(Event::Error("announce from non-unicast address".into()));
            return false;
        }
        let (announce, signature) = match Announce::decode_signed(&frame.body) {
            Ok(value) => value,
            Err(err) => {
                self.stats.dropped_frames += 1;
                out.events
                    .push(Event::Error(format!("bad announce body: {err}")));
                return false;
            }
        };
        if announce.version != crate::wire::PROTO_VERSION
            || !announce.ident.is_self_consistent()
            || announce.ident.node_id != frame.src
        {
            self.stats.dropped_frames += 1;
            out.events
                .push(Event::Error("announce identity mismatch".into()));
            return false;
        }
        let unsigned_len = frame.body.len() - crate::services::ANNOUNCE_SIG_LEN;
        let payload =
            announce_signature_payload(&frame.src, frame.seq, &frame.body[..unsigned_len]);
        if announce.ident.verify(&payload, &signature).is_err() {
            self.stats.dropped_frames += 1;
            out.events
                .push(Event::Error("bad announce signature".into()));
            return false;
        }
        let hops = ANNOUNCE_TTL.saturating_sub(frame.ttl.min(ANNOUNCE_TTL));
        let info = self.upsert_peer_from_announce(&announce, hops, link, now_ms);
        out.events.push(Event::NodeSeen(info));
        self.on_peer_identity_learned(frame.src, now_ms, out);
        true
    }

    fn upsert_peer_from_announce(
        &mut self,
        announce: &Announce,
        hops: u8,
        link: Option<&LinkInfo>,
        now_ms: u64,
    ) -> NodeInfo {
        let ident = announce.ident;
        let node = ident.node_id;
        let is_contact = self.contacts.contains_key(&node);
        let (rssi, snr) = link.map(|l| (l.rssi, l.snr)).unwrap_or((None, None));
        let name = if announce.name.is_empty() {
            self.peers
                .get(&node)
                .map(|p| p.info.name.clone())
                .unwrap_or_else(|| node.to_hex())
        } else {
            announce.name.clone()
        };
        let entry = self.peers.entry(node).or_insert_with(|| PeerEntry {
            info: NodeInfo {
                node_id: node,
                ident,
                name: name.clone(),
                class: announce.class,
                caps: announce.caps,
                hops,
                last_seen_ms: now_ms,
                rssi,
                snr,
                last_position: None,
                battery_pct: None,
                is_contact,
            },
            last_announce_ms: 0,
            announce_seen: false,
        });
        entry.info.ident = ident;
        entry.info.name = name;
        entry.info.class = announce.class;
        entry.info.caps = announce.caps;
        entry.info.hops = hops;
        entry.info.last_seen_ms = now_ms;
        entry.info.is_contact = is_contact;
        if rssi.is_some() {
            entry.info.rssi = rssi;
        }
        if snr.is_some() {
            entry.info.snr = snr;
        }
        entry.last_announce_ms = now_ms;
        entry.announce_seen = true;
        entry.info.clone()
    }

    // -----------------------------------------------------------------------------------------
    // Application actions
    // -----------------------------------------------------------------------------------------

    /// Send a plain text message (single frame, or streamed as a long-text resource).
    pub fn send_text(&mut self, target: Target, text: &str, now_ms: u64) -> Result<Processed> {
        let message = AppMessage {
            id: self.allocate_message_id(),
            kind: MessageKind::Text,
            sent_at_ms: now_ms,
            text: Some(text.to_string()),
            reply_to: None,
            thread: None,
            attachment: None,
            position: None,
            telemetry: None,
            sender: None,
            signature: None,
        };
        self.send_app_message(target, message, now_ms)
    }

    /// Send an arbitrary application message.
    pub fn send_message(
        &mut self,
        target: Target,
        message: AppMessage,
        now_ms: u64,
    ) -> Result<Processed> {
        self.send_app_message(target, message, now_ms)
    }

    /// Broadcast/`target` a position report.
    pub fn send_position(
        &mut self,
        target: Target,
        position: Position,
        now_ms: u64,
    ) -> Result<Processed> {
        let message = AppMessage {
            id: self.allocate_message_id(),
            kind: MessageKind::Position,
            sent_at_ms: now_ms,
            text: None,
            reply_to: None,
            thread: None,
            attachment: None,
            position: Some(position),
            telemetry: None,
            sender: None,
            signature: None,
        };
        self.send_app_message(target, message, now_ms)
    }

    /// Emit telemetry to the mesh: every joined channel, or every contact when no channel is
    /// configured. Use [`Engine::send_telemetry_to`] for an explicit destination.
    pub fn send_telemetry(&mut self, telemetry: Telemetry, now_ms: u64) -> Result<Processed> {
        let mut targets: Vec<Target> = self
            .channels
            .keys()
            .map(|id| Target::Channel(*id))
            .collect();
        targets.sort_by_key(|target| target.address().0);
        if targets.is_empty() {
            let mut contacts: Vec<NodeId> = self
                .contacts
                .keys()
                .filter(|id| self.peer_identity(**id).is_some())
                .copied()
                .collect();
            contacts.sort_unstable();
            targets = contacts.into_iter().map(Target::Direct).collect();
        }
        if targets.is_empty() {
            return Err(Error::Config("no telemetry destination"));
        }
        let mut out = Processed::default();
        for target in targets {
            let message = AppMessage {
                id: self.allocate_message_id(),
                kind: MessageKind::Telemetry,
                sent_at_ms: now_ms,
                text: None,
                reply_to: None,
                thread: None,
                attachment: None,
                position: None,
                telemetry: Some(telemetry.clone()),
                sender: None,
                signature: None,
            };
            out.merge(self.send_app_message(target, message, now_ms)?);
        }
        Ok(out)
    }

    /// Emit telemetry to one explicit target.
    pub fn send_telemetry_to(
        &mut self,
        target: Target,
        telemetry: Telemetry,
        now_ms: u64,
    ) -> Result<Processed> {
        let message = AppMessage {
            id: self.allocate_message_id(),
            kind: MessageKind::Telemetry,
            sent_at_ms: now_ms,
            text: None,
            reply_to: None,
            thread: None,
            attachment: None,
            position: None,
            telemetry: Some(telemetry),
            sender: None,
            signature: None,
        };
        self.send_app_message(target, message, now_ms)
    }

    /// Queue a resource transfer (attachment / long text) to a direct peer or channel.
    #[allow(clippy::too_many_arguments)]
    pub fn send_resource(
        &mut self,
        target: Target,
        msg_id: u32,
        res_id: u32,
        kind: ResourceKind,
        mime: &str,
        data: &[u8],
        now_ms: u64,
    ) -> Result<Processed> {
        self.now_ms = now_ms;
        let key = self.transfer_key_for(target)?;
        self.start_resource_with_key(target, Some(res_id), msg_id, key, kind, mime, data, now_ms)
    }

    /// Send an acknowledgement frame (PROTOCOL.md §8). ACK frames never request ACKs.
    pub fn send_ack(&mut self, to: NodeId, ack: Ack, now_ms: u64) -> Result<Processed> {
        self.now_ms = now_ms;
        let Some(peer) = self.peer_identity(to) else {
            return Err(Error::UnknownNode(to));
        };
        let include_identity = !self.peer_knows_us.contains(&to);
        let frame = self.build_ack_frame(&peer, &ack, include_identity)?;
        let mut out = Processed::default();
        self.emit_frame(&mut out, frame, SendMode::Direct(to));
        Ok(out)
    }

    /// Retransmit an unacknowledged direct message originated by `src`.
    ///
    /// `msg_id` is only unique per sender (ADR-0015 §2.2), so the lookup is scoped by the sender
    /// of the message being addressed. Outgoing messages are originated by this node, so callers
    /// pass [`Engine::node_id`]; a foreign sender never matches a local pending entry. See
    /// [`Engine::retry_message`] for the compatibility wrapper that assumes the local node.
    pub fn retry_message_from(
        &mut self,
        src: NodeId,
        msg_id: u32,
        now_ms: u64,
    ) -> Result<Processed> {
        self.now_ms = now_ms;
        let key = (src, msg_id);
        let Some((peer, plaintext, include_identity, attempts)) =
            self.pending_msgs.get(&key).map(|pending| {
                (
                    pending.peer,
                    pending.plaintext.clone(),
                    pending.include_identity,
                    pending.attempts,
                )
            })
        else {
            return Err(Error::Malformed("message is not pending for that sender"));
        };
        if attempts >= MAX_MSG_RETRIES {
            self.pending_msgs.remove(&key);
            return Err(Error::Malformed("retry budget exhausted"));
        }
        if let Some(pending) = self.pending_msgs.get_mut(&key) {
            pending.attempts += 1;
            pending.last_tx_ms = now_ms;
        }
        let frame = self.seal_frame(
            FrameType::Data,
            peer.node_id,
            Flags::ENCRYPTED | Flags::ACK_REQUESTED,
            0,
            msg_id,
            &plaintext,
            &peer,
            include_identity,
        )?;
        let mut out = Processed::default();
        self.emit_frame(&mut out, frame, SendMode::Direct(peer.node_id));
        Ok(out)
    }

    /// Compatibility wrapper for [`Engine::retry_message_from`] using the local node id.
    ///
    /// Kept so pre-ADR-0015 embedders (and the FFI's old mobile surface) keep working. New code
    /// that already knows the sender should call [`Engine::retry_message_from`] explicitly.
    pub fn retry_message(&mut self, msg_id: u32, now_ms: u64) -> Result<Processed> {
        let src = self.node_id();
        self.retry_message_from(src, msg_id, now_ms)
    }

    /// Cancel a message and/or its in-flight resource transfer originated by `src`.
    ///
    /// Removes every outgoing resource owned by `(src, msg_id)` (so ticks can no longer release
    /// chunks or retransmit manifests) and drops a pending direct message waiting for a delivery
    /// ack. No frames are emitted; the peer learns about the cancellation only through
    /// message-level timeout/cleanup (wire-compatible phase 1).
    ///
    /// `src` scopes the cancellation to the sender that owns the message (ADR-0015 §2.2).
    /// Outgoing messages are originated by this node, so embedders pass [`Engine::node_id`]; a
    /// foreign sender never cancels a local transfer even when the numeric `msg_id` matches. See
    /// [`Engine::cancel_message`] for the compatibility wrapper that assumes the local node.
    ///
    /// Returns `(cancelled, processed)`: `cancelled` is `false` when the id is unknown or already
    /// complete/delivered, so embedders can distinguish "nothing to cancel" from a real
    /// cancellation. [`Event::MessageCancelled`] is surfaced in `processed` on success.
    ///
    /// Message ids stay used after cancellation; [`Engine::allocate_message_id`] never reissues
    /// them.
    pub fn cancel_message_from(&mut self, src: NodeId, msg_id: u32) -> (bool, Processed) {
        let mut out = Processed::default();
        let res_ids: Vec<u32> = self
            .outgoing
            .iter()
            .filter(|(_, resource)| resource.owner == src && resource.msg_id == msg_id)
            .map(|(res_id, _)| *res_id)
            .collect();
        for res_id in &res_ids {
            self.outgoing.remove(res_id);
        }
        let had_pending = self.pending_msgs.remove(&(src, msg_id)).is_some();
        let cancelled = !res_ids.is_empty() || had_pending;
        if cancelled {
            tracing::debug!(
                src = %src,
                msg_id,
                res_ids = ?res_ids,
                had_pending,
                "outgoing message cancelled"
            );
            out.events.push(Event::MessageCancelled { msg_id, res_ids });
        }
        (cancelled, out)
    }

    /// Compatibility wrapper for [`Engine::cancel_message_from`] using the local node id.
    ///
    /// Kept so pre-ADR-0015 embedders (and the FFI's old mobile surface) keep working. New code
    /// that already knows the sender should call [`Engine::cancel_message_from`] explicitly.
    pub fn cancel_message(&mut self, msg_id: u32) -> (bool, Processed) {
        let src = self.node_id();
        self.cancel_message_from(src, msg_id)
    }

    fn send_app_message(
        &mut self,
        target: Target,
        message: AppMessage,
        now_ms: u64,
    ) -> Result<Processed> {
        self.now_ms = now_ms;
        match target {
            Target::Direct(peer_id) => {
                let Some(peer) = self.peer_identity(peer_id) else {
                    return Err(Error::UnknownNode(peer_id));
                };
                let wants_identity = !self.peer_knows_us.contains(&peer_id);
                let plaintext = cbor_bytes(&message);
                let plain_body_len = 5 + SEAL_OVERHEAD + plaintext.len();
                let body_len = plain_body_len
                    + if wants_identity {
                        crate::crypto::PUBLIC_IDENTITY_LEN
                    } else {
                        0
                    };
                if body_len <= MAX_BODY || plain_body_len <= MAX_BODY {
                    // Include the identity hint when it fits; if the payload only fits without
                    // it, the receiver must already know us (contact or announce).
                    let include_identity = wants_identity && body_len <= MAX_BODY;
                    let frame = self.seal_frame(
                        FrameType::Data,
                        peer_id,
                        Flags::ENCRYPTED | Flags::ACK_REQUESTED,
                        0,
                        message.id,
                        &plaintext,
                        &peer,
                        include_identity,
                    )?;
                    self.remember_ack_recipient(message.id, peer_id, now_ms);
                    let owner = self.node_id();
                    self.pending_msgs.insert(
                        (owner, message.id),
                        PendingMessage {
                            peer,
                            plaintext,
                            include_identity,
                            attempts: 0,
                            last_tx_ms: now_ms,
                        },
                    );
                    let mut out = Processed::default();
                    self.emit_frame(&mut out, frame, SendMode::Direct(peer_id));
                    Ok(out)
                } else {
                    // Too large for one frame: long text goes through the resource path with
                    // CBOR(AppMessage) as the plaintext so metadata survives.
                    let msg_id = message.id;
                    self.start_resource_with_key(
                        Target::Direct(peer_id),
                        None,
                        msg_id,
                        TransferKey::Peer(peer),
                        ResourceKind::LongText,
                        "application/cbor",
                        &plaintext,
                        now_ms,
                    )
                }
            }
            Target::Channel(channel_id) => {
                let Some(entry) = self.channels.get(&channel_id) else {
                    return Err(Error::UnknownNode(channel_id));
                };
                let key = entry.key.clone();
                let repeat_text = message.kind == MessageKind::Text;
                let signature = self.identity.sign(&group_signature_payload(
                    &self.node_id(),
                    &channel_id,
                    &message,
                ));
                let msg_id = message.id;
                let group = crate::services::GroupMessage {
                    sender: self.node_id(),
                    message,
                    signature: signature.to_vec(),
                };
                let plaintext = cbor_bytes(&group);
                let body_len = 5 + SEAL_OVERHEAD + plaintext.len();
                if body_len <= MAX_BODY {
                    let frame = self.seal_frame_channel(
                        FrameType::Data,
                        channel_id,
                        Flags::ENCRYPTED,
                        0,
                        msg_id,
                        &plaintext,
                        &key,
                    )?;
                    let mut out = Processed::default();
                    if repeat_text {
                        // Channel text has no ARQ: schedule the same frame (same seq, so receivers
                        // dedup) a few times on later ticks. Direct messages and resources are
                        // unchanged. The first copy is emitted immediately below.
                        let frame_to_repeat = frame.clone();
                        self.emit_frame(&mut out, frame, SendMode::Flood);
                        self.schedule_channel_repeats(frame_to_repeat, msg_id, now_ms);
                    } else {
                        self.emit_frame(&mut out, frame, SendMode::Flood);
                    }
                    Ok(out)
                } else {
                    self.start_resource_with_key(
                        Target::Channel(channel_id),
                        None,
                        msg_id,
                        TransferKey::Channel {
                            id: channel_id,
                            key,
                        },
                        ResourceKind::LongText,
                        "application/cbor",
                        &plaintext,
                        now_ms,
                    )
                }
            }
        }
    }

    fn transfer_key_for(&self, target: Target) -> Result<TransferKey> {
        match target {
            Target::Direct(peer_id) => {
                let Some(peer) = self.peer_identity(peer_id) else {
                    return Err(Error::UnknownNode(peer_id));
                };
                Ok(TransferKey::Peer(peer))
            }
            Target::Channel(channel_id) => {
                let Some(entry) = self.channels.get(&channel_id) else {
                    return Err(Error::UnknownNode(channel_id));
                };
                Ok(TransferKey::Channel {
                    id: channel_id,
                    key: entry.key.clone(),
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn start_resource_with_key(
        &mut self,
        target: Target,
        res_id: Option<u32>,
        msg_id: u32,
        key: TransferKey,
        kind: ResourceKind,
        mime: &str,
        data: &[u8],
        now_ms: u64,
    ) -> Result<Processed> {
        self.now_ms = now_ms;
        let res_id = match res_id {
            Some(id) => id,
            None => self.allocate_res_id(),
        };
        if self.outgoing.contains_key(&res_id) {
            return Err(Error::Malformed("resource id already in use"));
        }
        let total_len = (1 + SEAL_OVERHEAD + data.len()) as u32;
        if total_len > MAX_RESOURCE_BYTES {
            return Err(Error::PayloadTooLarge {
                size: total_len as usize,
                max: MAX_RESOURCE_BYTES as usize,
            });
        }
        let chunk_bytes = CHUNK_BYTES.min(MAX_CHUNK_BYTES);
        let count = chunk_count(total_len, chunk_bytes)?;
        let aad = resource_aad(res_id, msg_id, total_len, chunk_bytes);
        let sealed = match &key {
            TransferKey::Peer(peer) => self.identity.seal(peer, &aad, data)?,
            TransferKey::Channel {
                key: channel_key, ..
            } => channel_key.seal(&aad, data)?,
        };
        let mut blob = Vec::with_capacity(1 + sealed.len());
        blob.push(0);
        blob.extend_from_slice(&sealed);
        debug_assert_eq!(blob.len() as u32, total_len);
        let digest: [u8; 32] = Sha256::digest(&blob).into();
        let manifest = ResourceManifest {
            res_id,
            msg_id,
            kind,
            mime: mime.to_string(),
            total_len,
            chunk_bytes,
            chunk_count: count,
            sha256: digest,
        };
        let manifest_plaintext = cbor_bytes(&manifest);
        let mut sender = ResourceSender::new(res_id, count, chunk_bytes as usize);
        sender.window = RESOURCE_WINDOW;
        sender.arm(now_ms, RESOURCE_RTO_MS);

        let include_identity = match &key {
            TransferKey::Peer(peer) => !self.peer_knows_us.contains(&peer.node_id),
            TransferKey::Channel { .. } => false,
        };
        let mut out = Processed::default();
        let mut manifest_frame = match &key {
            TransferKey::Peer(peer) => self.seal_frame(
                FrameType::Data,
                peer.node_id,
                Flags::ENCRYPTED,
                PAYLOAD_IS_MANIFEST,
                msg_id,
                &manifest_plaintext,
                peer,
                include_identity,
            ),
            TransferKey::Channel {
                id,
                key: channel_key,
            } => self.seal_frame_channel(
                FrameType::Data,
                *id,
                Flags::ENCRYPTED,
                PAYLOAD_IS_MANIFEST,
                msg_id,
                &manifest_plaintext,
                channel_key,
            ),
        };
        if matches!(manifest_frame, Err(Error::PayloadTooLarge { .. })) {
            // The manifest with a 72-byte identity hint does not fit; omit the hint and rely
            // on the peer book (the addressee must have announced or be a contact).
            manifest_frame = match &key {
                TransferKey::Peer(peer) => self.seal_frame(
                    FrameType::Data,
                    peer.node_id,
                    Flags::ENCRYPTED,
                    PAYLOAD_IS_MANIFEST,
                    msg_id,
                    &manifest_plaintext,
                    peer,
                    false,
                ),
                TransferKey::Channel {
                    id,
                    key: channel_key,
                } => self.seal_frame_channel(
                    FrameType::Data,
                    *id,
                    Flags::ENCRYPTED,
                    PAYLOAD_IS_MANIFEST,
                    msg_id,
                    &manifest_plaintext,
                    channel_key,
                ),
            };
        }
        let manifest_frame = manifest_frame?;
        if let Target::Direct(peer) = target {
            self.remember_ack_recipient(msg_id, peer, now_ms);
        }
        self.emit_frame(&mut out, manifest_frame, self.send_mode_for(target));

        let first = {
            let owner = self.node_id();
            let mut resource = OutgoingResource {
                owner,
                msg_id,
                target,
                key,
                manifest: manifest.clone(),
                manifest_plaintext,
                blob,
                sender,
                started_ms: now_ms,
                paced_ms: now_ms,
                ack_seen: false,
            };
            // Release only the first paced batch: the rest of the window follows on later ticks
            // instead of hitting the transport as one burst.
            let first = resource.sender.take_unsent(RESOURCE_TX_BATCH as usize);
            self.outgoing.insert(res_id, resource);
            first
        };
        self.emit_resource_chunks(res_id, &first, &mut out);
        out.events.push(Event::ResourceProgress {
            peer: target.address(),
            res_id,
            received: 0,
            total: count,
        });
        Ok(out)
    }

    fn build_ack_frame(
        &mut self,
        peer: &PublicIdentity,
        ack: &Ack,
        include_identity: bool,
    ) -> Result<Frame> {
        let plaintext = cbor_bytes(ack);
        self.seal_frame(
            FrameType::Ack,
            peer.node_id,
            Flags::ENCRYPTED | Flags::PRIORITY,
            PAYLOAD_IS_ACK,
            ack.msg_id,
            &plaintext,
            peer,
            include_identity,
        )
    }

    /// Send an acknowledgement without surfacing an error when the peer is unknown.
    ///
    /// A channel resource's ACK is a direct sealed frame, so it needs the sender's X25519 key.
    /// When the peer book does not have that identity yet (the sender's announce was missed),
    /// request it with a probe instead of silently dropping the ACK. Once the announce arrives
    /// [`Engine::on_peer_identity_learned`] retries the pending ACKs and deferred surfacing.
    fn queue_ack(&mut self, to: NodeId, ack: Ack, now_ms: u64, out: &mut Processed) {
        if let Some(peer) = self.peer_identity(to) {
            let include_identity = !self.peer_knows_us.contains(&to);
            if let Ok(frame) = self.build_ack_frame(&peer, &ack, include_identity) {
                self.emit_frame(out, frame, SendMode::Direct(to));
            }
        } else {
            self.request_identity(to, now_ms, out);
        }
    }

    /// Ask an unknown unilateral peer to announce itself so we can resolve its Ed25519/X25519
    /// keys. Only unicast node ids are probed.
    ///
    /// A first-contact probe is often lost — it can collide with the sender's own channel-text
    /// repeat burst on the half-duplex link — so while the peer stays unknown this is retried on
    /// a short bounded schedule instead of once per 30 s (F16): the first
    /// [`IDENTITY_PROBE_MAX_ATTEMPTS`] probes are spaced [`IDENTITY_PROBE_RETRY_MS`] apart (the
    /// engine timer also drives the retries, see [`Engine::tick`]), then
    /// [`IDENTITY_PROBE_INTERVAL_MS`] applies again. A fresh unknown-signer frame after that
    /// interval starts a new burst.
    fn request_identity(&mut self, node: NodeId, now_ms: u64, out: &mut Processed) {
        if self.peer_identity(node).is_some() {
            self.identity_probes.remove(&node);
            return;
        }
        if !node.is_unicast() {
            return;
        }
        let next_attempt = match self.identity_probes.get(&node) {
            None => Some(1),
            Some(probe) if probe.attempts < IDENTITY_PROBE_MAX_ATTEMPTS => {
                (now_ms.saturating_sub(probe.last_sent_ms) >= IDENTITY_PROBE_RETRY_MS)
                    .then(|| probe.attempts.saturating_add(1))
            }
            Some(probe) => (now_ms.saturating_sub(probe.last_sent_ms)
                >= IDENTITY_PROBE_INTERVAL_MS)
                .then_some(1),
        };
        if let Some(attempts) = next_attempt {
            self.send_identity_probe(node, now_ms, out, attempts);
        }
    }

    /// Emit one identity `Probe` to `node` and remember the attempt.
    fn send_identity_probe(
        &mut self,
        node: NodeId,
        now_ms: u64,
        out: &mut Processed,
        attempts: u8,
    ) {
        self.identity_probes.insert(
            node,
            IdentityProbe {
                last_sent_ms: now_ms,
                attempts,
            },
        );
        tracing::debug!(peer = %node, attempts, "probing unknown peer for identity");
        let frame = Frame {
            typ: FrameType::Probe,
            flags: Flags::empty(),
            ttl: self.config.default_ttl,
            src: self.node_id(),
            dst: node,
            seq: self.next_seq(),
            body: Vec::new(),
        };
        self.emit_frame(out, frame, SendMode::Direct(node));
    }

    /// Retry identity probes whose peer is still unknown (F16).
    ///
    /// The first probe is often lost to the sender's own channel-text repeat burst; the timer
    /// retries it [`IDENTITY_PROBE_RETRY_MS`] apart without waiting for another frame from the
    /// peer, up to [`IDENTITY_PROBE_MAX_ATTEMPTS`] probes per burst. After the burst only a fresh
    /// unknown-signer frame (or a timer-driven call from the deferred long-text path) can start a
    /// new burst, and only once [`IDENTITY_PROBE_INTERVAL_MS`] has passed since the last probe.
    fn tick_identity_probes(&mut self, now_ms: u64, out: &mut Processed) {
        let due: Vec<(NodeId, u8)> = self
            .identity_probes
            .iter()
            .filter_map(|(node, probe)| {
                (self.peer_identity(*node).is_none()
                    && probe.attempts < IDENTITY_PROBE_MAX_ATTEMPTS
                    && now_ms.saturating_sub(probe.last_sent_ms) >= IDENTITY_PROBE_RETRY_MS)
                    .then_some((*node, probe.attempts.saturating_add(1)))
            })
            .collect();
        for (node, attempts) in due {
            self.send_identity_probe(node, now_ms, out, attempts);
        }
        let known: Vec<NodeId> = self
            .identity_probes
            .keys()
            .copied()
            .filter(|node| self.peers.contains_key(node))
            .collect();
        for node in known {
            self.identity_probes.remove(&node);
        }
    }

    /// Resume work that was waiting for `peer`'s public identity.
    ///
    /// Called after an announce (or an identity hint) resolves a previously unknown peer: surface
    /// channel long texts that completed while the signer was unknown, and send the window ACK
    /// for any incoming resource from that peer so the sender learns what we already have.
    fn on_peer_identity_learned(&mut self, peer: NodeId, now_ms: u64, out: &mut Processed) {
        let pending: Vec<(NodeId, u32)> = self
            .pending_channel_groups
            .iter()
            .filter(|((owner, _), _)| *owner == peer)
            .map(|(key, _)| *key)
            .collect();
        for key in pending {
            let Some(group) = self.pending_channel_groups.remove(&key) else {
                continue;
            };
            self.surface_long_text(
                peer,
                Some(group.channel),
                &group.manifest,
                &group.data,
                now_ms,
                out,
            );
        }
        let incoming: Vec<ResourceKey> = self
            .incoming
            .iter()
            .filter(|((owner, _), _)| *owner == peer)
            .map(|(key, _)| *key)
            .collect();
        for id in incoming {
            self.send_window_ack(id, now_ms, out);
        }
        // Short texts that waited for this identity (F16).
        let texts: Vec<(NodeId, u32)> = self
            .pending_channel_texts
            .keys()
            .filter(|(owner, _)| *owner == peer)
            .copied()
            .collect();
        for key in texts {
            let Some(text) = self.pending_channel_texts.remove(&key) else {
                continue;
            };
            if let Some(signer) = self.peer_identity(peer) {
                let link = text.link.clone();
                self.deliver_channel_text(
                    text.channel,
                    text.msg_ref,
                    text.group,
                    Some(&link),
                    &signer,
                    now_ms,
                    out,
                );
            }
        }
    }

    /// Retain a completed channel long text until the sender's identity can verify it.
    fn defer_channel_group(
        &mut self,
        peer: NodeId,
        channel: NodeId,
        manifest: &ResourceManifest,
        data: &[u8],
        now_ms: u64,
    ) {
        if !self
            .pending_channel_groups
            .contains_key(&(peer, manifest.msg_id))
            && self.pending_channel_groups.len() >= MAX_PENDING_CHANNEL_GROUPS
        {
            if let Some(oldest) = self
                .pending_channel_groups
                .iter()
                .min_by_key(|(_, group)| group.completed_ms)
                .map(|(key, _)| *key)
            {
                self.pending_channel_groups.remove(&oldest);
            }
        }
        self.pending_channel_groups.insert(
            (peer, manifest.msg_id),
            PendingChannelGroup {
                channel,
                manifest: manifest.clone(),
                data: data.to_vec(),
                completed_ms: now_ms,
            },
        );
    }

    // -----------------------------------------------------------------------------------------
    // Bookkeeping
    // -----------------------------------------------------------------------------------------

    /// Add or update a contact.
    pub fn add_contact(&mut self, ident: PublicIdentity, name: Option<String>) {
        self.contacts.insert(ident.node_id, name);
        let entry = self
            .peers
            .entry(ident.node_id)
            .or_insert_with(|| PeerEntry {
                info: NodeInfo {
                    node_id: ident.node_id,
                    ident,
                    name: ident.node_id.to_hex(),
                    class: NodeClass::Client,
                    caps: 0,
                    hops: 0,
                    last_seen_ms: 0,
                    rssi: None,
                    snr: None,
                    last_position: None,
                    battery_pct: None,
                    is_contact: true,
                },
                last_announce_ms: 0,
                announce_seen: false,
            });
        entry.info.is_contact = true;
    }

    /// Seed the peer book with an identity persisted by the embedder, without making the node a
    /// contact.
    ///
    /// The bridge's node table outlives the engine's in-memory peer book: after a restart
    /// `/api/nodes` still lists a previously announced peer while `mesh.known_nodes` is 0, and
    /// that peer's channel messages are rejected as coming from an unknown signer until it
    /// re-announces (F18). The bridge calls this for every persisted node at startup so a peer
    /// that announced once stays verifiable across restarts — no re-announce, no contact, no
    /// identity Probe needed.
    ///
    /// `name` is the stored display name; it is ignored when empty or when it is just the hex
    /// node id. A peer already in the book (announced or hinted since startup, or added as a
    /// contact just before) keeps its live entry, except that a hex/empty display name is filled
    /// from `name` (or the contact label). `is_contact` only reflects the existing contact list —
    /// this entry point never edits it, so an ordinary peer stays a non-contact. `announce_seen`
    /// stays false, so the next announce still refreshes class, capabilities, hops and RSSI.
    ///
    /// Returns `false` (and changes nothing) for an identity that is not self-consistent.
    pub fn seed_peer(
        &mut self,
        ident: PublicIdentity,
        name: Option<&str>,
        last_seen_ms: u64,
    ) -> bool {
        if !ident.is_self_consistent() {
            return false;
        }
        let node = ident.node_id;
        let hex = node.to_hex();
        let stored_name = name
            .map(str::trim)
            .filter(|name| !name.is_empty() && *name != hex)
            .map(str::to_string);
        let contact_label = self
            .contacts
            .get(&node)
            .cloned()
            .flatten()
            .map(|name| name.trim().to_string())
            .filter(|name| !name.is_empty() && *name != hex);
        let contact = self.contacts.contains_key(&node);
        let display_name = stored_name.or(contact_label);
        if let Some(entry) = self.peers.get_mut(&node) {
            // A live announce name wins; only a placeholder (hex/empty) is filled in.
            if entry.info.name.is_empty() || entry.info.name == hex {
                if let Some(name) = display_name {
                    entry.info.name = name;
                }
            }
            entry.info.last_seen_ms = entry.info.last_seen_ms.max(last_seen_ms);
            entry.info.is_contact |= contact;
            return true;
        }
        self.peers.insert(
            node,
            PeerEntry {
                info: NodeInfo {
                    node_id: node,
                    ident,
                    name: display_name.unwrap_or(hex),
                    class: NodeClass::Client,
                    caps: 0,
                    hops: 0,
                    last_seen_ms,
                    rssi: None,
                    snr: None,
                    last_position: None,
                    battery_pct: None,
                    is_contact: contact,
                },
                last_announce_ms: 0,
                announce_seen: false,
            },
        );
        true
    }

    /// Remove a contact (the peer entry is kept until it expires).
    pub fn remove_contact(&mut self, node: NodeId) {
        self.contacts.remove(&node);
        if let Some(entry) = self.peers.get_mut(&node) {
            entry.info.is_contact = false;
        }
    }

    /// Add a channel from a pre-shared secret; returns the channel address.
    pub fn add_channel(&mut self, name: &str, psk: &[u8; 32]) -> NodeId {
        let key = ChannelKey::from_psk(psk, name);
        let id = key.id();
        self.channels.insert(
            id,
            ChannelEntry {
                name: name.to_string(),
                key,
                psk: *psk,
            },
        );
        id
    }

    /// Leave a channel.
    pub fn remove_channel(&mut self, id: NodeId) {
        self.channels.remove(&id);
    }

    /// Joined channels as `(channel_id, name)`, sorted by id.
    pub fn channels(&self) -> Vec<(NodeId, String)> {
        let mut out: Vec<(NodeId, String)> = self
            .channels
            .iter()
            .map(|(id, entry)| (*id, entry.name.clone()))
            .collect();
        out.sort_by_key(|(id, _)| id.0);
        out
    }

    /// Clear all mesh/user state while preserving the node identity and its monotonic counters.
    ///
    /// Used by an embedder's confirmed "factory reset": contacts, channels, peers, seen/dedup
    /// state, in-flight messages/resources and the store-and-forward queue are dropped, but the
    /// [`Identity`], frame sequence, message-id counter and resource counter are retained. The
    /// caller re-adds the built-in public channel afterwards (or replaces the whole engine when
    /// rotating the identity). No frames are emitted.
    pub fn reset_mesh_data(&mut self) {
        let capacity = Self::store_capacity(&self.config.role);
        let ttl = match &self.config.role {
            Role::Relay(relay) => relay.store_ttl_ms,
            Role::Client => STORE_TTL_MS,
        };
        self.peers.clear();
        self.contacts.clear();
        self.channels.clear();
        self.dedup = DedupCache::new(DEDUP_CAPACITY, DEDUP_TTL_MS);
        self.heard_at.clear();
        self.peer_knows_us.clear();
        self.ack_sent_at.clear();
        self.pending_msgs.clear();
        self.ack_recipients.clear();
        self.outgoing.clear();
        self.incoming.clear();
        self.completed.clear();
        self.seen_msgs.clear();
        self.seen_refs.clear();
        self.pending_channel_texts.clear();
        self.store = StoreQueue::new(capacity, ttl);
        self.store_offer_at.clear();
        self.store_offer_cursor.clear();
        self.stats.known_nodes = 0;
        self.stats.channels = 0;
        self.stats.stored_envelopes = 0;
        self.last_announce_ms = u64::MAX;
        self.orig_window_start_ms = 0;
        self.orig_count = 0;
        self.channel_repeats.clear();
        self.identity_probes.clear();
        self.pending_channel_groups.clear();
        self.relay_hold_until.clear();
        self.held_relays.clear();
    }

    /// Known nodes, sorted by node id.
    pub fn known_nodes(&self) -> Vec<NodeInfo> {
        let mut out: Vec<NodeInfo> = self.peers.values().map(|p| p.info.clone()).collect();
        out.sort_by_key(|info| info.node_id.0);
        out
    }

    /// Look up a known node.
    pub fn node_info(&self, id: NodeId) -> Option<NodeInfo> {
        self.peers.get(&id).map(|p| p.info.clone())
    }

    /// Manifest of an in-progress incoming resource transfer from `peer` with `res_id`.
    ///
    /// Read-only introspection for embedders that surface transfer metadata (MIME type, owning
    /// message id) before completion, for example to route page resources while they are still
    /// arriving. Returns `None` when no such transfer is currently active. This is local engine
    /// state only; it does not affect the wire protocol or transfer behaviour.
    pub fn incoming_resource_manifest(
        &self,
        peer: NodeId,
        res_id: u32,
    ) -> Option<ResourceManifest> {
        self.incoming
            .get(&(peer, res_id))
            .map(|resource| resource.manifest.clone())
    }

    /// Engine counters plus current queue/peer sizes.
    pub fn stats(&self) -> Stats {
        Stats {
            stored_envelopes: self.store.group_count(),
            known_nodes: self.peers.len(),
            channels: self.channels.len(),
            ..self.stats.clone()
        }
    }

    // -----------------------------------------------------------------------------------------
    // Timers & persistence
    // -----------------------------------------------------------------------------------------

    /// Drive periodic work: re-announces, retransmissions, store-and-forward offers, pruning.
    pub fn tick(&mut self, now_ms: u64) -> Processed {
        self.now_ms = now_ms;
        let mut out = Processed::default();

        // Re-announce on schedule (rate limited by the announce interval).
        let interval = self
            .config
            .announce_interval_ms
            .max(ANNOUNCE_MIN_INTERVAL_MS);
        let due = self.last_announce_ms == u64::MAX
            || now_ms.saturating_sub(self.last_announce_ms) >= interval;
        if due && self.can_originate(now_ms) {
            if let Ok(announce) = self.announce(now_ms) {
                out.merge(announce);
            }
        }

        self.tick_pending_messages(now_ms, &mut out);
        // Channel text copies are emitted before resource retries so a media storm cannot starve
        // Public Mesh chat text in the same tick.
        self.tick_channel_repeats(now_ms, &mut out);
        self.tick_outgoing_resources(now_ms, &mut out);
        self.prune_incoming(now_ms);
        self.tick_incoming_resources(now_ms, &mut out);
        // Relay copies held out of a sender's resource burst go out once its hold has lapsed,
        // after this node's own text, ACKs and retries of this tick.
        self.release_held_relays(now_ms, &mut out);
        // F16: first-contact probes are retried on a bounded timer while the peer stays unknown.
        self.tick_identity_probes(now_ms, &mut out);

        self.store.prune(now_ms);
        self.dedup.prune(now_ms);
        self.prune_peers(now_ms);
        self.prune_seen(now_ms);
        out
    }

    /// Export persistable state (contacts, channels, counters).
    pub fn export_state(&self) -> StateSnapshot {
        let mut contacts: Vec<(PublicIdentity, Option<String>)> = self
            .contacts
            .iter()
            .filter_map(|(id, name)| {
                self.peers
                    .get(id)
                    .map(|peer| (peer.info.ident, name.clone()))
            })
            .collect();
        contacts.sort_by_key(|(ident, _)| ident.node_id.0);
        let mut channels: Vec<(NodeId, String, [u8; 32])> = self
            .channels
            .iter()
            .map(|(id, entry)| (*id, entry.name.clone(), entry.psk))
            .collect();
        channels.sort_by_key(|(id, _, _)| id.0);
        StateSnapshot {
            contacts,
            channels,
            last_seq: self.seq,
            msg_counter: self.msg_counter,
            msg_id_epoch: self.msg_id_epoch,
        }
    }

    /// Restore state previously produced by [`Engine::export_state`].
    pub fn import_state(&mut self, state: StateSnapshot) {
        for (ident, name) in state.contacts {
            self.add_contact(ident, name);
        }
        for (_id, name, psk) in state.channels {
            self.add_channel(&name, &psk);
        }
        self.seq = self.seq.max(state.last_seq);
        // Persisted message-id allocation state. Monotonic counters prevent id reuse across
        // restarts; a legacy snapshot (epoch 0 / counter 0) starts at a high floor so ids issued
        // before the counter was persisted can never be re-derived.
        self.msg_counter = self.msg_counter.max(state.msg_counter);
        if state.msg_id_epoch == 0 {
            self.msg_counter = self.msg_counter.max(LEGACY_MSG_COUNTER_START);
            self.msg_id_epoch = self.msg_id_epoch.max(MSG_ID_EPOCH);
        } else {
            self.msg_id_epoch = self.msg_id_epoch.max(state.msg_id_epoch);
        }
    }

    // -----------------------------------------------------------------------------------------
    // Frame construction helpers
    // -----------------------------------------------------------------------------------------

    fn next_seq(&mut self) -> u32 {
        self.seq = self.seq.wrapping_add(1);
        self.seq
    }

    /// Allocate a fresh outgoing message id for a user-visible message.
    ///
    /// The counter and derivation epoch are part of [`Engine::export_state`], so an embedder that
    /// persists/imports the state never reuses an id after a restart. Within a session the loop
    /// also skips ids that are still pending or carried by an in-flight resource.
    pub fn allocate_message_id(&mut self) -> u32 {
        loop {
            self.msg_counter = self.msg_counter.wrapping_add(1);
            let seed = self.identity.seed();
            let mut hasher = Sha256::new();
            hasher.update(b"openmesh/v1/msg-id");
            hasher.update(self.msg_id_epoch.to_be_bytes());
            hasher.update(seed);
            hasher.update(self.msg_counter.to_be_bytes());
            let digest: [u8; 32] = hasher.finalize().into();
            let id = u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]]);
            if id != 0 && !self.msg_id_in_use(id) {
                return id;
            }
        }
    }

    /// Sequence number of the most recently originated frame.
    ///
    /// Senders MUST keep this monotonic across restarts: receivers deduplicate by `(src, seq)` for
    /// [`DEDUP_TTL_MS`], so reusing small sequence numbers after a restart makes a running peer drop
    /// the new frames as duplicates (observed as a bridge-restart media stall).
    pub fn last_seq(&self) -> u32 {
        self.seq
    }

    /// Raise the sequence floor so the next originated frame has `seq > floor`.
    ///
    /// Embedders that restart must restore the persisted [`Engine::last_seq`] through this method
    /// before emitting frames; the engine's own sequence counter is not part of [`EngineConfig`].
    pub fn set_sequence_floor(&mut self, floor: u32) {
        self.seq = self.seq.max(floor);
    }

    /// Whether a locally-originated message id is still pending (direct ack) or carried by an
    /// in-flight resource. Only local entries count: `msg_id` is unique per sender, not globally.
    fn msg_id_in_use(&self, id: u32) -> bool {
        let owner = self.node_id();
        self.pending_msgs.contains_key(&(owner, id))
            || self
                .outgoing
                .values()
                .any(|resource| resource.owner == owner && resource.msg_id == id)
    }

    fn remember_ack_recipient(&mut self, msg_id: u32, peer: NodeId, now_ms: u64) {
        self.ack_recipients.insert(msg_id, (peer, now_ms));
        self.trim_ack_recipients();
    }

    fn ack_recipient_matches(&self, msg_id: u32, from: NodeId) -> bool {
        self.ack_recipients
            .get(&msg_id)
            .is_some_and(|(peer, _)| *peer == from)
    }

    fn trim_ack_recipients(&mut self) {
        while self.ack_recipients.len() > SEEN_MSG_CAPACITY {
            let oldest = self
                .ack_recipients
                .iter()
                .min_by_key(|entry| entry.1.1)
                .map(|(msg_id, _)| *msg_id);
            if let Some(msg_id) = oldest {
                self.ack_recipients.remove(&msg_id);
            } else {
                break;
            }
        }
    }

    /// Generate a fresh random non-zero resource id, avoiding every active outgoing transfer.
    /// Callers supplying an explicit id to [`Engine::send_resource`] get the same active-id check.
    fn allocate_res_id(&self) -> u32 {
        self.allocate_res_id_with(fresh_random_resource_id)
    }

    fn allocate_res_id_with(&self, mut candidate: impl FnMut() -> u32) -> u32 {
        loop {
            let id = candidate();
            if id != 0 && !self.outgoing.contains_key(&id) {
                return id;
            }
        }
    }

    fn peer_identity(&self, node: NodeId) -> Option<PublicIdentity> {
        self.peers.get(&node).map(|peer| peer.info.ident)
    }

    /// Schedule the duplicate copies of a short channel text message (`repeats - 1` copies).
    fn schedule_channel_repeats(&mut self, frame: Frame, msg_id: u32, now_ms: u64) {
        let copies = self.config.channel_text_repeats.clamp(1, 5);
        let seq = frame.seq;
        for copy in 1..copies {
            let delay = self.channel_repeat_delay(msg_id, seq, copy);
            self.channel_repeats.push(PendingChannelRepeat {
                frame: frame.clone(),
                due_ms: now_ms.saturating_add(delay),
            });
        }
        tracing::debug!(
            msg_id,
            copies,
            spacing_ms = self.config.channel_text_spacing_ms,
            jitter_ms = self.config.channel_text_jitter_ms,
            "channel text repetition scheduled"
        );
    }

    /// Deterministic pseudo-random delay for copy `copy` of a channel text message: base spacing
    /// times the copy index plus jitter derived from the message id and frame sequence. Determinism
    /// keeps tests reproducible while still de-correlating copies from other senders/traffic.
    fn channel_repeat_delay(&self, msg_id: u32, seq: u32, copy: u8) -> u64 {
        let spacing = self.config.channel_text_spacing_ms;
        let jitter = self.config.channel_text_jitter_ms;
        let base = spacing.saturating_mul(u64::from(copy));
        if jitter == 0 {
            return base;
        }
        let mut hash = u64::from(msg_id)
            ^ (u64::from(seq) << 32)
            ^ (u64::from(copy) << 16)
            ^ 0x9e37_79b9_7f4a_7c15;
        hash ^= hash >> 30;
        hash = hash.wrapping_mul(0xbf58_476d_1ce4_e5b9);
        hash ^= hash >> 27;
        hash = hash.wrapping_mul(0x94d0_49bb_1331_11eb);
        hash ^= hash >> 31;
        base.saturating_add(hash % (jitter.saturating_add(1)))
    }

    /// Emit channel text copies whose due time has elapsed. Called from [`Engine::tick`] before
    /// resource retries; the frames are byte-identical retransmissions (same `(src, seq)`), so
    /// receivers suppress duplicates but the airtime redundancy improves delivery on a lossy link.
    fn tick_channel_repeats(&mut self, now_ms: u64, out: &mut Processed) {
        if self.channel_repeats.is_empty() {
            return;
        }
        let mut pending = Vec::with_capacity(self.channel_repeats.len());
        let mut due = Vec::new();
        for repeat in self.channel_repeats.drain(..) {
            if repeat.due_ms <= now_ms {
                due.push(repeat.frame);
            } else {
                pending.push(repeat);
            }
        }
        self.channel_repeats = pending;
        for frame in due {
            tracing::debug!(
                msg_ref = format!("{:#010x}", frame.body.first().copied().unwrap_or_default()),
                seq = frame.seq,
                "channel text repeat emitted"
            );
            self.emit_frame(out, frame, SendMode::Flood);
        }
    }

    fn emit_frame(&mut self, out: &mut Processed, frame: Frame, mode: SendMode) {
        self.stats.tx_frames += 1;
        let len = crate::wire::HEADER_LEN + frame.body.len();
        self.stats.airtime_tx_ms +=
            crate::util::lora_airtime_ms(&crate::util::MEDIUM_FAST, len) as u64;
        out.outbound.push(Outbound {
            frame,
            mode,
            link: None,
        });
    }

    /// Whether the relay copy of `frame` waits in the relay hold (see [`RELAY_HOLD_MS`]).
    ///
    /// Priority frames (ACKs) are never held. A held frame extends its sender's hold by
    /// [`RELAY_HOLD_MS`] so a burst longer than the first hold stays covered, bounded by
    /// [`RELAY_HOLD_MAX_MS`] since the sender's last manifest.
    fn relay_hold_active(&mut self, frame: &Frame, now_ms: u64) -> bool {
        if frame.flags.contains(Flags::PRIORITY) {
            return false;
        }
        let Some(hold) = self.relay_hold_until.get_mut(&frame.src) else {
            return false;
        };
        if hold.until_ms <= now_ms {
            return false;
        }
        let extended = now_ms
            .saturating_add(RELAY_HOLD_MS)
            .min(hold.armed_ms.saturating_add(RELAY_HOLD_MAX_MS));
        hold.until_ms = hold.until_ms.max(extended);
        true
    }

    /// Emit the held relay copies whose sender's relay hold has lapsed, oldest first.
    fn release_held_relays(&mut self, now_ms: u64, out: &mut Processed) {
        let mut index = 0;
        while index < self.held_relays.len() {
            let still_held = self
                .relay_hold_until
                .get(&self.held_relays[index].src)
                .is_some_and(|hold| hold.until_ms > now_ms);
            if still_held {
                index += 1;
                continue;
            }
            let relay = self.held_relays.remove(index);
            self.stats.forwarded_frames += 1;
            self.emit_frame(out, relay.frame, relay.mode);
        }
    }

    fn can_originate(&mut self, now_ms: u64) -> bool {
        if now_ms.saturating_sub(self.orig_window_start_ms) >= 60_000 {
            self.orig_window_start_ms = now_ms;
            self.orig_count = 0;
        }
        if self.orig_count >= MAX_ORIGINATE_PER_MIN {
            return false;
        }
        self.orig_count += 1;
        true
    }

    fn send_mode_for(&self, target: Target) -> SendMode {
        match target {
            Target::Channel(_) => SendMode::Flood,
            Target::Direct(node) => self.reply_mode(node),
        }
    }

    fn reply_mode(&self, node: NodeId) -> SendMode {
        if self.heard_at.contains_key(&node) {
            SendMode::Direct(node)
        } else {
            SendMode::Flood
        }
    }

    fn relay_mode(&self, frame: &Frame) -> SendMode {
        if frame.is_broadcast() {
            SendMode::Flood
        } else {
            self.reply_mode(frame.dst)
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn seal_frame(
        &mut self,
        typ: FrameType,
        dst: NodeId,
        header_flags: u8,
        payload_flags: u8,
        msg_ref: u32,
        plaintext: &[u8],
        peer: &PublicIdentity,
        include_identity: bool,
    ) -> Result<Frame> {
        let mut frame = Frame {
            typ,
            flags: Flags::from_bits(header_flags),
            ttl: self.config.default_ttl,
            src: self.node_id(),
            dst,
            seq: self.next_seq(),
            body: Vec::new(),
        };
        let aad = frame.aad();
        let sealed = self.identity.seal(peer, &aad, plaintext)?;
        let identity = if include_identity {
            Some(self.public_identity())
        } else {
            None
        };
        let payload_flags = if include_identity {
            payload_flags | PAYLOAD_IDENTITY_INCLUDED
        } else {
            payload_flags
        };
        frame.body = sealed_body(payload_flags, msg_ref, identity.as_ref(), &sealed);
        if frame.body.len() > MAX_BODY {
            return Err(Error::PayloadTooLarge {
                size: frame.body.len(),
                max: MAX_BODY,
            });
        }
        Ok(frame)
    }

    #[allow(clippy::too_many_arguments)]
    fn seal_frame_channel(
        &mut self,
        typ: FrameType,
        dst: NodeId,
        header_flags: u8,
        payload_flags: u8,
        msg_ref: u32,
        plaintext: &[u8],
        key: &ChannelKey,
    ) -> Result<Frame> {
        let mut frame = Frame {
            typ,
            flags: Flags::from_bits(header_flags),
            ttl: self.config.default_ttl,
            src: self.node_id(),
            dst,
            seq: self.next_seq(),
            body: Vec::new(),
        };
        let aad = frame.aad();
        let sealed = key.seal(&aad, plaintext)?;
        frame.body = sealed_body(payload_flags, msg_ref, None, &sealed);
        if frame.body.len() > MAX_BODY {
            return Err(Error::PayloadTooLarge {
                size: frame.body.len(),
                max: MAX_BODY,
            });
        }
        Ok(frame)
    }

    fn build_chunk_frame(
        &mut self,
        dst: NodeId,
        msg_ref: u32,
        res_id: u32,
        index: u16,
        slice: &[u8],
    ) -> Frame {
        Frame {
            typ: FrameType::Resource,
            flags: Flags::from_bits(Flags::ENCRYPTED),
            ttl: self.config.default_ttl,
            src: self.node_id(),
            dst,
            seq: self.next_seq(),
            body: chunk_body(msg_ref, res_id, index, slice),
        }
    }

    fn emit_resource_chunks(&mut self, res_id: u32, indices: &[u16], out: &mut Processed) {
        if indices.is_empty() {
            return;
        }
        let Some(resource) = self.outgoing.get(&res_id) else {
            return;
        };
        let dst = resource.key.address();
        let msg_ref = resource.msg_id;
        let chunk_bytes = resource.manifest.chunk_bytes as usize;
        let blob = resource.blob.clone();
        let target = resource.target;
        for &index in indices {
            let start = index as usize * chunk_bytes;
            if start >= blob.len() {
                continue;
            }
            let end = (start + chunk_bytes).min(blob.len());
            let frame = self.build_chunk_frame(dst, msg_ref, res_id, index, &blob[start..end]);
            self.emit_frame(out, frame, self.send_mode_for(target));
        }
    }

    // -----------------------------------------------------------------------------------------
    // Receive: peer bookkeeping
    // -----------------------------------------------------------------------------------------

    /// Update peer link statistics and direct-reachability tracking. Returns whether the frame
    /// appears to have been transmitted by its source (full origination TTL).
    fn note_heard(&mut self, frame: &Frame, link: Option<&LinkInfo>, now_ms: u64) -> bool {
        if let Some(link) = link {
            if let Some(peer) = link.peer {
                self.heard_at.insert(peer, now_ms);
                if let Some(entry) = self.peers.get_mut(&peer) {
                    entry.info.last_seen_ms = now_ms;
                    if link.rssi.is_some() {
                        entry.info.rssi = link.rssi;
                    }
                    if link.snr.is_some() {
                        entry.info.snr = link.snr;
                    }
                }
            }
        }
        // A frame that still carries its full origination hop budget came from the source
        // itself, not from a relay. This is the only way to tell a neighbour from a relay on a
        // shared broadcast medium (v1 has no per-hop transmitter id).
        let direct = frame.ttl >= origin_ttl(frame.typ);
        if direct && frame.src.is_unicast() {
            self.heard_at.insert(frame.src, now_ms);
            if let Some(entry) = self.peers.get_mut(&frame.src) {
                entry.info.last_seen_ms = now_ms;
            }
        }
        direct
    }

    fn learn_link_stats(&mut self, frame: &Frame, link: Option<&LinkInfo>, now_ms: u64) {
        let Some(link) = link else { return };
        if let Some(entry) = self.peers.get_mut(&frame.src) {
            entry.info.last_seen_ms = now_ms;
            if let Some(rssi) = link.rssi {
                entry.info.rssi = Some(rssi);
            }
            if let Some(snr) = link.snr {
                entry.info.snr = Some(snr);
            }
        }
    }

    /// Learn a public identity from an `IDENTITY_INCLUDED` hint.
    fn learn_identity(
        &mut self,
        ident: PublicIdentity,
        link: Option<&LinkInfo>,
        now_ms: u64,
    ) -> Option<NodeInfo> {
        if !ident.is_self_consistent() {
            return None;
        }
        if let Some(entry) = self.peers.get_mut(&ident.node_id) {
            entry.info.ident = ident;
            entry.info.last_seen_ms = now_ms;
            if let Some(link) = link {
                if link.rssi.is_some() {
                    entry.info.rssi = link.rssi;
                }
                if link.snr.is_some() {
                    entry.info.snr = link.snr;
                }
            }
            return Some(entry.info.clone());
        }
        let is_contact = self.contacts.contains_key(&ident.node_id);
        let name = self
            .contacts
            .get(&ident.node_id)
            .cloned()
            .flatten()
            .unwrap_or_else(|| ident.node_id.to_hex());
        let info = NodeInfo {
            node_id: ident.node_id,
            ident,
            name,
            class: NodeClass::Client,
            caps: 0,
            hops: 0,
            last_seen_ms: now_ms,
            rssi: link.and_then(|l| l.rssi),
            snr: link.and_then(|l| l.snr),
            last_position: None,
            battery_pct: None,
            is_contact,
        };
        self.peers.insert(
            ident.node_id,
            PeerEntry {
                info: info.clone(),
                last_announce_ms: 0,
                announce_seen: false,
            },
        );
        Some(info)
    }

    fn mark_seen_msg(&mut self, from: NodeId, msg_id: u32, now_ms: u64) -> bool {
        let key = (from, msg_id);
        if self.seen_msgs.contains_key(&key) {
            return false;
        }
        self.seen_msgs.insert(key, now_ms);
        true
    }

    fn mark_seen_ref(&mut self, msg_ref: u32, now_ms: u64) {
        self.seen_refs.insert(msg_ref, now_ms);
    }

    // -----------------------------------------------------------------------------------------
    // Receive: direct data / acks / manifests / chunks
    // -----------------------------------------------------------------------------------------

    fn process_direct_data(
        &mut self,
        frame: &Frame,
        link: Option<&LinkInfo>,
        now_ms: u64,
        out: &mut Processed,
    ) {
        if !frame.flags.contains(Flags::ENCRYPTED) {
            self.stats.dropped_frames += 1;
            out.events
                .push(Event::Error("direct data frame is not encrypted".into()));
            return;
        }
        let Ok((payload_flags, msg_ref, hint, sealed)) = parse_sealed_body(&frame.body) else {
            self.stats.dropped_frames += 1;
            return;
        };
        if let Some(ident) = hint {
            if ident.node_id == frame.src && ident.is_self_consistent() {
                self.learn_identity(ident, link, now_ms);
                self.on_peer_identity_learned(frame.src, now_ms, out);
            }
        }
        let Some(peer) = self.peer_identity(frame.src) else {
            self.stats.dropped_frames += 1;
            out.events
                .push(Event::Error("direct data from unknown sender".into()));
            return;
        };
        // Receiving a sealed frame from a peer proves that peer knows our identity.
        self.peer_knows_us.insert(frame.src);
        let aad = frame.aad();
        let plaintext = match self.identity.open(&peer, &aad, sealed) {
            Ok(plaintext) => plaintext,
            Err(_) => {
                self.stats.dropped_frames += 1;
                out.events
                    .push(Event::Error("direct data decrypt failed".into()));
                return;
            }
        };
        if payload_flags & PAYLOAD_IS_ACK != 0 {
            match cbor_from_bytes::<Ack>(&plaintext) {
                Ok(ack) => self.handle_ack(frame.src, msg_ref, ack, now_ms, out),
                Err(err) => out
                    .events
                    .push(Event::Error(format!("bad ack body: {err}"))),
            }
            return;
        }
        if payload_flags & PAYLOAD_IS_MANIFEST != 0 {
            match cbor_from_bytes::<ResourceManifest>(&plaintext) {
                Ok(manifest) => {
                    let key = TransferKey::Peer(peer);
                    self.begin_incoming_resource(
                        frame.src, None, key, manifest, msg_ref, now_ms, out,
                    );
                }
                Err(err) => out
                    .events
                    .push(Event::Error(format!("bad manifest: {err}"))),
            }
            return;
        }
        match cbor_from_bytes::<AppMessage>(&plaintext) {
            Ok(message) => {
                self.mark_seen_ref(msg_ref, now_ms);
                self.handle_direct_app_message(frame, peer, message, link, now_ms, out);
            }
            Err(err) => {
                self.stats.dropped_frames += 1;
                out.events
                    .push(Event::Error(format!("bad app message: {err}")));
            }
        }
    }

    fn handle_direct_app_message(
        &mut self,
        frame: &Frame,
        peer: PublicIdentity,
        message: AppMessage,
        link: Option<&LinkInfo>,
        now_ms: u64,
        out: &mut Processed,
    ) {
        let first = self.mark_seen_msg(peer.node_id, message.id, now_ms);
        if first {
            if let Some(position) = &message.position {
                if let Some(entry) = self.peers.get_mut(&peer.node_id) {
                    entry.info.last_position = Some(position.clone());
                }
            }
            if let Some(telemetry) = &message.telemetry {
                if let Some(entry) = self.peers.get_mut(&peer.node_id) {
                    if telemetry.battery_pct.is_some() {
                        entry.info.battery_pct = telemetry.battery_pct;
                    }
                }
            }
            out.events.push(Event::Message(ReceivedMessage {
                from: peer.node_id,
                message: message.clone(),
                link: link.cloned().unwrap_or_default(),
                via_store: false,
            }));
            if let Some(position) = &message.position {
                out.events.push(Event::Position {
                    from: peer.node_id,
                    channel: None,
                    position: position.clone(),
                });
            }
            if let Some(telemetry) = &message.telemetry {
                out.events.push(Event::Telemetry {
                    from: peer.node_id,
                    telemetry: telemetry.clone(),
                });
            }
        }
        if frame.flags.contains(Flags::ACK_REQUESTED) {
            self.send_delivered_ack(peer.node_id, message.id, now_ms, out);
        }
    }

    fn send_delivered_ack(&mut self, to: NodeId, msg_id: u32, now_ms: u64, out: &mut Processed) {
        let key = (to, msg_id);
        if let Some(last) = self.ack_sent_at.get(&key) {
            if now_ms.saturating_sub(*last) < RE_ACK_MIN_INTERVAL_MS {
                return;
            }
        }
        self.ack_sent_at.insert(key, now_ms);
        let ack = Ack {
            kind: AckKind::Delivered,
            msg_id,
            res_id: None,
            next_expected: None,
            bitmap: None,
            timestamp_ms: now_ms,
        };
        self.queue_ack(to, ack, now_ms, out);
    }

    fn process_channel_data(
        &mut self,
        frame: &Frame,
        link: Option<&LinkInfo>,
        now_ms: u64,
        out: &mut Processed,
    ) {
        let Some(entry) = self.channels.get(&frame.dst) else {
            return;
        };
        let key = entry.key.clone();
        if !frame.flags.contains(Flags::ENCRYPTED) {
            self.stats.dropped_frames += 1;
            return;
        }
        let Ok((payload_flags, msg_ref, hint, sealed)) = parse_sealed_body(&frame.body) else {
            self.stats.dropped_frames += 1;
            return;
        };
        if let Some(ident) = hint {
            if ident.node_id == frame.src && ident.is_self_consistent() {
                self.learn_identity(ident, link, now_ms);
                self.on_peer_identity_learned(frame.src, now_ms, out);
            }
        }
        let aad = frame.aad();
        let plaintext = match key.open(&aad, sealed) {
            Ok(plaintext) => plaintext,
            Err(_) => {
                self.stats.dropped_frames += 1;
                out.events
                    .push(Event::Error("channel decrypt failed".into()));
                return;
            }
        };
        // Channel frames cannot carry the 72-byte identity hint, so a receiver that missed the
        // sender's announce probes it for an announce instead of dropping its group messages and
        // resource ACKs. The probe is retried on a short bounded schedule (F16).
        if self.peer_identity(frame.src).is_none() {
            self.request_identity(frame.src, now_ms, out);
        }
        if payload_flags & PAYLOAD_IS_MANIFEST != 0 {
            if let Ok(manifest) = cbor_from_bytes::<ResourceManifest>(&plaintext) {
                let key = TransferKey::Channel { id: frame.dst, key };
                self.begin_incoming_resource(
                    frame.src,
                    Some(frame.dst),
                    key,
                    manifest,
                    msg_ref,
                    now_ms,
                    out,
                );
            }
            return;
        }
        if payload_flags & PAYLOAD_IS_ACK != 0 {
            return;
        }
        let Ok(group) = cbor_from_bytes::<crate::services::GroupMessage>(&plaintext) else {
            self.stats.dropped_frames += 1;
            return;
        };
        if group.sender != frame.src {
            self.stats.dropped_frames += 1;
            out.events
                .push(Event::Error("group message sender mismatch".into()));
            return;
        }
        let Some(signer) = self.peer_identity(group.sender) else {
            // The channel key already authenticated the text; only the Ed25519 key that proves
            // authorship is missing. Keep it for the announce that answers our probe (F16).
            self.stats.dropped_frames += 1;
            out.events
                .push(Event::Error("group message from unknown signer".into()));
            self.defer_channel_text(frame.dst, msg_ref, group, link, now_ms);
            return;
        };
        self.deliver_channel_text(frame.dst, msg_ref, group, link, &signer, now_ms, out);
    }

    /// Keep a short channel text until its sender's identity is learned; bounded, oldest first.
    fn defer_channel_text(
        &mut self,
        channel: NodeId,
        msg_ref: u32,
        group: crate::services::GroupMessage,
        link: Option<&LinkInfo>,
        now_ms: u64,
    ) {
        if self.pending_channel_texts.len() >= MAX_PENDING_CHANNEL_TEXTS {
            let oldest = self
                .pending_channel_texts
                .iter()
                .min_by_key(|(_, text)| (text.received_ms, text.group.message.id))
                .map(|(key, _)| *key);
            if let Some(oldest) = oldest {
                self.pending_channel_texts.remove(&oldest);
            }
        }
        self.pending_channel_texts.insert(
            (group.sender, group.message.id),
            PendingChannelText {
                channel,
                msg_ref,
                group,
                link: link.cloned().unwrap_or_default(),
                received_ms: now_ms,
            },
        );
    }

    /// Verify a decoded channel text against the sender's known identity and surface it.
    #[allow(clippy::too_many_arguments)]
    fn deliver_channel_text(
        &mut self,
        channel: NodeId,
        msg_ref: u32,
        group: crate::services::GroupMessage,
        link: Option<&LinkInfo>,
        signer: &PublicIdentity,
        now_ms: u64,
        out: &mut Processed,
    ) {
        let payload = group_signature_payload(&group.sender, &channel, &group.message);
        let Ok(signature) = <[u8; 64]>::try_from(group.signature.as_slice()) else {
            self.stats.dropped_frames += 1;
            out.events
                .push(Event::Error("group message signature length".into()));
            return;
        };
        if signer.verify(&payload, &signature).is_err() {
            self.stats.dropped_frames += 1;
            out.events
                .push(Event::Error("group message signature invalid".into()));
            return;
        }
        self.mark_seen_ref(msg_ref, now_ms);
        if self.mark_seen_msg(group.sender, group.message.id, now_ms) {
            if let Some(position) = &group.message.position {
                if let Some(entry) = self.peers.get_mut(&group.sender) {
                    entry.info.last_position = Some(position.clone());
                }
            }
            out.events.push(Event::GroupMessage(ReceivedGroupMessage {
                channel,
                sender: group.sender,
                message: group.message.clone(),
                link: link.cloned().unwrap_or_default(),
            }));
            if let Some(position) = &group.message.position {
                out.events.push(Event::Position {
                    from: group.sender,
                    channel: Some(channel),
                    position: position.clone(),
                });
            }
            if let Some(telemetry) = &group.message.telemetry {
                out.events.push(Event::Telemetry {
                    from: group.sender,
                    telemetry: telemetry.clone(),
                });
            }
        }
    }

    fn process_ack(&mut self, frame: &Frame, now_ms: u64, out: &mut Processed) {
        let Ok((payload_flags, msg_ref, hint, sealed)) = parse_sealed_body(&frame.body) else {
            self.stats.dropped_frames += 1;
            return;
        };
        if payload_flags & PAYLOAD_IS_ACK == 0 {
            self.stats.dropped_frames += 1;
            tracing::debug!(
                from = %frame.src,
                dst = %frame.dst,
                "dropped ACK frame: payload lacks the IS_ACK flag"
            );
            out.events
                .push(Event::Error("ack frame without IS_ACK".into()));
            return;
        }
        if let Some(ident) = hint {
            if ident.node_id == frame.src && ident.is_self_consistent() {
                self.learn_identity(ident, None, now_ms);
            }
        }
        let Some(peer) = self.peer_identity(frame.src) else {
            self.stats.dropped_frames += 1;
            tracing::debug!(
                from = %frame.src,
                "dropped ACK frame: unknown peer identity (no announce/contact yet)"
            );
            return;
        };
        let aad = frame.aad();
        let Ok(plaintext) = self.identity.open(&peer, &aad, sealed) else {
            self.stats.dropped_frames += 1;
            tracing::debug!(from = %frame.src, "dropped ACK frame: decryption failed");
            return;
        };
        match cbor_from_bytes::<Ack>(&plaintext) {
            Ok(ack) => {
                self.stats.acks_rx += 1;
                tracing::debug!(
                    from = %frame.src,
                    kind = ?ack.kind,
                    msg_id = ack.msg_id,
                    msg_ref = format!("{:#010x}", ack.msg_id),
                    res_id = ?ack.res_id,
                    next_expected = ?ack.next_expected,
                    bitmap = ?ack.bitmap,
                    "ack accepted"
                );
                self.peer_knows_us.insert(frame.src);
                self.handle_ack(frame.src, msg_ref, ack, now_ms, out);
            }
            Err(err) => {
                tracing::debug!(from = %frame.src, error = %err, "dropped ACK frame: bad body");
                out.events
                    .push(Event::Error(format!("bad ack body: {err}")));
            }
        }
    }

    fn handle_ack(
        &mut self,
        from: NodeId,
        msg_ref: u32,
        ack: Ack,
        now_ms: u64,
        out: &mut Processed,
    ) {
        if msg_ref != ack.msg_id {
            self.stats.dropped_frames += 1;
            tracing::debug!(from = %from, msg_ref, msg_id = ack.msg_id, "ACK message reference mismatch");
            return;
        }
        match ack.kind {
            AckKind::Delivered => {
                let local = self.node_id();
                let key = (local, ack.msg_id);
                let expected = self
                    .pending_msgs
                    .get(&key)
                    .is_some_and(|pending| pending.peer.node_id == from);
                if expected {
                    self.pending_msgs.remove(&key);
                    out.events.push(Event::Ack { from, ack });
                }
            }
            AckKind::Read => {
                // Delivery clears the pending retry entry; the bounded recipient association
                // retained after delivery still authenticates a later read receipt.
                if self.ack_recipient_matches(ack.msg_id, from) {
                    let local = self.node_id();
                    self.pending_msgs.remove(&(local, ack.msg_id));
                    out.events.push(Event::Ack { from, ack });
                }
            }
            AckKind::ResourceWindow => {
                let Some(res_id) = ack.res_id else { return };
                let (Some(next_expected), Some(bitmap)) = (ack.next_expected, ack.bitmap) else {
                    return;
                };
                let pace_interval = self.resource_pace_interval_ms;
                let (completed, unsent, progress) = {
                    let Some(resource) = self.outgoing.get_mut(&res_id) else {
                        return;
                    };
                    if resource.msg_id != ack.msg_id
                        || resource
                            .key
                            .peer()
                            .is_some_and(|expected| expected.node_id != from)
                    {
                        return;
                    }
                    match resource
                        .sender
                        .on_ack(next_expected, bitmap, now_ms, RESOURCE_RTO_MS)
                    {
                        Ok(true) => (true, Vec::new(), None),
                        Ok(false) => {
                            // Release the next paced batch of never-sent chunks, and also repair
                            // any sent-but-unacked chunks the peer reported as missing. This is what
                            // completes small resources: if the last chunk was lost (or emitted in a
                            // burst that the companion radio dropped), the ack for N-1 chunks is the
                            // signal to release it again on a paced link.
                            //
                            // Both tick and ack releases share the same duty-aware interval so a
                            // fast-acking/fast-ticking embedder cannot outpace the radio.
                            resource.ack_seen = true;
                            let batch = usize::from(RESOURCE_TX_BATCH).max(1);
                            let paced = now_ms.saturating_sub(resource.paced_ms) >= pace_interval;
                            // A window ACK with no acknowledged progress after a paced burst means
                            // the peer has the manifest but not even the first payload batch (e.g. the
                            // companion radio lost it). Resend those sent-but-unacked chunks before
                            // releasing more never-sent ones, otherwise the receiver can never make
                            // progress and its ACK stays at next_expected=0.
                            let repair_first = resource.ack_seen
                                && resource.sender.acked_count() == 0
                                && resource.sender.next_unsent > 0;
                            let mut release = if paced {
                                if repair_first {
                                    resource
                                        .sender
                                        .pending_window()
                                        .into_iter()
                                        .take(batch)
                                        .collect()
                                } else {
                                    resource.sender.take_unsent(batch)
                                }
                            } else {
                                Vec::new()
                            };
                            if paced && !repair_first && release.len() < batch {
                                let pending = resource.sender.pending_window();
                                release.extend(
                                    pending
                                        .into_iter()
                                        .filter(|index| !resource.sender.acked[*index as usize])
                                        .take(batch - release.len()),
                                );
                            }
                            if !release.is_empty() {
                                resource.paced_ms = now_ms;
                            }
                            tracing::debug!(
                                res_id,
                                acked = resource.sender.acked_count(),
                                total = resource.sender.total_chunks,
                                next_unsent = resource.sender.next_unsent,
                                pending = resource.sender.pending_window().len(),
                                released = release.len(),
                                paced,
                                repair_first,
                                ack_seen = resource.ack_seen,
                                retries = resource.sender.retries,
                                deadline_ms = resource.sender.deadline_ms,
                                "resource window ack applied"
                            );
                            (
                                false,
                                release,
                                Some((resource.sender.acked_count(), resource.sender.total_chunks)),
                            )
                        }
                        Err(_) => return,
                    }
                };
                self.stats.window_acks_rx += 1;
                tracing::debug!(
                    from = %from,
                    res_id,
                    msg_id = ack.msg_id,
                    next_expected,
                    bitmap = format!("{bitmap:#010x}"),
                    "resource window ack applied"
                );
                if completed {
                    self.finish_outgoing_resource(res_id, from, out);
                } else {
                    self.emit_resource_chunks(res_id, &unsent, out);
                    if let Some((received, total)) = progress {
                        out.events.push(Event::ResourceProgress {
                            peer: from,
                            res_id,
                            received,
                            total,
                        });
                    }
                }
            }
            AckKind::ResourceComplete => {
                let Some(res_id) = ack.res_id else { return };
                let known = self.outgoing.get(&res_id).is_some_and(|resource| {
                    resource.msg_id == ack.msg_id
                        && resource.key.peer().is_none_or(|peer| peer.node_id == from)
                });
                if known {
                    self.finish_outgoing_resource(res_id, from, out);
                }
            }
        }
    }

    fn finish_outgoing_resource(&mut self, res_id: u32, from: NodeId, out: &mut Processed) {
        if self.outgoing.remove(&res_id).is_some() {
            tracing::debug!(res_id, peer = %from, "outgoing resource complete");
            out.events.push(Event::ResourceSent { peer: from, res_id });
        }
    }

    // --- store and forward ----------------------------------------------------------------

    fn maybe_store(&mut self, frame: &Frame, now_ms: u64) {
        let (capacity, ttl_ms) = match &self.config.role {
            Role::Relay(relay) => (relay.store_capacity, relay.store_ttl_ms),
            Role::Client => return,
        };
        if capacity == 0 || !frame.typ.is_storable() {
            return;
        }
        if !frame.dst.is_unicast() || frame.dst == self.node_id() || frame.is_broadcast() {
            return;
        }
        if !frame.flags.contains(Flags::ENCRYPTED) || frame.body.len() < 5 {
            return;
        }
        if let Some(seen) = self.heard_at.get(&frame.dst) {
            if now_ms.saturating_sub(*seen) < STORE_PEER_REACHABLE_MS {
                return;
            }
        }
        let msg_ref =
            u32::from_be_bytes([frame.body[1], frame.body[2], frame.body[3], frame.body[4]]);
        let envelope = StoredEnvelope {
            msg_id: msg_ref,
            dst: frame.dst,
            src: frame.src,
            frame_type: frame.typ as u8,
            flags: frame.flags.bits(),
            seq: frame.seq,
            body: frame.body.clone(),
            stored_at_ms: now_ms,
            expires_at_ms: now_ms,
        };
        let _ = ttl_ms;
        self.store.push_evicting(envelope, now_ms);
    }

    /// Up to [`MAX_STORE_OFFER_IDS`] ids for `peer`, rotating across envelopes so a backlog larger
    /// than one frame is delivered over successive offers instead of the same prefix forever.
    fn rotated_store_offer_ids(&mut self, peer: NodeId) -> Vec<u32> {
        let ids = self.store.ids_for(peer);
        if ids.is_empty() {
            return ids;
        }
        let start = self.store_offer_cursor.get(&peer).copied().unwrap_or(0) % ids.len();
        let take = MAX_STORE_OFFER_IDS.min(ids.len());
        let mut out = Vec::with_capacity(take);
        for offset in 0..take {
            out.push(ids[(start + offset) % ids.len()]);
        }
        self.store_offer_cursor
            .insert(peer, (start + take) % ids.len());
        out
    }

    fn maybe_offer_store(&mut self, peer: NodeId, now_ms: u64, out: &mut Processed) {
        if !matches!(self.config.role, Role::Relay(_)) {
            return;
        }
        if self.config.caps & crate::services::caps::STORE == 0 {
            return;
        }
        let ids = self.rotated_store_offer_ids(peer);
        if ids.is_empty() {
            return;
        }
        if let Some(last) = self.store_offer_at.get(&peer) {
            if now_ms.saturating_sub(*last) < STORE_OFFER_INTERVAL_MS {
                return;
            }
        }
        let count = self.store.count_for(peer) as u32;
        let offer = StoreOffer { ids, count };
        // StoreOffer bodies are CLEAR-TEXT CBOR (PROTOCOL.md §4.1, §10): a relay that has never
        // heard the addressee's announce has no key material to seal with, and `msg_ref` is
        // already clear in Data/Resource bodies, so nothing new is leaked.
        let body = cbor_bytes(&offer);
        if body.len() > MAX_BODY {
            return;
        }
        let frame = Frame {
            typ: FrameType::StoreOffer,
            flags: Flags::from_bits(Flags::PRIORITY),
            ttl: self.config.default_ttl,
            src: self.node_id(),
            dst: peer,
            seq: self.next_seq(),
            body,
        };
        self.store_offer_at.insert(peer, now_ms);
        let mode = self.reply_mode(peer);
        self.emit_frame(out, frame, mode);
    }

    fn process_store_offer(&mut self, frame: &Frame, out: &mut Processed) {
        let Ok(offer) = cbor_from_bytes::<StoreOffer>(&frame.body) else {
            self.stats.dropped_frames += 1;
            return;
        };
        let offered = offer.ids.clone();
        // Offers carry only clear-text ids, not the sender. Filtering by the global `seen_refs`
        // map would suppress a different sender's envelope that happens to share an id, so ask
        // for every offered id and let the application-level `(src, msg_id)` dedup drop replays.
        let wanted: Vec<u32> = offered.clone();
        out.events.push(Event::StoreOffer {
            from: frame.src,
            ids: offered,
        });
        if wanted.is_empty() {
            return;
        }
        let want = StoreWant { ids: wanted };
        let body = cbor_bytes(&want);
        if body.len() > MAX_BODY {
            return;
        }
        let reply = Frame {
            typ: FrameType::StoreWant,
            flags: Flags::from_bits(Flags::PRIORITY),
            ttl: self.config.default_ttl,
            src: self.node_id(),
            dst: frame.src,
            seq: self.next_seq(),
            body,
        };
        let mode = self.reply_mode(frame.src);
        self.emit_frame(out, reply, mode);
    }

    fn process_store_want(&mut self, frame: &Frame, out: &mut Processed) {
        if !matches!(self.config.role, Role::Relay(_)) {
            return;
        }
        let Ok(want) = cbor_from_bytes::<StoreWant>(&frame.body) else {
            self.stats.dropped_frames += 1;
            return;
        };
        let envelopes = self.store.frames_for(frame.src, &want.ids);
        for envelope in envelopes {
            let Ok(typ) = FrameType::from_u8(envelope.frame_type) else {
                continue;
            };
            let frame = Frame {
                typ,
                flags: Flags::from_bits(envelope.flags),
                ttl: DEFAULT_TTL,
                src: envelope.src,
                dst: envelope.dst,
                seq: envelope.seq,
                body: envelope.body,
            };
            let mode = self.reply_mode(frame.dst);
            self.emit_frame(out, frame, mode);
        }
    }

    /// Answer duplicate `Data` frames addressed to us with `ACK_REQ` without re-decrypting.
    fn maybe_reack_duplicate(&mut self, frame: &Frame, now_ms: u64, out: &mut Processed) {
        if frame.dst != self.node_id()
            || frame.typ != FrameType::Data
            || !frame.flags.contains(Flags::ACK_REQUESTED)
            || frame.body.len() < 5
        {
            return;
        }
        if frame.body[0] & PAYLOAD_IS_ACK != 0 || frame.body[0] & PAYLOAD_IS_MANIFEST != 0 {
            return;
        }
        let msg_ref =
            u32::from_be_bytes([frame.body[1], frame.body[2], frame.body[3], frame.body[4]]);
        if self.seen_msgs.contains_key(&(frame.src, msg_ref)) {
            self.send_delivered_ack(frame.src, msg_ref, now_ms, out);
        }
    }

    // -----------------------------------------------------------------------------------------
    // Resources: receiver side
    // -----------------------------------------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    fn begin_incoming_resource(
        &mut self,
        peer: NodeId,
        channel: Option<NodeId>,
        key: TransferKey,
        manifest: ResourceManifest,
        msg_ref: u32,
        now_ms: u64,
        out: &mut Processed,
    ) {
        let id = (peer, manifest.res_id);
        if msg_ref != manifest.msg_id {
            self.stats.dropped_frames += 1;
            out.events
                .push(Event::Error("resource manifest message mismatch".into()));
            return;
        }
        self.mark_seen_ref(msg_ref, now_ms);
        // A duplicate id is valid only for the byte-for-byte same manifest. Acking a different
        // manifest would acknowledge the old transfer and could complete a restarted sender's new
        // payload without receiving it (resource ids are only 32 bits, so collisions are valid input).
        if let Some(existing) = self.incoming.get(&id) {
            if existing.manifest != manifest || existing.channel != channel {
                self.stats.dropped_frames += 1;
                out.events.push(Event::Error(
                    "mismatched duplicate resource manifest".into(),
                ));
                return;
            }
            tracing::debug!(
                peer = %peer,
                res_id = manifest.res_id,
                msg_id = manifest.msg_id,
                "duplicate resource manifest; re-queuing window ack"
            );
            self.send_window_ack(id, now_ms, out);
            return;
        }
        if let Some((done, previous_channel, previous)) = self.completed.get(&id).cloned() {
            if now_ms.saturating_sub(done) < RESOURCE_KEEP_MS {
                if previous != manifest || previous_channel != channel {
                    self.stats.dropped_frames += 1;
                    out.events.push(Event::Error(
                        "mismatched duplicate resource manifest".into(),
                    ));
                    return;
                }
                self.send_resource_complete_ack(peer, &previous, now_ms, out);
                return;
            }
            self.completed.remove(&id);
        }
        // Even empty plaintext needs the payload flag, nonce prefix and authentication tag.
        if manifest.total_len < (1 + SEAL_OVERHEAD) as u32
            || manifest.total_len > MAX_RESOURCE_BYTES
            || manifest.chunk_bytes == 0
            || manifest.chunk_bytes > MAX_CHUNK_BYTES
            || manifest.chunk_count
                != chunk_count(manifest.total_len, manifest.chunk_bytes).unwrap_or(u16::MAX)
        {
            self.stats.dropped_frames += 1;
            out.events
                .push(Event::Error("invalid resource manifest".into()));
            return;
        }
        // Bound partial-transfer state before allocating a receiver (expiry first, then caps).
        self.prune_incoming(now_ms);
        let active = self.incoming.len();
        let active_bytes: u64 = self
            .incoming
            .values()
            .map(|resource| u64::from(resource.manifest.total_len))
            .sum();
        if active >= MAX_INCOMING_RESOURCES
            || active_bytes.saturating_add(u64::from(manifest.total_len)) > MAX_INCOMING_BYTES
        {
            self.stats.dropped_frames += 1;
            out.events
                .push(Event::Error("incoming resource limit reached".into()));
            return;
        }
        let Ok(receiver) = ResourceReceiver::new(
            manifest.res_id,
            manifest.total_len,
            manifest.chunk_bytes as usize,
        ) else {
            out.events
                .push(Event::Error("resource receiver init failed".into()));
            return;
        };
        let total = receiver.total();
        self.incoming.insert(
            id,
            IncomingResource {
                peer,
                channel,
                manifest: manifest.clone(),
                receiver,
                key,
                dirty: false,
                last_ack_ms: now_ms,
                last_activity_ms: now_ms,
                progress_reported: 0,
                chunks_since_ack: 0,
            },
        );
        out.events.push(Event::ResourceProgress {
            peer,
            res_id: manifest.res_id,
            received: 0,
            total,
        });
        if total == 0 {
            self.complete_incoming_resource(id, now_ms, out);
        }
    }

    fn process_incoming_chunk(&mut self, frame: &Frame, now_ms: u64, out: &mut Processed) {
        let Ok((msg_ref, res_id, index, slice)) = parse_chunk_body(&frame.body) else {
            self.stats.dropped_frames += 1;
            return;
        };
        if slice.len() > MAX_CHUNK_BYTES as usize {
            self.stats.dropped_frames += 1;
            return;
        }
        let id = (frame.src, res_id);
        let frame_channel = (frame.dst != self.node_id()).then_some(frame.dst);
        if !self.incoming.contains_key(&id) {
            // A retransmitted chunk of an already completed resource: repeat the completion ack
            // only when message reference and channel also bind it to that resource.
            if let Some((done, completed_channel, manifest)) = self.completed.get(&id).cloned() {
                if now_ms.saturating_sub(done) < RESOURCE_KEEP_MS {
                    if manifest.msg_id != msg_ref || completed_channel != frame_channel {
                        self.stats.dropped_frames += 1;
                        return;
                    }
                    self.send_resource_complete_ack(frame.src, &manifest, now_ms, out);
                }
            }
            return;
        }
        if self.incoming.get(&id).is_some_and(|resource| {
            resource.manifest.msg_id != msg_ref || resource.channel != frame_channel
        }) {
            self.stats.dropped_frames += 1;
            out.events
                .push(Event::Error("resource chunk message mismatch".into()));
            return;
        }
        if self.peer_identity(frame.src).is_none() {
            self.request_identity(frame.src, now_ms, out);
        }
        self.mark_seen_ref(msg_ref, now_ms);
        let outcome = {
            let resource = self.incoming.get_mut(&id).expect("checked above");
            let expected_before = resource.receiver.ack_window().0;
            match resource.receiver.insert_chunk(index, slice) {
                Ok(true) => {
                    resource.dirty = true;
                    resource.last_activity_ms = now_ms;
                    resource.chunks_since_ack += 1;
                    let complete = resource.receiver.is_complete();
                    let hole = index > expected_before;
                    let ack_now =
                        !complete && (hole || resource.chunks_since_ack >= RESOURCE_ACK_EVERY);
                    ChunkOutcome::Inserted { complete, ack_now }
                }
                Ok(false) => ChunkOutcome::Duplicate,
                Err(_) => ChunkOutcome::Rejected,
            }
        };
        match outcome {
            ChunkOutcome::Inserted { complete: true, .. } => {
                self.send_window_ack(id, now_ms, out);
                self.complete_incoming_resource(id, now_ms, out);
            }
            ChunkOutcome::Inserted { ack_now: true, .. } => {
                self.send_window_ack(id, now_ms, out);
            }
            ChunkOutcome::Inserted { .. } => {}
            ChunkOutcome::Duplicate => {
                // The sender is retransmitting, so our last ack was likely lost.
                self.send_window_ack(id, now_ms, out);
            }
            ChunkOutcome::Rejected => {
                self.stats.dropped_frames += 1;
            }
        }
    }

    fn send_window_ack(&mut self, id: ResourceKey, now_ms: u64, out: &mut Processed) {
        let snapshot = {
            let Some(resource) = self.incoming.get_mut(&id) else {
                return;
            };
            let (next_expected, bitmap) = resource.receiver.ack_window();
            let received = resource.receiver.received();
            let total = resource.receiver.total();
            resource.dirty = false;
            resource.last_ack_ms = now_ms;
            resource.chunks_since_ack = 0;
            let progress = if received != resource.progress_reported {
                resource.progress_reported = received;
                Some((received, total))
            } else {
                None
            };
            AckSnapshot {
                peer: resource.peer,
                res_id: resource.manifest.res_id,
                msg_id: resource.manifest.msg_id,
                progress,
                ack: Ack {
                    kind: AckKind::ResourceWindow,
                    msg_id: resource.manifest.msg_id,
                    res_id: Some(resource.manifest.res_id),
                    next_expected: Some(next_expected),
                    bitmap: Some(bitmap),
                    timestamp_ms: now_ms,
                },
            }
        };
        if let Some((received, total)) = snapshot.progress {
            out.events.push(Event::ResourceProgress {
                peer: snapshot.peer,
                res_id: snapshot.res_id,
                received,
                total,
            });
        }
        tracing::debug!(
            peer = %snapshot.peer,
            res_id = snapshot.res_id,
            next_expected = snapshot.ack.next_expected,
            bitmap = snapshot
                .ack
                .bitmap
                .map(|bitmap| format!("{bitmap:#010x}"))
                .unwrap_or_default(),
            "window ack queued"
        );
        let _ = snapshot.msg_id;
        self.queue_ack(snapshot.peer, snapshot.ack, now_ms, out);
    }

    fn send_resource_complete_ack(
        &mut self,
        peer: NodeId,
        manifest: &ResourceManifest,
        now_ms: u64,
        out: &mut Processed,
    ) {
        let ack = Ack {
            kind: AckKind::ResourceComplete,
            msg_id: manifest.msg_id,
            res_id: Some(manifest.res_id),
            next_expected: None,
            bitmap: None,
            timestamp_ms: now_ms,
        };
        self.queue_ack(peer, ack, now_ms, out);
    }

    fn complete_incoming_resource(&mut self, id: ResourceKey, now_ms: u64, out: &mut Processed) {
        let Some(resource) = self.incoming.remove(&id) else {
            return;
        };
        let IncomingResource {
            peer,
            channel,
            manifest,
            receiver,
            key,
            ..
        } = resource;
        let Ok(blob) = receiver.into_blob() else {
            out.events
                .push(Event::Error("resource reassembly failed".into()));
            return;
        };
        let digest: [u8; 32] = Sha256::digest(&blob).into();
        if digest != manifest.sha256 {
            self.stats.dropped_frames += 1;
            out.events
                .push(Event::Error("resource sha256 mismatch".into()));
            return;
        }
        let aad = resource_aad(
            manifest.res_id,
            manifest.msg_id,
            manifest.total_len,
            manifest.chunk_bytes,
        );
        // The sealed blob starts with payload_flags(1) = 0; the AEAD ciphertext follows it.
        let sealed = &blob[1..];
        let data = match &key {
            TransferKey::Peer(ident) => self.identity.open(ident, &aad, sealed),
            TransferKey::Channel {
                key: channel_key, ..
            } => channel_key.open(&aad, sealed),
        };
        let data = match data {
            Ok(data) => data,
            Err(_) => {
                self.stats.dropped_frames += 1;
                out.events
                    .push(Event::Error("resource decrypt failed".into()));
                return;
            }
        };
        self.completed
            .insert(id, (now_ms, channel, manifest.clone()));
        self.send_resource_complete_ack(peer, &manifest, now_ms, out);
        out.events.push(Event::ResourceReceived {
            peer,
            channel,
            manifest: manifest.clone(),
            data: data.clone(),
        });
        // Long text and channel history carry a CBOR application envelope as their plaintext:
        // surface it as a normal message so clients do not have to decode resources themselves.
        if manifest.kind == ResourceKind::LongText {
            self.surface_long_text(peer, channel, &manifest, &data, now_ms, out);
        }
    }

    fn surface_long_text(
        &mut self,
        peer: NodeId,
        channel: Option<NodeId>,
        manifest: &ResourceManifest,
        data: &[u8],
        now_ms: u64,
        out: &mut Processed,
    ) {
        match channel {
            None => {
                let Ok(message) = cbor_from_bytes::<AppMessage>(data) else {
                    return;
                };
                if message.id != manifest.msg_id {
                    return;
                }
                if self.mark_seen_msg(peer, message.id, now_ms) {
                    out.events.push(Event::Message(ReceivedMessage {
                        from: peer,
                        message: message.clone(),
                        link: LinkInfo::default(),
                        via_store: false,
                    }));
                    if let Some(position) = &message.position {
                        out.events.push(Event::Position {
                            from: peer,
                            channel: None,
                            position: position.clone(),
                        });
                    }
                    if let Some(telemetry) = &message.telemetry {
                        out.events.push(Event::Telemetry {
                            from: peer,
                            telemetry: telemetry.clone(),
                        });
                    }
                }
            }
            Some(channel_id) => {
                let Ok(group) = cbor_from_bytes::<crate::services::GroupMessage>(data) else {
                    return;
                };
                if group.sender != peer || group.message.id != manifest.msg_id {
                    return;
                }
                let Some(signer) = self.peer_identity(group.sender) else {
                    // The channel key authenticated the resource but not who wrote the embedded
                    // group message. Ask the sender to announce and keep the decoded payload so the
                    // message can still be surfaced once the identity arrives; dropping it here
                    // would lose a completed long text merely because the announce was missed.
                    self.request_identity(peer, now_ms, out);
                    self.defer_channel_group(peer, channel_id, manifest, data, now_ms);
                    return;
                };
                let payload = group_signature_payload(&group.sender, &channel_id, &group.message);
                let Ok(signature) = <[u8; 64]>::try_from(group.signature.as_slice()) else {
                    return;
                };
                if signer.verify(&payload, &signature).is_err() {
                    out.events
                        .push(Event::Error("long-text group signature invalid".into()));
                    return;
                }
                if self.mark_seen_msg(group.sender, group.message.id, now_ms) {
                    out.events.push(Event::GroupMessage(ReceivedGroupMessage {
                        channel: channel_id,
                        sender: group.sender,
                        message: group.message.clone(),
                        link: LinkInfo::default(),
                    }));
                    if let Some(position) = &group.message.position {
                        out.events.push(Event::Position {
                            from: group.sender,
                            channel: Some(channel_id),
                            position: position.clone(),
                        });
                    }
                }
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Resources: sender side timers
    // -----------------------------------------------------------------------------------------

    fn tick_outgoing_resources(&mut self, now_ms: u64, out: &mut Processed) {
        // A companion radio (BLE/USB) has a shallow FIFO and its failed-media storm was starving
        // channel text. Cap/back off much sooner there; non-companion links keep the patient
        // best-effort budget. Text itself has no ARQ, so it must win the airtime contention.
        let (retry_cap, retry_budget_ms, max_retry_backoff_ms) = if self.config.companion_attached {
            (
                self.config
                    .companion_resource_retry_cap
                    .clamp(1, RESOURCE_MAX_RETRIES),
                COMPANION_RESOURCE_RETRY_BUDGET_MS,
                COMPANION_RESOURCE_MAX_RETRY_BACKOFF_MS,
            )
        } else {
            (
                RESOURCE_MAX_RETRIES,
                RESOURCE_RETRY_BUDGET_MS,
                RESOURCE_MAX_RETRY_BACKOFF_MS,
            )
        };
        let ids: Vec<u32> = self.outgoing.keys().copied().collect();
        for res_id in ids {
            let Some(snapshot) = self.outgoing_snapshot(res_id, now_ms) else {
                continue;
            };
            if now_ms.saturating_sub(snapshot.started_ms) > RESOURCE_TRANSFER_TIMEOUT_MS {
                self.outgoing.remove(&res_id);
                out.events.push(Event::Error(format!(
                    "resource {res_id} timed out after {} retries",
                    RESOURCE_MAX_RETRIES
                )));
                continue;
            }
            // Paced emission: release at most `RESOURCE_TX_BATCH` never-sent chunks per tick. The
            // bridge ticks at 1 Hz, so a duty-cycle-paced companion TX path is not flooded by the
            // whole window in one burst (the live photo failure).
            let (unsent, repair_first) = match self.outgoing.get_mut(&res_id) {
                Some(resource) => {
                    if now_ms.saturating_sub(resource.paced_ms) < self.resource_pace_interval_ms {
                        (Vec::new(), false)
                    } else if resource.ack_seen
                        && resource.sender.acked_count() == 0
                        && resource.sender.next_unsent > 0
                    {
                        // The peer acknowledged the manifest but has no payload chunks (the initial
                        // paced batch was lost). Retransmit that first batch before newer chunks;
                        // this is the manifest-only-ACK recovery path seen on phone→PC media.
                        let mut repair = resource.sender.pending_window();
                        repair.truncate(usize::from(RESOURCE_TX_BATCH).max(1));
                        (repair, true)
                    } else {
                        (
                            resource.sender.take_unsent(RESOURCE_TX_BATCH as usize),
                            false,
                        )
                    }
                }
                None => continue,
            };
            self.emit_resource_chunks(res_id, &unsent, out);
            if !unsent.is_empty() {
                // We are still streaming never-sent chunks: push the retransmission deadline out
                // so the RTO does not fire while the paced link is still delivering this batch.
                if let Some(resource) = self.outgoing.get_mut(&res_id) {
                    resource.paced_ms = now_ms;
                    resource.sender.deadline_ms = now_ms.saturating_add(RESOURCE_RTO_MS);
                    tracing::debug!(
                        res_id,
                        released = unsent.len(),
                        repair_first,
                        ack_seen = resource.ack_seen,
                        next_unsent = resource.sender.next_unsent,
                        total = resource.sender.total_chunks,
                        "paced resource batch released"
                    );
                }
                continue;
            }

            if now_ms < snapshot.deadline_ms {
                continue;
            }
            // Duty-aware retries: a companion radio FIFO holds one paced batch, so an RTO that
            // fires between paced boundaries must wait for the next boundary instead of emitting
            // a burst (this is what dropped the final tail chunks on hardware and stalled 32/34).
            if now_ms.saturating_sub(snapshot.paced_ms) < self.resource_pace_interval_ms {
                if let Some(resource) = self.outgoing.get_mut(&res_id) {
                    resource.sender.deadline_ms = snapshot
                        .paced_ms
                        .saturating_add(self.resource_pace_interval_ms);
                    tracing::debug!(
                        res_id,
                        acked = resource.sender.acked_count(),
                        total = resource.sender.total_chunks,
                        pending = snapshot.pending.len(),
                        paced_ms = snapshot.paced_ms,
                        deferred_deadline_ms = resource.sender.deadline_ms,
                        "resource retry deferred to the paced boundary"
                    );
                }
                continue;
            }
            // RTO: repair the manifest only when the receiver may not have the resource (no
            // acknowledged progress yet) or periodically to recover a restarted receiver state.
            // Once progress is being acknowledged, a retry is just one paced batch of missing
            // chunks - adding the manifest would push the burst past the radio FIFO again.
            let repair_manifest = snapshot.acked_count == 0 || snapshot.retries % 4 == 1;
            let manifest_frame = if repair_manifest {
                match &snapshot.key {
                    TransferKey::Peer(peer) => self.seal_frame(
                        FrameType::Data,
                        peer.node_id,
                        Flags::ENCRYPTED,
                        PAYLOAD_IS_MANIFEST,
                        snapshot.msg_id,
                        &snapshot.manifest_plaintext,
                        peer,
                        snapshot.include_identity,
                    ),
                    TransferKey::Channel { id, key } => self.seal_frame_channel(
                        FrameType::Data,
                        *id,
                        Flags::ENCRYPTED,
                        PAYLOAD_IS_MANIFEST,
                        snapshot.msg_id,
                        &snapshot.manifest_plaintext,
                        key,
                    ),
                }
                .ok()
            } else {
                None
            };
            let retry_ok = match self.outgoing.get_mut(&res_id) {
                Some(resource) => resource
                    .sender
                    .schedule_retry_with_cap(
                        now_ms,
                        RESOURCE_RTO_MS,
                        retry_budget_ms,
                        max_retry_backoff_ms,
                        retry_cap,
                    )
                    .is_some(),
                None => false,
            };
            if !retry_ok {
                self.outgoing.remove(&res_id);
                out.events.push(Event::Error(format!(
                    "resource {res_id} failed after {retry_cap} retries without acknowledged progress"
                )));
                continue;
            }
            if let Some(frame) = manifest_frame {
                self.emit_frame(out, frame, self.send_mode_for(snapshot.target));
            }
            // One paced batch per retry, never the whole pending window: the radio transmits this
            // in one FIFO-sized burst and later paced retries repair the remaining chunks. Prefer
            // never-sent chunks (the tail) over resending already-delivered duplicates, otherwise a
            // small resource can wait for an ack round-trip before its final chunk is first sent.
            let batch = usize::from(RESOURCE_TX_BATCH).max(1);
            let mut pending = match self.outgoing.get_mut(&res_id) {
                Some(resource) => resource.sender.take_unsent(batch),
                None => Vec::new(),
            };
            if pending.len() < batch && !snapshot.pending.is_empty() {
                // Rotate the repair window across retries (retry 0 starts at chunk 0, retry 1 at
                // `batch`, ...). Always resending the first `batch` pending chunks can starve a
                // later lost chunk forever when acks lag behind retries (the 32/34 tail case).
                let window = snapshot.pending;
                let start = (usize::from(snapshot.retries).wrapping_mul(batch)) % window.len();
                for offset in 0..window.len() {
                    if pending.len() >= batch {
                        break;
                    }
                    let index = window[(start + offset) % window.len()];
                    if !pending.contains(&index) {
                        pending.push(index);
                    }
                }
            }
            if !pending.is_empty() {
                self.emit_resource_chunks(res_id, &pending, out);
                if let Some(resource) = self.outgoing.get_mut(&res_id) {
                    resource.paced_ms = now_ms;
                    resource.sender.deadline_ms =
                        now_ms.saturating_add(self.resource_pace_interval_ms.max(RESOURCE_RTO_MS));
                    tracing::debug!(
                        res_id,
                        retried = pending.len(),
                        acked = resource.sender.acked_count(),
                        total = resource.sender.total_chunks,
                        retries = resource.sender.retries,
                        manifest = repair_manifest,
                        next_deadline_ms = resource.sender.deadline_ms,
                        "paced resource retry released"
                    );
                }
            }
        }
    }

    fn outgoing_snapshot(&self, res_id: u32, _now_ms: u64) -> Option<OutgoingSnapshot> {
        let resource = self.outgoing.get(&res_id)?;
        let include_identity = match &resource.key {
            TransferKey::Peer(peer) => !self.peer_knows_us.contains(&peer.node_id),
            TransferKey::Channel { .. } => false,
        };
        Some(OutgoingSnapshot {
            msg_id: resource.msg_id,
            target: resource.target,
            key: resource.key.clone(),
            manifest_plaintext: resource.manifest_plaintext.clone(),
            pending: resource.sender.pending_window(),
            include_identity,
            started_ms: resource.started_ms,
            deadline_ms: resource.sender.deadline_ms,
            paced_ms: resource.paced_ms,
            acked_count: resource.sender.acked_count(),
            retries: resource.sender.retries,
        })
    }

    /// Drop partial incoming transfers that stopped making progress.
    fn prune_incoming(&mut self, now_ms: u64) {
        let idle = INCOMING_RESOURCE_IDLE_MS;
        self.incoming
            .retain(|_, resource| now_ms.saturating_sub(resource.last_activity_ms) < idle);
    }

    fn tick_incoming_resources(&mut self, now_ms: u64, out: &mut Processed) {
        let ids: Vec<ResourceKey> = self
            .incoming
            .iter()
            .filter(|(_, resource)| {
                resource.dirty
                    && now_ms.saturating_sub(resource.last_activity_ms) >= RESOURCE_ACK_DELAY_MS
            })
            .map(|(id, _)| *id)
            .collect();
        for id in ids {
            self.send_window_ack(id, now_ms, out);
        }
    }

    fn tick_pending_messages(&mut self, now_ms: u64, out: &mut Processed) {
        let due: Vec<MessageKey> = self
            .pending_msgs
            .iter()
            .filter(|(_, pending)| now_ms.saturating_sub(pending.last_tx_ms) >= ACK_TIMEOUT_MS)
            .map(|(key, _)| *key)
            .collect();
        for (src, msg_id) in due {
            let key = (src, msg_id);
            let Some((peer, plaintext, include_identity, attempts)) =
                self.pending_msgs.get(&key).map(|pending| {
                    (
                        pending.peer,
                        pending.plaintext.clone(),
                        pending.include_identity,
                        pending.attempts,
                    )
                })
            else {
                continue;
            };
            if attempts >= MAX_MSG_RETRIES {
                self.pending_msgs.remove(&key);
                out.events.push(Event::Error(format!(
                    "message {msg_id} unacked after {MAX_MSG_RETRIES} retries"
                )));
                continue;
            }
            if let Some(pending) = self.pending_msgs.get_mut(&key) {
                pending.attempts += 1;
                pending.last_tx_ms = now_ms;
            }
            match self.seal_frame(
                FrameType::Data,
                peer.node_id,
                Flags::ENCRYPTED | Flags::ACK_REQUESTED,
                0,
                msg_id,
                &plaintext,
                &peer,
                include_identity,
            ) {
                Ok(frame) => self.emit_frame(out, frame, SendMode::Direct(peer.node_id)),
                Err(_) => {
                    self.pending_msgs.remove(&key);
                }
            }
        }
    }

    // -----------------------------------------------------------------------------------------
    // Pruning
    // -----------------------------------------------------------------------------------------

    fn prune_peers(&mut self, now_ms: u64) {
        let me = self.node_id();
        self.heard_at
            .retain(|id, seen| now_ms.saturating_sub(*seen) < PEER_EXPIRY_MS && *id != me);
        let contact_ids: HashSet<NodeId> = self.contacts.keys().copied().collect();
        self.peers.retain(|id, peer| {
            contact_ids.contains(id)
                || peer.info.is_contact
                || now_ms.saturating_sub(peer.info.last_seen_ms) < PEER_EXPIRY_MS
        });
        self.store_offer_cursor
            .retain(|id, _| self.peers.contains_key(id) || self.contacts.contains_key(id));
    }

    fn prune_seen(&mut self, now_ms: u64) {
        self.seen_msgs
            .retain(|_, seen| now_ms.saturating_sub(*seen) < SEEN_MSG_TTL_MS);
        self.seen_refs
            .retain(|_, seen| now_ms.saturating_sub(*seen) < SEEN_MSG_TTL_MS);
        self.completed
            .retain(|_, (done, _, _)| now_ms.saturating_sub(*done) < RESOURCE_KEEP_MS);
        self.pending_channel_texts.retain(|_, text| {
            now_ms.saturating_sub(text.received_ms) < PENDING_CHANNEL_TEXT_TTL_MS
        });
        self.ack_sent_at
            .retain(|_, at| now_ms.saturating_sub(*at) < SEEN_MSG_TTL_MS);
        self.ack_recipients
            .retain(|_, (_, at)| now_ms.saturating_sub(*at) < SEEN_MSG_TTL_MS);
        self.trim_ack_recipients();
        self.identity_probes.retain(|_, probe| {
            now_ms.saturating_sub(probe.last_sent_ms) < IDENTITY_PROBE_INTERVAL_MS
        });
        if self.identity_probes.len() > SEEN_MSG_CAPACITY {
            let excess = self.identity_probes.len() - SEEN_MSG_CAPACITY;
            let mut oldest: Vec<(u64, NodeId)> = self
                .identity_probes
                .iter()
                .map(|(node, probe)| (probe.last_sent_ms, *node))
                .collect();
            oldest.sort_unstable_by_key(|(sent, _)| *sent);
            for (_, node) in oldest.into_iter().take(excess) {
                self.identity_probes.remove(&node);
            }
        }
        self.relay_hold_until
            .retain(|_, hold| hold.until_ms > now_ms);
        if self.relay_hold_until.len() > MAX_RELAY_HOLD_SENDERS {
            let excess = self.relay_hold_until.len() - MAX_RELAY_HOLD_SENDERS;
            let mut oldest: Vec<(u64, NodeId)> = self
                .relay_hold_until
                .iter()
                .map(|(node, hold)| (hold.until_ms, *node))
                .collect();
            oldest.sort_unstable_by_key(|(until, _)| *until);
            for (_, node) in oldest.into_iter().take(excess) {
                self.relay_hold_until.remove(&node);
            }
        }
        self.pending_channel_groups
            .retain(|_, group| now_ms.saturating_sub(group.completed_ms) < RESOURCE_KEEP_MS);
        self.store_offer_at
            .retain(|_, at| now_ms.saturating_sub(*at) < STORE_OFFER_INTERVAL_MS.saturating_mul(4));
        if self.seen_msgs.len() > SEEN_MSG_CAPACITY {
            trim_times(&mut self.seen_msgs, SEEN_MSG_CAPACITY);
        }
        if self.seen_refs.len() > SEEN_MSG_CAPACITY {
            trim_times(&mut self.seen_refs, SEEN_MSG_CAPACITY);
        }
    }
}

#[derive(Clone, Debug)]
enum ChunkOutcome {
    Inserted { complete: bool, ack_now: bool },
    Duplicate,
    Rejected,
}

#[derive(Clone, Debug)]
struct AckSnapshot {
    peer: NodeId,
    res_id: u32,
    msg_id: u32,
    progress: Option<(u16, u16)>,
    ack: Ack,
}

/// A sealed `Data` frame whose plaintext is a `ResourceManifest`, seen without keys: the
/// payload flag sits in the first body byte (PROTOCOL.md §5, §10).
fn is_sealed_manifest(frame: &Frame) -> bool {
    frame.typ == FrameType::Data
        && frame.flags.contains(Flags::ENCRYPTED)
        && frame
            .body
            .first()
            .is_some_and(|flags| flags & PAYLOAD_IS_MANIFEST != 0)
}

/// Keep at most `capacity` entries in a timestamp map by dropping the oldest.
fn trim_times<K: core::hash::Hash + Eq + Copy>(map: &mut HashMap<K, u64>, capacity: usize) {
    if map.len() <= capacity {
        return;
    }
    let mut entries: Vec<(u64, K)> = map.iter().map(|(key, value)| (*value, *key)).collect();
    entries.sort_unstable_by_key(|(value, _)| *value);
    let excess = map.len().saturating_sub(capacity);
    for (_, key) in entries.into_iter().take(excess) {
        map.remove(&key);
    }
}

/// Convenience: construct an engine with an identity derived from a seed.
pub fn engine_from_seed(seed: &[u8; 32], config: EngineConfig) -> Engine {
    Engine::new(Identity::from_seed(seed), config)
}

/// Convenience: build a `StoreWant` helper (used by the engine and tests).
pub fn store_want(ids: Vec<u32>) -> StoreWant {
    StoreWant { ids }
}

/// Compute the expected acknowledgement bitmap for a set of received chunk indices
/// (test/vector helper).
pub fn expected_ack_bitmap(total_chunks: u16, next_expected: u16, received: &[u16]) -> u32 {
    ack_bitmap(total_chunks, next_expected, |index| {
        received.contains(&index)
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Identity;

    fn engine(seed: u8) -> Engine {
        engine_from_seed(&[seed; 32], EngineConfig::client(format!("node-{seed}")))
    }

    #[test]
    fn sealed_body_layout_offsets() {
        let ident = Identity::from_seed(&[5u8; 32]).public();
        let body = sealed_body(
            PAYLOAD_IDENTITY_INCLUDED,
            0x0102_0304,
            Some(&ident),
            &[9, 9],
        );
        assert_eq!(body[0], PAYLOAD_IDENTITY_INCLUDED);
        assert_eq!(&body[1..5], &0x0102_0304u32.to_be_bytes());
        assert_eq!(&body[5..77], &ident.to_bytes());
        assert_eq!(&body[77..], &[9, 9]);
        let (flags, msg_ref, hint, sealed) = parse_sealed_body(&body).unwrap();
        assert_eq!(flags, PAYLOAD_IDENTITY_INCLUDED);
        assert_eq!(msg_ref, 0x0102_0304);
        assert_eq!(hint, Some(ident));
        assert_eq!(sealed, &[9, 9]);

        let body = sealed_body(0, 7, None, &[1, 2, 3]);
        assert_eq!(body.len(), 8);
        let (flags, msg_ref, hint, sealed) = parse_sealed_body(&body).unwrap();
        assert_eq!((flags, msg_ref, hint), (0, 7, None));
        assert_eq!(sealed, &[1, 2, 3]);

        assert!(parse_sealed_body(&[]).is_err());
        assert!(parse_sealed_body(&[0x08, 0, 0, 0, 0]).is_err());
        assert!(parse_sealed_body(&[PAYLOAD_IDENTITY_INCLUDED, 0, 0, 0, 0]).is_err());
    }

    #[test]
    fn chunk_body_roundtrip() {
        let body = chunk_body(0xAA, 0xBB, 3, &[1, 2, 3, 4]);
        assert_eq!(body.len(), 15);
        let (msg_ref, res_id, index, slice) = parse_chunk_body(&body).unwrap();
        assert_eq!((msg_ref, res_id, index), (0xAA, 0xBB, 3));
        assert_eq!(slice, &[1, 2, 3, 4]);
        assert!(parse_chunk_body(&[0u8; 3]).is_err());
        let mut bad = body.clone();
        bad[0] = 1;
        assert!(parse_chunk_body(&bad).is_err());
    }

    #[test]
    fn empty_resource_manifest_is_rejected_without_panicking() {
        let sender = Identity::from_seed(&[10u8; 32]);
        let mut recipient = engine(11);
        recipient.add_contact(sender.public(), None);
        let manifest = ResourceManifest {
            res_id: 7,
            msg_id: 9,
            kind: ResourceKind::Attachment,
            mime: "application/octet-stream".into(),
            total_len: 0,
            chunk_bytes: DEFAULT_CHUNK_BYTES,
            chunk_count: 0,
            sha256: Sha256::digest([]).into(),
        };
        let mut frame = Frame {
            typ: FrameType::Data,
            flags: Flags::from_bits(Flags::ENCRYPTED),
            ttl: DEFAULT_TTL,
            src: sender.node_id(),
            dst: recipient.node_id(),
            seq: 1,
            body: Vec::new(),
        };
        let sealed = sender
            .seal(
                &recipient.public_identity(),
                &frame.aad(),
                &cbor_bytes(&manifest),
            )
            .unwrap();
        frame.body = sealed_body(PAYLOAD_IS_MANIFEST, manifest.msg_id, None, &sealed);

        let processed = recipient.on_frame(frame, None, 0);

        assert_eq!(recipient.stats().dropped_frames, 1);
        assert!(processed.events.iter().any(|event| {
            matches!(event, Event::Error(message) if message == "invalid resource manifest")
        }));
    }

    #[test]
    fn aad_ignores_ttl_but_not_dst() {
        let mut frame = Frame {
            typ: FrameType::Data,
            flags: Flags::from_bits(Flags::ENCRYPTED),
            ttl: 5,
            src: NodeId([1; 8]),
            dst: NodeId([2; 8]),
            seq: 9,
            body: vec![1],
        };
        let aad = frame.aad();
        frame.ttl = 3;
        assert_eq!(frame.aad(), aad);
        frame.dst = NodeId([3; 8]);
        assert_ne!(frame.aad(), aad);
    }

    #[test]
    fn originate_rate_limit() {
        let mut e = engine(1);
        let mut emitted = 0;
        for _ in 0..MAX_ORIGINATE_PER_MIN + 5 {
            if e.can_originate(0) {
                emitted += 1;
            }
        }
        assert_eq!(emitted, MAX_ORIGINATE_PER_MIN as usize);
        assert!(e.can_originate(60_000));
    }

    #[test]
    fn announce_is_binary_and_relays_are_deduped() {
        let mut a = engine(1);
        let out = a.announce(0).unwrap();
        assert_eq!(out.outbound.len(), 1);
        let frame = out.outbound[0].frame.clone();
        assert_eq!(frame.typ, FrameType::Announce);
        assert_eq!(frame.ttl, ANNOUNCE_TTL);
        assert!(frame.dst.is_broadcast());
        let (decoded, _sig) = Announce::decode_signed(&frame.body).unwrap();
        assert_eq!(decoded.ident, a.public_identity());

        let mut b = engine(2);
        let processed = b.on_frame(frame.clone(), None, 10);
        assert!(
            matches!(processed.events[0], Event::NodeSeen(ref info) if info.node_id == a.node_id())
        );
        assert_eq!(b.stats().known_nodes, 1);
        // A relayed copy of the same announce is suppressed by dedup.
        let relayed = frame.relay_copy().unwrap();
        let duplicate = b.on_frame(relayed, None, 20);
        assert!(duplicate.events.is_empty());
        assert_eq!(b.stats().dedup_hits, 1);
    }

    #[test]
    fn export_import_roundtrip() {
        let mut a = engine(7);
        let contact = Identity::from_seed(&[8u8; 32]).public();
        a.add_contact(contact, Some("Bob".into()));
        let channel = a.add_channel("family", &[3u8; 32]);
        a.announce(123).unwrap();
        let snapshot = a.export_state();
        assert_eq!(snapshot.contacts.len(), 1);
        assert_eq!(snapshot.channels.len(), 1);
        assert_eq!(snapshot.last_seq, a.seq);

        let mut b = engine_from_seed(&[7u8; 32], EngineConfig::client("node-7"));
        b.import_state(snapshot);
        assert!(b.node_info(contact.node_id).unwrap().is_contact);
        assert_eq!(b.channels(), vec![(channel, "family".to_string())]);
        assert_eq!(b.seq, a.seq);
    }

    #[test]
    fn engine_config_carries_the_regulatory_override() {
        let region = crate::util::region("EU868").expect("EU868");
        let mut config = EngineConfig::client("node");
        assert_eq!(config.effective_duty_pct(region), Some(10));
        assert!(!config.regulatory.is_active());
        config.regulatory = crate::regulatory::RegulatoryOverride {
            enabled: true,
            acknowledged: true,
            duty_cycle_pct: Some(100),
            ..Default::default()
        };
        assert_eq!(config.effective_duty_pct(region), Some(100));
        // An engine built from that config keeps the override (no wire effect).
        let engine = Engine::new(Identity::from_seed(&[1u8; 32]), config);
        assert_eq!(engine.config().effective_duty_pct(region), Some(100));
        assert!(engine.config().regulatory.is_active());
    }

    #[test]
    fn channel_text_is_repeated_and_receiver_dedups() {
        let mut config = EngineConfig::client("node-201");
        config.channel_text_repeats = 3;
        config.channel_text_spacing_ms = 100;
        config.channel_text_jitter_ms = 0;
        let mut sender = engine_from_seed(&[201u8; 32], config);
        let mut receiver = engine(202);
        receiver.add_contact(sender.public_identity(), Some("sender".into()));
        let channel = sender.add_channel("Public Mesh", &[42u8; 32]);
        receiver.add_channel("Public Mesh", &[42u8; 32]);

        let sent = sender
            .send_text(Target::Channel(channel), "hello mesh", 0)
            .expect("send channel text");
        assert_eq!(sent.outbound.len(), 1, "first copy is immediate");
        let first = sent.outbound[0].frame.clone();
        let frame_airtime = crate::util::lora_airtime_ms(
            &crate::util::MEDIUM_FAST,
            crate::wire::HEADER_LEN + first.body.len(),
        ) as u64;
        let mut receive = |frame: Frame| -> usize {
            receiver
                .on_frame(frame, None, 0)
                .events
                .iter()
                .filter(|event| matches!(event, Event::GroupMessage(_)))
                .count()
        };
        let mut group_events = receive(first.clone());
        assert_eq!(group_events, 1);

        let channel_frames = |processed: &Processed| {
            processed
                .outbound
                .iter()
                .filter(|out| out.frame.typ == FrameType::Data && out.frame.dst == channel)
                .count()
        };
        let second = sender.tick(100);
        assert_eq!(
            channel_frames(&second),
            1,
            "second copy due at 100 ms (the first tick also emits the startup announce)"
        );
        let announce_airtime = second
            .outbound
            .iter()
            .find(|out| out.frame.typ == FrameType::Announce)
            .map(|out| {
                crate::util::lora_airtime_ms(
                    &crate::util::MEDIUM_FAST,
                    crate::wire::HEADER_LEN + out.frame.body.len(),
                ) as u64
            })
            .unwrap_or(0);
        let second_frame = second
            .outbound
            .iter()
            .find(|out| out.frame.typ == FrameType::Data && out.frame.dst == channel)
            .expect("second channel copy")
            .frame
            .clone();
        assert_eq!(second_frame.seq, first.seq, "same frame/seq");
        assert_eq!(second_frame.body, first.body);
        group_events += receive(second_frame);

        let third = sender.tick(200);
        assert_eq!(channel_frames(&third), 1, "third copy due at 200 ms");
        let third_frame = third
            .outbound
            .iter()
            .find(|out| out.frame.typ == FrameType::Data && out.frame.dst == channel)
            .expect("third channel copy")
            .frame
            .clone();
        assert_eq!(third_frame.seq, first.seq);
        group_events += receive(third_frame);

        assert_eq!(
            group_events, 1,
            "receiver dedups the repeated (src, seq) frames"
        );
        assert_eq!(receiver.stats().dedup_hits, 2);
        assert_eq!(
            sender.stats().tx_frames,
            4,
            "3 text copies + startup announce"
        );
        assert_eq!(
            sender.stats().airtime_tx_ms,
            frame_airtime * 3 + announce_airtime
        );
        assert_eq!(channel_frames(&sender.tick(10_000)), 0, "no extra copies");
    }

    /// A channel long text from `sender`, as the frames a radio puts on air back-to-back:
    /// the sealed manifest followed by its first chunk batch.
    fn resource_burst(seed: u8) -> (Engine, NodeId, Vec<Frame>) {
        let mut sender = engine(seed);
        let channel = sender.add_channel("Public Mesh", &[93u8; 32]);
        let sent = sender
            .send_text(Target::Channel(channel), &"long channel text ".repeat(5), 0)
            .expect("send long channel text");
        let frames: Vec<Frame> = sent.outbound.into_iter().map(|out| out.frame).collect();
        assert_eq!(frames.len(), 3, "manifest + two chunks");
        assert!(is_sealed_manifest(&frames[0]));
        assert!(!is_sealed_manifest(&frames[1]));
        (sender, channel, frames)
    }

    /// The relay copies of `sender`'s frames in `processed` (a node's own announce is not one).
    fn relays_of(sender: NodeId, processed: &Processed) -> Vec<Frame> {
        processed
            .outbound
            .iter()
            .filter(|out| out.frame.src == sender)
            .map(|out| out.frame.clone())
            .collect()
    }

    #[test]
    fn relay_copies_of_a_resource_burst_are_held_until_the_burst_has_passed() {
        // F15/F20: a sender's manifest and chunks follow each other back-to-back on air. A relay
        // that rebroadcast the manifest at once transmits over the sender's next chunks (the
        // receiver then misses them). The copies wait for the burst, unchanged and in order.
        let (sender, _channel, frames) = resource_burst(241);
        let src = sender.node_id();
        let mut relay = engine(242);
        assert!(relay.channels.is_empty(), "the relay is not in the channel");
        for (index, frame) in frames.iter().enumerate() {
            let processed = relay.on_frame(frame.clone(), None, index as u64 * 700);
            assert!(
                relays_of(src, &processed).is_empty(),
                "frame {index}: no relay copy while the burst is on air"
            );
        }
        assert_eq!(relay.held_relays.len(), 3);
        assert_eq!(relay.stats().forwarded_frames, 0);
        // The last frame arrived at 1400 ms; its hold lapses at 1400 + RELAY_HOLD_MS.
        let lapse = 1_400 + RELAY_HOLD_MS;
        assert!(relays_of(src, &relay.tick(lapse - 1)).is_empty());
        let copies = relays_of(src, &relay.tick(lapse));
        assert_eq!(copies.len(), 3, "every held copy is released");
        for (copy, original) in copies.iter().zip(frames.iter()) {
            assert_eq!(copy.ttl, original.ttl - 1, "a relay decrements the TTL");
            assert_eq!(copy.seq, original.seq);
            assert_eq!(copy.dst, original.dst);
            assert_eq!(copy.flags, original.flags);
            assert_eq!(copy.body, original.body, "body and flags are untouched");
        }
        assert!(relay.held_relays.is_empty());
        assert_eq!(relay.stats().forwarded_frames, 3);
        assert!(
            relays_of(src, &relay.tick(10_000)).is_empty(),
            "nothing is released twice"
        );
    }

    #[test]
    fn relay_hold_follows_a_longer_burst_up_to_its_bound() {
        let (sender, _channel, frames) = resource_burst(243);
        let src = sender.node_id();
        let mut relay = engine(244);
        let chunk = |seq: u32| Frame {
            seq,
            ..frames[1].clone()
        };
        assert!(relays_of(src, &relay.on_frame(frames[0].clone(), None, 0)).is_empty());
        // Each held frame inside the hold extends it by RELAY_HOLD_MS, but never past
        // armed + RELAY_HOLD_MAX_MS.
        let mut arrivals = Vec::new();
        for (at, seq) in [
            (1_900, 10),
            (3_800, 11),
            (5_700, 12),
            (7_600, 13),
            (7_900, 14),
        ] {
            arrivals.push(at);
            let processed = relay.on_frame(chunk(seq), None, at);
            assert!(
                relays_of(src, &processed).is_empty(),
                "frame at {at} ms is still held"
            );
            assert_eq!(relay.held_relays.len(), arrivals.len() + 1);
        }
        assert_eq!(
            relay.relay_hold_until[&src].until_ms, 8_000,
            "the hold never grows past armed + RELAY_HOLD_MAX_MS"
        );
        // After the bound the sender's frames relay at once again.
        let late = relays_of(src, &relay.on_frame(chunk(15), None, 8_000));
        assert_eq!(late.len(), 1);
        assert_eq!(late[0].seq, 15);
        let released = relays_of(src, &relay.tick(8_000));
        assert_eq!(released.len(), 6, "manifest copy + five held frames");
        let seqs: Vec<u32> = released.iter().map(|frame| frame.seq).collect();
        assert_eq!(
            seqs,
            vec![frames[0].seq, 10, 11, 12, 13, 14],
            "oldest first"
        );
        assert!(relay.held_relays.is_empty());
    }

    #[test]
    fn priority_frames_and_traffic_without_a_manifest_relay_immediately() {
        let (mut sender, channel, frames) = resource_burst(245);
        let src = sender.node_id();
        let mut relay = engine(246);
        // Short channel text and announces carry no burst: relayed in the same `Processed`.
        let short = sender
            .send_text(Target::Channel(channel), "short", 0)
            .expect("short channel text");
        assert_eq!(short.outbound.len(), 1);
        let processed = relay.on_frame(short.outbound[0].frame.clone(), None, 0);
        assert_eq!(
            relays_of(src, &processed).len(),
            1,
            "short text relayed at once"
        );
        let announce = sender
            .announce(0)
            .expect("announce")
            .outbound
            .remove(0)
            .frame;
        let processed = relay.on_frame(announce, None, 1);
        assert_eq!(
            relays_of(src, &processed).len(),
            1,
            "announce relayed at once"
        );
        assert!(relay.held_relays.is_empty());

        // Inside a hold, priority frames (ACKs) still relay at once.
        relay.on_frame(frames[0].clone(), None, 2_000);
        let mut priority = frames[1].clone();
        priority.seq = 20;
        priority.flags = Flags::from_bits(Flags::PRIORITY);
        let processed = relay.on_frame(priority, None, 2_100);
        let copies = relays_of(src, &processed);
        assert_eq!(copies.len(), 1, "priority frames are never held");
        assert_eq!(copies[0].ttl, DEFAULT_TTL - 1);
    }

    #[test]
    fn held_relay_queue_is_bounded_and_drops_the_oldest() {
        let (sender, _channel, frames) = resource_burst(247);
        let src = sender.node_id();
        let mut relay = engine(248);
        relay.on_frame(frames[0].clone(), None, 0);
        let manifest_seq = frames[0].seq;
        // Distinct sequence numbers that cannot collide with the sender's own (dedup is per
        // `(src, seq)`).
        let first = frames[2].seq + 1_000;
        let last = first + MAX_HELD_RELAYS as u32;
        for seq in first..=last {
            let frame = Frame {
                seq,
                ..frames[1].clone()
            };
            relay.on_frame(frame, None, 10);
        }
        assert_eq!(relay.held_relays.len(), MAX_HELD_RELAYS);
        let released = relays_of(src, &relay.tick(RELAY_HOLD_MAX_MS + RELAY_HOLD_MS));
        let seqs: Vec<u32> = released.iter().map(|frame| frame.seq).collect();
        assert_eq!(seqs.len(), MAX_HELD_RELAYS);
        assert!(
            !seqs.contains(&manifest_seq),
            "the oldest copy (the manifest) made room for the newest"
        );
        assert_eq!(seqs.last().copied(), Some(last));
    }

    #[test]
    fn relay_hold_is_cleared_by_reset_and_pruned_when_lapsed() {
        let (_sender, _channel, frames) = resource_burst(249);
        let mut relay = engine(250);
        relay.on_frame(frames[0].clone(), None, 0);
        relay.on_frame(frames[1].clone(), None, 100);
        assert_eq!(relay.relay_hold_until.len(), 1);
        assert_eq!(relay.held_relays.len(), 2);
        let src = _sender.node_id();
        relay.reset_mesh_data();
        assert!(relay.relay_hold_until.is_empty());
        assert!(relay.held_relays.is_empty());
        assert!(relays_of(src, &relay.tick(60_000)).is_empty());

        let mut relay = engine(251);
        let processed = relay.on_frame(frames[2].clone(), None, 0);
        assert_eq!(
            relays_of(src, &processed).len(),
            1,
            "no manifest: relayed at once"
        );
        assert!(relay.held_relays.is_empty(), "no manifest, nothing held");
        assert!(relay.relay_hold_until.is_empty());
    }

    #[test]
    fn channel_resource_probes_unknown_sender_and_surfaces_after_announce() {
        // A channel long text arrives at a receiver that missed the sender's announce. The
        // channel key authenticates the resource, but the embedded GroupMessage signature needs
        // the sender's Ed25519 key: the receiver must probe the sender, keep the completed text
        // until the announce resolves the key, and then ACK completion.
        let mut sender = engine(231);
        let mut receiver = engine(232);
        let psk = [91u8; 32];
        let channel = sender.add_channel("Public Mesh", &psk);
        receiver.add_channel("Public Mesh", &psk);
        let text = "long channel text ".repeat(5);
        let sent = sender
            .send_text(Target::Channel(channel), &text, 0)
            .expect("send long channel text");
        let frames: Vec<Frame> = sent.outbound.into_iter().map(|out| out.frame).collect();
        assert_eq!(frames.len(), 3, "manifest + two chunks");
        assert!(receiver.peer_identity(sender.node_id()).is_none());

        let mut probes = Vec::new();
        let mut completed = false;
        let mut surfaced = false;
        for frame in frames {
            let processed = receiver.on_frame(frame, None, 0);
            completed |= processed
                .events
                .iter()
                .any(|event| matches!(event, Event::ResourceReceived { .. }));
            surfaced |= processed
                .events
                .iter()
                .any(|event| matches!(event, Event::GroupMessage(_)));
            probes.extend(
                processed
                    .outbound
                    .into_iter()
                    .filter(|out| out.frame.typ == FrameType::Probe)
                    .map(|out| out.frame),
            );
        }
        assert!(completed, "resource reassembled and decrypted");
        assert!(
            !surfaced,
            "group message cannot be verified before the sender key is known"
        );
        assert_eq!(probes.len(), 1, "one probe per unknown sender");
        let probe = probes.pop().expect("probe frame");
        assert_eq!(probe.dst, sender.node_id());
        assert_eq!(receiver.pending_channel_groups.len(), 1);

        // A retried manifest inside the 4 s first-contact retry interval must not add probe
        // traffic (F16 retries are bounded; see the probe-retry tests below).
        let retry_before = sender.tick(3_000);
        let duplicate = retry_before
            .outbound
            .into_iter()
            .find(|out| {
                out.frame.typ == FrameType::Data
                    && out
                        .frame
                        .body
                        .first()
                        .is_some_and(|flags| flags & PAYLOAD_IS_MANIFEST != 0)
            })
            .expect("retry manifest")
            .frame;
        let duplicate = receiver.on_frame(duplicate, None, 3_000);
        assert!(
            duplicate
                .outbound
                .iter()
                .all(|out| out.frame.typ != FrameType::Probe),
            "probes are rate-limited per peer"
        );

        // The sender answers the probe with an announce; the receiver verifies and surfaces the
        // deferred long text without waiting for another resource frame.
        let probe_reply = sender.on_frame(probe, None, 4_000);
        let announce = probe_reply
            .outbound
            .into_iter()
            .find(|out| out.frame.typ == FrameType::Announce)
            .expect("probe reply announce")
            .frame;
        let learned = receiver.on_frame(announce, None, 4_000);
        assert!(learned.events.iter().any(|event| {
            matches!(event, Event::GroupMessage(group) if group.message.text.as_deref() == Some(text.as_str()))
        }));
        assert!(receiver.pending_channel_groups.is_empty());

        // The next retried manifest now produces the completion ACK and finishes the transfer.
        let retry = sender.tick(6_000);
        let retried_manifest = retry
            .outbound
            .into_iter()
            .find(|out| {
                out.frame.typ == FrameType::Data
                    && out
                        .frame
                        .body
                        .first()
                        .is_some_and(|flags| flags & PAYLOAD_IS_MANIFEST != 0)
            })
            .expect("retry manifest")
            .frame;
        let retried = receiver.on_frame(retried_manifest, None, 6_000);
        let ack = retried
            .outbound
            .into_iter()
            .find(|out| out.frame.typ == FrameType::Ack)
            .expect("completion ack")
            .frame;
        let finished = sender.on_frame(ack, None, 6_000);
        assert!(
            finished
                .events
                .iter()
                .any(|event| matches!(event, Event::ResourceSent { .. }))
        );
        assert!(sender.outgoing.is_empty());
    }

    #[test]
    fn seeded_peer_verifies_channel_messages_without_becoming_a_contact() {
        // F18: the bridge seeds the peer book from its persisted node table at startup. A peer
        // that announced before a bridge restart must stay verifiable: its channel messages are
        // accepted without a re-announce, a Probe or a contact, and the stored display name is
        // kept (no hex placeholder). The seed is not a contact and does not become one.
        let mut sender = engine(151);
        let mut receiver = engine(152);
        let psk = [55u8; 32];
        let channel = sender.add_channel("Public Mesh", &psk);
        receiver.add_channel("Public Mesh", &psk);

        assert!(receiver.seed_peer(sender.public_identity(), Some("phone"), 1_000));
        let info = receiver
            .node_info(sender.node_id())
            .expect("seeded peer is known");
        assert_eq!(
            info.name, "phone",
            "the stored name is kept, not the hex id"
        );
        assert!(info.ident == sender.public_identity());
        assert!(!info.is_contact, "a seeded peer is not a contact");
        assert!(
            receiver.contacts.is_empty(),
            "the contact list is untouched"
        );
        assert_eq!(receiver.stats().known_nodes, 1);
        assert!(receiver.peer_identity(sender.node_id()).is_some());

        // A channel message from the seeded peer verifies without any probe traffic.
        let text = "hello after the bridge restart";
        let sent = sender
            .send_text(Target::Channel(channel), text, 2_000)
            .expect("send channel text");
        let mut accepted = false;
        let mut probes = 0;
        let mut errors = 0;
        for out in sent.outbound {
            let processed = receiver.on_frame(out.frame, None, 2_000);
            probes += processed
                .outbound
                .iter()
                .filter(|out| out.frame.typ == FrameType::Probe)
                .count();
            errors += processed
                .events
                .iter()
                .filter(|event| matches!(event, Event::Error(_)))
                .count();
            accepted |= processed.events.iter().any(|event| {
                matches!(event, Event::GroupMessage(group)
                    if group.message.text.as_deref() == Some(text))
            });
        }
        assert!(accepted, "the seeded peer's message must be accepted");
        assert_eq!(probes, 0, "a seeded peer needs no identity probe");
        assert_eq!(errors, 0);
        assert_eq!(receiver.stats().dropped_frames, 0);
    }

    #[test]
    fn seed_peer_keeps_contact_state_and_fills_hex_contact_placeholders() {
        // `add_contact` creates the peer entry with a hex placeholder name. Seeding from the
        // persisted node table fills the stored announce name while keeping the contact flag; a
        // peer that is not a contact stays one. Invalid (not self-consistent) identities are
        // ignored.
        let sender = engine(161);
        let other = engine(162);
        let mut receiver = engine(163);
        receiver.add_contact(sender.public_identity(), Some("My Phone".into()));
        assert_eq!(
            receiver.node_info(sender.node_id()).unwrap().name,
            sender.node_id().to_hex(),
            "add_contact still starts from the hex placeholder"
        );
        assert!(receiver.seed_peer(sender.public_identity(), Some("qa-phone4"), 1_000));
        let info = receiver.node_info(sender.node_id()).unwrap();
        assert_eq!(
            info.name, "qa-phone4",
            "the stored announce name replaces the hex placeholder"
        );
        assert!(info.is_contact, "contact flag is preserved");
        assert_eq!(
            receiver
                .contacts
                .get(&sender.node_id())
                .cloned()
                .flatten()
                .as_deref(),
            Some("My Phone")
        );

        // A non-contact peer stays a non-contact; an empty name falls back to the hex id.
        assert!(receiver.seed_peer(other.public_identity(), Some(""), 2_000));
        let other_info = receiver.node_info(other.node_id()).unwrap();
        assert_eq!(other_info.name, other.node_id().to_hex());
        assert!(!other_info.is_contact);
        assert!(!receiver.contacts.contains_key(&other.node_id()));

        // A peer whose claimed address does not derive from its keys is rejected.
        let bogus = PublicIdentity {
            node_id: NodeId([0x99; 8]),
            ..other.public_identity()
        };
        assert!(!receiver.seed_peer(bogus, Some("bogus"), 3_000));
        assert!(receiver.node_info(NodeId([0x99; 8])).is_none());
    }

    #[test]
    fn lost_identity_probe_is_retried_and_the_next_message_is_accepted() {
        // F16: the receiver missed the sender's announce, and its first Probe is lost (on the
        // half-duplex link it can collide with the sender's own channel-text repeat burst). The
        // engine must retry the probe on its timer — not only when a new frame from the peer
        // arrives — and once the sender answers it, the next message must verify without
        // another probe.
        let mut sender = engine(171);
        let mut receiver = engine(172);
        let psk = [66u8; 32];
        let channel = sender.add_channel("Public Mesh", &psk);
        receiver.add_channel("Public Mesh", &psk);

        let first = sender
            .send_text(Target::Channel(channel), "first contact (probe lost)", 0)
            .expect("first channel text");
        let first_frame = first
            .outbound
            .into_iter()
            .find(|out| out.frame.typ == FrameType::Data && out.frame.dst == channel)
            .expect("channel frame")
            .frame;
        let first_seen = receiver.on_frame(first_frame, None, 0);
        let probes: Vec<Frame> = first_seen
            .outbound
            .iter()
            .filter(|out| out.frame.typ == FrameType::Probe)
            .map(|out| out.frame.clone())
            .collect();
        assert_eq!(probes.len(), 1, "one probe per unknown sender");
        assert_eq!(probes[0].dst, sender.node_id());
        assert!(
            first_seen
                .events
                .iter()
                .any(|event| matches!(event, Event::Error(_))),
            "the unverifiable message is reported as dropped"
        );
        assert_eq!(receiver.stats().dropped_frames, 1);
        // The probe is lost: it never reaches the sender, so the peer stays unknown.
        assert!(receiver.peer_identity(sender.node_id()).is_none());

        // A tick inside the retry interval must not probe yet; the timer retries at +4 s.
        assert!(
            receiver
                .tick(3_000)
                .outbound
                .iter()
                .all(|out| out.frame.typ != FrameType::Probe)
        );
        let retry = receiver.tick(IDENTITY_PROBE_RETRY_MS);
        let retried: Vec<Frame> = retry
            .outbound
            .iter()
            .filter(|out| out.frame.typ == FrameType::Probe)
            .map(|out| out.frame.clone())
            .collect();
        assert_eq!(
            retried.len(),
            1,
            "the timer retries a lost first-contact probe without a new frame from the peer"
        );
        assert_eq!(retried[0].dst, sender.node_id());

        // The second probe reaches the sender, which answers with an announce (PROTOCOL §6.2).
        let reply = sender.on_frame(retried[0].clone(), None, 4_100);
        let announce = reply
            .outbound
            .into_iter()
            .find(|out| out.frame.typ == FrameType::Announce)
            .expect("probe reply announce")
            .frame;
        let learned = receiver.on_frame(announce, None, 4_200);
        assert!(learned.events.iter().any(|event| {
            matches!(event, Event::NodeSeen(info) if info.node_id == sender.node_id())
        }));
        assert!(receiver.peer_identity(sender.node_id()).is_some());

        // The next message is accepted without another probe or error.
        let text = "second message accepted";
        let second = sender
            .send_text(Target::Channel(channel), text, 5_000)
            .expect("second channel text");
        let mut accepted = false;
        let mut probes = 0;
        let mut errors = 0;
        for out in second.outbound {
            let processed = receiver.on_frame(out.frame, None, 5_000);
            probes += processed
                .outbound
                .iter()
                .filter(|out| out.frame.typ == FrameType::Probe)
                .count();
            errors += processed
                .events
                .iter()
                .filter(|event| matches!(event, Event::Error(_)))
                .count();
            accepted |= processed.events.iter().any(|event| {
                matches!(event, Event::GroupMessage(group)
                    if group.message.text.as_deref() == Some(text))
            });
        }
        assert!(
            accepted,
            "the next message from the now-known sender is accepted"
        );
        assert_eq!(probes, 0, "no probe after the identity is known");
        assert_eq!(errors, 0);
        assert_eq!(
            receiver.stats().dropped_frames,
            1,
            "the first message left the fast path once (it was kept for the announce)"
        );
    }

    /// Two engines sharing a channel where the receiver has never seen the sender: the first
    /// short text arrives, the probe is lost, and the sender's announce answers the retried probe.
    fn first_contact(seed_sender: u8, seed_receiver: u8, text: &str) -> (Engine, Engine, NodeId) {
        let mut sender = engine(seed_sender);
        let mut receiver = engine(seed_receiver);
        let psk = [67u8; 32];
        let channel = sender.add_channel("Public Mesh", &psk);
        receiver.add_channel("Public Mesh", &psk);
        let first = sender
            .send_text(Target::Channel(channel), text, 0)
            .expect("first channel text");
        let frame = first
            .outbound
            .into_iter()
            .find(|out| out.frame.typ == FrameType::Data && out.frame.dst == channel)
            .expect("channel frame")
            .frame;
        let seen = receiver.on_frame(frame, None, 0);
        assert!(
            seen.events
                .iter()
                .any(|event| matches!(event, Event::Error(_))),
            "reported as not verifiable yet"
        );
        assert!(
            !seen
                .events
                .iter()
                .any(|event| matches!(event, Event::GroupMessage(_))),
            "not delivered before the identity is known"
        );
        assert_eq!(receiver.pending_channel_texts.len(), 1);
        (sender, receiver, channel)
    }

    fn group_texts(events: &[Event], text: &str) -> usize {
        events
            .iter()
            .filter(|event| {
                matches!(event, Event::GroupMessage(group) if group.message.text.as_deref() == Some(text))
            })
            .count()
    }

    #[test]
    fn first_contact_channel_text_is_delivered_when_the_probe_answer_arrives() {
        // F16 residual: the first short text of a first contact used to be lost (only the next
        // one surfaced). It is kept until the announce that answers our probe resolves the key.
        let text = "first contact (probe lost)";
        let (mut sender, mut receiver, _channel) = first_contact(181, 182, text);
        assert!(receiver.peer_identity(sender.node_id()).is_none());
        let retried = receiver.tick(IDENTITY_PROBE_RETRY_MS);
        let probe = retried
            .outbound
            .into_iter()
            .find(|out| out.frame.typ == FrameType::Probe)
            .expect("retried probe")
            .frame;
        let reply = sender.on_frame(probe, None, 4_100);
        let announce = reply
            .outbound
            .into_iter()
            .find(|out| out.frame.typ == FrameType::Announce)
            .expect("probe reply announce")
            .frame;
        let learned = receiver.on_frame(announce, None, 4_200);
        assert_eq!(
            group_texts(&learned.events, text),
            1,
            "the first message is delivered with the announce that resolves its signer"
        );
        assert!(receiver.pending_channel_texts.is_empty());
        // Delivered exactly once: a repeat copy or the same text again is deduplicated.
        assert_eq!(group_texts(&receiver.tick(5_000).events, text), 0);
    }

    #[test]
    fn first_contact_texts_accumulate_until_one_probe_answer_resolves_them() {
        // Two texts from the still-unknown sender are both kept; the retried probe's answer
        // (the announce) releases them together.
        let text = "hello from a new node";
        let (mut sender, mut receiver, channel) = first_contact(183, 184, text);
        let again = sender
            .send_text(Target::Channel(channel), "second text", 1_000)
            .expect("second text");
        let frame = again
            .outbound
            .into_iter()
            .find(|out| out.frame.typ == FrameType::Data && out.frame.dst == channel)
            .expect("channel frame")
            .frame;
        let _ = receiver.on_frame(frame, None, 1_000);
        assert_eq!(receiver.pending_channel_texts.len(), 2);
        let retried = receiver.tick(IDENTITY_PROBE_RETRY_MS);
        let probe = retried
            .outbound
            .into_iter()
            .find(|out| out.frame.typ == FrameType::Probe)
            .expect("retried probe")
            .frame;
        let reply = sender.on_frame(probe, None, 2_000);
        let announce = reply
            .outbound
            .into_iter()
            .find(|out| out.frame.typ == FrameType::Announce)
            .expect("announce")
            .frame;
        let learned = receiver.on_frame(announce, None, 2_100);
        assert_eq!(group_texts(&learned.events, text), 1);
        assert_eq!(group_texts(&learned.events, "second text"), 1);
        assert!(receiver.pending_channel_texts.is_empty());
    }

    #[test]
    fn deferred_channel_text_expires_without_the_sender_identity() {
        let text = "never verified";
        let (_sender, mut receiver, _channel) = first_contact(185, 186, text);
        let _ = receiver.tick(PENDING_CHANNEL_TEXT_TTL_MS - 1);
        assert_eq!(receiver.pending_channel_texts.len(), 1);
        let _ = receiver.tick(PENDING_CHANNEL_TEXT_TTL_MS);
        assert!(
            receiver.pending_channel_texts.is_empty(),
            "expired silently"
        );
        // Even a late identity does not deliver it any more.
        let identity = Identity::from_seed(&[187u8; 32]).public();
        receiver.add_contact(identity, None);
        assert_eq!(
            group_texts(
                &receiver.tick(PENDING_CHANNEL_TEXT_TTL_MS + 10).events,
                text
            ),
            0
        );
    }

    #[test]
    fn deferred_channel_texts_are_bounded() {
        let mut sender = engine(188);
        let mut receiver = engine(189);
        let psk = [68u8; 32];
        let channel = sender.add_channel("Public Mesh", &psk);
        receiver.add_channel("Public Mesh", &psk);
        for index in 0..(MAX_PENDING_CHANNEL_TEXTS + 2) {
            let sent = sender
                .send_text(
                    Target::Channel(channel),
                    &format!("text {index}"),
                    index as u64,
                )
                .expect("text");
            let frame = sent
                .outbound
                .into_iter()
                .find(|out| out.frame.typ == FrameType::Data && out.frame.dst == channel)
                .expect("channel frame")
                .frame;
            receiver.on_frame(frame, None, index as u64);
        }
        assert_eq!(
            receiver.pending_channel_texts.len(),
            MAX_PENDING_CHANNEL_TEXTS
        );
        assert!(
            !receiver
                .pending_channel_texts
                .values()
                .any(|text| text.group.message.text.as_deref() == Some("text 0")),
            "the oldest text made room for the newest"
        );
        receiver.reset_mesh_data();
        assert!(receiver.pending_channel_texts.is_empty());
    }

    #[test]
    fn identity_probe_burst_is_bounded_and_a_new_burst_waits_for_the_interval() {
        // F16 bound: at most IDENTITY_PROBE_MAX_ATTEMPTS probes per burst, retried by the timer;
        // after the burst the tick is silent, and a fresh unknown-signer frame starts a new burst
        // only once IDENTITY_PROBE_INTERVAL_MS has passed since the last probe.
        fn probe_count(processed: &Processed) -> usize {
            processed
                .outbound
                .iter()
                .filter(|out| out.frame.typ == FrameType::Probe)
                .count()
        }
        fn feed_unknown_channel_text(
            sender: &mut Engine,
            receiver: &mut Engine,
            channel: NodeId,
            now: u64,
        ) -> usize {
            let sent = sender
                .send_text(Target::Channel(channel), "message", now)
                .expect("channel text");
            let mut probes = 0;
            for out in sent.outbound {
                probes += probe_count(&receiver.on_frame(out.frame, None, now));
            }
            probes
        }

        let mut sender = engine(181);
        let mut receiver = engine(182);
        let psk = [67u8; 32];
        let channel = sender.add_channel("Public Mesh", &psk);
        receiver.add_channel("Public Mesh", &psk);

        // First unknown frame probes once; a second frame 1 s later is inside the retry interval
        // and must not probe.
        assert_eq!(
            feed_unknown_channel_text(&mut sender, &mut receiver, channel, 0),
            1
        );
        assert_eq!(
            feed_unknown_channel_text(&mut sender, &mut receiver, channel, 1_000),
            0,
            "no probe inside the retry interval"
        );
        // The timer drives the rest of the burst: 4 probes total, 4 s apart.
        let mut timer_probes = 0;
        for now in [4_000, 8_000, 12_000] {
            timer_probes += probe_count(&receiver.tick(now));
        }
        assert_eq!(
            timer_probes, 3,
            "the timer completes a burst of IDENTITY_PROBE_MAX_ATTEMPTS probes"
        );
        // Burst exhausted: the tick stays silent, and a fresh unknown-signer frame is not answered
        // with a probe until 30 s have passed since the last one.
        for now in [16_000, 20_000, 24_000, 30_000] {
            assert_eq!(probe_count(&receiver.tick(now)), 0, "tick at {now} ms");
        }
        assert_eq!(
            feed_unknown_channel_text(&mut sender, &mut receiver, channel, 20_000),
            0,
            "a frame inside the 30 s interval must not restart the burst"
        );
        // 30 s after the last probe (12 s) a fresh unknown frame starts a new burst.
        assert_eq!(
            feed_unknown_channel_text(&mut sender, &mut receiver, channel, 42_000),
            1,
            "a new burst starts once the 30 s interval has passed"
        );
        assert_eq!(
            probe_count(&receiver.tick(46_000)),
            1,
            "new burst retries on the timer"
        );
    }

    #[test]
    fn channel_text_repetition_is_configurable_and_direct_messages_are_not_repeated() {
        let mut config = EngineConfig::client("node-211");
        config.channel_text_repeats = 2;
        config.channel_text_spacing_ms = 1_000;
        config.channel_text_jitter_ms = 0;
        let mut sender = engine_from_seed(&[211u8; 32], config);
        let receiver = engine(212);
        sender.add_contact(receiver.public_identity(), Some("b".into()));
        let channel = sender.add_channel("Public Mesh", &[43u8; 32]);
        let sent = sender
            .send_text(Target::Channel(channel), "two copies", 0)
            .expect("channel");
        assert_eq!(sent.outbound.len(), 1);
        let channel_frames = |processed: &Processed| {
            processed
                .outbound
                .iter()
                .filter(|out| out.frame.typ == FrameType::Data && out.frame.dst == channel)
                .count()
        };
        assert_eq!(
            channel_frames(&sender.tick(1_000)),
            1,
            "second configured copy"
        );
        assert!(sender.tick(2_000).outbound.is_empty());

        // Direct messages are unchanged (no repetition).
        let direct = sender
            .send_text(Target::Direct(receiver.node_id()), "direct", 2_000)
            .expect("direct");
        assert_eq!(direct.outbound.len(), 1);
        assert_eq!(channel_frames(&sender.tick(3_000)), 0);
        assert_eq!(channel_frames(&sender.tick(10_000)), 0);

        // One copy disables repetition entirely.
        let mut config = EngineConfig::client("node-213");
        config.channel_text_repeats = 1;
        let mut single = engine_from_seed(&[213u8; 32], config);
        let channel = single.add_channel("Public Mesh", &[44u8; 32]);
        single
            .send_text(Target::Channel(channel), "single", 0)
            .expect("single");
        let single_channel = single.add_channel("Public Mesh", &[44u8; 32]);
        assert_eq!(
            single
                .tick(10_000)
                .outbound
                .iter()
                .filter(|out| out.frame.typ == FrameType::Data && out.frame.dst == single_channel)
                .count(),
            0
        );
    }

    #[test]
    fn channel_text_copies_are_emitted_before_resource_retries() {
        let mut config = EngineConfig::client("node-221");
        config.channel_text_repeats = 2;
        config.channel_text_spacing_ms = 3_000;
        config.channel_text_jitter_ms = 0;
        let mut sender = engine_from_seed(&[221u8; 32], config);
        let channel = sender.add_channel("Public Mesh", &[45u8; 32]);
        sender
            .send_text(Target::Channel(channel), "priority", 0)
            .expect("text");
        sender
            .send_resource(
                Target::Channel(channel),
                0x9000_0001,
                0x9000_0002,
                ResourceKind::Attachment,
                "image/webp",
                &[7u8; 700],
                0,
            )
            .expect("resource");

        let processed = sender.tick(3_000);
        let text_pos = processed
            .outbound
            .iter()
            .position(|out| out.frame.typ == FrameType::Data && out.frame.dst == channel)
            .expect("channel text repeat");
        let resource_pos = processed
            .outbound
            .iter()
            .position(|out| out.frame.typ == FrameType::Resource)
            .expect("resource retry");
        assert!(
            text_pos < resource_pos,
            "channel text repeat (pos {text_pos}) must precede resource retries (pos {resource_pos})"
        );
    }

    #[test]
    fn companion_resource_retries_are_capped_and_release_the_queue() {
        let mut config = EngineConfig::client("node-231");
        config.companion_attached = true;
        config.companion_resource_retry_cap = 6;
        let mut sender = engine_from_seed(&[231u8; 32], config);
        let channel = sender.add_channel("Public Mesh", &[46u8; 32]);
        let res_id = 0x9100_0001;
        sender
            .send_resource(
                Target::Channel(channel),
                0x9100_0002,
                res_id,
                ResourceKind::Attachment,
                "image/webp",
                &[8u8; 900],
                0,
            )
            .expect("resource");

        let mut failed = false;
        let mut frames_after_failure = 0usize;
        for step in 0..140u32 {
            let now = u64::from(step) * 1_000;
            let processed = sender.tick(now);
            if processed.events.iter().any(|event| {
                matches!(event, Event::Error(message) if message.contains("failed after 6 retries"))
            }) {
                failed = true;
            }
            if failed && sender.outgoing.contains_key(&res_id) {
                panic!("resource still queued after companion retry cap");
            }
            if failed {
                frames_after_failure += processed.outbound.len();
            }
        }
        assert!(failed, "companion retry cap did not fail the resource");
        assert!(!sender.outgoing.contains_key(&res_id));
        assert_eq!(frames_after_failure, 0, "no retry frames after the give-up");
    }

    #[test]
    fn malformed_input_never_panics() {
        let mut e = engine(3);
        for len in 0..300usize {
            let bytes = vec![0xFFu8; len];
            let _ = e.ingest(&bytes, None, len as u64);
        }
        let _ = e.ingest(&[], None, 0);
    }

    #[test]
    fn resource_pace_hint_defaults_and_clamps() {
        let mut e = engine(11);
        assert_eq!(e.resource_pace_interval_ms(), RESOURCE_PACE_INTERVAL_MS);
        e.set_resource_pace_interval_ms(12_220);
        assert_eq!(e.resource_pace_interval_ms(), 12_220);
        e.set_resource_pace_interval_ms(0);
        assert_eq!(e.resource_pace_interval_ms(), 1);
    }

    #[test]
    fn tail_completes_with_two_chunk_acks_and_delayed_final_ack() {
        // The Android app can ack a couple of chunks at a time, and the final ack may be delayed.
        // This variant drives the sender with explicit 2-chunk window acks (instead of the default
        // 8-chunk/5 s cadence), holds the final ack back by a minute, and limits the radio FIFO to
        // one paced batch. The sender must keep releasing/retrying the tail at the paced rate and
        // finish once the delayed ack arrives.
        use crate::services::{Ack, AckKind};
        let mut a = engine(71);
        let mut b = engine(72);
        let a_id = a.node_id();
        let b_id = b.node_id();
        a.add_contact(b.public_identity(), Some("b".into()));
        b.add_contact(a.public_identity(), Some("a".into()));
        a.set_resource_pace_interval_ms(12_220);
        let data = vec![7u8; 6018];
        let res_id = 0x7171_0001u32;
        let msg_id = 0x7171_0002u32;
        let start = a
            .send_resource(
                Target::Direct(b_id),
                msg_id,
                res_id,
                ResourceKind::Attachment,
                "image/webp",
                &data,
                0,
            )
            .expect("send");
        let fifo_capacity = usize::from(RESOURCE_TX_BATCH) + 1;
        let mut a_frames: Vec<Outbound> = start.outbound;
        let mut now = 0u64;
        let mut last_acked = 0u16;
        let mut final_ack_due: Option<u64> = None;
        let mut completed = false;
        for _step in 0..2400u32 {
            now += 1_000;
            let mut next_a: Vec<Outbound> = Vec::new();
            for out in a_frames.drain(..).take(fifo_capacity) {
                let b_out = b.on_frame(out.frame, None, now);
                for event in &b_out.events {
                    if matches!(event, Event::ResourceReceived { .. }) {
                        completed = true;
                    }
                }
                for ack in b_out.outbound {
                    let a_out = a.on_frame(ack.frame, None, now);
                    next_a.extend(a_out.outbound);
                }
            }
            // Explicit 2-chunk window acks, final ack delayed by 60 s after it is first due.
            let received = b
                .incoming
                .values()
                .map(|resource| resource.receiver.reassembler.received_chunks())
                .max()
                .unwrap_or(0);
            if received >= last_acked.saturating_add(2) {
                let (next_expected, bitmap) = b
                    .incoming
                    .values()
                    .map(|resource| resource.receiver.ack_window())
                    .next()
                    .unwrap_or((received, 0));
                let due = *final_ack_due.get_or_insert_with(|| {
                    if next_expected >= 34 {
                        now + 60_000
                    } else {
                        now
                    }
                });
                if now >= due {
                    let ack = Ack {
                        kind: AckKind::ResourceWindow,
                        msg_id,
                        res_id: Some(res_id),
                        next_expected: Some(next_expected),
                        bitmap: Some(bitmap),
                        timestamp_ms: now,
                    };
                    let ack_out = b.send_ack(a_id, ack, now).expect("ack");
                    for frame in ack_out.outbound {
                        let a_out = a.on_frame(frame.frame, None, now);
                        next_a.extend(a_out.outbound);
                    }
                    last_acked = next_expected;
                    if next_expected >= 34 {
                        final_ack_due = None;
                    }
                }
            }
            let a_out = a.tick(now);
            next_a.extend(a_out.outbound);
            // Ignore the receiver's default periodic acks: this test controls the ack cadence.
            let _ = b.tick(now);
            a_frames = next_a;
            if completed {
                break;
            }
        }
        assert!(completed, "tail did not complete after {now} ms");
        assert!(!a.outgoing.contains_key(&res_id));
    }

    #[test]
    fn dropped_tail_is_retried_until_complete() {
        // Hardware-equivalent tail case: 34 chunks, batch 2, duty-aware pace, a radio FIFO that
        // only absorbs one paced batch per engine emission (extra frames in the same tick are
        // dropped). The final three chunks are lost on first transmission, so only the retry path
        // can finish the transfer. Before the paced-retry fix, each RTO emitted manifest + up to
        // four chunks at once, the FIFO dropped the tail of every burst, and the transfer froze at
        // 32/34 - this test would time out.
        let mut a = engine(61);
        let mut b = engine(62);
        a.add_contact(b.public_identity(), Some("b".into()));
        b.add_contact(a.public_identity(), Some("a".into()));
        a.set_resource_pace_interval_ms(12_220);
        let b_id = b.node_id();
        let data = vec![6u8; 6018];
        let res_id = 0x6161_0001u32;
        let start = a
            .send_resource(
                Target::Direct(b_id),
                0x6161_0002,
                res_id,
                ResourceKind::Attachment,
                "image/webp",
                &data,
                0,
            )
            .expect("send");
        let fifo_capacity = usize::from(RESOURCE_TX_BATCH) + 1;
        let mut a_frames: Vec<Outbound> = start.outbound;
        let mut lost: std::collections::HashSet<u16> = [31u16, 32, 33].into_iter().collect();
        let mut now = 0u64;
        let mut b_received = 0u16;
        let mut completed = false;
        for _step in 0..1800u32 {
            now += 1_000;
            let mut next_a: Vec<Outbound> = Vec::new();
            // Radio FIFO: only the first `fifo_capacity` frames of an engine emission survive.
            for out in a_frames.drain(..).take(fifo_capacity) {
                if out.frame.typ == FrameType::Resource && out.frame.body.len() >= 11 {
                    let index = u16::from_be_bytes([out.frame.body[9], out.frame.body[10]]);
                    if lost.remove(&index) {
                        continue;
                    }
                }
                let b_out = b.on_frame(out.frame, None, now);
                for event in &b_out.events {
                    if let Event::ResourceProgress { received, .. } = event {
                        b_received = *received;
                    }
                    if matches!(event, Event::ResourceReceived { .. }) {
                        completed = true;
                    }
                }
                for ack in b_out.outbound {
                    let a_out = a.on_frame(ack.frame, None, now);
                    next_a.extend(a_out.outbound);
                }
            }
            let a_out = a.tick(now);
            next_a.extend(a_out.outbound);
            let b_out = b.tick(now);
            for ack in b_out.outbound {
                let a_out = a.on_frame(ack.frame, None, now);
                next_a.extend(a_out.outbound);
            }
            a_frames = next_a;
            if completed {
                break;
            }
        }
        assert!(
            completed,
            "tail did not recover: receiver has {b_received}/34 chunks after {now} ms"
        );
        assert_eq!(b_received, 34);
        assert!(
            !a.outgoing.contains_key(&res_id),
            "sender still has the resource"
        );
    }

    #[test]
    fn retry_bursts_stay_within_one_paced_batch() {
        // Regression repro for the 32/34 tail stall: the RTO path used to emit a manifest plus up
        // to `RESOURCE_TX_BATCH * 2` pending chunks in one tick, ignoring the duty-aware pace. The
        // companion radio FIFO holds one paced batch, so every tail retransmission overflowed it
        // and the final chunks were never delivered.
        //
        // No receiver here: we only assert the sender's per-tick emission shape. 34 chunks, batch
        // 2, paced interval, no acks, so the window fills and every later emission is a retry.
        let mut e = engine(51);
        e.set_resource_pace_interval_ms(12_220);
        let channel = e.add_channel("retry-burst", &[3u8; 32]);
        let data = vec![5u8; 6018];
        e.send_resource(
            Target::Channel(channel),
            0x7777_0001,
            0x7777_0002,
            ResourceKind::Attachment,
            "image/webp",
            &data,
            0,
        )
        .expect("send");

        let max_burst = usize::from(RESOURCE_TX_BATCH) + 1; // one paced batch plus its manifest
        let mut max_seen = 0usize;
        let mut retry_bursts = Vec::new();
        for step in 0..600u32 {
            let now = u64::from(step) * 1_000;
            let processed = e.tick(now);
            let frames = processed.outbound.len();
            if frames > 0 {
                if frames > max_burst {
                    retry_bursts.push((now, frames));
                }
                max_seen = max_seen.max(frames);
            }
            assert!(
                frames <= max_burst,
                "tick at {now} emitted {frames} frames in one burst (max {max_burst});                  tail retries must stay within one paced batch"
            );
        }
        assert!(max_seen > 0, "sender emitted nothing");
        assert!(
            retry_bursts.is_empty(),
            "bursty retry emissions observed: {retry_bursts:?}"
        );
    }

    #[test]
    fn restart_without_sequence_floor_is_dropped_as_duplicate() {
        // Bridge-restart media stall: a continuously running peer deduplicates frames by
        // `(src, seq)` for DEDUP_TTL_MS. If the restarted sender starts at seq 0 again, every new
        // frame looks like a duplicate and is dropped before it can be acknowledged. Restoring the
        // persisted sequence floor fixes it.
        let mut sender = engine_from_seed(&[9u8; 32], EngineConfig::client("bridge"));
        let mut phone = engine_from_seed(&[10u8; 32], EngineConfig::client("phone"));
        sender.add_contact(phone.public_identity(), Some("phone".into()));
        phone.add_contact(sender.public_identity(), Some("bridge".into()));

        let first = sender
            .send_text(Target::Direct(phone.node_id()), "before restart", 1_000)
            .expect("first message");
        let mut first_message = 0;
        for out in first.outbound {
            let processed = phone.on_frame(out.frame, None, 1_000);
            first_message += processed
                .events
                .iter()
                .filter(|event| matches!(event, Event::Message(_)))
                .count();
        }
        assert_eq!(first_message, 1, "pre-restart message must arrive");
        let old_seq = sender.last_seq();
        assert!(old_seq > 0);

        // Unfixed restart: same identity and a freshly zeroed sequence counter.
        let mut restarted = engine_from_seed(&[9u8; 32], EngineConfig::client("bridge"));
        restarted.add_contact(phone.public_identity(), Some("phone".into()));
        let collided = restarted
            .send_text(Target::Direct(phone.node_id()), "after restart", 2_000)
            .expect("collided message");
        let dedup_before = phone.stats().dedup_hits;
        for out in collided.outbound {
            let processed = phone.on_frame(out.frame, None, 2_000);
            assert!(
                !processed
                    .events
                    .iter()
                    .any(|event| matches!(event, Event::Message(_))),
                "colliding seq frame must not surface as a new message"
            );
        }
        assert!(
            phone.stats().dedup_hits > dedup_before,
            "the restarted sender's reused sequence numbers must be deduplicated"
        );

        // Restoring the persisted floor makes the next frame acceptable again.
        restarted.set_sequence_floor(old_seq);
        let fixed = restarted
            .send_text(
                Target::Direct(phone.node_id()),
                "after sequence floor",
                3_000,
            )
            .expect("post-floor message");
        let mut delivered = false;
        for out in fixed.outbound {
            let processed = phone.on_frame(out.frame, None, 3_000);
            delivered |= processed
                .events
                .iter()
                .any(|event| matches!(event, Event::Message(_)));
        }
        assert!(
            delivered,
            "a restored sequence floor must let frames through"
        );
    }

    #[test]
    fn asymmetric_ack_loss_does_not_deadlock_sender() {
        // Hardware symptom: phone→bridge ACK direction is lossy while bridge→phone data is clean.
        // The sender must keep retrying and the receiver must re-ack duplicate chunks; dropping an
        // entire minute of window ACKs must not deadlock the transfer.
        let mut sender = engine(81);
        let mut phone = engine(82);
        sender.add_contact(phone.public_identity(), Some("phone".into()));
        phone.add_contact(sender.public_identity(), Some("bridge".into()));
        sender.set_resource_pace_interval_ms(2_000);
        let phone_id = phone.node_id();
        let data = vec![11u8; 1_200];
        let res_id = 0x8181_0001u32;
        let start = sender
            .send_resource(
                Target::Direct(phone_id),
                0x8181_0002,
                res_id,
                ResourceKind::Attachment,
                "image/webp",
                &data,
                0,
            )
            .expect("send");
        let drop_acks_until = 60_000u64;
        let mut frames: Vec<Outbound> = start.outbound;
        let mut now = 0u64;
        let mut completed = false;
        let mut phone_received = false;
        for _step in 0..300u32 {
            now += 1_000;
            let mut next: Vec<Outbound> = Vec::new();
            for out in frames.drain(..) {
                let received = phone.on_frame(out.frame, None, now);
                phone_received |= received
                    .events
                    .iter()
                    .any(|event| matches!(event, Event::ResourceReceived { .. }));
                for ack in received.outbound {
                    if now >= drop_acks_until {
                        let applied = sender.on_frame(ack.frame, None, now);
                        next.extend(applied.outbound);
                    }
                }
            }
            next.extend(sender.tick(now).outbound);
            // Do not let the phone's quiet-timer acks through during the lossy window either.
            let phone_tick = phone.tick(now);
            phone_received |= phone_tick
                .events
                .iter()
                .any(|event| matches!(event, Event::ResourceReceived { .. }));
            for ack in phone_tick.outbound {
                if now >= drop_acks_until {
                    let applied = sender.on_frame(ack.frame, None, now);
                    next.extend(applied.outbound);
                }
            }
            frames = next;
            if !sender.outgoing.contains_key(&res_id) {
                completed = true;
                break;
            }
        }
        assert!(
            completed,
            "sender deadlocked after asymmetric ACK loss (resource still outgoing)"
        );
        assert!(
            phone_received,
            "phone must have received the whole resource"
        );
        assert!(
            sender.stats().acks_rx > 0,
            "accepted ACK counter must advance once the ACK direction recovers"
        );
    }

    #[test]
    fn window_ack_counter_reports_accepted_acks() {
        // Dedicated counter for the controlled `--log debug` ACK-uplink diagnosis: a window ACK
        // that is received, decrypted and applied must increment `window_acks_rx` (while
        // `rx_frames` remains the all-frame counter).
        let mut sender = engine(91);
        let mut phone = engine(92);
        sender.add_contact(phone.public_identity(), Some("phone".into()));
        phone.add_contact(sender.public_identity(), Some("bridge".into()));
        let phone_id = phone.node_id();
        let data = vec![13u8; 600];
        let start = sender
            .send_resource(
                Target::Direct(phone_id),
                0x9191_0001,
                0x9191_0002,
                ResourceKind::Attachment,
                "image/webp",
                &data,
                0,
            )
            .expect("send");
        let mut delivered_ack = false;
        let mut phone_acks = 0;
        for out in start.outbound {
            let processed = phone.on_frame(out.frame, None, 0);
            for ack in processed.outbound {
                // The phone's relay copies of the sender's frames are normal managed flooding;
                // only the window ack is delivered back to the sender here.
                if ack.frame.typ != FrameType::Ack {
                    continue;
                }
                phone_acks += 1;
                let applied = sender.on_frame(ack.frame, None, 3_000);
                delivered_ack |= applied
                    .events
                    .iter()
                    .any(|event| matches!(event, Event::ResourceProgress { .. }));
            }
        }
        // `RESOURCE_ACK_EVERY = 2`: the second new chunk of the initial batch triggers the window
        // ack immediately (in the gap after the sender's frame), not on a later timer tick. The
        // timer at +5 s of quiet sees a clean window and adds nothing.
        assert_eq!(phone_acks, 1, "one window ack for the two-chunk batch");
        assert!(delivered_ack);
        let quiet_tick = phone.tick(RESOURCE_ACK_DELAY_MS);
        assert!(
            quiet_tick
                .outbound
                .iter()
                .all(|out| out.frame.typ != FrameType::Ack),
            "the acked window must not be re-acked by the quiet timer"
        );
        assert_eq!(sender.stats().window_acks_rx, 1);
        assert!(sender.stats().acks_rx >= 1);
        assert!(sender.stats().rx_frames >= 1);
    }

    fn ack_frames(processed: &Processed) -> Vec<Frame> {
        processed
            .outbound
            .iter()
            .filter(|out| out.frame.typ == FrameType::Ack)
            .map(|out| out.frame.clone())
            .collect()
    }

    #[test]
    fn receiver_acks_each_two_chunk_batch_after_the_second_chunk_with_no_timer_ack() {
        // F15 receiver-side policy (`RESOURCE_ACK_EVERY = 2`, quiet-time timer): the receiver acks
        // the initial two-chunk batch right after chunk1 arrives — in the gap the sender's pacing
        // leaves after the frame — instead of firing a wall-clock delayed ack at manifest + 5 s
        // (which collided with the sender's chunk1 on hardware). No ack is emitted between the
        // chunks or by the quiet timer while chunks keep arriving within 5 s of each other.
        let mut sender = engine(191);
        let mut receiver = engine(192);
        sender.add_contact(receiver.public_identity(), Some("receiver".into()));
        receiver.add_contact(sender.public_identity(), Some("sender".into()));
        sender.set_resource_pace_interval_ms(12_220);
        let data = vec![9u8; 600]; // 4 chunks: manifest + 2 initial chunks, 2 paced chunks
        let start = sender
            .send_resource(
                Target::Direct(receiver.node_id()),
                0x1919_0001,
                0x1919_0002,
                ResourceKind::Attachment,
                "image/webp",
                &data,
                0,
            )
            .expect("send");
        let mut frames = start.outbound.into_iter().map(|out| out.frame);
        let manifest = frames.next().expect("manifest");
        let chunk0 = frames.next().expect("chunk0");
        let chunk1 = frames.next().expect("chunk1");
        assert!(
            frames.next().is_none(),
            "initial batch is manifest + two chunks"
        );

        // Bench-shaped timing: manifest at 0, chunk0 at +2.7 s, chunk1 at +6.8 s (the bridge hold).
        let seen = receiver.on_frame(manifest, None, 0);
        assert!(
            ack_frames(&seen).is_empty(),
            "no ack for the manifest alone"
        );
        let seen = receiver.on_frame(chunk0, None, 2_700);
        assert!(
            ack_frames(&seen).is_empty(),
            "one chunk is below RESOURCE_ACK_EVERY"
        );
        // The old policy fired a delayed ack here (5 s after the manifest): it is gone.
        assert!(
            ack_frames(&receiver.tick(5_000)).is_empty(),
            "no wall-clock ack at manifest+5 s while chunks are still arriving"
        );
        let seen = receiver.on_frame(chunk1, None, 6_800);
        let acks = ack_frames(&seen);
        assert_eq!(acks.len(), 1, "the second chunk triggers one window ack");
        let ack = sender.on_frame(acks[0].clone(), None, 7_500);
        assert!(
            ack.events
                .iter()
                .any(|event| matches!(event, Event::ResourceProgress { .. })),
            "the sender applies the two-chunk ack"
        );
        // Quiet timer: clean window after the ack, and no ack while chunk2 has just arrived.
        assert!(ack_frames(&receiver.tick(9_000)).is_empty());

        // Paced batch 2 (chunk2, chunk3) released at the 12.22 s boundary (the tick also runs
        // the sender's own periodic announce; only the resource frames are delivered here).
        let batch: Vec<Frame> = sender
            .tick(12_220)
            .outbound
            .into_iter()
            .map(|out| out.frame)
            .filter(|frame| frame.typ == FrameType::Resource)
            .collect();
        assert_eq!(batch.len(), 2, "paced batch is two chunks");
        let (chunk2, chunk3) = (batch[0].clone(), batch[1].clone());
        let seen = receiver.on_frame(chunk2, None, 13_000);
        assert!(
            ack_frames(&seen).is_empty(),
            "chunk2 alone is below the ack every"
        );
        assert!(
            ack_frames(&receiver.tick(16_000)).is_empty(),
            "the quiet timer counts from the last chunk, not from the last ack"
        );
        let seen = receiver.on_frame(chunk3, None, 15_700);
        assert!(
            seen.events
                .iter()
                .any(|event| matches!(event, Event::ResourceReceived { .. })),
            "the fourth chunk completes the resource"
        );
        let acks = ack_frames(&seen);
        assert_eq!(
            acks.len(),
            2,
            "completion sends the window ack and the resource-complete ack"
        );
    }

    #[test]
    fn quiet_timer_acks_a_lone_chunk_five_seconds_after_it_arrived() {
        // The delayed-ack timer is an "end of burst" safety net: it measures quiet time since the
        // last chunk that arrived, not since the manifest or the previous ack. A lone first chunk
        // (its partner lost) is acked 5 s after that chunk — and 5 s after the manifest is not
        // enough when the chunk arrived later.
        let mut sender = engine(193);
        let mut receiver = engine(194);
        sender.add_contact(receiver.public_identity(), Some("receiver".into()));
        receiver.add_contact(sender.public_identity(), Some("sender".into()));
        let data = vec![5u8; 600]; // 4 chunks
        let start = sender
            .send_resource(
                Target::Direct(receiver.node_id()),
                0x1939_0001,
                0x1939_0002,
                ResourceKind::Attachment,
                "image/webp",
                &data,
                0,
            )
            .expect("send");
        let mut frames = start.outbound.into_iter().map(|out| out.frame);
        let manifest = frames.next().expect("manifest");
        let chunk0 = frames.next().expect("chunk0");
        assert!(ack_frames(&receiver.on_frame(manifest, None, 0)).is_empty());
        // Only chunk0 arrives (at +1 s); chunk1 is lost, so one chunk is unacknowledged.
        let seen = receiver.on_frame(chunk0, None, 1_000);
        assert!(ack_frames(&seen).is_empty());
        assert!(
            ack_frames(&receiver.tick(5_000)).is_empty(),
            "5 s after the manifest is not 5 s of quiet: the chunk arrived at +1 s"
        );
        assert!(ack_frames(&receiver.tick(5_999)).is_empty());
        let acked = receiver.tick(6_000);
        assert_eq!(
            ack_frames(&acked).len(),
            1,
            "the end-of-burst timer acks 5 s after the last chunk"
        );
    }

    fn outbound_msg_ref(out: &Outbound) -> Option<u32> {
        let frame = &out.frame;
        (matches!(frame.typ, FrameType::Data | FrameType::Resource) && frame.body.len() >= 5).then(
            || u32::from_be_bytes([frame.body[1], frame.body[2], frame.body[3], frame.body[4]]),
        )
    }

    #[test]
    fn cancel_in_flight_resource_stops_all_further_chunks() {
        let mut sender = engine(101);
        let mut peer = engine(102);
        sender.add_contact(peer.public_identity(), Some("peer".into()));
        peer.add_contact(sender.public_identity(), Some("sender".into()));
        let peer_id = peer.node_id();
        let data = vec![21u8; 6_018];
        let msg_id = 0x1111_2222u32;
        let res_id = 0x3333_4444u32;
        let sent = sender
            .send_resource(
                Target::Direct(peer_id),
                msg_id,
                res_id,
                ResourceKind::Attachment,
                "image/webp",
                &data,
                0,
            )
            .expect("send");
        assert!(!sent.outbound.is_empty());
        // Let at least one paced batch leave before cancelling.
        let _ = sender.tick(1_000);

        let (cancelled, processed) = sender.cancel_message(msg_id);
        assert!(cancelled, "an in-flight resource must be cancellable");
        assert!(matches!(
            processed.events.as_slice(),
            [Event::MessageCancelled {
                msg_id: cancelled_id,
                res_ids,
            }] if *cancelled_id == msg_id && res_ids.contains(&res_id)
        ));
        assert!(!sender.outgoing.contains_key(&res_id));

        // No ticks may emit anything for the cancelled resource any more.
        for step in 1..=60u64 {
            let processed = sender.tick(step * 1_000);
            assert!(
                processed
                    .outbound
                    .iter()
                    .all(|out| outbound_msg_ref(out) != Some(msg_id)),
                "cancelled resource emitted a frame at tick {step}"
            );
        }
        // Cancelling again is a no-op (nothing left to cancel).
        assert!(!sender.cancel_message(msg_id).0);
    }

    #[test]
    fn cancel_pending_message_stops_retransmissions() {
        let mut sender = engine(111);
        let mut peer = engine(112);
        sender.add_contact(peer.public_identity(), Some("peer".into()));
        peer.add_contact(sender.public_identity(), Some("sender".into()));
        let sent = sender
            .send_text(Target::Direct(peer.node_id()), "cancel me", 0)
            .expect("send");
        let msg_id = sent
            .outbound
            .iter()
            .find_map(outbound_msg_ref)
            .expect("message id");
        let (cancelled, processed) = sender.cancel_message(msg_id);
        assert!(cancelled, "a queued direct message must be cancellable");
        assert!(matches!(
            processed.events.as_slice(),
            [Event::MessageCancelled { msg_id: id, res_ids }]
                if *id == msg_id && res_ids.is_empty()
        ));
        // ACK timeout would normally retransmit; cancellation removed it from pending.
        for step in 1..=10u64 {
            let processed = sender.tick(step * 10_000);
            assert!(
                processed
                    .outbound
                    .iter()
                    .all(|out| outbound_msg_ref(out) != Some(msg_id)),
                "cancelled pending message was retransmitted"
            );
        }
    }

    #[test]
    fn cancel_unknown_or_delivered_returns_false() {
        let mut sender = engine(121);
        let (cancelled, processed) = sender.cancel_message(0xDEAD_BEEF);
        assert!(!cancelled);
        assert!(processed.events.is_empty());

        // A completed resource is gone from the outgoing map; cancelling reports nothing to do.
        let mut peer = engine(122);
        sender.add_contact(peer.public_identity(), Some("peer".into()));
        peer.add_contact(sender.public_identity(), Some("sender".into()));
        let data = vec![22u8; 400];
        let msg_id = 0x5555_6666u32;
        let res_id = 0x7777_8888u32;
        let sent = sender
            .send_resource(
                Target::Direct(peer.node_id()),
                msg_id,
                res_id,
                ResourceKind::Attachment,
                "image/webp",
                &data,
                0,
            )
            .expect("send");
        let mut frames: Vec<Outbound> = sent.outbound;
        let mut now = 0u64;
        let mut received_complete = false;
        for _ in 0..60 {
            now += 1_000;
            let mut next: Vec<Outbound> = Vec::new();
            for out in frames.drain(..) {
                let processed = peer.on_frame(out.frame, None, now);
                received_complete |= processed
                    .events
                    .iter()
                    .any(|event| matches!(event, Event::ResourceReceived { .. }));
                for ack in processed.outbound {
                    let applied = sender.on_frame(ack.frame, None, now);
                    next.extend(applied.outbound);
                }
            }
            next.extend(sender.tick(now).outbound);
            frames = next;
            if received_complete && !sender.outgoing.contains_key(&res_id) {
                break;
            }
        }
        assert!(received_complete, "test setup must complete the transfer");
        let (cancelled, processed) = sender.cancel_message(msg_id);
        assert!(!cancelled, "a completed message has nothing to cancel");
        assert!(processed.events.is_empty());
    }

    #[test]
    fn cancel_only_affects_the_target_transfer() {
        let mut sender = engine(131);
        let mut peer = engine(132);
        sender.add_contact(peer.public_identity(), Some("peer".into()));
        peer.add_contact(sender.public_identity(), Some("sender".into()));
        let peer_id = peer.node_id();
        let first_id = 0x1010_2020u32;
        let second_id = 0x3030_4040u32;
        sender
            .send_resource(
                Target::Direct(peer_id),
                first_id,
                0xA1A1_0001,
                ResourceKind::Attachment,
                "image/webp",
                &vec![1u8; 1_200],
                0,
            )
            .expect("first");
        sender
            .send_resource(
                Target::Direct(peer_id),
                second_id,
                0xA2A2_0002,
                ResourceKind::Attachment,
                "image/webp",
                &vec![2u8; 1_200],
                0,
            )
            .expect("second");
        let (cancelled, _) = sender.cancel_message(first_id);
        assert!(cancelled);
        let mut frames = Vec::new();
        for step in 1..=5u64 {
            frames.extend(sender.tick(step * 2_000).outbound);
        }
        assert!(
            frames
                .iter()
                .all(|out| outbound_msg_ref(out) != Some(first_id)),
            "cancelled transfer must stay silent"
        );
        assert!(
            frames
                .iter()
                .any(|out| outbound_msg_ref(out) == Some(second_id)),
            "the other transfer must keep progressing"
        );
    }

    #[test]
    fn cancelled_message_id_stays_used() {
        let mut sender = engine(141);
        let peer = engine(142);
        sender.add_contact(peer.public_identity(), Some("peer".into()));
        let sent = sender
            .send_text(Target::Direct(peer.node_id()), "cancel id", 0)
            .expect("send");
        let msg_id = sent
            .outbound
            .iter()
            .find_map(outbound_msg_ref)
            .expect("message id");
        assert!(sender.cancel_message(msg_id).0);
        let next_id = sender.allocate_message_id();
        assert_ne!(next_id, msg_id, "a cancelled id must not be reissued");
        assert_ne!(next_id, 0);
    }

    fn deliver_frames(
        processed: Processed,
        receiver: &mut Engine,
        now: u64,
        events: &mut Vec<Event>,
    ) {
        for out in processed.outbound {
            events.extend(receiver.on_frame(out.frame, None, now).events);
        }
    }

    #[test]
    fn pending_lookup_retry_and_cancel_are_sender_scoped() {
        let mut sender = engine(171);
        let peer = engine(172);
        let foreign = engine(173);
        sender.add_contact(peer.public_identity(), Some("peer".into()));
        let local = sender.node_id();
        let sent = sender
            .send_text(Target::Direct(peer.node_id()), "sender scoped", 0)
            .expect("send");
        let msg_id = sent
            .outbound
            .iter()
            .find_map(outbound_msg_ref)
            .expect("message id");
        // Outbound bookkeeping is local-only: the same numeric id under a foreign sender is not a
        // key for this message.
        assert!(sender.pending_msgs.contains_key(&(local, msg_id)));
        assert!(
            !sender
                .pending_msgs
                .contains_key(&(foreign.node_id(), msg_id))
        );

        // A foreign sender cannot retry or cancel a local pending message, even with the same id.
        assert!(
            sender
                .retry_message_from(foreign.node_id(), msg_id, 1)
                .is_err(),
            "a foreign sender must not match a local pending message"
        );
        assert_eq!(
            sender
                .pending_msgs
                .get(&(local, msg_id))
                .expect("pending entry")
                .attempts,
            0,
            "a rejected retry must not consume the local retry budget"
        );
        let (cancelled, processed) = sender.cancel_message_from(foreign.node_id(), msg_id);
        assert!(!cancelled);
        assert!(processed.events.is_empty());
        assert!(sender.pending_msgs.contains_key(&(local, msg_id)));

        // The compatibility wrapper defaults to the local node and still works.
        let retried = sender.retry_message(msg_id, 2).expect("compat retry");
        assert_eq!(retried.outbound.len(), 1);
        assert_eq!(outbound_msg_ref(&retried.outbound[0]), Some(msg_id));

        let (cancelled, processed) = sender.cancel_message(msg_id);
        assert!(cancelled);
        assert!(matches!(
            processed.events.as_slice(),
            [Event::MessageCancelled { msg_id: id, res_ids }]
                if *id == msg_id && res_ids.is_empty()
        ));
        assert!(!sender.pending_msgs.contains_key(&(local, msg_id)));
        assert!(
            !sender.cancel_message(msg_id).0,
            "compat cancel stays idempotent"
        );
    }

    #[test]
    fn attachment_cancel_is_sender_scoped() {
        let mut sender = engine(174);
        let peer = engine(175);
        let foreign = engine(176);
        sender.add_contact(peer.public_identity(), Some("peer".into()));
        let local = sender.node_id();
        let msg_id = 0x5151_6161u32;
        let res_id = 0x7171_8181u32;
        sender
            .send_resource(
                Target::Direct(peer.node_id()),
                msg_id,
                res_id,
                ResourceKind::Attachment,
                "image/webp",
                &vec![3u8; 1_200],
                0,
            )
            .expect("send resource");
        assert!(
            sender
                .outgoing
                .get(&res_id)
                .is_some_and(|resource| resource.owner == local),
            "outgoing attachments are owned by the local sender"
        );

        // A foreign sender with the same numeric id cannot cancel the local attachment.
        let (cancelled, processed) = sender.cancel_message_from(foreign.node_id(), msg_id);
        assert!(!cancelled);
        assert!(processed.events.is_empty());
        assert!(
            sender.outgoing.contains_key(&res_id),
            "foreign sender must not cancel a local attachment"
        );

        // The owning sender removes it and reports the resource ids.
        let (cancelled, processed) = sender.cancel_message_from(local, msg_id);
        assert!(cancelled);
        assert!(matches!(
            processed.events.as_slice(),
            [Event::MessageCancelled { msg_id: id, res_ids }]
                if *id == msg_id && res_ids.contains(&res_id)
        ));
        assert!(!sender.outgoing.contains_key(&res_id));
        assert!(!sender.cancel_message_from(foreign.node_id(), msg_id).0);
    }

    #[test]
    fn app_message_dedup_is_scoped_to_the_sender() {
        let mut receiver = engine(177);
        let mut alice = engine(178);
        let mut bob = engine(179);
        receiver.add_contact(alice.public_identity(), Some("alice".into()));
        receiver.add_contact(bob.public_identity(), Some("bob".into()));
        alice.add_contact(receiver.public_identity(), Some("receiver".into()));
        bob.add_contact(receiver.public_identity(), Some("receiver".into()));
        let receiver_id = receiver.node_id();
        let shared_id = 0x0102_0304u32;

        let from_alice = alice
            .send_message(
                Target::Direct(receiver_id),
                AppMessage::text(shared_id, 100, "from alice"),
                100,
            )
            .expect("alice message");
        let from_bob = bob
            .send_message(
                Target::Direct(receiver_id),
                AppMessage::text(shared_id, 200, "from bob"),
                200,
            )
            .expect("bob message");
        let mut events = Vec::new();
        deliver_frames(from_alice, &mut receiver, 100, &mut events);
        deliver_frames(from_bob, &mut receiver, 200, &mut events);

        let messages: Vec<(NodeId, Option<String>)> = events
            .iter()
            .filter_map(|event| match event {
                Event::Message(received) => Some((received.from, received.message.text.clone())),
                _ => None,
            })
            .collect();
        assert_eq!(
            messages.len(),
            2,
            "the same id from two senders must surface as two messages"
        );
        assert!(
            messages
                .iter()
                .any(|(from, text)| *from == alice.node_id()
                    && text.as_deref() == Some("from alice"))
        );
        assert!(
            messages
                .iter()
                .any(|(from, text)| *from == bob.node_id() && text.as_deref() == Some("from bob"))
        );

        // A local outgoing message may legitimately reuse the same numeric id; it lives in the
        // local-only `(src, msg_id)` namespace and must not be confused with either inbound one.
        receiver
            .send_message(
                Target::Direct(alice.node_id()),
                AppMessage::text(shared_id, 300, "local reply"),
                300,
            )
            .expect("local message");
        assert!(
            receiver
                .pending_msgs
                .contains_key(&(receiver_id, shared_id))
        );
        assert!(
            !receiver
                .pending_msgs
                .contains_key(&(alice.node_id(), shared_id))
        );

        // Each sender's re-encrypted duplicate is suppressed independently...
        let retry_alice = alice
            .retry_message_from(alice.node_id(), shared_id, 400)
            .expect("retry alice");
        deliver_frames(retry_alice, &mut receiver, 400, &mut events);
        let retry_bob = bob
            .retry_message_from(bob.node_id(), shared_id, 500)
            .expect("retry bob");
        deliver_frames(retry_bob, &mut receiver, 500, &mut events);
        assert_eq!(
            events
                .iter()
                .filter(|event| matches!(event, Event::Message(_)))
                .count(),
            2,
            "duplicate deliveries must stay suppressed per sender"
        );
        // ...without touching the unrelated local pending entry.
        assert!(
            receiver
                .pending_msgs
                .contains_key(&(receiver_id, shared_id))
        );
        assert!(receiver.cancel_message(shared_id).0);
    }

    fn resource_chunk_index(out: &Outbound) -> Option<u16> {
        let frame = &out.frame;
        (frame.typ == FrameType::Resource && frame.body.len() >= 11)
            .then(|| u16::from_be_bytes([frame.body[9], frame.body[10]]))
    }

    /// Deliver an A→B frame list, ignoring the initial payload chunks (simulates the companion
    /// radio losing the first paced batch while the manifest gets through) and return B's events.
    fn deliver_after_dropping_initial_chunks(
        frames: Vec<Outbound>,
        phone: &mut Engine,
        now: u64,
        drop_resources: bool,
    ) -> Vec<Event> {
        let mut events = Vec::new();
        for out in frames {
            if drop_resources && out.frame.typ == FrameType::Resource {
                continue;
            }
            let processed = phone.on_frame(out.frame, None, now);
            events.extend(processed.events);
        }
        events
    }

    fn manifest_only_ack_batch(
        phone: &mut Engine,
        sender: NodeId,
        msg_id: u32,
        res_id: u32,
        now: u64,
    ) {
        let ack = crate::services::Ack {
            kind: crate::services::AckKind::ResourceWindow,
            msg_id,
            res_id: Some(res_id),
            next_expected: Some(0),
            bitmap: Some(0),
            timestamp_ms: now,
        };
        let processed = phone.send_ack(sender, ack, now).expect("ack");
        assert!(!processed.outbound.is_empty());
    }

    #[test]
    fn manifest_only_ack_releases_the_lost_initial_batch() {
        // Hardware shape: the sender's manifest arrives, the receiver ACKs the manifest with
        // next_expected=0/bitmap=0, but the initial payload batch was lost. The sender must retransmit
        // that first batch (not only later never-sent chunks) and then complete the transfer.
        let mut sender = engine(161);
        let mut phone = engine(162);
        sender.add_contact(phone.public_identity(), Some("phone".into()));
        phone.add_contact(sender.public_identity(), Some("sender".into()));
        sender.set_resource_pace_interval_ms(12_220);
        let data = vec![17u8; 2_500];
        let res_id = 0xC001_0001u32;
        let msg_id = 0xC001_0002u32;
        let start = sender
            .send_resource(
                Target::Direct(phone.node_id()),
                msg_id,
                res_id,
                ResourceKind::Attachment,
                "image/webp",
                &data,
                0,
            )
            .expect("send");
        let sender_id = sender.node_id();
        // Only the manifest reaches the phone; the initial paced batch is lost.
        let _ = deliver_after_dropping_initial_chunks(start.outbound, &mut phone, 0, true);

        // Receiver asks for chunks 0.. with an empty bitmap.
        manifest_only_ack_batch(&mut phone, sender_id, msg_id, res_id, 6_000);
        let ack_frames = phone
            .send_ack(
                sender_id,
                crate::services::Ack {
                    kind: crate::services::AckKind::ResourceWindow,
                    msg_id,
                    res_id: Some(res_id),
                    next_expected: Some(0),
                    bitmap: Some(0),
                    timestamp_ms: 6_000,
                },
                6_000,
            )
            .expect("ack");
        let mut frames: Vec<Outbound> = Vec::new();
        for out in ack_frames.outbound {
            let applied = sender.on_frame(out.frame, None, 6_000);
            frames.extend(applied.outbound);
        }

        let mut now = 6_000u64;
        let mut repair_seen = false;
        let mut completed = false;
        for _step in 0..300u32 {
            now += 1_000;
            let mut next: Vec<Outbound> = Vec::new();
            let mut emitted: Vec<Outbound> = Vec::new();
            for out in frames.drain(..) {
                if let Some(index) = resource_chunk_index(&out) {
                    if !repair_seen && index < 2 {
                        repair_seen = true;
                    }
                }
                let received = phone.on_frame(out.frame, None, now);
                for ack in received.outbound {
                    let applied = sender.on_frame(ack.frame, None, now);
                    next.extend(applied.outbound);
                }
            }
            let tick = sender.tick(now);
            for out in &tick.outbound {
                if let Some(index) = resource_chunk_index(out) {
                    if !repair_seen && now >= 6_000 && index < 2 {
                        repair_seen = true;
                    }
                }
            }
            emitted.extend(tick.outbound);
            next.extend(emitted);
            let phone_tick = phone.tick(now);
            for ack in phone_tick.outbound {
                let applied = sender.on_frame(ack.frame, None, now);
                next.extend(applied.outbound);
            }
            frames = next;
            if !sender.outgoing.contains_key(&res_id) {
                completed = true;
                break;
            }
        }
        assert!(
            repair_seen,
            "the sender must retransmit the lost initial batch after the manifest-only ACK"
        );
        assert!(
            completed,
            "transfer must complete after the initial batch is repaired (now={now})"
        );
    }

    #[test]
    fn manifest_only_ack_recovers_eight_chunk_window_variant() {
        // Same recovery path with an 8-chunk resource and the receiver's normal 8-chunk/5 s window
        // ACK cadence (small resources complete as soon as the repaired first batch is acked).
        let mut sender = engine(171);
        let mut phone = engine(172);
        sender.add_contact(phone.public_identity(), Some("phone".into()));
        phone.add_contact(sender.public_identity(), Some("sender".into()));
        sender.set_resource_pace_interval_ms(12_220);
        let data = vec![18u8; 1_300];
        let res_id = 0xC002_0001u32;
        let msg_id = 0xC002_0002u32;
        let start = sender
            .send_resource(
                Target::Direct(phone.node_id()),
                msg_id,
                res_id,
                ResourceKind::Attachment,
                "image/webp",
                &data,
                0,
            )
            .expect("send");
        let sender_id = sender.node_id();
        let _ = deliver_after_dropping_initial_chunks(start.outbound, &mut phone, 0, true);
        manifest_only_ack_batch(&mut phone, sender_id, msg_id, res_id, 6_000);
        let ack_frames = phone
            .send_ack(
                sender_id,
                crate::services::Ack {
                    kind: crate::services::AckKind::ResourceWindow,
                    msg_id,
                    res_id: Some(res_id),
                    next_expected: Some(0),
                    bitmap: Some(0),
                    timestamp_ms: 6_000,
                },
                6_000,
            )
            .expect("ack");
        let mut frames: Vec<Outbound> = Vec::new();
        for out in ack_frames.outbound {
            let applied = sender.on_frame(out.frame, None, 6_000);
            frames.extend(applied.outbound);
        }
        let mut now = 6_000u64;
        let mut completed = false;
        for _step in 0..300u32 {
            now += 1_000;
            let mut next: Vec<Outbound> = Vec::new();
            for out in frames.drain(..) {
                let received = phone.on_frame(out.frame, None, now);
                for ack in received.outbound {
                    let applied = sender.on_frame(ack.frame, None, now);
                    next.extend(applied.outbound);
                }
            }
            next.extend(sender.tick(now).outbound);
            let phone_tick = phone.tick(now);
            for ack in phone_tick.outbound {
                let applied = sender.on_frame(ack.frame, None, now);
                next.extend(applied.outbound);
            }
            frames = next;
            if !sender.outgoing.contains_key(&res_id) {
                completed = true;
                break;
            }
        }
        assert!(
            completed,
            "8-chunk manifest-only ACK transfer must complete (now={now})"
        );
    }

    #[test]
    fn reset_mesh_data_keeps_identity_and_counters_but_clears_channels_and_contacts() {
        let mut engine = engine(181);
        let node = engine.node_id();
        let seq = engine.last_seq();
        let channel = engine.add_channel("family", &[7u8; 32]);
        assert!(engine.channels().iter().any(|(id, _)| *id == channel));
        engine.add_contact(
            crate::Identity::from_seed(&[182u8; 32]).public(),
            Some("friend".into()),
        );
        assert!(!engine.known_nodes().is_empty());

        engine.reset_mesh_data();

        assert_eq!(engine.node_id(), node);
        assert_eq!(engine.last_seq(), seq);
        assert!(engine.channels().is_empty());
        assert!(engine.known_nodes().is_empty());
        // The built-in public channel can be re-added immediately after a reset.
        let public = crate::public_channel();
        let id = engine.add_channel(public.name, &public.psk);
        assert_eq!(id, public.id);
        assert_eq!(engine.channels().len(), 1);
    }

    #[test]
    fn persisted_msg_counter_prevents_id_reuse_after_restart() {
        let seed = [7u8; 32];
        let mut a = engine_from_seed(&seed, EngineConfig::client("restart"));
        let first = a.allocate_message_id();
        let snapshot = a.export_state();
        assert_eq!(snapshot.msg_id_epoch, MSG_ID_EPOCH);
        assert_eq!(snapshot.msg_counter, 1);
        assert_eq!(snapshot.last_seq, a.seq);

        // Simulate an app restart: same identity, state restored from the persisted snapshot.
        let mut b = engine_from_seed(&seed, EngineConfig::client("restart"));
        b.import_state(snapshot);
        let second = b.allocate_message_id();
        assert_ne!(
            first, second,
            "a restart must not reuse the previous message id"
        );
        assert!(b.msg_counter > 1);
    }

    #[test]
    fn legacy_snapshot_cannot_rederive_old_message_ids() {
        // Snapshots written before task-16 have no counter/epoch: import must start at the legacy
        // floor with the current epoch so ids issued by old engines (counter 1..N, epoch 0) never
        // reappear.
        let mut e = engine_from_seed(&[8u8; 32], EngineConfig::client("legacy"));
        e.import_state(StateSnapshot {
            contacts: Vec::new(),
            channels: Vec::new(),
            last_seq: 0,
            msg_counter: 0,
            msg_id_epoch: 0,
        });
        let id = e.allocate_message_id();
        assert!(e.msg_counter >= LEGACY_MSG_COUNTER_START);

        let seed = e.identity.seed();
        let legacy_ids: std::collections::HashSet<u32> = (1u32..=32)
            .map(|counter| {
                let mut hasher = Sha256::new();
                hasher.update(b"openmesh/v1/msg-id");
                hasher.update(seed);
                hasher.update(counter.to_be_bytes());
                let digest: [u8; 32] = hasher.finalize().into();
                u32::from_be_bytes([digest[0], digest[1], digest[2], digest[3]])
            })
            .collect();
        assert!(
            !legacy_ids.contains(&id),
            "legacy-derived ids must never be reissued"
        );
    }

    #[test]
    fn stalled_attachment_id_is_not_reused_for_the_next_message() {
        let mut e = engine(13);
        let channel = e.add_channel("media", &[6u8; 32]);
        let image_id = e.allocate_message_id();
        let image = vec![7u8; 400];
        let sent = e
            .send_resource(
                Target::Channel(channel),
                image_id,
                0x1111_2222,
                ResourceKind::Attachment,
                "image/webp",
                &image,
                0,
            )
            .expect("image resource");
        assert!(!sent.outbound.is_empty());
        assert!(
            e.outgoing
                .values()
                .any(|resource| resource.msg_id == image_id)
        );

        let voice_id = e.allocate_message_id();
        assert_ne!(
            image_id, voice_id,
            "the stalled image id must not be reused"
        );
        let voice = vec![8u8; 308];
        e.send_resource(
            Target::Channel(channel),
            voice_id,
            0x3333_4444,
            ResourceKind::Attachment,
            "audio/c2-1300",
            &voice,
            1,
        )
        .expect("voice resource");
    }

    #[test]
    fn resource_pace_hint_limits_tick_release() {
        let mut e = engine(12);
        e.set_resource_pace_interval_ms(10_000);
        let channel = e.add_channel("pace", &[9u8; 32]);
        let data: Vec<u8> = (0..900u32).map(|i| (i % 251) as u8).collect();
        let sent = e
            .send_resource(
                Target::Channel(channel),
                1,
                2,
                ResourceKind::Attachment,
                "image/webp",
                &data,
                0,
            )
            .expect("send");
        let resource_frames = |processed: &Processed| {
            processed
                .outbound
                .iter()
                .filter(|outbound| outbound.frame.typ == FrameType::Resource)
                .count()
        };
        assert_eq!(
            resource_frames(&sent),
            2,
            "only the first paced batch is released"
        );
        assert_eq!(
            resource_frames(&e.tick(1_000)),
            0,
            "interval has not elapsed yet"
        );
        assert_eq!(
            resource_frames(&e.tick(10_000)),
            2,
            "one interval releases one batch"
        );
        assert_eq!(
            resource_frames(&e.tick(20_000)),
            2,
            "the remaining chunks follow"
        );
    }

    fn test_ack(kind: AckKind, msg_id: u32, res_id: Option<u32>, now_ms: u64) -> Ack {
        Ack {
            kind,
            msg_id,
            res_id,
            next_expected: matches!(kind, AckKind::ResourceWindow).then_some(0),
            bitmap: matches!(kind, AckKind::ResourceWindow).then_some(0),
            timestamp_ms: now_ms,
        }
    }

    fn deliver_test_ack(from: &mut Engine, to: &mut Engine, ack: Ack) -> Processed {
        let now_ms = ack.timestamp_ms;
        let processed = from
            .send_ack(to.node_id(), ack, now_ms)
            .expect("build test ack");
        assert_eq!(processed.outbound.len(), 1);
        to.on_frame(processed.outbound[0].frame.clone(), None, now_ms)
    }

    fn test_ack_count(processed: &Processed, kind: AckKind) -> usize {
        processed
            .events
            .iter()
            .filter(|event| matches!(event, Event::Ack { ack, .. } if ack.kind == kind))
            .count()
    }

    #[test]
    fn direct_acks_require_msg_ref_and_original_recipient() {
        let mut sender = engine(201);
        let mut recipient = engine(202);
        let mut third_party = engine(203);
        sender.add_contact(recipient.public_identity(), None);
        sender.add_contact(third_party.public_identity(), None);
        recipient.add_contact(sender.public_identity(), None);
        third_party.add_contact(sender.public_identity(), None);

        let sent = sender
            .send_text(Target::Direct(recipient.node_id()), "bind this ack", 0)
            .expect("send direct message");
        let msg_id = u32::from_be_bytes(sent.outbound[0].frame.body[1..5].try_into().unwrap());
        let local = sender.node_id();

        let wrong_peer = deliver_test_ack(
            &mut third_party,
            &mut sender,
            test_ack(AckKind::Delivered, msg_id, None, 1),
        );
        assert_eq!(test_ack_count(&wrong_peer, AckKind::Delivered), 0);
        assert!(sender.pending_msgs.contains_key(&(local, msg_id)));

        // msg_ref is outside the AEAD payload but is not part of its tag: corrupting it must not
        // let an otherwise valid ACK bind to a different clear-text reference.
        let mut mismatched = recipient
            .send_ack(
                sender.node_id(),
                test_ack(AckKind::Delivered, msg_id, None, 2),
                2,
            )
            .expect("build mismatched ack");
        mismatched.outbound[0].frame.body[1..5].copy_from_slice(&(msg_id ^ 0x80).to_be_bytes());
        let mismatched = sender.on_frame(mismatched.outbound[0].frame.clone(), None, 2);
        assert_eq!(test_ack_count(&mismatched, AckKind::Delivered), 0);
        assert!(sender.pending_msgs.contains_key(&(local, msg_id)));

        let delivered = deliver_test_ack(
            &mut recipient,
            &mut sender,
            test_ack(AckKind::Delivered, msg_id, None, 3),
        );
        assert_eq!(test_ack_count(&delivered, AckKind::Delivered), 1);
        assert!(!sender.pending_msgs.contains_key(&(local, msg_id)));

        let wrong_read = deliver_test_ack(
            &mut third_party,
            &mut sender,
            test_ack(AckKind::Read, msg_id, None, 4),
        );
        assert_eq!(test_ack_count(&wrong_read, AckKind::Read), 0);

        // The intended recipient may still send read after delivered cleared the retry entry.
        let read = deliver_test_ack(
            &mut recipient,
            &mut sender,
            test_ack(AckKind::Read, msg_id, None, 5),
        );
        assert_eq!(test_ack_count(&read, AckKind::Read), 1);
    }

    #[test]
    fn resource_id_allocation_skips_active_and_zero_candidates() {
        let mut sender = engine(207);
        let recipient = engine(208);
        sender.add_contact(recipient.public_identity(), None);
        let active = 0xC011_1DE0;
        sender
            .send_resource(
                Target::Direct(recipient.node_id()),
                0xC011_0001,
                active,
                ResourceKind::Attachment,
                "application/octet-stream",
                &[1u8; 200],
                0,
            )
            .expect("start active resource");

        let rejected = sender.send_resource(
            Target::Direct(recipient.node_id()),
            0xC011_0002,
            active,
            ResourceKind::Attachment,
            "application/octet-stream",
            &[2u8; 200],
            1,
        );
        assert!(matches!(rejected, Err(Error::Malformed(_))));

        let fresh = 0xC011_0003;
        let mut candidates = [active, 0, fresh].into_iter();
        let allocated = sender
            .allocate_res_id_with(|| candidates.next().expect("deterministic candidate sequence"));
        assert_eq!(allocated, fresh);
        assert!(sender.outgoing.contains_key(&active));
        assert!(!sender.outgoing.contains_key(&allocated));
    }

    #[test]
    fn active_resource_collision_is_not_acknowledged_or_mixed() {
        let mut original = engine(209);
        let mut receiver = engine(210);
        original.add_contact(receiver.public_identity(), None);
        receiver.add_contact(original.public_identity(), None);
        let res_id = 0xC011_1000;
        let original_msg = 0xC011_1001;
        let colliding_msg = 0xC011_1002;
        let start = original
            .send_resource(
                Target::Direct(receiver.node_id()),
                original_msg,
                res_id,
                ResourceKind::Attachment,
                "application/octet-stream",
                &[1u8; 200],
                0,
            )
            .expect("start original resource");
        let original_manifest = start
            .outbound
            .iter()
            .find(|out| out.frame.typ == FrameType::Data)
            .expect("original manifest")
            .frame
            .clone();
        let original_chunk = start
            .outbound
            .iter()
            .find(|out| out.frame.typ == FrameType::Resource)
            .expect("original chunk")
            .frame
            .clone();
        let _ = receiver.on_frame(original_manifest, None, 0);
        let key = (original.node_id(), res_id);
        let expected_manifest = receiver
            .incoming
            .get(&key)
            .expect("original incoming resource")
            .manifest
            .clone();

        // A restarted engine has no active-id entry. Force the 32-bit collision rather than
        // relying on a probabilistic random-id assertion.
        let mut collider = engine(209);
        collider.add_contact(receiver.public_identity(), None);
        collider.set_sequence_floor(original.last_seq());
        let collision = collider
            .send_resource(
                Target::Direct(receiver.node_id()),
                colliding_msg,
                res_id,
                ResourceKind::Attachment,
                "application/octet-stream",
                &[2u8; 200],
                1_000,
            )
            .expect("start forced colliding resource");
        let colliding_manifest = collision
            .outbound
            .iter()
            .find(|out| out.frame.typ == FrameType::Data)
            .expect("colliding manifest")
            .frame
            .clone();
        let rejected = receiver.on_frame(colliding_manifest, None, 1_000);
        assert!(
            rejected
                .outbound
                .iter()
                .all(|out| out.frame.typ != FrameType::Ack),
            "must not ACK the old window"
        );
        assert!(rejected.events.iter().any(|event| {
            matches!(event, Event::Error(message) if message == "mismatched duplicate resource manifest")
        }));
        assert_eq!(
            receiver
                .incoming
                .get(&key)
                .map(|resource| &resource.manifest),
            Some(&expected_manifest)
        );

        let colliding_chunk = collision
            .outbound
            .iter()
            .find(|out| out.frame.typ == FrameType::Resource)
            .expect("colliding chunk")
            .frame
            .clone();
        let rejected = receiver.on_frame(colliding_chunk, None, 1_001);
        assert!(
            rejected
                .outbound
                .iter()
                .all(|out| out.frame.typ != FrameType::Ack)
        );
        assert!(rejected.events.iter().any(|event| {
            matches!(event, Event::Error(message) if message == "resource chunk message mismatch")
        }));
        assert_eq!(
            receiver
                .incoming
                .get(&key)
                .expect("original remains active")
                .receiver
                .received(),
            0,
            "colliding payload must not enter the original reassembly"
        );

        let _ = receiver.on_frame(original_chunk, None, 1_002);
        assert_eq!(
            receiver
                .incoming
                .get(&key)
                .expect("original remains active")
                .receiver
                .received(),
            1,
            "the original chunk remains acceptable"
        );
    }

    #[test]
    fn completed_resource_collision_is_rejected_but_exact_duplicate_is_acked() {
        let sender = engine(214);
        let mut receiver = engine(215);
        receiver.add_contact(sender.public_identity(), None);
        let manifest = ResourceManifest {
            res_id: 0xC011_2000,
            msg_id: 0xC011_2001,
            kind: ResourceKind::Attachment,
            mime: "application/octet-stream".into(),
            total_len: (1 + SEAL_OVERHEAD) as u32,
            chunk_bytes: DEFAULT_CHUNK_BYTES,
            chunk_count: 1,
            sha256: [7u8; 32],
        };
        let key = (sender.node_id(), manifest.res_id);
        receiver
            .completed
            .insert(key, (1_000, None, manifest.clone()));
        let transfer_key = TransferKey::Peer(sender.public_identity());

        let mut mismatched = manifest.clone();
        mismatched.msg_id = 0xC011_2002;
        let mut rejected = Processed::default();
        receiver.begin_incoming_resource(
            sender.node_id(),
            None,
            transfer_key.clone(),
            mismatched.clone(),
            mismatched.msg_id,
            1_100,
            &mut rejected,
        );
        assert!(rejected.outbound.is_empty(), "must not ACK old completion");
        assert!(rejected.events.iter().any(|event| {
            matches!(event, Event::Error(message) if message == "mismatched duplicate resource manifest")
        }));
        assert_eq!(
            receiver
                .completed
                .get(&key)
                .map(|(_, _, manifest)| manifest),
            Some(&manifest)
        );

        let mut duplicate = Processed::default();
        receiver.begin_incoming_resource(
            sender.node_id(),
            None,
            transfer_key,
            manifest.clone(),
            manifest.msg_id,
            1_101,
            &mut duplicate,
        );
        assert_eq!(duplicate.outbound.len(), 1);
        assert_eq!(duplicate.outbound[0].frame.typ, FrameType::Ack);
        assert!(!duplicate.events.iter().any(|event| {
            matches!(event, Event::Error(message) if message.contains("mismatched"))
        }));
    }

    #[test]
    fn duplicate_resource_validation_includes_channel() {
        let sender = engine(218);
        let mut receiver = engine(219);
        receiver.add_contact(sender.public_identity(), None);
        let channel_a = ChannelKey::from_psk(&[31u8; 32], "channel-a").id();
        let channel_b = ChannelKey::from_psk(&[32u8; 32], "channel-b").id();
        let manifest = ResourceManifest {
            res_id: 0xC011_5000,
            msg_id: 0xC011_5001,
            kind: ResourceKind::Attachment,
            mime: "application/octet-stream".into(),
            total_len: (1 + SEAL_OVERHEAD) as u32,
            chunk_bytes: DEFAULT_CHUNK_BYTES,
            chunk_count: 1,
            sha256: [8u8; 32],
        };
        let key = (sender.node_id(), manifest.res_id);
        let transfer_a = TransferKey::Channel {
            id: channel_a,
            key: ChannelKey::from_psk(&[31u8; 32], "channel-a"),
        };
        let transfer_b = TransferKey::Channel {
            id: channel_b,
            key: ChannelKey::from_psk(&[32u8; 32], "channel-b"),
        };
        let mut accepted = Processed::default();
        receiver.begin_incoming_resource(
            sender.node_id(),
            Some(channel_a),
            transfer_a,
            manifest.clone(),
            manifest.msg_id,
            1_000,
            &mut accepted,
        );
        assert_eq!(
            receiver.incoming.get(&key).map(|resource| resource.channel),
            Some(Some(channel_a))
        );

        let mut active_collision = Processed::default();
        receiver.begin_incoming_resource(
            sender.node_id(),
            Some(channel_b),
            transfer_b.clone(),
            manifest.clone(),
            manifest.msg_id,
            1_001,
            &mut active_collision,
        );
        assert!(active_collision.outbound.is_empty());
        assert!(active_collision.events.iter().any(|event| {
            matches!(event, Event::Error(message) if message == "mismatched duplicate resource manifest")
        }));
        assert_eq!(
            receiver.incoming.get(&key).map(|resource| resource.channel),
            Some(Some(channel_a))
        );

        let chunk = Frame {
            typ: FrameType::Resource,
            flags: Flags::from_bits(Flags::ENCRYPTED),
            ttl: DEFAULT_TTL,
            src: sender.node_id(),
            dst: channel_b,
            seq: 1,
            body: chunk_body(manifest.msg_id, manifest.res_id, 0, &[0u8; 29]),
        };
        let mut wrong_channel_chunk = Processed::default();
        receiver.process_incoming_chunk(&chunk, 1_002, &mut wrong_channel_chunk);
        assert_eq!(
            receiver
                .incoming
                .get(&key)
                .expect("active channel-a resource")
                .receiver
                .received(),
            0
        );

        let original = receiver
            .incoming
            .remove(&key)
            .expect("move active resource to completed cache");
        receiver
            .completed
            .insert(key, (1_000, Some(channel_a), original.manifest));
        let mut completed_collision = Processed::default();
        receiver.begin_incoming_resource(
            sender.node_id(),
            Some(channel_b),
            transfer_b,
            manifest.clone(),
            manifest.msg_id,
            1_003,
            &mut completed_collision,
        );
        assert!(completed_collision.outbound.is_empty());
        assert!(completed_collision.events.iter().any(|event| {
            matches!(event, Event::Error(message) if message == "mismatched duplicate resource manifest")
        }));
        assert_eq!(
            receiver.completed.get(&key).map(|(_, channel, _)| *channel),
            Some(Some(channel_a))
        );
    }

    #[test]
    fn restarted_resource_collision_cannot_complete_a_different_payload() {
        fn exchange(
            frames: Vec<Outbound>,
            sender: &mut Engine,
            receiver: &mut Engine,
            now: u64,
        ) -> (Vec<Event>, Vec<Event>, usize) {
            let mut received_events = Vec::new();
            let mut sender_events = Vec::new();
            let mut ack_frames = 0;
            for outbound in frames {
                let processed = receiver.on_frame(outbound.frame, None, now);
                received_events.extend(processed.events);
                ack_frames += processed
                    .outbound
                    .iter()
                    .filter(|out| out.frame.typ == FrameType::Ack)
                    .count();
                for ack in processed
                    .outbound
                    .into_iter()
                    .filter(|out| out.frame.typ == FrameType::Ack)
                {
                    let processed = sender.on_frame(ack.frame, None, now);
                    sender_events.extend(processed.events);
                }
            }
            (received_events, sender_events, ack_frames)
        }

        let mut before_restart = engine(216);
        let mut receiver = engine(217);
        before_restart.add_contact(receiver.public_identity(), None);
        receiver.add_contact(before_restart.public_identity(), None);
        let res_id = 0xC011_4000;
        let first_msg = 0xC011_4001;
        let first_payload = vec![1u8; 200];
        let first = before_restart
            .send_resource(
                Target::Direct(receiver.node_id()),
                first_msg,
                res_id,
                ResourceKind::Attachment,
                "application/octet-stream",
                &first_payload,
                0,
            )
            .expect("first resource");
        let (received, sent, acks) =
            exchange(first.outbound, &mut before_restart, &mut receiver, 0);
        assert!(received.iter().any(|event| matches!(
            event,
            Event::ResourceReceived { data, .. } if *data == first_payload
        )));
        assert!(sent.iter().any(|event| matches!(
            event,
            Event::ResourceSent { res_id: id, .. } if *id == res_id
        )));
        assert!(acks > 0);
        assert!(!before_restart.outgoing.contains_key(&res_id));
        let snapshot = before_restart.export_state();

        // Rebuild with the same identity/snapshot, but force the collision explicitly so this test
        // has no random inequality assertion. Neither a stale manifest ACK nor cached-chunk ACK may
        // complete the different payload under task-11's msg_id guards.
        let mut restarted = engine(216);
        restarted.import_state(snapshot);
        restarted.set_sequence_floor(before_restart.last_seq());
        let second_msg = 0xC011_4002;
        let second_payload = vec![2u8; 200];
        let collision = restarted
            .send_resource(
                Target::Direct(receiver.node_id()),
                second_msg,
                res_id,
                ResourceKind::Attachment,
                "application/octet-stream",
                &second_payload,
                1_000,
            )
            .expect("forced collision resource");
        let (received, sent, acks) =
            exchange(collision.outbound, &mut restarted, &mut receiver, 1_000);
        assert_eq!(acks, 0, "mismatched cached resource must not be ACKed");
        assert!(!received.iter().any(|event| matches!(
            event,
            Event::ResourceReceived { data, .. } if *data == second_payload
        )));
        assert!(
            !sent
                .iter()
                .any(|event| matches!(event, Event::ResourceSent { .. }))
        );
        assert!(restarted.outgoing.contains_key(&res_id));

        // The production allocator obtains this fresh id from OsRng; use an explicit distinct value
        // here to test delivery deterministically rather than making a probabilistic assertion.
        let fresh_res_id = 0xC011_4003;
        let fresh = restarted
            .send_resource(
                Target::Direct(receiver.node_id()),
                0xC011_4004,
                fresh_res_id,
                ResourceKind::Attachment,
                "application/octet-stream",
                &second_payload,
                2_000,
            )
            .expect("fresh-id resource");
        let (received, sent, acks) = exchange(fresh.outbound, &mut restarted, &mut receiver, 2_000);
        assert!(acks > 0);
        assert!(received.iter().any(|event| matches!(
            event,
            Event::ResourceReceived { data, .. } if *data == second_payload
        )));
        assert!(sent.iter().any(|event| matches!(
            event,
            Event::ResourceSent { res_id: id, .. } if *id == fresh_res_id
        )));
        assert!(!restarted.outgoing.contains_key(&fresh_res_id));
    }

    #[test]
    fn resource_acks_require_manifest_msg_id_and_sender() {
        let mut sender = engine(211);
        let mut recipient = engine(212);
        let mut third_party = engine(213);
        sender.add_contact(recipient.public_identity(), None);
        sender.add_contact(third_party.public_identity(), None);
        recipient.add_contact(sender.public_identity(), None);
        third_party.add_contact(sender.public_identity(), None);
        let msg_id = 0xA11A_0001;
        let res_id = 0xB22B_0002;
        sender
            .send_resource(
                Target::Direct(recipient.node_id()),
                msg_id,
                res_id,
                ResourceKind::Attachment,
                "application/octet-stream",
                &[7u8; 400],
                0,
            )
            .expect("start resource");
        assert!(sender.outgoing.contains_key(&res_id));

        let stale_window = deliver_test_ack(
            &mut recipient,
            &mut sender,
            test_ack(AckKind::ResourceWindow, msg_id ^ 1, Some(res_id), 1),
        );
        assert!(test_ack_count(&stale_window, AckKind::ResourceWindow) == 0);
        assert_eq!(sender.stats.window_acks_rx, 0);
        assert!(sender.outgoing.contains_key(&res_id));

        let wrong_peer = deliver_test_ack(
            &mut third_party,
            &mut sender,
            test_ack(AckKind::ResourceComplete, msg_id, Some(res_id), 2),
        );
        assert!(
            !wrong_peer
                .events
                .iter()
                .any(|event| matches!(event, Event::ResourceSent { .. }))
        );
        assert!(sender.outgoing.contains_key(&res_id));

        let stale_complete = deliver_test_ack(
            &mut recipient,
            &mut sender,
            test_ack(AckKind::ResourceComplete, msg_id ^ 1, Some(res_id), 3),
        );
        assert!(
            !stale_complete
                .events
                .iter()
                .any(|event| matches!(event, Event::ResourceSent { .. }))
        );
        assert!(sender.outgoing.contains_key(&res_id));

        let complete = deliver_test_ack(
            &mut recipient,
            &mut sender,
            test_ack(AckKind::ResourceComplete, msg_id, Some(res_id), 4),
        );
        assert_eq!(
            complete
                .events
                .iter()
                .filter(
                    |event| matches!(event, Event::ResourceSent { res_id: id, .. } if *id == res_id)
                )
                .count(),
            1
        );
        assert!(!sender.outgoing.contains_key(&res_id));
    }

    #[test]
    fn ack_recipients_are_bounded_expire_and_reset() {
        let peer = engine(221).node_id();
        let mut e = engine(222);
        for index in 0..=SEEN_MSG_CAPACITY as u32 {
            e.remember_ack_recipient(index + 1, peer, u64::from(index));
        }
        assert_eq!(e.ack_recipients.len(), SEEN_MSG_CAPACITY);
        assert!(!e.ack_recipients.contains_key(&1));
        assert!(
            e.ack_recipients
                .contains_key(&(SEEN_MSG_CAPACITY as u32 + 1))
        );

        let mut expiring = engine(223);
        expiring.remember_ack_recipient(42, peer, 0);
        assert!(expiring.ack_recipient_matches(42, peer));
        expiring.prune_seen(SEEN_MSG_TTL_MS);
        assert!(!expiring.ack_recipient_matches(42, peer));

        expiring.remember_ack_recipient(43, peer, SEEN_MSG_TTL_MS);
        expiring.reset_mesh_data();
        assert!(expiring.ack_recipients.is_empty());
    }

    fn manifest_frame(frame: &Frame) -> bool {
        frame.typ == FrameType::Data
            && frame
                .body
                .first()
                .is_some_and(|flags| flags & PAYLOAD_IS_MANIFEST != 0)
    }

    #[test]
    fn partial_incoming_resource_expires_and_can_restart() {
        let mut sender = engine(220);
        let mut receiver = engine(221);
        sender.add_contact(receiver.public_identity(), None);
        receiver.add_contact(sender.public_identity(), None);

        let sent = sender
            .send_resource(
                Target::Direct(receiver.node_id()),
                1,
                77,
                ResourceKind::Attachment,
                "application/octet-stream",
                &[1u8; 400],
                0,
            )
            .expect("send");
        let manifest = sent
            .outbound
            .iter()
            .find(|outbound| manifest_frame(&outbound.frame))
            .expect("manifest")
            .frame
            .clone();

        receiver.on_frame(manifest.clone(), None, 0);
        assert_eq!(
            receiver.incoming.len(),
            1,
            "manifest opens a partial transfer"
        );

        // No chunks: after the idle deadline the abandoned transfer must be dropped.
        receiver.tick(INCOMING_RESOURCE_IDLE_MS + 1);
        assert!(
            receiver.incoming.is_empty(),
            "an idle partial resource must not be retained forever"
        );

        // After expiry a new transfer must start normally (state is not stuck on the stale id).
        let later = INCOMING_RESOURCE_IDLE_MS + 2;
        let sent_again = sender
            .send_resource(
                Target::Direct(receiver.node_id()),
                2,
                78,
                ResourceKind::Attachment,
                "application/octet-stream",
                &[3u8; 400],
                later,
            )
            .expect("send again");
        let manifest_again = sent_again
            .outbound
            .iter()
            .find(|outbound| manifest_frame(&outbound.frame))
            .expect("second manifest")
            .frame
            .clone();
        let processed = receiver.on_frame(manifest_again, None, later);
        assert_eq!(receiver.incoming.len(), 1);
        assert!(
            processed
                .events
                .iter()
                .any(|event| matches!(event, Event::ResourceProgress { .. }))
        );
    }

    #[test]
    fn store_offers_rotate_through_all_envelopes() {
        let mut config = EngineConfig::client("relay");
        config.role = Role::Relay(RelayConfig {
            store_capacity: 64,
            store_ttl_ms: 600_000,
            max_frames_per_min: 120,
        });
        config.caps |= crate::services::caps::STORE;
        let mut relay = engine_from_seed(&[240u8; 32], config);
        let peer = NodeId::new([7; 8]);
        let total = MAX_STORE_OFFER_IDS as u32 + 4;
        for msg_id in 0..total {
            let stored = StoredEnvelope {
                msg_id,
                dst: peer,
                src: NodeId::new([9; 8]),
                frame_type: 1,
                flags: 1,
                seq: msg_id,
                body: vec![1, 2, 3],
                stored_at_ms: 0,
                expires_at_ms: 0,
            };
            assert!(relay.store.push_evicting(stored, 0));
        }

        let mut offered = HashSet::new();
        let mut now = 0u64;
        for _ in 0..3 {
            now += STORE_OFFER_INTERVAL_MS + 1;
            let mut out = Processed::default();
            relay.maybe_offer_store(peer, now, &mut out);
            for outbound in &out.outbound {
                if outbound.frame.typ == FrameType::StoreOffer {
                    let offer: StoreOffer =
                        cbor_from_bytes(&outbound.frame.body).expect("offer decodes");
                    offered.extend(offer.ids);
                }
            }
        }
        assert_eq!(
            offered.len(),
            total as usize,
            "successive offers must cover every retained envelope"
        );
    }

    #[test]
    fn store_offers_are_not_suppressed_by_another_senders_message_id() {
        let mut receiver = engine(230);
        let relay = engine(231);
        receiver.add_contact(relay.public_identity(), None);
        // A message with id 77 from some other sender has been seen already.
        receiver.mark_seen_ref(77, 0);

        let offer = StoreOffer {
            ids: vec![77],
            count: 1,
        };
        let frame = Frame {
            typ: FrameType::StoreOffer,
            flags: Flags::from_bits(Flags::PRIORITY),
            ttl: DEFAULT_TTL,
            src: relay.node_id(),
            dst: receiver.node_id(),
            seq: 1,
            body: cbor_bytes(&offer),
        };
        let mut out = Processed::default();
        receiver.process_store_offer(&frame, &mut out);
        let want_frame = out
            .outbound
            .iter()
            .find(|outbound| outbound.frame.typ == FrameType::StoreWant)
            .expect("a want must be emitted even though this id was seen from another sender")
            .frame
            .clone();
        let want: StoreWant = cbor_from_bytes(&want_frame.body).expect("want decodes");
        assert!(want.ids.contains(&77));
    }

    #[test]
    fn incoming_partial_resource_count_is_bounded() {
        let mut sender = engine(222);
        let mut receiver = engine(223);
        sender.add_contact(receiver.public_identity(), None);
        receiver.add_contact(sender.public_identity(), None);

        let manifests: Vec<Frame> = (1..=MAX_INCOMING_RESOURCES as u32 + 4)
            .map(|index| {
                let sent = sender
                    .send_resource(
                        Target::Direct(receiver.node_id()),
                        index,
                        index * 7 + 1,
                        ResourceKind::Attachment,
                        "application/octet-stream",
                        &[2u8; 200],
                        u64::from(index),
                    )
                    .expect("send");
                sent.outbound
                    .iter()
                    .find(|outbound| manifest_frame(&outbound.frame))
                    .expect("manifest")
                    .frame
                    .clone()
            })
            .collect();

        let mut rejected = 0;
        for manifest in &manifests {
            let before = receiver.stats().dropped_frames;
            receiver.on_frame(manifest.clone(), None, 0);
            if receiver.stats().dropped_frames > before {
                rejected += 1;
            }
        }
        assert_eq!(receiver.incoming.len(), MAX_INCOMING_RESOURCES);
        assert!(
            rejected >= 4,
            "manifests above the partial-transfer cap must be dropped"
        );
    }
}
