//! # openmesh-ffi — UniFFI surface for OpenMesh mobile clients
//!
//! Thin, typed wrapper over [`openmesh_core`] for Android (`apps/android`) and, later, iOS. The
//! normative contract is `docs/design/android-ga.md` §1.
//!
//! Design rules enforced here:
//!
//! * one [`OpenMeshNode`] per local identity, backed by `Arc<Mutex<Engine>>` and `Send + Sync`;
//! * every method takes `&self`, no callbacks into platform code and no panics across the
//!   boundary (all failures map to [`FfiError`]);
//! * time is always passed in (`nowMs`) — the engine never reads the wall clock;
//! * the identity seed is copied at construction and never returned;
//! * attachments are encapsulated: [`OpenMeshNode::send_attachment`] creates the message,
//!   manifest and resource transfer and returns the events plus outbound frames;
//! * engine state export/import is opaque JSON (`export_state`/`import_state`), while message
//!   history lives in the app's database.

#![warn(missing_docs)]

uniffi::setup_scaffolding!();

mod pages;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use base64::Engine as _;
use sha2::{Digest, Sha256};

use openmesh_core::regulatory::{self, RegulatoryOverride};
use openmesh_core::util;
use openmesh_core::{
    Ack, AckKind, AppMessage, AttachmentRef, Engine, EngineConfig, Error, Event, Identity,
    LinkInfo, MessageKind, NodeClass, NodeId, NodeInfo, Position, Processed, PublicIdentity,
    RelayConfig, ResourceKind, Role, SendMode, StateSnapshot, Target,
};
use openmesh_voice::{VoiceError, VoiceTier};

/// Accepted identity seed length (32 bytes).
pub const SEED_LEN: usize = 32;
/// Maximum OMP frame accepted by [`OpenMeshNode::ingest_frame`] (240 bytes).
pub const MAX_FRAME_LEN: usize = openmesh_core::MTU;
/// (filename, duration_ms) remembered from an attachment message until its resource completes.
///
/// Keyed by `(sender, msg_id)`: ids are only unique per sender (ADR-0015 §2.2).
type IncomingAttachmentMeta = (Option<String>, Option<u64>);
/// Message id and MIME of one outgoing resource transfer, for progress/sent events.
#[derive(Clone, Debug)]
struct OutgoingResourceMeta {
    msg_id: u32,
    mime: String,
}
/// Chunk size advertised in outgoing attachment references (matches PROTOCOL.md §9).
const ATTACHMENT_CHUNK_BYTES: u16 = 180;
/// Relay store-and-forward window used when `storeForward` is enabled.
const RELAY_STORE_CAPACITY: usize = 256;

fn to_u64(value: i64, what: &str) -> Result<u64, FfiError> {
    u64::try_from(value).map_err(|_| FfiError::invalid(format!("{what} must not be negative")))
}

fn to_u32(value: i64, what: &str) -> Result<u32, FfiError> {
    u32::try_from(value)
        .map_err(|_| FfiError::invalid(format!("{what} is out of range (expected 0..=4294967295)")))
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

fn b64_decode(value: &str) -> Option<Vec<u8>> {
    let value = value.trim();
    base64::engine::general_purpose::STANDARD
        .decode(value)
        .ok()
        .or_else(|| {
            base64::engine::general_purpose::URL_SAFE_NO_PAD
                .decode(value)
                .ok()
        })
}

fn b64_url(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn url_encode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Types (docs/design/android-ga.md §1)
// ---------------------------------------------------------------------------------------------

/// Engine configuration supplied at construction time.
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiConfig {
    /// Display name announced to the mesh (max 32 UTF-8 bytes).
    pub name: String,
    /// `client`, `repeater`, `gateway` or `tracker`.
    pub node_class: String,
    /// LoRa profile (`LONG_SLOW`, `LONG_FAST`, `MEDIUM_FAST`, `SHORT_FAST`, `SHORT_TURBO`).
    pub profile: String,
    /// Regulatory region (`EU868`, `EU433`, `US915`, `AU915`, `IN865`, `KR920`, `AS923`).
    pub region: String,
    /// Enable store-and-forward for other nodes (repeater/gateway behaviour).
    pub store_forward: bool,
    /// Accept and decrypt channel traffic.
    pub accept_channels: bool,
    /// Announce period in seconds (minimum 300).
    pub announce_interval_s: i64,
}

impl Default for FfiConfig {
    fn default() -> Self {
        Self {
            name: "openmesh".to_string(),
            node_class: "client".to_string(),
            profile: "MEDIUM_FAST".to_string(),
            region: "EU868".to_string(),
            store_forward: false,
            accept_channels: true,
            announce_interval_s: 1800,
        }
    }
}

/// Destination of an application message.
#[derive(Clone, Debug, uniffi::Enum)]
pub enum FfiTarget {
    /// Direct, end-to-end encrypted message to one node (hex node id).
    Direct {
        /// 8-byte node id, lowercase hex.
        node_id_hex: String,
    },
    /// Group message to a joined channel (hex channel id).
    Channel {
        /// 8-byte channel id, lowercase hex.
        channel_id_hex: String,
    },
}

/// Preferred transmission mode of one outbound frame.
#[derive(Clone, Debug, uniffi::Enum)]
pub enum FfiSendMode {
    /// Broadcast on every interface.
    Flood,
    /// Point-to-point to the peer if the link exists (hex node id), otherwise flood.
    Direct {
        /// Neighbour node id, lowercase hex.
        peer_hex: String,
    },
}

/// One OMP frame to put on the air, in order.
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiOutbound {
    /// Encoded OMP/1 frame (at most 240 bytes).
    pub frame: Vec<u8>,
    /// Preferred transmission mode.
    pub mode: FfiSendMode,
}

/// A node the engine has learned about.
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiNode {
    /// 8-byte node id, lowercase hex.
    pub node_id_hex: String,
    /// Announced display name (may be empty).
    pub name: String,
    /// `client`, `repeater`, `gateway`, `room_server` or `tracker`.
    pub class: String,
    /// Capability strings (`relay`, `store`, `gps`, `wifi`, `ethernet`, `ble`, `usb`, ...).
    pub caps: Vec<String>,
    /// Announce hop count when known.
    pub hops: i32,
    /// Unix milliseconds when the node was last heard (embedder time).
    pub last_seen_ms: i64,
    /// RSSI in dBm when known.
    pub rssi: Option<i32>,
    /// SNR in dB when known.
    pub snr: Option<f64>,
    /// Battery percentage from telemetry when known.
    pub battery_pct: Option<i32>,
    /// Last reported latitude in degrees when known.
    pub lat: Option<f64>,
    /// Last reported longitude in degrees when known.
    pub lon: Option<f64>,
}

/// A channel invitation: returned once by create/join with the PSK.
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiChannel {
    /// 8-byte channel id, lowercase hex.
    pub channel_id_hex: String,
    /// Human-readable channel name.
    pub name: String,
    /// `openmesh://channel?...` invite URL (contains the PSK; share via QR).
    pub invite_url: String,
    /// Base64 32-byte channel key — returned once, never persisted by the FFI layer.
    pub psk_b64: String,
}

/// A joined channel (no PSK).
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiChannelInfo {
    /// 8-byte channel id, lowercase hex.
    pub channel_id_hex: String,
    /// Human-readable channel name.
    pub name: String,
    /// `openmesh://channel?...` invite URL for sharing.
    pub invite_url: String,
}

/// Engine counters for the status screen.
#[derive(Clone, Copy, Debug, uniffi::Record)]
pub struct FfiStats {
    /// Frames emitted for transmission.
    pub tx_frames: i64,
    /// Frames received and processed.
    pub rx_frames: i64,
    /// Frames re-broadcast for other nodes.
    pub forwarded: i64,
    /// Frames dropped (malformed, invalid signature, unknown sender, exhausted TTL, ...).
    pub dropped: i64,
    /// Known nodes in the peer book.
    pub nodes: i64,
    /// Joined channels.
    pub channels: i64,
    /// Best-effort transmitted airtime in milliseconds.
    pub airtime_ms: i64,
    /// Effective duty cycle used by the engine (override or region default); `null` for fair-use
    /// regions with no numeric limit.
    pub effective_duty_pct: Option<i32>,
}

/// One event produced by the engine.
#[derive(Clone, Debug, uniffi::Enum)]
pub enum FfiEvent {
    /// A direct message was received and decrypted.
    Message {
        /// Sender node id, lowercase hex.
        from: String,
        /// Message id chosen by the sender.
        msg_id: i64,
        /// Application message kind: `text`, `position`, `attachment`, `group_invite`,
        /// `telemetry` or `control`.
        ///
        /// Flow-C page requests arrive as `control` messages with text `OM/page/1 ...`; the
        /// client should hide all control chatter from the chat UI and may parse the text with
        /// `openmesh_page_request_parse` when it serves cached pages.
        kind: String,
        /// Text payload when the message carries text.
        text: Option<String>,
        /// Local (embedder) time when the event was produced, in Unix milliseconds.
        received_at_ms: i64,
        /// Channel id when the message arrived on a channel.
        channel: Option<String>,
    },
    /// A channel/group message was received, decrypted and signature-verified.
    GroupMessage {
        /// Channel id, lowercase hex.
        channel: String,
        /// Sender node id, lowercase hex.
        from: String,
        /// Message id.
        msg_id: i64,
        /// Application message kind (`text`, `position`, `attachment`, `group_invite`,
        /// `telemetry` or `control`).
        kind: String,
        /// Text payload when present.
        text: Option<String>,
    },
    /// A delivery/read/resource acknowledgement arrived.
    Ack {
        /// Message being acknowledged.
        msg_id: i64,
        /// `delivered`, `read`, `resource_window` or `resource_complete`.
        kind: String,
    },
    /// A node was discovered or refreshed.
    NodeSeen {
        /// The node as currently known.
        node: FfiNode,
    },
    /// A position report was received.
    Position {
        /// Reporting node id, lowercase hex.
        from: String,
        /// Channel id when it arrived on a channel.
        channel: Option<String>,
        /// Latitude in degrees.
        lat: f64,
        /// Longitude in degrees.
        lon: f64,
        /// Altitude in metres when known.
        alt_m: Option<i32>,
        /// Horizontal accuracy in metres when known.
        accuracy_m: Option<i32>,
        /// Speed in cm/s when known.
        speed_cm_s: Option<i32>,
        /// Heading in degrees when known.
        heading_deg: Option<i32>,
        /// Fix timestamp in Unix milliseconds.
        timestamp_ms: i64,
    },
    /// An infrastructure node reported telemetry.
    Telemetry {
        /// Reporting node (with battery/position merged when known).
        node: FfiNode,
    },
    /// Progress of an incoming or outgoing resource transfer.
    ResourceProgress {
        /// Peer the transfer is with, lowercase hex.
        peer: String,
        /// Message that owns the resource (resolved from the incoming manifest when available,
        /// otherwise 0).
        msg_id: i64,
        /// Resource id.
        res_id: i64,
        /// Chunks received/accepted so far.
        received: i64,
        /// Total chunks expected.
        total: i64,
        /// MIME type from the resource manifest when known.
        ///
        /// For incoming transfers this is available from the manifest and includes page MIMEs
        /// (`application/openmesh-page-manifest+cbor`, `application/openmesh-page+cbor`) before
        /// the transfer completes, so callers can route page resources early. For outgoing
        /// transfers it is the MIME passed to [`OpenMeshNode::send_attachment`].
        mime: Option<String>,
        /// Original filename when the transfer was announced by an attachment message.
        filename: Option<String>,
    },
    /// A resource transfer completed, verified and decrypted.
    ResourceReceived {
        /// Sender node id, lowercase hex.
        peer: String,
        /// Channel id when the resource arrived on a channel.
        channel: Option<String>,
        /// Message that owns the resource.
        msg_id: i64,
        /// Resource id of the completed transfer (matches `ResourceProgress.res_id`).
        res_id: i64,
        /// MIME type from the manifest (page manifests and blocks carry
        /// `application/openmesh-page-manifest+cbor` or `application/openmesh-page+cbor`).
        mime: String,
        /// Original filename when known.
        filename: Option<String>,
        /// Decrypted payload (attachment bytes; page block or manifest bytes for page MIMEs;
        /// long text arrives as CBOR).
        data: Vec<u8>,
        /// Audio duration in milliseconds when applicable.
        duration_ms: Option<i64>,
    },
    /// One of our outgoing attachments was fully acknowledged.
    AttachmentSent {
        /// Peer that completed the transfer, lowercase hex.
        peer: String,
        /// Message the attachment belongs to.
        msg_id: i64,
    },
    /// A relay holds envelopes for this node (store-and-forward).
    StoreOffer {
        /// Relay node id, lowercase hex.
        relay: String,
        /// Number of envelopes offered.
        count: i64,
    },
    /// An outgoing message/resource transfer was cancelled locally by the app.
    MessageCancelled {
        /// Message whose transfer was cancelled.
        msg_id: i64,
    },
    /// A non-fatal protocol problem worth surfacing in logs/UI.
    Error {
        /// Plain-language message (never contains secrets).
        message: String,
    },
}

/// Result of feeding input to the engine or originating a message.
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiProcessed {
    /// Events to surface to the UI, in order.
    pub events: Vec<FfiEvent>,
    /// Frames to transmit, in order (each at most 240 bytes).
    pub outbound: Vec<FfiOutbound>,
    /// Message id of the originated message, for send methods only.
    ///
    /// This field is additive to the v0.4.0 `FfiProcessed` table in `android-ga.md` §1: the app
    /// needs the id to key its Room rows before any ack/echo event exists.
    pub msg_id: Option<i64>,
}

/// Errors crossing the FFI boundary (mapped to a Kotlin exception hierarchy).
#[derive(Clone, Debug, thiserror::Error, uniffi::Error)]
pub enum FfiError {
    /// A caller-supplied value (node id, seed, config, JSON) is invalid.
    #[error("invalid argument: {msg}")]
    InvalidArgument {
        /// Plain-language reason.
        msg: String,
    },
    /// The peer identity is not in the peer book yet (wait for an announce or add a contact).
    #[error("unknown peer: {msg}")]
    UnknownPeer {
        /// Plain-language reason.
        msg: String,
    },
    /// A frame or payload exceeded the protocol limit.
    #[error("payload too large: {msg}")]
    PayloadTooLarge {
        /// Plain-language reason.
        msg: String,
    },
    /// The core rejected the operation or the FFI layer hit an internal problem.
    #[error("internal error: {msg}")]
    Internal {
        /// Plain-language reason.
        msg: String,
    },
}

impl FfiError {
    fn invalid(msg: impl Into<String>) -> Self {
        Self::InvalidArgument { msg: msg.into() }
    }

    fn internal(msg: impl Into<String>) -> Self {
        Self::Internal { msg: msg.into() }
    }
}

// ---------------------------------------------------------------------------------------------
// Object
// ---------------------------------------------------------------------------------------------

/// A local OpenMesh node: protocol engine plus the small amount of app-level state the FFI
/// layer needs (channel keys for invite URLs, message/resource correlations).
#[derive(uniffi::Object)]
pub struct OpenMeshNode {
    engine: Mutex<Engine>,
    config: Mutex<FfiConfig>,
    node_id_hex: String,
    public_identity: Vec<u8>,
    last_now_ms: AtomicU64,
    /// Outgoing resource id → message id and MIME, for `ResourceProgress`/`AttachmentSent`.
    outgoing_resources: Mutex<HashMap<u32, OutgoingResourceMeta>>,
    /// Received attachment `(sender, msg_id)` → (filename, duration_ms), for `ResourceReceived`.
    incoming_attachments: Mutex<HashMap<(NodeId, u32), IncomingAttachmentMeta>>,
    /// Received direct `(sender, msg_id)` pairs, for read receipts (`markRead`/`markReadFrom`).
    received_from: Mutex<HashSet<(NodeId, u32)>>,
    /// Channel id → PSK, so channel invite URLs can be regenerated.
    channel_keys: Mutex<HashMap<NodeId, [u8; 32]>>,
    /// Events produced by synchronous calls that return a plain value (e.g. `cancelMessage`), delivered
    /// on the next call that returns an `FfiProcessed` so the UI's event callback sees them.
    pending_events: Mutex<Vec<Event>>,
}

impl fmt::Debug for OpenMeshNode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Never print key material; the node id and public identity are public.
        f.debug_struct("OpenMeshNode")
            .field("node_id", &self.node_id_hex)
            .finish_non_exhaustive()
    }
}

#[uniffi::export]
impl OpenMeshNode {
    /// Create a node from a 32-byte identity seed and configuration.
    ///
    /// The seed must come from the platform CSPRNG and be stored encrypted by the app; it is
    /// copied into the engine and never returned by any method.
    #[uniffi::constructor]
    pub fn new(seed: Vec<u8>, config: FfiConfig) -> Result<Arc<Self>, FfiError> {
        if seed.len() != SEED_LEN {
            return Err(FfiError::invalid(format!(
                "seed must be {SEED_LEN} bytes, got {}",
                seed.len()
            )));
        }
        validate_config(&config)?;
        let mut seed_bytes = [0u8; SEED_LEN];
        seed_bytes.copy_from_slice(&seed);
        drop(seed);
        let identity = Identity::from_seed(&seed_bytes);
        let public_identity = identity.public();
        let node_id_hex = public_identity.node_id.to_hex();
        let engine_config = engine_config_for(&config)?;
        let engine = Engine::new(identity, engine_config);
        Ok(Arc::new(Self {
            engine: Mutex::new(engine),
            config: Mutex::new(config),
            node_id_hex,
            public_identity: public_identity.to_bytes().to_vec(),
            last_now_ms: AtomicU64::new(0),
            outgoing_resources: Mutex::new(HashMap::new()),
            incoming_attachments: Mutex::new(HashMap::new()),
            received_from: Mutex::new(HashSet::new()),
            channel_keys: Mutex::new(HashMap::new()),
            pending_events: Mutex::new(Vec::new()),
        }))
    }

    /// This node's self-certifying id as lowercase hex (16 characters).
    pub fn node_id(&self) -> String {
        self.node_id_hex.clone()
    }

    /// The 72-byte public identity (`node_id || Ed25519 public || X25519 public`), base64.
    ///
    /// Public data: share it via the contact QR/invite.
    pub fn public_identity_b64(&self) -> String {
        b64(&self.public_identity)
    }

    /// The current configuration as JSON (same shape as [`FfiConfig`]).
    pub fn config_json(&self) -> String {
        let config = self
            .config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let region = region_for(&config);
        let (regulatory_override, effective_duty_pct) = {
            let engine = match self.engine.lock() {
                Ok(engine) => engine,
                Err(poisoned) => poisoned.into_inner(),
            };
            (
                engine.config().regulatory.clone(),
                engine.config().effective_duty_pct(region),
            )
        };
        let mut value = config_to_json(&config);
        if let Some(object) = value.as_object_mut() {
            object.insert(
                "regulatoryOverride".into(),
                override_to_json(&regulatory_override),
            );
            object.insert(
                "overrideActive".into(),
                serde_json::json!(regulatory_override.enabled),
            );
            object.insert(
                "effectiveDutyPct".into(),
                serde_json::json!(effective_duty_pct.map(i32::from)),
            );
        }
        serde_json::to_string(&value).unwrap_or_else(|_| "{}".to_string())
    }

    /// Apply a partial configuration JSON patch (unknown fields are rejected).
    pub fn set_config(&self, json_patch: String) -> Result<(), FfiError> {
        let patch: serde_json::Value = serde_json::from_str(&json_patch)
            .map_err(|e| FfiError::invalid(format!("config patch is not valid JSON: {e}")))?;
        let object = patch
            .as_object()
            .ok_or_else(|| FfiError::invalid("config patch must be a JSON object"))?;
        let mut config = self
            .config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let mut regulatory_override: Option<RegulatoryOverride> = None;
        for (key, value) in object {
            let key = key.as_str();
            match key {
                "name" => {
                    config.name = string_value(key, value)?;
                }
                "nodeClass" | "node_class" => {
                    config.node_class = string_value(key, value)?;
                }
                "profile" => {
                    config.profile = string_value(key, value)?;
                }
                "region" => {
                    config.region = string_value(key, value)?;
                }
                "storeForward" | "store_forward" => {
                    config.store_forward = bool_value(key, value)?;
                }
                "acceptChannels" | "accept_channels" => {
                    config.accept_channels = bool_value(key, value)?;
                }
                "announceIntervalS" | "announce_interval_s" => {
                    config.announce_interval_s = value
                        .as_i64()
                        .ok_or_else(|| FfiError::invalid(format!("{key} must be an integer")))?;
                }
                "regulatoryOverride" | "regulatory_override" => {
                    let current = match &regulatory_override {
                        Some(current) => current.clone(),
                        None => {
                            let engine = self.lock_engine()?;
                            engine.config().regulatory.clone()
                        }
                    };
                    regulatory_override = Some(parse_override_patch(value, &current)?);
                }
                other => {
                    return Err(FfiError::invalid(format!("unknown config field '{other}'")));
                }
            }
        }
        validate_config(&config)?;
        let region = region_for(&config);
        let mut engine_config = engine_config_for(&config)?;
        {
            let mut engine = self.lock_engine()?;
            engine_config.regulatory = match regulatory_override {
                Some(override_config) => {
                    if let Some(frequency) = override_config.frequency_khz {
                        if !regulatory::frequency_supported(frequency) {
                            return Err(FfiError::invalid(format!(
                                "frequency {frequency} kHz is outside the supported radio range {}..={} kHz",
                                regulatory::RADIO_MIN_FREQUENCY_KHZ,
                                regulatory::RADIO_MAX_FREQUENCY_KHZ
                            )));
                        }
                    }
                    regulatory::validate(region, &override_config)
                        .map_err(|error| FfiError::invalid(error.message()))?;
                    override_config
                }
                None => engine.config().regulatory.clone(),
            };
            engine.set_config(engine_config);
        }
        *self
            .config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = config;
        Ok(())
    }

    /// Apply the duty-aware resource chunk pacing hint, in milliseconds.
    ///
    /// Derive the value with [`openmesh_resource_pace_interval_ms`] from the active radio profile
    /// and region duty cycle, and call this after every config change (especially profile/region
    /// changes). The engine then releases at most its internal chunk batch per interval on both
    /// tick- and ack-driven paths, so the companion radio's FIFO is not overrun in duty-cycle
    /// regions and a fast app tick cannot offer chunks faster than airtime allows.
    pub fn set_resource_pace_interval_ms(&self, ms: u64) -> Result<(), FfiError> {
        let mut engine = self.lock_engine()?;
        engine.set_resource_pace_interval_ms(ms);
        Ok(())
    }

    /// Sequence number of the most recently originated frame (`seq` in the OMP header).
    ///
    /// Persist this value cheaply (for example in SharedPreferences) after sending and restore it
    /// with [`OpenMeshNode::set_sequence_floor`] immediately after the next process start / state
    /// import. Peers deduplicate frames by `(src, seq)` for 30 minutes (`DEDUP_TTL_MS`); if the app
    /// rewinds its sequence counter after a restart, the peer silently drops the new frames as
    /// duplicates (the "phone→PC media never arrives after app restart" failure).
    pub fn last_seq(&self) -> u32 {
        match self.engine.lock() {
            Ok(engine) => engine.last_seq(),
            Err(poisoned) => poisoned.into_inner().last_seq(),
        }
    }

    /// Raise the frame sequence floor so the next originated frame has `seq > floor`.
    ///
    /// Call this after [`OpenMeshNode::import_state`] / engine start with the persisted
    /// [`OpenMeshNode::last_seq`] value, and keep persisting `last_seq` as frames are sent. It is
    /// idempotent and monotonic: a lower value never rewinds the engine.
    pub fn set_sequence_floor(&self, seq: u32) -> Result<(), FfiError> {
        let mut engine = self.lock_engine()?;
        engine.set_sequence_floor(seq);
        Ok(())
    }

    /// Cancel an outgoing message and/or its in-flight resource transfer.
    ///
    /// Compatibility wrapper for the pre-ADR-0015 surface: it assumes the sender is the local node,
    /// which is always true for outgoing messages. New clients should call
    /// [`OpenMeshNode::cancel_message_from`] with the message's sender.
    ///
    /// Stops chunk releases and retransmissions immediately and never sends a cancellation frame
    /// on air (wire-compatible: the peer cleans up on its own timeout). The message id stays used.
    /// Returns `true` when something was cancelled, `false` when the id is unknown or already
    /// complete/delivered. The [`FfiEvent::MessageCancelled`] event is delivered by the next call
    /// that returns [`FfiProcessed`] (e.g. the next `tick`), so the Android event callback settles
    /// the UI.
    pub fn cancel_message(&self, msg_id: u32) -> bool {
        let local = self.local_node_id();
        self.cancel_owned(local, msg_id)
    }

    /// Cancel a message/transfer addressed by its explicit sender and id (ADR-0015 §2.2).
    ///
    /// `src_hex` is the sender of the message being addressed. Outgoing messages and their
    /// attachment transfers are originated by this node, so the only value that can match is
    /// [`OpenMeshNode::node_id`]; a different sender returns `Ok(false)` and never touches a local
    /// transfer with the same numeric id. Malformed hex is rejected rather than treated as "no
    /// match". The deprecated `cancelMessage(msgId)` remains available and defaults to the local
    /// node.
    pub fn cancel_message_from(&self, src_hex: String, msg_id: u32) -> Result<bool, FfiError> {
        let src = parse_node_id(&src_hex)?;
        Ok(self.cancel_owned(src, msg_id))
    }

    /// Encode an RGBA8 buffer to AVIF using the bundled encoder.
    ///
    /// `quality` is the ravif 1–100 scale (`qualityFromFraction`: 0.28→28, 0.40→40, 0.50→50) and
    /// `speed` is 1–10 (tiny 10, medium/high 8). Returns complete `ftypavif` file bytes with MIME
    /// `image/avif`. The Android client should call this from a background thread/coroutine; the
    /// platform WebP/JPEG path remains the fallback on error and must not be labelled AVIF.
    pub fn encode_avif(
        &self,
        rgba: Vec<u8>,
        width: u32,
        height: u32,
        quality: u8,
        speed: u8,
    ) -> Result<Vec<u8>, FfiError> {
        openmesh_image::encode_avif_rgba_with_speed(&rgba, width, height, quality, speed).map_err(
            |error| match error {
                openmesh_image::ImageError::Encode(_) => FfiError::internal(error.to_string()),
                _ => FfiError::invalid(error.to_string()),
            },
        )
    }

    /// Feed one complete OMP frame received from the radio.
    pub fn ingest_frame(&self, frame: Vec<u8>, now_ms: i64) -> Result<FfiProcessed, FfiError> {
        if frame.is_empty() {
            return Err(FfiError::invalid("frame is empty"));
        }
        if frame.len() > MAX_FRAME_LEN {
            return Err(FfiError::PayloadTooLarge {
                msg: format!("frame is {} bytes; the MTU is {MAX_FRAME_LEN}", frame.len()),
            });
        }
        let now_ms = to_u64(now_ms, "nowMs")?;
        self.note_now(now_ms);
        let processed = {
            let mut engine = self.lock_engine()?;
            engine.ingest(&frame, Some(LinkInfo::default()), now_ms)
        };
        self.map_processed(processed)
    }

    /// Advance engine timers (re-announce, retransmits, resource ARQ, store offers, peer aging).
    pub fn tick(&self, now_ms: i64) -> Result<FfiProcessed, FfiError> {
        let now_ms = to_u64(now_ms, "nowMs")?;
        self.note_now(now_ms);
        let processed = {
            let mut engine = self.lock_engine()?;
            engine.tick(now_ms)
        };
        self.map_processed(processed)
    }

    /// Send a direct or channel text message.
    pub fn send_text(
        &self,
        target: FfiTarget,
        text: String,
        now_ms: i64,
    ) -> Result<FfiProcessed, FfiError> {
        if text.trim().is_empty() {
            return Err(FfiError::invalid("message text is empty"));
        }
        let now_ms = to_u64(now_ms, "nowMs")?;
        self.note_now(now_ms);
        let target = parse_target(&target)?;
        let processed = {
            let mut engine = self.lock_engine()?;
            engine
                .send_text(target, &text, now_ms)
                .map_err(map_core_error)?
        };
        self.map_processed(processed)
    }

    /// Share a position fix once.
    #[allow(clippy::too_many_arguments)]
    pub fn send_position(
        &self,
        target: FfiTarget,
        lat: f64,
        lon: f64,
        alt_m: Option<i32>,
        accuracy_m: Option<i32>,
        now_ms: i64,
    ) -> Result<FfiProcessed, FfiError> {
        if !(-90.0..=90.0).contains(&lat) || !(-180.0..=180.0).contains(&lon) {
            return Err(FfiError::invalid("latitude/longitude out of range"));
        }
        let now_ms = to_u64(now_ms, "nowMs")?;
        self.note_now(now_ms);
        let target = parse_target(&target)?;
        let position = Position {
            lat_e7: (lat * 1e7).round() as i32,
            lon_e7: (lon * 1e7).round() as i32,
            alt_m: alt_m.map(|value| value.clamp(i16::MIN as i32, i16::MAX as i32) as i16),
            accuracy_m: accuracy_m.map(|value| value.clamp(0, u8::MAX as i32) as u8),
            speed_cm_s: None,
            heading_deg: None,
            timestamp_ms: now_ms,
        };
        let processed = {
            let mut engine = self.lock_engine()?;
            engine
                .send_position(target, position, now_ms)
                .map_err(map_core_error)?
        };
        self.map_processed(processed)
    }

    /// Send an attachment: creates the announcing message and the resource transfer in one call.
    ///
    /// The caller may send the first returned frames before the full transfer finishes; further
    /// frames arrive from [`OpenMeshNode::tick`]. `AttachmentSent` is emitted when the peer
    /// acknowledges the whole transfer.
    #[allow(clippy::too_many_arguments)]
    pub fn send_attachment(
        &self,
        target: FfiTarget,
        mime: String,
        filename: Option<String>,
        data: Vec<u8>,
        duration_ms: Option<i64>,
        now_ms: i64,
    ) -> Result<FfiProcessed, FfiError> {
        if mime.trim().is_empty() {
            return Err(FfiError::invalid("attachment MIME type is empty"));
        }
        if data.is_empty() {
            return Err(FfiError::invalid("attachment data is empty"));
        }
        let max = self.attachment_limit()?;
        if data.len() > max {
            return Err(FfiError::PayloadTooLarge {
                msg: format!(
                    "attachment is {} bytes; this profile allows at most {max}",
                    data.len()
                ),
            });
        }
        let now_ms = to_u64(now_ms, "nowMs")?;
        self.note_now(now_ms);
        let target = parse_target(&target)?;
        // Allocate through the engine so the persisted counter/epoch (StateJson) prevents message-id
        // reuse across app restarts. Resource ids instead come from the CSPRNG on every call.
        let msg_id = {
            let mut engine = self.lock_engine()?;
            engine.allocate_message_id()
        };
        let res_id = self.next_res_id();
        let filename = filename.filter(|name| !name.trim().is_empty());
        let duration_ms = duration_ms.map(|value| value.max(0).min(u32::MAX as i64) as u32);
        let digest: [u8; 32] = Sha256::digest(&data).into();
        let chunk_count = (data.len() as u64)
            .div_ceil(ATTACHMENT_CHUNK_BYTES as u64)
            .min(u16::MAX as u64) as u16;
        let attachment = AttachmentRef {
            res_id,
            mime: mime.clone(),
            size: data.len().min(u32::MAX as usize) as u32,
            sha256: digest,
            chunk_bytes: ATTACHMENT_CHUNK_BYTES,
            chunk_count,
            duration_ms,
            name: filename.clone(),
        };
        let message = AppMessage {
            id: msg_id,
            kind: MessageKind::Attachment,
            sent_at_ms: now_ms,
            text: None,
            reply_to: None,
            thread: None,
            attachment: Some(attachment),
            position: None,
            telemetry: None,
            sender: None,
            signature: None,
        };
        let mut processed = {
            let mut engine = self.lock_engine()?;
            engine
                .send_message(target, message, now_ms)
                .map_err(map_core_error)?
        };
        let resource = {
            let mut engine = self.lock_engine()?;
            engine
                .send_resource(
                    target,
                    msg_id,
                    res_id,
                    ResourceKind::Attachment,
                    &mime,
                    &data,
                    now_ms,
                )
                .map_err(map_core_error)?
        };
        processed.merge(resource);
        self.outgoing_resources
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(res_id, OutgoingResourceMeta { msg_id, mime });
        let mut result = self.map_processed(processed)?;
        result.msg_id = Some(i64::from(msg_id));
        Ok(result)
    }

    /// Send a flow-C page request as a direct `MessageKind::Control` message.
    ///
    /// `site_hex` is the full 64-hex Ed25519 site public key; when `block_hex_or_none` is `None`
    /// the text is `OM/page/1 root <site>`, otherwise `OM/page/1 block <block>`. The request is an
    /// ordinary direct application message (no new frame type or wire field). A peer that has the
    /// manifest/block cached answers with an ordinary `ResourceKind::Attachment` resource whose
    /// MIME is `application/openmesh-page-manifest+cbor` or `application/openmesh-page+cbor`;
    /// that arrives as [`FfiEvent::ResourceReceived`] (and progress events while it transfers).
    ///
    /// Requests are explicit only: this method never retries, prefetches or crawls. The caller
    /// enforces the 20 s client timeout and one outstanding request per site, and ignores control
    /// messages in the chat UI (`FfiEvent::Message::kind == "control"`).
    pub fn send_page_request(
        &self,
        target: FfiTarget,
        site_hex: String,
        block_hex_or_none: Option<String>,
        now_ms: i64,
    ) -> Result<FfiProcessed, FfiError> {
        let text = match block_hex_or_none {
            Some(block_hex) => pages::openmesh_page_request_block(block_hex),
            None => pages::openmesh_page_request_root(site_hex),
        }
        .map_err(|error| FfiError::invalid(error.to_string()))?;
        let target = parse_target(&target)?;
        if !matches!(target, Target::Direct(_)) {
            return Err(FfiError::invalid(
                "page requests are direct control messages; use a direct target",
            ));
        }
        let now_ms = to_u64(now_ms, "nowMs")?;
        self.note_now(now_ms);
        let msg_id = {
            let mut engine = self.lock_engine()?;
            engine.allocate_message_id()
        };
        let message = AppMessage {
            id: msg_id,
            kind: MessageKind::Control,
            sent_at_ms: now_ms,
            text: Some(text),
            reply_to: None,
            thread: None,
            attachment: None,
            position: None,
            telemetry: None,
            sender: None,
            signature: None,
        };
        let processed = {
            let mut engine = self.lock_engine()?;
            engine
                .send_message(target, message, now_ms)
                .map_err(map_core_error)?
        };
        let mut result = self.map_processed(processed)?;
        result.msg_id = Some(i64::from(msg_id));
        Ok(result)
    }

    /// Build and emit a signed announce.
    pub fn announce(&self, now_ms: i64) -> Result<FfiProcessed, FfiError> {
        let now_ms = to_u64(now_ms, "nowMs")?;
        self.note_now(now_ms);
        let processed = {
            let mut engine = self.lock_engine()?;
            engine.announce(now_ms).map_err(map_core_error)?
        };
        self.map_processed(processed)
    }

    /// Retransmit an unacknowledged outgoing message.
    ///
    /// Compatibility wrapper: outgoing messages are owned by the local node, so this is equivalent
    /// to `retryMessageFrom(nodeId(), msgId, nowMs)`. New clients that already carry the sender
    /// should call [`OpenMeshNode::retry_message_from`].
    pub fn retry_message(&self, msg_id: i64, now_ms: i64) -> Result<FfiProcessed, FfiError> {
        let msg_id = to_u32(msg_id, "msgId")?;
        let now_ms = to_u64(now_ms, "nowMs")?;
        self.note_now(now_ms);
        let local = self.local_node_id();
        self.retry_owned(local, msg_id, now_ms)
    }

    /// Retransmit an unacknowledged message addressed by its explicit sender and id.
    ///
    /// `src_hex` is the sender of the message being retried (ADR-0015 §2.2). Only outgoing
    /// messages owned by this node are retryable, so the only accepted value is
    /// [`OpenMeshNode::node_id`]; a different sender yields an `InvalidArgument` error instead of
    /// matching a local message that happens to share the numeric id. The deprecated
    /// `retryMessage(msgId, nowMs)` remains available and defaults to the local node.
    pub fn retry_message_from(
        &self,
        src_hex: String,
        msg_id: i64,
        now_ms: i64,
    ) -> Result<FfiProcessed, FfiError> {
        let src = parse_node_id(&src_hex)?;
        let msg_id = to_u32(msg_id, "msgId")?;
        let now_ms = to_u64(now_ms, "nowMs")?;
        self.note_now(now_ms);
        self.retry_owned(src, msg_id, now_ms)
    }

    /// Send a read receipt for a received direct message.
    ///
    /// Compatibility wrapper for the pre-ADR-0015 surface. Ids are not globally unique: when
    /// exactly one sender is known for `msg_id` this behaves as before; when several senders used
    /// the same id it fails with `InvalidArgument` listing them instead of acknowledging an
    /// arbitrary peer (ADR-0015 §2.3). Unknown ids keep the historical `UnknownPeer` error. New
    /// clients should call [`OpenMeshNode::mark_read_from`].
    pub fn mark_read(&self, msg_id: i64, now_ms: i64) -> Result<FfiProcessed, FfiError> {
        let msg_id = to_u32(msg_id, "msgId")?;
        let now_ms = to_u64(now_ms, "nowMs")?;
        self.note_now(now_ms);
        let senders = self.received_senders(msg_id);
        match senders.as_slice() {
            [] => Err(FfiError::UnknownPeer {
                msg: format!("no received message with id {msg_id}"),
            }),
            [from] => self.send_read_receipt(*from, msg_id, now_ms),
            _ => Err(FfiError::invalid(format!(
                "message id {msg_id} is ambiguous; call markReadFrom with one of: {}",
                senders
                    .iter()
                    .map(|sender| sender.to_hex())
                    .collect::<Vec<_>>()
                    .join(", ")
            ))),
        }
    }

    /// Send a read receipt for a received direct message from an explicit sender.
    ///
    /// `src_hex` is the authenticated sender of the message being acknowledged (ADR-0015 §2.2).
    /// The `(sender, msg_id)` pair must belong to a message this node received; the id alone is not
    /// enough because ids are per-sender. Use this whenever the client knows the sender.
    pub fn mark_read_from(
        &self,
        src_hex: String,
        msg_id: i64,
        now_ms: i64,
    ) -> Result<FfiProcessed, FfiError> {
        let from = parse_node_id(&src_hex)?;
        let msg_id = to_u32(msg_id, "msgId")?;
        let now_ms = to_u64(now_ms, "nowMs")?;
        self.note_now(now_ms);
        self.send_read_receipt(from, msg_id, now_ms)
    }

    /// Add a contact from a base64 72-byte public identity and a display name.
    pub fn add_contact(&self, identity_b64: String, name: String) -> Result<(), FfiError> {
        let bytes = b64_decode(&identity_b64)
            .ok_or_else(|| FfiError::invalid("identity is not valid base64"))?;
        let identity = PublicIdentity::from_bytes(&bytes)
            .map_err(|_| FfiError::invalid("identity is not a valid public identity"))?;
        if !identity.is_self_consistent() {
            return Err(FfiError::invalid("identity keys do not match the node id"));
        }
        let mut engine = self.lock_engine()?;
        engine.add_contact(
            identity,
            (!name.trim().is_empty()).then(|| name.trim().to_string()),
        );
        Ok(())
    }

    /// Remove a contact by hex node id.
    pub fn remove_contact(&self, node_id_hex: String) -> Result<(), FfiError> {
        let node = parse_node_id(&node_id_hex)?;
        let mut engine = self.lock_engine()?;
        engine.remove_contact(node);
        Ok(())
    }

    /// Create a private channel with a fresh random 32-byte key. The PSK is returned once.
    pub fn create_channel(&self, name: String) -> Result<FfiChannel, FfiError> {
        if name.trim().is_empty() {
            return Err(FfiError::invalid("channel name is empty"));
        }
        // `Identity::generate` uses the core's CSPRNG; the seed is discarded immediately.
        let psk = Identity::generate().seed();
        self.join_with_psk(name.trim(), &psk)
    }

    /// Join a channel from a name and base64 32-byte PSK.
    pub fn join_channel(&self, name: String, psk_b64: String) -> Result<FfiChannel, FfiError> {
        if name.trim().is_empty() {
            return Err(FfiError::invalid("channel name is empty"));
        }
        let raw =
            b64_decode(&psk_b64).ok_or_else(|| FfiError::invalid("PSK is not valid base64"))?;
        let psk: [u8; 32] = raw
            .try_into()
            .map_err(|_| FfiError::invalid("PSK must be 32 bytes"))?;
        self.join_with_psk(name.trim(), &psk)
    }

    /// Joined channels with invite URLs (no separate PSK field).
    pub fn channels(&self) -> Vec<FfiChannelInfo> {
        let keys = self
            .channel_keys
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let channels = {
            let engine = match self.engine.lock() {
                Ok(engine) => engine,
                Err(poisoned) => poisoned.into_inner(),
            };
            engine.channels()
        };
        channels
            .into_iter()
            .map(|(id, name)| {
                let invite_url = keys
                    .get(&id)
                    .map(|psk| channel_invite_url(id, &name, psk))
                    .unwrap_or_else(|| {
                        format!(
                            "openmesh://channel?name={}&id={}",
                            url_encode(&name),
                            id.to_hex()
                        )
                    });
                FfiChannelInfo {
                    channel_id_hex: id.to_hex(),
                    name,
                    invite_url,
                }
            })
            .collect()
    }

    /// Known nodes (contacts included); the UI sorts and filters.
    pub fn nodes(&self) -> Vec<FfiNode> {
        let engine = match self.engine.lock() {
            Ok(engine) => engine,
            Err(poisoned) => poisoned.into_inner(),
        };
        engine.known_nodes().into_iter().map(node_to_ffi).collect()
    }

    /// Engine counters for the status screen.
    pub fn stats(&self) -> FfiStats {
        let engine = match self.engine.lock() {
            Ok(engine) => engine,
            Err(poisoned) => poisoned.into_inner(),
        };
        let config = self
            .config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let effective_duty_pct = engine
            .config()
            .effective_duty_pct(region_for(&config))
            .map(i32::from);
        let stats = engine.stats();
        FfiStats {
            tx_frames: stats.tx_frames as i64,
            rx_frames: stats.rx_frames as i64,
            forwarded: stats.forwarded_frames as i64,
            dropped: stats.dropped_frames as i64,
            nodes: stats.known_nodes as i64,
            channels: stats.channels as i64,
            airtime_ms: stats.airtime_tx_ms as i64,
            effective_duty_pct,
        }
    }

    /// Export contacts, channels and counters as opaque JSON bytes for encrypted storage.
    pub fn export_state(&self) -> Result<Vec<u8>, FfiError> {
        let snapshot = {
            let engine = self.lock_engine()?;
            engine.export_state()
        };
        let state = StateJson::from_core(&snapshot);
        serde_json::to_vec(&state)
            .map_err(|e| FfiError::internal(format!("cannot encode state: {e}")))
    }

    /// Restore state produced by [`OpenMeshNode::export_state`].
    pub fn import_state(&self, state: Vec<u8>) -> Result<(), FfiError> {
        let parsed: StateJson = serde_json::from_slice(&state)
            .map_err(|e| FfiError::invalid(format!("state is not valid JSON: {e}")))?;
        let snapshot = parsed.to_core()?;
        let mut engine = self.lock_engine()?;
        engine.import_state(snapshot);
        drop(engine);
        let mut keys = self
            .channel_keys
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        keys.clear();
        for (id, name, psk) in parsed.channels_to_keys()? {
            let _ = name;
            keys.insert(id, psk);
        }
        Ok(())
    }
}

impl OpenMeshNode {
    fn lock_engine(&self) -> Result<MutexGuard<'_, Engine>, FfiError> {
        self.engine
            .lock()
            .map_err(|_| FfiError::internal("engine lock poisoned"))
    }

    fn note_now(&self, now_ms: u64) {
        self.last_now_ms.store(now_ms, Ordering::Relaxed);
    }

    fn current_now(&self) -> u64 {
        self.last_now_ms.load(Ordering::Relaxed)
    }

    fn local_node_id(&self) -> NodeId {
        match self.engine.lock() {
            Ok(engine) => engine.node_id(),
            Err(poisoned) => poisoned.into_inner().node_id(),
        }
    }

    /// Cancel `(src, msg_id)` and queue the resulting event for the next `FfiProcessed` call.
    fn cancel_owned(&self, src: NodeId, msg_id: u32) -> bool {
        let (cancelled, processed) = {
            let mut engine = match self.engine.lock() {
                Ok(engine) => engine,
                Err(poisoned) => poisoned.into_inner(),
            };
            engine.cancel_message_from(src, msg_id)
        };
        if cancelled {
            self.pending_events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .extend(processed.events);
        }
        cancelled
    }

    /// Retry a message owned by `src`, rejecting senders that cannot own an outgoing message.
    fn retry_owned(&self, src: NodeId, msg_id: u32, now_ms: u64) -> Result<FfiProcessed, FfiError> {
        if src != self.local_node_id() {
            return Err(FfiError::invalid(format!(
                "only an outgoing message owned by this node can be retried, not one from {}",
                src.to_hex()
            )));
        }
        let processed = {
            let mut engine = self.lock_engine()?;
            engine
                .retry_message_from(src, msg_id, now_ms)
                .map_err(map_core_error)?
        };
        self.map_processed(processed)
    }

    /// Senders of received direct messages that used `msg_id`, sorted for a deterministic error.
    fn received_senders(&self, msg_id: u32) -> Vec<NodeId> {
        let mut senders: Vec<NodeId> = self
            .received_from
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .filter(|(_, id)| *id == msg_id)
            .map(|(sender, _)| *sender)
            .collect();
        senders.sort_unstable();
        senders.dedup();
        senders
    }

    fn send_read_receipt(
        &self,
        from: NodeId,
        msg_id: u32,
        now_ms: u64,
    ) -> Result<FfiProcessed, FfiError> {
        let known = self
            .received_from
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .contains(&(from, msg_id));
        if !known {
            return Err(FfiError::UnknownPeer {
                msg: format!(
                    "no received message with id {msg_id} from {}",
                    from.to_hex()
                ),
            });
        }
        let ack = Ack {
            kind: AckKind::Read,
            msg_id,
            res_id: None,
            next_expected: None,
            bitmap: None,
            timestamp_ms: now_ms,
        };
        let processed = {
            let mut engine = self.lock_engine()?;
            engine.send_ack(from, ack, now_ms).map_err(map_core_error)?
        };
        self.map_processed(processed)
    }

    fn next_res_id(&self) -> u32 {
        self.next_res_id_with(openmesh_core::fresh_random_resource_id)
    }

    fn next_res_id_with(&self, mut candidate: impl FnMut() -> u32) -> u32 {
        loop {
            let id = candidate();
            if id == 0 {
                continue;
            }
            let outgoing = self
                .outgoing_resources
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if !outgoing.contains_key(&id) {
                return id;
            }
        }
    }

    fn attachment_limit(&self) -> Result<usize, FfiError> {
        let config = self
            .config
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let profile = openmesh_core::util::PROFILES
            .iter()
            .find(|profile| profile.name == config.profile)
            .unwrap_or(&openmesh_core::util::PROFILES[2]);
        let region = openmesh_core::util::REGIONS
            .iter()
            .find(|region| region.name == config.region)
            .unwrap_or(&openmesh_core::util::REGIONS[0]);
        Ok(openmesh_core::util::max_attachment_bytes(profile, region))
    }

    fn join_with_psk(&self, name: &str, psk: &[u8; 32]) -> Result<FfiChannel, FfiError> {
        let mut engine = self.lock_engine()?;
        let channel_id = engine.add_channel(name, psk);
        drop(engine);
        self.channel_keys
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert(channel_id, *psk);
        Ok(FfiChannel {
            channel_id_hex: channel_id.to_hex(),
            name: name.to_string(),
            invite_url: channel_invite_url(channel_id, name, psk),
            psk_b64: b64(psk),
        })
    }

    fn map_processed(&self, mut processed: Processed) -> Result<FfiProcessed, FfiError> {
        let pending: Vec<Event> = {
            let mut queue = self
                .pending_events
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            std::mem::take(&mut *queue)
        };
        if !pending.is_empty() {
            processed.events.splice(0..0, pending);
        }
        let now = self.current_now();
        let msg_id = processed.outbound.iter().find_map(|outbound| {
            let frame = &outbound.frame;
            (frame.typ == openmesh_core::FrameType::Data && frame.body.len() >= 5).then(|| {
                u32::from_be_bytes([frame.body[1], frame.body[2], frame.body[3], frame.body[4]])
            })
        });
        let mut outbound = Vec::with_capacity(processed.outbound.len());
        for item in processed.outbound {
            let mode = match item.mode {
                SendMode::Flood => FfiSendMode::Flood,
                SendMode::Direct(peer) => FfiSendMode::Direct {
                    peer_hex: peer.to_hex(),
                },
            };
            outbound.push(FfiOutbound {
                frame: item.frame.encode().map_err(map_core_error)?,
                mode,
            });
        }
        let mut events = Vec::with_capacity(processed.events.len());
        for event in processed.events {
            events.push(self.map_event(event, now));
        }
        Ok(FfiProcessed {
            events,
            outbound,
            msg_id: msg_id.map(i64::from),
        })
    }

    fn map_event(&self, event: Event, now_ms: u64) -> FfiEvent {
        match event {
            Event::Message(received) => {
                if let Some(attachment) = received.message.attachment.as_ref() {
                    self.remember_attachment(
                        received.from,
                        received.message.id,
                        attachment.name.clone(),
                        attachment.duration_ms.map(u64::from),
                    );
                }
                self.received_from
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .insert((received.from, received.message.id));
                FfiEvent::Message {
                    from: received.from.to_hex(),
                    msg_id: i64::from(received.message.id),
                    kind: message_kind_str(received.message.kind).to_string(),
                    text: received.message.text,
                    received_at_ms: now_ms as i64,
                    channel: None,
                }
            }
            Event::GroupMessage(received) => {
                if let Some(attachment) = received.message.attachment.as_ref() {
                    self.remember_attachment(
                        received.sender,
                        received.message.id,
                        attachment.name.clone(),
                        attachment.duration_ms.map(u64::from),
                    );
                }
                FfiEvent::GroupMessage {
                    channel: received.channel.to_hex(),
                    from: received.sender.to_hex(),
                    msg_id: i64::from(received.message.id),
                    kind: message_kind_str(received.message.kind).to_string(),
                    text: received.message.text,
                }
            }
            Event::Ack { ack, .. } => FfiEvent::Ack {
                msg_id: i64::from(ack.msg_id),
                kind: ack_kind_str(ack.kind).to_string(),
            },
            Event::Position {
                from,
                channel,
                position,
            } => FfiEvent::Position {
                from: from.to_hex(),
                channel: channel.map(|id| id.to_hex()),
                lat: position.lat_e7 as f64 / 1e7,
                lon: position.lon_e7 as f64 / 1e7,
                alt_m: position.alt_m.map(i32::from),
                accuracy_m: position.accuracy_m.map(i32::from),
                speed_cm_s: position.speed_cm_s.map(i32::from),
                heading_deg: position.heading_deg.map(i32::from),
                timestamp_ms: position.timestamp_ms as i64,
            },
            Event::Telemetry { from, telemetry } => {
                let node = {
                    let engine = match self.engine.lock() {
                        Ok(engine) => engine,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    engine.node_info(from)
                };
                let mut node = node
                    .map(node_to_ffi)
                    .unwrap_or_else(|| minimal_node(from, now_ms));
                if node.battery_pct.is_none() {
                    node.battery_pct = telemetry.battery_pct.map(i32::from);
                }
                FfiEvent::Telemetry { node }
            }
            Event::NodeSeen(info) => FfiEvent::NodeSeen {
                node: node_to_ffi(info),
            },
            Event::StoreOffer { from, ids } => FfiEvent::StoreOffer {
                relay: from.to_hex(),
                count: ids.len().min(i64::MAX as usize) as i64,
            },
            Event::StoreAccepted { .. } => FfiEvent::Error {
                message: "store accepted (reserved)".to_string(),
            },
            Event::ResourceProgress {
                peer,
                res_id,
                received,
                total,
            } => {
                let outgoing = self
                    .outgoing_resources
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .get(&res_id)
                    .cloned();
                let (msg_id, mime, filename) = match outgoing {
                    Some(meta) => (meta.msg_id, Some(meta.mime), None),
                    None => {
                        let manifest = match self.engine.lock() {
                            Ok(engine) => engine.incoming_resource_manifest(peer, res_id),
                            Err(poisoned) => poisoned
                                .into_inner()
                                .incoming_resource_manifest(peer, res_id),
                        };
                        match manifest {
                            Some(manifest) => {
                                let filename = self
                                    .incoming_attachments
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                                    .get(&(peer, manifest.msg_id))
                                    .and_then(|(name, _)| name.clone());
                                (manifest.msg_id, Some(manifest.mime), filename)
                            }
                            None => (0, None, None),
                        }
                    }
                };
                FfiEvent::ResourceProgress {
                    peer: peer.to_hex(),
                    msg_id: i64::from(msg_id),
                    res_id: i64::from(res_id),
                    received: i64::from(received),
                    total: i64::from(total),
                    mime,
                    filename,
                }
            }
            Event::ResourceReceived {
                peer,
                channel,
                manifest,
                data,
            } => {
                let (filename, duration_ms) = self
                    .incoming_attachments
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&(peer, manifest.msg_id))
                    .unwrap_or((None, None));
                FfiEvent::ResourceReceived {
                    peer: peer.to_hex(),
                    channel: channel.map(|id| id.to_hex()),
                    msg_id: i64::from(manifest.msg_id),
                    res_id: i64::from(manifest.res_id),
                    mime: manifest.mime,
                    filename,
                    data,
                    duration_ms: duration_ms.map(|value| value as i64),
                }
            }
            Event::ResourceSent { peer, res_id } => {
                let msg_id = self
                    .outgoing_resources
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .remove(&res_id)
                    .map(|meta| meta.msg_id)
                    .unwrap_or(0);
                FfiEvent::AttachmentSent {
                    peer: peer.to_hex(),
                    msg_id: i64::from(msg_id),
                }
            }
            Event::MessageCancelled { msg_id, .. } => FfiEvent::MessageCancelled {
                msg_id: i64::from(msg_id),
            },
            Event::Error(message) => FfiEvent::Error { message },
        }
    }

    fn remember_attachment(
        &self,
        sender: NodeId,
        msg_id: u32,
        filename: Option<String>,
        duration_ms: Option<u64>,
    ) {
        self.incoming_attachments
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .insert((sender, msg_id), (filename, duration_ms));
    }
}

// ---------------------------------------------------------------------------------------------
// Configuration helpers
// ---------------------------------------------------------------------------------------------

fn validate_config(config: &FfiConfig) -> Result<(), FfiError> {
    if config.name.trim().is_empty() {
        return Err(FfiError::invalid("node name is empty"));
    }
    if config.name.len() > 32 {
        return Err(FfiError::invalid("node name is longer than 32 bytes"));
    }
    if parse_node_class(&config.node_class).is_none() {
        return Err(FfiError::invalid(format!(
            "unknown node class '{}' (use client, repeater, gateway or tracker)",
            config.node_class
        )));
    }
    if !openmesh_core::util::PROFILES
        .iter()
        .any(|profile| profile.name == config.profile)
    {
        return Err(FfiError::invalid(format!(
            "unknown radio profile '{}'",
            config.profile
        )));
    }
    if !openmesh_core::util::REGIONS
        .iter()
        .any(|region| region.name == config.region)
    {
        return Err(FfiError::invalid(format!(
            "unknown region '{}'",
            config.region
        )));
    }
    if config.announce_interval_s < 300 {
        return Err(FfiError::invalid(
            "announceIntervalS must be at least 300 seconds",
        ));
    }
    if config.announce_interval_s > 24 * 3600 {
        return Err(FfiError::invalid(
            "announceIntervalS must be at most 24 hours",
        ));
    }
    Ok(())
}

fn parse_node_class(value: &str) -> Option<NodeClass> {
    Some(match value.trim().to_ascii_lowercase().as_str() {
        "client" => NodeClass::Client,
        "repeater" => NodeClass::Repeater,
        "gateway" => NodeClass::Gateway,
        "room_server" | "roomserver" => NodeClass::RoomServer,
        "tracker" => NodeClass::Tracker,
        _ => return None,
    })
}

fn engine_config_for(config: &FfiConfig) -> Result<EngineConfig, FfiError> {
    let class = parse_node_class(&config.node_class)
        .ok_or_else(|| FfiError::invalid("unknown node class"))?;
    let mut engine_config = match class {
        NodeClass::Client | NodeClass::Tracker => EngineConfig::client(config.name.trim()),
        NodeClass::Repeater | NodeClass::Gateway | NodeClass::RoomServer => {
            EngineConfig::repeater(config.name.trim())
        }
    };
    engine_config.class = class;
    engine_config.accept_channels = config.accept_channels;
    engine_config.announce_interval_ms = (config.announce_interval_s as u64) * 1000;
    // Phone engines send through a companion radio (BLE/USB); use the short media retry cap so a
    // failed resource transfer cannot starve channel text.
    engine_config.companion_attached = true;
    if config.store_forward {
        engine_config.caps |= openmesh_core::services::caps::STORE;
        engine_config.role = Role::Relay(RelayConfig {
            store_capacity: RELAY_STORE_CAPACITY,
            store_ttl_ms: 72 * 3_600_000,
            max_frames_per_min: 240,
        });
    } else {
        engine_config.caps &= !openmesh_core::services::caps::STORE;
        engine_config.role = Role::Client;
    }
    Ok(engine_config)
}

fn region_for(config: &FfiConfig) -> &'static util::Region {
    util::region(&config.region).unwrap_or(&util::REGIONS[0])
}

/// Merge a camelCase (or snake_case) `regulatoryOverride` JSON object onto the current override.
fn parse_override_patch(
    value: &serde_json::Value,
    current: &RegulatoryOverride,
) -> Result<RegulatoryOverride, FfiError> {
    let object = value
        .as_object()
        .ok_or_else(|| FfiError::invalid("regulatoryOverride must be an object"))?;
    let mut merged = current.clone();
    for (key, value) in object {
        match key.as_str() {
            "enabled" => {
                merged.enabled = value.as_bool().ok_or_else(|| {
                    FfiError::invalid("regulatoryOverride.enabled must be a boolean")
                })?;
            }
            "acknowledged" | "confirm" => {
                merged.acknowledged = value.as_bool().ok_or_else(|| {
                    FfiError::invalid(format!("regulatoryOverride.{key} must be a boolean"))
                })?;
            }
            "dutyCyclePct" | "duty_cycle_pct" => {
                merged.duty_cycle_pct = match value {
                    serde_json::Value::Null => None,
                    other => Some(other.as_u64().filter(|duty| *duty <= 100).ok_or_else(|| {
                        FfiError::invalid("regulatoryOverride.dutyCyclePct must be 0..=100")
                    })? as u8),
                };
            }
            "maxPowerDbm" | "max_power_dbm" => {
                merged.max_power_dbm = match value {
                    serde_json::Value::Null => None,
                    other => Some(
                        other
                            .as_i64()
                            .and_then(|power| i8::try_from(power).ok())
                            .ok_or_else(|| {
                                FfiError::invalid(
                                    "regulatoryOverride.maxPowerDbm must be an integer dBm value",
                                )
                            })?,
                    ),
                };
            }
            "frequencyKhz" | "frequency_khz" => {
                merged.frequency_khz = match value {
                    serde_json::Value::Null => None,
                    other => Some(
                        other
                            .as_u64()
                            .and_then(|frequency| u32::try_from(frequency).ok())
                            .ok_or_else(|| {
                                FfiError::invalid(
                                    "regulatoryOverride.frequencyKhz must be a positive integer",
                                )
                            })?,
                    ),
                };
            }
            "reason" => {
                merged.reason = match value {
                    serde_json::Value::Null => None,
                    other => Some(
                        other
                            .as_str()
                            .ok_or_else(|| {
                                FfiError::invalid("regulatoryOverride.reason must be a string")
                            })?
                            .to_string(),
                    ),
                };
            }
            other => {
                return Err(FfiError::invalid(format!(
                    "unknown regulatoryOverride field '{other}'"
                )));
            }
        }
    }
    Ok(merged)
}

fn override_to_json(override_config: &RegulatoryOverride) -> serde_json::Value {
    serde_json::json!({
        "enabled": override_config.enabled,
        "acknowledged": override_config.acknowledged,
        "dutyCyclePct": override_config.duty_cycle_pct,
        "maxPowerDbm": override_config.max_power_dbm,
        "frequencyKhz": override_config.frequency_khz,
        "reason": override_config.reason,
    })
}

fn config_to_json(config: &FfiConfig) -> serde_json::Value {
    serde_json::json!({
        "name": config.name,
        "nodeClass": config.node_class,
        "profile": config.profile,
        "region": config.region,
        "storeForward": config.store_forward,
        "acceptChannels": config.accept_channels,
        "announceIntervalS": config.announce_interval_s,
    })
}

fn string_value(key: &str, value: &serde_json::Value) -> Result<String, FfiError> {
    value
        .as_str()
        .map(str::to_string)
        .ok_or_else(|| FfiError::invalid(format!("{key} must be a string")))
}

fn bool_value(key: &str, value: &serde_json::Value) -> Result<bool, FfiError> {
    value
        .as_bool()
        .ok_or_else(|| FfiError::invalid(format!("{key} must be a boolean")))
}

fn parse_target(target: &FfiTarget) -> Result<Target, FfiError> {
    match target {
        FfiTarget::Direct { node_id_hex } => Ok(Target::Direct(parse_node_id(node_id_hex)?)),
        FfiTarget::Channel { channel_id_hex } => {
            Ok(Target::Channel(parse_node_id(channel_id_hex)?))
        }
    }
}

fn parse_node_id(value: &str) -> Result<NodeId, FfiError> {
    NodeId::from_hex(value.trim()).map_err(|_| {
        FfiError::invalid(format!("invalid node id '{value}' (expected 16 hex chars)"))
    })
}

fn channel_invite_url(channel_id: NodeId, name: &str, psk: &[u8; 32]) -> String {
    format!(
        "openmesh://channel?name={}&id={}&psk={}",
        url_encode(name),
        channel_id.to_hex(),
        b64_url(psk)
    )
}

fn map_core_error(error: Error) -> FfiError {
    match error {
        Error::UnknownNode(id) => FfiError::UnknownPeer {
            msg: format!("unknown node {}", id.to_hex()),
        },
        Error::PayloadTooLarge { size, max } => FfiError::PayloadTooLarge {
            msg: format!("payload is {size} bytes; the limit is {max}"),
        },
        Error::Config(message) | Error::Malformed(message) => {
            FfiError::invalid(message.to_string())
        }
        Error::BufferTooSmall { need, have } => {
            FfiError::invalid(format!("buffer too small: need {need} bytes, have {have}"))
        }
        Error::UnsupportedVersion(version) => {
            FfiError::invalid(format!("unsupported protocol version {version}"))
        }
        other => FfiError::internal(other.to_string()),
    }
}

fn ack_kind_str(kind: AckKind) -> &'static str {
    match kind {
        AckKind::Delivered => "delivered",
        AckKind::Read => "read",
        AckKind::ResourceWindow => "resource_window",
        AckKind::ResourceComplete => "resource_complete",
    }
}

fn message_kind_str(kind: MessageKind) -> &'static str {
    match kind {
        MessageKind::Text => "text",
        MessageKind::Position => "position",
        MessageKind::Attachment => "attachment",
        MessageKind::GroupInvite => "group_invite",
        MessageKind::Telemetry => "telemetry",
        MessageKind::Control => "control",
    }
}

fn node_to_ffi(info: NodeInfo) -> FfiNode {
    let (lat, lon) = info
        .last_position
        .as_ref()
        .map(|position| (position.lat_e7 as f64 / 1e7, position.lon_e7 as f64 / 1e7))
        .unzip();
    FfiNode {
        node_id_hex: info.node_id.to_hex(),
        name: info.name,
        class: info.class.as_str().to_string(),
        caps: caps_to_strings(info.caps),
        hops: i32::from(info.hops),
        last_seen_ms: info.last_seen_ms as i64,
        rssi: info.rssi.map(i32::from),
        snr: info.snr.map(f64::from),
        battery_pct: info.battery_pct.map(i32::from),
        lat,
        lon,
    }
}

fn minimal_node(node_id: NodeId, now_ms: u64) -> FfiNode {
    FfiNode {
        node_id_hex: node_id.to_hex(),
        name: String::new(),
        class: "client".to_string(),
        caps: Vec::new(),
        hops: 0,
        last_seen_ms: now_ms as i64,
        rssi: None,
        snr: None,
        battery_pct: None,
        lat: None,
        lon: None,
    }
}

fn caps_to_strings(caps: u16) -> Vec<String> {
    use openmesh_core::services::caps;
    let table = [
        (caps::RELAY, "relay"),
        (caps::STORE, "store"),
        (caps::GPS, "gps"),
        (caps::WIFI, "wifi"),
        (caps::ETHERNET, "ethernet"),
        (caps::BLE, "ble"),
        (caps::USB, "usb"),
        (caps::SCREEN, "screen"),
        (caps::AUDIO_OUT, "audio_out"),
        (caps::SOLAR, "solar"),
    ];
    table
        .iter()
        .filter(|(bit, _)| caps & bit != 0)
        .map(|(_, name)| name.to_string())
        .collect()
}

// ---------------------------------------------------------------------------------------------
// State export/import (opaque JSON; the platform encrypts it)
// ---------------------------------------------------------------------------------------------

#[derive(serde::Serialize, serde::Deserialize)]
struct StateJson {
    version: u32,
    contacts: Vec<StateContact>,
    channels: Vec<StateChannel>,
    last_seq: u32,
    /// Monotonic message-id allocation counter (added in state version 2; defaults to 0 = legacy).
    #[serde(default)]
    msg_counter: u32,
    /// Message-id derivation epoch (added in state version 2; defaults to 0 = legacy).
    #[serde(default)]
    msg_id_epoch: u32,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StateContact {
    identity_b64: String,
    name: Option<String>,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct StateChannel {
    channel_id_hex: String,
    name: String,
    psk_b64: String,
}

impl StateJson {
    fn from_core(snapshot: &StateSnapshot) -> Self {
        Self {
            version: 2,
            contacts: snapshot
                .contacts
                .iter()
                .map(|(identity, name)| StateContact {
                    identity_b64: b64(&identity.to_bytes()),
                    name: name.clone(),
                })
                .collect(),
            channels: snapshot
                .channels
                .iter()
                .map(|(channel_id, name, psk)| StateChannel {
                    channel_id_hex: channel_id.to_hex(),
                    name: name.clone(),
                    psk_b64: b64(psk),
                })
                .collect(),
            last_seq: snapshot.last_seq,
            msg_counter: snapshot.msg_counter,
            msg_id_epoch: snapshot.msg_id_epoch,
        }
    }

    fn to_core(&self) -> Result<StateSnapshot, FfiError> {
        let mut contacts = Vec::with_capacity(self.contacts.len());
        for contact in &self.contacts {
            let bytes = b64_decode(&contact.identity_b64)
                .ok_or_else(|| FfiError::invalid("state contact identity is not base64"))?;
            let identity = PublicIdentity::from_bytes(&bytes)
                .map_err(|_| FfiError::invalid("state contact identity is invalid"))?;
            contacts.push((identity, contact.name.clone()));
        }
        let mut channels = Vec::with_capacity(self.channels.len());
        for channel in &self.channels {
            let channel_id = parse_node_id(&channel.channel_id_hex)?;
            let raw = b64_decode(&channel.psk_b64)
                .ok_or_else(|| FfiError::invalid("state channel PSK is not base64"))?;
            let psk: [u8; 32] = raw
                .try_into()
                .map_err(|_| FfiError::invalid("state channel PSK must be 32 bytes"))?;
            channels.push((channel_id, channel.name.clone(), psk));
        }
        Ok(StateSnapshot {
            contacts,
            channels,
            last_seq: self.last_seq,
            msg_counter: self.msg_counter,
            msg_id_epoch: self.msg_id_epoch,
        })
    }

    fn channels_to_keys(&self) -> Result<Vec<(NodeId, String, [u8; 32])>, FfiError> {
        let mut out = Vec::with_capacity(self.channels.len());
        for channel in &self.channels {
            let channel_id = parse_node_id(&channel.channel_id_hex)?;
            let raw = b64_decode(&channel.psk_b64)
                .ok_or_else(|| FfiError::invalid("state channel PSK is not base64"))?;
            let psk: [u8; 32] = raw
                .try_into()
                .map_err(|_| FfiError::invalid("state channel PSK must be 32 bytes"))?;
            out.push((channel_id, channel.name.clone(), psk));
        }
        Ok(out)
    }
}

// ---------------------------------------------------------------------------------------------
// Voice (Codec2 tiny/medium) — additive free functions (media-tiers.md §4)
// ---------------------------------------------------------------------------------------------

/// Shared media tier definitions (`content/presets/media.json`, single source for web/Android).
const MEDIA_TIERS_JSON: &str = include_str!("../../../content/presets/media.json");

fn parse_voice_tier(tier: &str) -> Result<VoiceTier, FfiError> {
    match tier.trim().to_ascii_lowercase().as_str() {
        "tiny" => Ok(VoiceTier::Tiny),
        "medium" => Ok(VoiceTier::Medium),
        "high" => Ok(VoiceTier::High),
        other => Err(FfiError::invalid(format!(
            "unknown voice tier '{other}' (expected tiny, medium or high)"
        ))),
    }
}

fn map_voice_error(error: VoiceError) -> FfiError {
    FfiError::invalid(error.to_string())
}

/// Encode 8 kHz mono s16le PCM into raw Codec2 frames for `tiny` or `medium`.
///
/// `high` is rejected (clients use the platform Opus/AAC recorder). Empty/short input and a
/// trailing partial sample/frame are handled by the codec crate (whole-frame truncation).
#[uniffi::export]
pub fn openmesh_voice_encode(tier: String, pcm_s16le: Vec<u8>) -> Result<Vec<u8>, FfiError> {
    let tier = parse_voice_tier(&tier)?;
    openmesh_voice::encode(tier, &pcm_s16le).map_err(map_voice_error)
}

/// Decode a raw Codec2 frame stream back to 8 kHz mono s16le PCM (`tiny`/`medium`).
///
/// A trailing partial payload frame is ignored; `high` is rejected.
#[uniffi::export]
pub fn openmesh_voice_decode(tier: String, payload: Vec<u8>) -> Result<Vec<u8>, FfiError> {
    let tier = parse_voice_tier(&tier)?;
    openmesh_voice::decode(tier, &payload).map_err(map_voice_error)
}

/// The `voice` block of `content/presets/media.json` as JSON (tiny/medium/high formats).
#[uniffi::export]
pub fn openmesh_voice_tiers_json() -> String {
    static VOICE: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    VOICE
        .get_or_init(|| {
            serde_json::from_str::<serde_json::Value>(MEDIA_TIERS_JSON)
                .ok()
                .and_then(|media| media.get("voice").cloned())
                .map(|voice| voice.to_string())
                .unwrap_or_else(|| "{}".to_string())
        })
        .clone()
}

/// Wall-clock milliseconds between resource chunk batches for a radio profile and region.
///
/// Duty-aware pacing hint: `batch * airtime(240 B frame) / (duty_pct / 100)`, clamped to
/// 250 ms..=120 s. Apply the result with [`OpenMeshNode::set_resource_pace_interval_ms`] at
/// startup and after config changes. Unknown profile/region names return an error.
#[uniffi::export]
pub fn openmesh_resource_pace_interval_ms(
    profile: String,
    region: String,
    batch: u16,
) -> Result<u64, FfiError> {
    let profile_name = profile.trim();
    let profile = util::PROFILES
        .iter()
        .find(|candidate| candidate.name.eq_ignore_ascii_case(profile_name))
        .ok_or_else(|| FfiError::invalid(format!("unknown radio profile: {profile_name}")))?;
    let region_name = region.trim();
    let region = util::region(region_name)
        .ok_or_else(|| FfiError::invalid(format!("unknown region: {region_name}")))?;
    Ok(util::resource_pace_interval_ms_for_region(
        profile,
        region,
        batch.max(1),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    const PAGE_SITE_KEY: &str = "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220";
    const PAGE_INDEX_BLOCK: &str =
        "1a5533e856e9867fe97e78aff15cb46bcd671e93754ac098f8123286bcab8224";
    const PAGE_MANIFEST_MIME: &str = "application/openmesh-page-manifest+cbor";
    const PAGE_BLOCK_MIME: &str = "application/openmesh-page+cbor";
    const PAGE_MANIFEST_ENVELOPE: &[u8] =
        include_bytes!("../../../content/pages/fixtures/text-site/manifest-envelope.cbor");
    const PAGE_INDEX_BYTES: &[u8] =
        include_bytes!("../../../content/pages/fixtures/text-site/blocks/index.cbor");

    fn node(name: &str, seed_byte: u8) -> Arc<OpenMeshNode> {
        let config = FfiConfig {
            name: name.to_string(),
            ..FfiConfig::default()
        };
        OpenMeshNode::new(vec![seed_byte; SEED_LEN], config).expect("node")
    }

    fn deliver(
        from: &OpenMeshNode,
        to: &OpenMeshNode,
        processed: &FfiProcessed,
        now: i64,
        events: &mut Vec<FfiEvent>,
    ) {
        for outbound in &processed.outbound {
            let frame = match &outbound.mode {
                FfiSendMode::Flood => outbound.frame.clone(),
                FfiSendMode::Direct { .. } => outbound.frame.clone(),
            };
            let delivered = to.ingest_frame(frame, now).expect("ingest");
            events.extend(delivered.events);
            for reply in delivered.outbound {
                let reply_events = from.ingest_frame(reply.frame, now).expect("ingest");
                events.extend(reply_events.events);
            }
        }
    }

    /// Feed every engine outbound frame into `target`, returning the resulting events.
    fn ingest_core_frames(target: &OpenMeshNode, processed: Processed, now: i64) -> Vec<FfiEvent> {
        let mut events = Vec::new();
        for outbound in processed.outbound {
            let delivered = target
                .ingest_frame(outbound.frame.encode().expect("encode"), now)
                .expect("ingest");
            events.extend(delivered.events);
        }
        events
    }

    /// Pump the two nodes until `predicate` matches or the frame budget is exhausted.
    fn pump(
        a: &OpenMeshNode,
        b: &OpenMeshNode,
        mut now: i64,
        mut predicate: impl FnMut(&[FfiEvent]) -> bool,
    ) -> Vec<FfiEvent> {
        let mut all = Vec::new();
        for step in 0..64 {
            now += 250;
            let pa = a.tick(now).expect("tick a");
            let pb = b.tick(now).expect("tick b");
            let mut events = Vec::new();
            deliver(a, b, &pa, now, &mut events);
            deliver(b, a, &pb, now, &mut events);
            all.extend(events);
            if predicate(&all) {
                break;
            }
            if step == 63 {
                break;
            }
        }
        all
    }

    #[test]
    fn sequence_floor_roundtrips_through_ffi_state_and_floor() {
        let source = node("sequence", 21);
        let sent = source.announce(0).expect("announce");
        assert!(!sent.outbound.is_empty());
        let seq = source.last_seq();
        assert!(seq > 0, "an emitted frame must advance last_seq");
        let state = source.export_state().expect("export");

        let restored = node("sequence", 21);
        restored.import_state(state).expect("import");
        assert_eq!(restored.last_seq(), seq, "state import restores last_seq");

        // The app persists the floor separately and applies it even if the full state snapshot is
        // stale: the floor must only move forward and new frames must stay above it.
        restored.set_sequence_floor(seq + 100).expect("set floor");
        assert_eq!(restored.last_seq(), seq + 100);
        restored
            .set_sequence_floor(seq)
            .expect("lower floor is ignored");
        assert_eq!(restored.last_seq(), seq + 100);

        let next = restored.announce(120_000).expect("announce after floor");
        assert!(!next.outbound.is_empty());
        assert!(restored.last_seq() > seq + 100);
    }

    #[test]
    fn stale_state_plus_persisted_floor_prevents_sequence_reuse() {
        // Reproduces the Android failure shape: full state restored from an older snapshot, then the
        // separate persisted floor (taken after more sends) is applied before sending again.
        let source = node("stale", 22);
        source.announce(0).expect("first announce");
        let stale_state = source.export_state().expect("export");
        let old_floor = source.last_seq();
        source.announce(61_000).expect("second announce");
        let fresh_floor = source.last_seq();
        assert!(fresh_floor > old_floor);

        let restarted = node("stale", 22);
        restarted
            .import_state(stale_state)
            .expect("import stale state");
        assert_eq!(restarted.last_seq(), old_floor);
        restarted
            .set_sequence_floor(fresh_floor)
            .expect("apply persisted floor");
        assert_eq!(restarted.last_seq(), fresh_floor);
        let next = restarted.announce(122_000).expect("post-floor announce");
        assert!(!next.outbound.is_empty());
        assert!(
            restarted.last_seq() > fresh_floor,
            "frames after a stale-state restore must never reuse an old sequence number"
        );
    }

    #[test]
    fn encode_avif_produces_a_deterministic_avif_or_a_validation_error() {
        let node = node("avif", 41);
        let mut rgba = Vec::with_capacity(32 * 24 * 4);
        for y in 0..24u32 {
            for x in 0..32u32 {
                rgba.extend_from_slice(&[x as u8, y as u8, (x ^ y) as u8, 255]);
            }
        }
        let first = node.encode_avif(rgba.clone(), 32, 24, 40, 8).expect("avif");
        let second = node.encode_avif(rgba.clone(), 32, 24, 40, 8).expect("avif");
        assert_eq!(first, second, "bundled encoder must be deterministic");
        assert_eq!(&first[4..12], b"ftypavif");

        assert!(
            node.encode_avif(rgba, 32, 24, 0, 11).is_ok(),
            "quality/speed are clamped"
        );
        assert!(node.encode_avif(vec![0; 8], 2, 2, 40, 8).is_err());
        assert!(node.encode_avif(Vec::new(), 0, 0, 40, 8).is_err());
    }

    #[test]
    fn cancel_message_stops_an_in_flight_attachment_and_surfaces_the_event() {
        let node = node("cancel", 31);
        let channel = node
            .join_channel("cancel-test".into(), b64(&[7u8; 32]))
            .expect("channel");
        let target = FfiTarget::Channel {
            channel_id_hex: channel.channel_id_hex.clone(),
        };
        let sent = node
            .send_attachment(
                target.clone(),
                "image/webp".into(),
                None,
                vec![1u8; 1_200],
                None,
                1_000,
            )
            .expect("attachment");
        let msg_id = sent.msg_id.expect("msg id");
        let res_ids: Vec<u32> = sent
            .outbound
            .iter()
            .filter_map(|out| {
                let frame = &out.frame;
                (frame.len() >= 14 && frame[0] >> 3 == 3)
                    .then(|| u32::from_be_bytes([frame[10], frame[11], frame[12], frame[13]]))
            })
            .collect();

        assert!(
            node.cancel_message(msg_id as u32),
            "in-flight send must cancel"
        );
        assert!(
            !node.cancel_message(msg_id as u32),
            "cancel is not idempotent-active"
        );

        // The cancelled event is delivered by the next processed call (Android calls tick).
        let processed = node.tick(2_000).expect("tick");
        assert!(processed.events.iter().any(|event| matches!(
            event,
            FfiEvent::MessageCancelled { msg_id: id } if *id == msg_id
        )));
        // No later tick may emit a frame that belongs to the cancelled message/resource.
        for step in 3..40u64 {
            let processed = node.tick((step * 1_000) as i64).expect("tick");
            for out in processed.outbound {
                let frame = &out.frame;
                if frame.len() >= 14 && matches!(frame[0] >> 3, 1 | 3) {
                    let msg_ref = u32::from_be_bytes([frame[2], frame[3], frame[4], frame[5]]);
                    assert_ne!(
                        msg_ref, msg_id as u32,
                        "cancelled attachment emitted a frame on tick {step}"
                    );
                    let res_id = u32::from_be_bytes([frame[6], frame[7], frame[8], frame[9]]);
                    assert!(
                        !res_ids.contains(&res_id),
                        "cancelled resource still emitting"
                    );
                }
            }
        }
    }

    #[test]
    fn sender_aware_retry_and_cancel_keep_the_legacy_surface() {
        let a = node("alice", 61);
        let b = node("bob", 62);
        let a_id = a.node_id();
        let b_id = b.node_id();
        a.add_contact(b.public_identity_b64(), "bob".into())
            .expect("contact b");
        b.add_contact(a.public_identity_b64(), "alice".into())
            .expect("contact a");
        let sent = a
            .send_text(
                FfiTarget::Direct {
                    node_id_hex: b_id.clone(),
                },
                "sender scoped".into(),
                1_000,
            )
            .expect("send");
        let msg_id = sent.msg_id.expect("msg id");
        let msg_u32 = msg_id as u32;

        // A foreign sender never owns a local outgoing message, even with the same numeric id.
        assert!(
            !a.cancel_message_from(b_id.clone(), msg_u32)
                .expect("valid sender"),
            "a foreign sender must not cancel a local message"
        );
        assert!(
            a.retry_message_from(b_id, msg_id, 2_000).is_err(),
            "a foreign sender must not retry a local message"
        );

        // The owning (local) sender can retry the pending message explicitly.
        let retried = a
            .retry_message_from(a_id.clone(), msg_id, 2_000)
            .expect("local retry");
        assert!(!retried.outbound.is_empty());

        // The legacy no-sender methods keep working and default to the local node.
        let compat = a.retry_message(msg_id, 3_000).expect("compat retry");
        assert!(!compat.outbound.is_empty());
        assert!(a.cancel_message(msg_u32), "compat cancel must succeed");
        assert!(
            !a.cancel_message_from(a_id, msg_u32).expect("valid sender"),
            "cancel stays idempotent"
        );
        assert!(!a.cancel_message(msg_u32));
        assert!(
            a.retry_message(msg_id, 4_000).is_err(),
            "a cancelled message is no longer pending"
        );
        assert!(a.cancel_message_from("not-hex".into(), msg_u32).is_err());
    }

    #[test]
    fn mark_read_resolves_unique_ids_and_rejects_ambiguous_ones() {
        let target = node("carol", 63);
        let target_ident = PublicIdentity::from_bytes(
            &b64_decode(&target.public_identity_b64()).expect("target identity"),
        )
        .expect("public identity");
        let target_id = NodeId::from_hex(&target.node_id()).expect("target id");
        let mut alice = openmesh_core::engine_from_seed(
            &[64u8; 32],
            openmesh_core::EngineConfig::client("alice"),
        );
        let mut bob = openmesh_core::engine_from_seed(
            &[65u8; 32],
            openmesh_core::EngineConfig::client("bob"),
        );
        alice.add_contact(target_ident, Some("carol".into()));
        bob.add_contact(target_ident, Some("carol".into()));
        let alice_id = alice.node_id();
        let bob_id = bob.node_id();
        target
            .add_contact(b64(&alice.public_identity().to_bytes()), "alice".into())
            .expect("add alice");
        target
            .add_contact(b64(&bob.public_identity().to_bytes()), "bob".into())
            .expect("add bob");

        let shared_id = 7_777u32;
        let received = ingest_core_frames(
            &target,
            alice
                .send_message(
                    Target::Direct(target_id),
                    AppMessage::text(shared_id, 1_000, "from alice"),
                    1_000,
                )
                .expect("alice message"),
            1_000,
        );
        assert!(received.iter().any(
            |event| matches!(event, FfiEvent::Message { text, .. } if text.as_deref() == Some("from alice"))
        ));
        ingest_core_frames(
            &target,
            bob.send_message(
                Target::Direct(target_id),
                AppMessage::text(shared_id, 2_000, "from bob"),
                2_000,
            )
            .expect("bob message"),
            2_000,
        );
        assert_eq!(target.received_senders(shared_id).len(), 2);

        // The compat method refuses to pick one arbitrarily.
        let ambiguous = target.mark_read(i64::from(shared_id), 3_000);
        assert!(
            matches!(ambiguous, Err(FfiError::InvalidArgument { ref msg }) if msg.contains("ambiguous")),
            "ambiguous ids must not acknowledge an arbitrary sender: {ambiguous:?}"
        );

        // Sender-aware read receipts work for both messages with the same id.
        let alice_receipt = target
            .mark_read_from(alice_id.to_hex(), i64::from(shared_id), 3_000)
            .expect("alice read receipt");
        let mut ack_events = Vec::new();
        for out in alice_receipt.outbound {
            ack_events.extend(alice.ingest(&out.frame, None, 3_000).events);
        }
        assert!(
            ack_events
                .iter()
                .any(|event| matches!(event, Event::Ack { ack, .. } if ack.kind == AckKind::Read)),
            "alice must receive the read receipt"
        );
        target
            .mark_read_from(bob_id.to_hex(), i64::from(shared_id), 3_100)
            .expect("bob read receipt");

        // A unique id keeps the historical compat path working.
        let unique_id = 7_778u32;
        ingest_core_frames(
            &target,
            alice
                .send_message(
                    Target::Direct(target_id),
                    AppMessage::text(unique_id, 4_000, "unique"),
                    4_000,
                )
                .expect("unique message"),
            4_000,
        );
        target
            .mark_read(i64::from(unique_id), 4_100)
            .expect("unique compat read");

        // The sender must match the message, not just its numeric id.
        assert!(matches!(
            target.mark_read_from(bob_id.to_hex(), i64::from(unique_id), 4_200),
            Err(FfiError::UnknownPeer { .. })
        ));
        assert!(matches!(
            target.mark_read_from("not-hex".into(), i64::from(unique_id), 4_300),
            Err(FfiError::InvalidArgument { .. })
        ));
    }

    #[test]
    fn incoming_attachment_metadata_is_scoped_by_sender() {
        let target = node("carol", 66);
        let target_ident = PublicIdentity::from_bytes(
            &b64_decode(&target.public_identity_b64()).expect("target identity"),
        )
        .expect("public identity");
        let target_id = NodeId::from_hex(&target.node_id()).expect("target id");
        let mut alice = openmesh_core::engine_from_seed(
            &[67u8; 32],
            openmesh_core::EngineConfig::client("alice"),
        );
        let mut bob = openmesh_core::engine_from_seed(
            &[68u8; 32],
            openmesh_core::EngineConfig::client("bob"),
        );
        alice.add_contact(target_ident, Some("carol".into()));
        bob.add_contact(target_ident, Some("carol".into()));
        target
            .add_contact(b64(&alice.public_identity().to_bytes()), "alice".into())
            .expect("add alice");
        target
            .add_contact(b64(&bob.public_identity().to_bytes()), "bob".into())
            .expect("add bob");

        let shared_id = 8_888u32;
        let message = |res_id: u32, name: &str| {
            let mut message = AppMessage::text(shared_id, 0, "");
            message.kind = MessageKind::Attachment;
            message.text = None;
            message.attachment = Some(AttachmentRef {
                res_id,
                mime: "a".into(),
                size: 1,
                sha256: [9u8; 32],
                chunk_bytes: 180,
                chunk_count: 1,
                duration_ms: None,
                name: Some(name.into()),
            });
            message
        };
        for (sender, res_id, name) in [(&mut alice, 0x1111u32, "a"), (&mut bob, 0x2222u32, "b")] {
            let sent = sender
                .send_message(Target::Direct(target_id), message(res_id, name), 1_000)
                .expect("attachment message");
            let events = ingest_core_frames(&target, sent, 1_000);
            assert!(
                events.iter().any(|event| matches!(
                    event,
                    FfiEvent::Message { msg_id, .. } if *msg_id == i64::from(shared_id)
                )),
                "attachment metadata must arrive as a message event"
            );
        }
        let metadata = target
            .incoming_attachments
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert_eq!(
            metadata.len(),
            2,
            "the same id from two senders must keep two metadata entries"
        );
        assert_eq!(
            metadata
                .get(&(alice.node_id(), shared_id))
                .and_then(|(name, _)| name.clone())
                .as_deref(),
            Some("a")
        );
        assert_eq!(
            metadata
                .get(&(bob.node_id(), shared_id))
                .and_then(|(name, _)| name.clone())
                .as_deref(),
            Some("b")
        );
    }

    #[test]
    fn resource_pace_interval_helper_matches_duty_budget() {
        // MEDIUM_FAST 240 B = 611 ms airtime; batch 2 at EU868 10 % duty = 12 220 ms.
        assert_eq!(
            openmesh_resource_pace_interval_ms("MEDIUM_FAST".into(), "EU868".into(), 2)
                .expect("pace"),
            12_220
        );
        assert!(openmesh_resource_pace_interval_ms("NOPE".into(), "EU868".into(), 2).is_err());
        assert!(
            openmesh_resource_pace_interval_ms("MEDIUM_FAST".into(), "NOPE".into(), 2).is_err()
        );
        let node = node("pacer", 7);
        node.set_resource_pace_interval_ms(12_220)
            .expect("apply pace");
        node.set_resource_pace_interval_ms(0)
            .expect("clamped by engine");
    }

    #[test]
    fn legacy_state_json_without_msg_fields_still_imports() {
        let node = node("legacy-state", 12);
        let exported = node.export_state().expect("export");
        let mut value: serde_json::Value = serde_json::from_slice(&exported).expect("state JSON");
        let object = value.as_object_mut().expect("state object");
        object.remove("msg_counter");
        object.remove("msg_id_epoch");
        object.insert("version".into(), serde_json::Value::from(1));
        let legacy = serde_json::to_vec(&value).expect("legacy bytes");
        node.import_state(legacy).expect("legacy import");

        // Re-export: the imported legacy state must have advanced to the new epoch/counter floor.
        let reexported = node.export_state().expect("re-export");
        let value: serde_json::Value = serde_json::from_slice(&reexported).expect("JSON");
        assert_eq!(value["version"], 2);
        assert_eq!(value["msg_id_epoch"], 1);
        assert!(value["msg_counter"].as_u64().expect("counter") >= 0x8000_0000);
    }

    #[test]
    fn restored_state_never_reuses_attachment_message_ids() {
        let first_node = node("media", 9);
        let channel = first_node
            .join_channel("media-test".into(), b64(&[7u8; 32]))
            .expect("channel");
        let target = FfiTarget::Channel {
            channel_id_hex: channel.channel_id_hex.clone(),
        };
        let first = first_node
            .send_attachment(
                target.clone(),
                "audio/c2-1300".into(),
                None,
                vec![1u8; 308],
                Some(2_000),
                1_000,
            )
            .expect("first attachment");
        let first_id = first.msg_id.expect("msg id");
        // A stalled transfer must not release its id: a second media message gets a fresh one.
        let stalled = first_node
            .send_attachment(
                target.clone(),
                "image/webp".into(),
                None,
                vec![2u8; 400],
                None,
                1_500,
            )
            .expect("second attachment");
        assert_ne!(first_id, stalled.msg_id.expect("msg id"));

        // Export/import simulates an app restart; the persisted counter/epoch must prevent reuse.
        let state = first_node.export_state().expect("export state");
        let text = String::from_utf8_lossy(&state);
        assert!(text.contains("msg_counter"));
        assert!(text.contains("msg_id_epoch"));
        let second_node = node("media", 9);
        second_node.import_state(state).expect("import state");
        let after_restart = second_node
            .send_attachment(
                target,
                "audio/c2-1300".into(),
                None,
                vec![3u8; 308],
                Some(2_000),
                2_000,
            )
            .expect("post-restart attachment");
        assert_ne!(first_id, after_restart.msg_id.expect("msg id"));
    }

    #[test]
    fn ffi_resource_id_candidates_skip_active_and_zero() {
        let node = node("resource-collision", 63);
        let active = 0xC011_3000;
        node.outgoing_resources
            .lock()
            .expect("outgoing resources")
            .insert(
                active,
                OutgoingResourceMeta {
                    msg_id: 123,
                    mime: "image/jpeg".into(),
                },
            );
        let fresh = 0xC011_3001;
        let mut candidates = [active, 0, fresh].into_iter();
        let allocated =
            node.next_res_id_with(|| candidates.next().expect("deterministic candidate sequence"));
        assert_eq!(allocated, fresh);
        assert_eq!(
            node.outgoing_resources
                .lock()
                .expect("outgoing resources")
                .get(&active)
                .map(|meta| meta.msg_id),
            Some(123)
        );
    }

    #[test]
    fn config_defaults_and_validation() {
        let config = FfiConfig::default();
        assert_eq!(config.node_class, "client");
        assert!(validate_config(&config).is_ok());
        assert!(
            validate_config(&FfiConfig {
                profile: "NOPE".into(),
                ..config.clone()
            })
            .is_err()
        );
        assert!(
            validate_config(&FfiConfig {
                region: "MARS".into(),
                ..config.clone()
            })
            .is_err()
        );
        assert!(
            validate_config(&FfiConfig {
                node_class: "wizard".into(),
                ..config.clone()
            })
            .is_err()
        );
        assert!(
            validate_config(&FfiConfig {
                announce_interval_s: 10,
                ..config
            })
            .is_err()
        );
    }

    #[test]
    fn identity_is_public_and_deterministic() {
        let a = node("a", 7);
        let b = node("a", 7);
        assert_eq!(a.node_id(), b.node_id());
        assert_eq!(a.node_id().len(), 16);
        let identity = b64_decode(&a.public_identity_b64()).expect("base64 identity");
        assert_eq!(identity.len(), 72);
        assert!(a.config_json().contains("\"nodeClass\":\"client\""));
    }

    #[test]
    fn set_config_applies_live_and_rejects_unknown_fields() {
        let a = node("a", 11);
        a.set_config(
            r#"{"name":"renamed","profile":"LONG_FAST","region":"US915","storeForward":true}"#
                .to_string(),
        )
        .expect("patch");
        assert!(a.config_json().contains("\"name\":\"renamed\""));
        assert!(a.config_json().contains("\"storeForward\":true"));
        assert!(a.set_config(r#"{"bogus":1}"#.to_string()).is_err());
    }

    #[test]
    fn two_nodes_exchange_direct_message_and_ack() {
        let a = node("alice", 1);
        let b = node("bob", 2);
        let bob = b.node_id();
        // Announces first so each peer identity is known.
        let now = 1_000;
        let pa = a.announce(now).expect("announce a");
        let pb = b.announce(now).expect("announce b");
        deliver(&a, &b, &pa, now, &mut Vec::new());
        deliver(&b, &a, &pb, now, &mut Vec::new());

        let sent = a
            .send_text(
                FfiTarget::Direct {
                    node_id_hex: bob.clone(),
                },
                "hello bob".into(),
                2_000,
            )
            .expect("send");
        assert!(sent.msg_id.is_some());
        let msg_id = sent.msg_id.unwrap();
        let mut events = Vec::new();
        deliver(&a, &b, &sent, 2_000, &mut events);
        events.extend(pump(&a, &b, 2_000, |events| {
            events
                .iter()
                .any(|event| matches!(event, FfiEvent::Ack { kind, .. } if kind == "delivered"))
        }));
        assert!(
            events.iter().any(|event| matches!(event, FfiEvent::Message { msg_id: id, text, .. } if *id == msg_id && text.as_deref() == Some("hello bob"))),
            "message not delivered: {events:?}"
        );
        assert!(
            events.iter().any(|event| matches!(event, FfiEvent::Ack { msg_id: id, kind } if *id == msg_id && kind == "delivered")),
            "ack not delivered: {events:?}"
        );
    }

    #[test]
    fn channel_create_join_and_group_message() {
        let a = node("alice", 3);
        let b = node("bob", 4);
        let channel = a.create_channel("family".into()).expect("create");
        assert_eq!(channel.channel_id_hex.len(), 16);
        assert!(channel.invite_url.starts_with("openmesh://channel?"));
        assert_eq!(
            b.join_channel(channel.name.clone(), channel.psk_b64.clone())
                .expect("join")
                .channel_id_hex,
            channel.channel_id_hex
        );
        let now = 500;
        let pa = a.announce(now).expect("announce a");
        let pb = b.announce(now).expect("announce b");
        deliver(&a, &b, &pa, now, &mut Vec::new());
        deliver(&b, &a, &pb, now, &mut Vec::new());
        let sent = a
            .send_text(
                FfiTarget::Channel {
                    channel_id_hex: channel.channel_id_hex.clone(),
                },
                "hi family".into(),
                1_000,
            )
            .expect("send channel");
        let mut events = Vec::new();
        deliver(&a, &b, &sent, 1_000, &mut events);
        events.extend(pump(&a, &b, 1_000, |_| false));
        assert!(
            events.iter().any(|event| matches!(event, FfiEvent::GroupMessage { channel: group_channel, text, .. } if group_channel == &channel.channel_id_hex && text.as_deref() == Some("hi family"))),
            "group message not delivered: {events:?}"
        );
        assert_eq!(b.channels().len(), 1);
        assert!(!b.channels()[0].invite_url.is_empty());
        assert!(!b.config_json().contains(&channel.psk_b64));
    }

    #[test]
    fn attachment_round_trip_delivers_resource_received() {
        let a = node("alice", 5);
        let b = node("bob", 6);
        let bob = b.node_id();
        let now = 1_000;
        let pa = a.announce(now).expect("announce a");
        let pb = b.announce(now).expect("announce b");
        deliver(&a, &b, &pa, now, &mut Vec::new());
        deliver(&b, &a, &pb, now, &mut Vec::new());

        let payload = b"a tiny image payload".to_vec();
        let sent = a
            .send_attachment(
                FfiTarget::Direct {
                    node_id_hex: bob.clone(),
                },
                "image/jpeg".into(),
                Some("photo.jpg".into()),
                payload.clone(),
                None,
                2_000,
            )
            .expect("send attachment");
        assert!(sent.msg_id.is_some());
        let mut events = Vec::new();
        deliver(&a, &b, &sent, 2_000, &mut events);
        events.extend(pump(&a, &b, 2_000, |events| {
            events
                .iter()
                .any(|event| matches!(event, FfiEvent::ResourceReceived { .. }))
        }));
        let received = events
            .iter()
            .find_map(|event| match event {
                FfiEvent::ResourceReceived {
                    mime,
                    filename,
                    data,
                    channel,
                    ..
                } => Some((
                    mime.clone(),
                    filename.clone(),
                    data.clone(),
                    channel.clone(),
                )),
                _ => None,
            })
            .expect("resource received");
        assert_eq!(received.0, "image/jpeg");
        assert_eq!(received.1.as_deref(), Some("photo.jpg"));
        assert_eq!(received.2, payload);
        assert!(received.3.is_none());
        assert!(
            events.iter().any(
                |event| matches!(event, FfiEvent::AttachmentSent { peer, .. } if peer == &bob)
            )
        );
    }

    #[test]
    fn send_page_request_sends_exact_control_text_and_is_visible() {
        let a = node("requester", 71);
        let b = node("responder", 72);
        let alice = a.node_id();
        let bob = b.node_id();
        let now = 1_000;
        let pa = a.announce(now).expect("announce a");
        let pb = b.announce(now).expect("announce b");
        deliver(&a, &b, &pa, now, &mut Vec::new());
        deliver(&b, &a, &pb, now, &mut Vec::new());
        let target = FfiTarget::Direct {
            node_id_hex: bob.clone(),
        };

        let root = a
            .send_page_request(target.clone(), PAGE_SITE_KEY.into(), None, 2_000)
            .expect("root request");
        let root_id = root.msg_id.expect("root msg id");
        let expected_root = format!("OM/page/1 root {PAGE_SITE_KEY}");
        let mut events = Vec::new();
        deliver(&a, &b, &root, 2_000, &mut events);
        assert!(
            events.iter().any(|event| matches!(
                event,
                FfiEvent::Message { from, msg_id, kind, text, .. }
                    if from == &alice
                        && *msg_id == root_id
                        && kind == "control"
                        && text.as_deref() == Some(expected_root.as_str())
            )),
            "root control message not visible: {events:?}"
        );

        let block = a
            .send_page_request(
                target,
                PAGE_SITE_KEY.into(),
                Some(PAGE_INDEX_BLOCK.into()),
                3_000,
            )
            .expect("block request");
        let block_id = block.msg_id.expect("block msg id");
        let expected_block = format!("OM/page/1 block {PAGE_INDEX_BLOCK}");
        events.clear();
        deliver(&a, &b, &block, 3_000, &mut events);
        assert!(
            events.iter().any(|event| matches!(
                event,
                FfiEvent::Message { from, msg_id, kind, text, .. }
                    if from == &alice
                        && *msg_id == block_id
                        && kind == "control"
                        && text.as_deref() == Some(expected_block.as_str())
            )),
            "block control message not visible: {events:?}"
        );

        assert!(
            a.send_page_request(
                FfiTarget::Direct { node_id_hex: bob },
                "not-hex".into(),
                None,
                4_000,
            )
            .is_err(),
            "invalid site key must fail"
        );
        assert!(
            a.send_page_request(
                FfiTarget::Direct {
                    node_id_hex: a.node_id(),
                },
                PAGE_SITE_KEY.into(),
                Some("not-hex".into()),
                4_000,
            )
            .is_err(),
            "invalid block id must fail"
        );
        assert!(
            a.send_page_request(
                FfiTarget::Channel {
                    channel_id_hex: "01".repeat(8),
                },
                PAGE_SITE_KEY.into(),
                None,
                4_000,
            )
            .is_err(),
            "page requests are direct only"
        );
    }

    #[test]
    fn flow_c_page_resources_arrive_with_page_mime_and_progress_metadata() {
        let a = node("sender", 73);
        let b = node("receiver", 74);
        let alice = a.node_id();
        let bob = b.local_node_id();
        let now = 1_000;
        let pa = a.announce(now).expect("announce a");
        let pb = b.announce(now).expect("announce b");
        deliver(&a, &b, &pa, now, &mut Vec::new());
        deliver(&b, &a, &pb, now, &mut Vec::new());

        // Flow-C responses are bare resources (no attachment app message) with a page MIME.
        let manifest_res_id = 0x0A01_0001u32;
        let manifest_msg_id;
        let processed = {
            let mut engine = a.lock_engine().expect("engine a");
            let msg_id = engine.allocate_message_id();
            manifest_msg_id = msg_id;
            engine
                .send_resource(
                    Target::Direct(bob),
                    msg_id,
                    manifest_res_id,
                    ResourceKind::Attachment,
                    PAGE_MANIFEST_MIME,
                    PAGE_MANIFEST_ENVELOPE,
                    2_000,
                )
                .expect("send manifest resource")
        };
        let processed = a.map_processed(processed).expect("map manifest resource");
        let mut events = Vec::new();
        deliver(&a, &b, &processed, 2_000, &mut events);
        if !events.iter().any(|event| {
            matches!(
                event,
                FfiEvent::ResourceReceived { mime, .. } if mime == PAGE_MANIFEST_MIME
            )
        }) {
            events.extend(pump(&a, &b, 2_000, |events| {
                events.iter().any(|event| {
                    matches!(
                        event,
                        FfiEvent::ResourceReceived { mime, .. } if mime == PAGE_MANIFEST_MIME
                    )
                })
            }));
        }
        let manifest = events
            .iter()
            .find_map(|event| match event {
                FfiEvent::ResourceReceived {
                    peer,
                    channel,
                    msg_id,
                    res_id,
                    mime,
                    filename,
                    data,
                    duration_ms,
                } if mime == PAGE_MANIFEST_MIME => Some((
                    peer.clone(),
                    channel.clone(),
                    *msg_id,
                    *res_id,
                    filename.clone(),
                    data.clone(),
                    *duration_ms,
                )),
                _ => None,
            })
            .expect("manifest resource received");
        assert_eq!(manifest.0, alice);
        assert_eq!(manifest.1, None);
        assert_eq!(manifest.2, i64::from(manifest_msg_id));
        assert_eq!(manifest.3, i64::from(manifest_res_id));
        assert_eq!(manifest.4, None);
        assert_eq!(manifest.5.as_slice(), PAGE_MANIFEST_ENVELOPE);
        assert_eq!(manifest.6, None);
        assert!(
            events.iter().any(|event| matches!(
                event,
                FfiEvent::ResourceProgress { peer, msg_id, res_id, mime, filename, .. }
                    if peer == &alice
                        && *msg_id == i64::from(manifest_msg_id)
                        && *res_id == i64::from(manifest_res_id)
                        && mime.as_deref() == Some(PAGE_MANIFEST_MIME)
                        && filename.is_none()
            )),
            "incoming page progress must carry mime and msg_id: {events:?}"
        );
        let info = crate::pages::openmesh_page_manifest_verify(
            crate::pages::FfiManifestInput::Envelope {
                bytes: manifest.5.clone(),
            },
            PAGE_SITE_KEY.into(),
        )
        .expect("verify manifest received over flow C");
        assert_eq!(info.site_key_hex, PAGE_SITE_KEY);

        let block_res_id = 0x0A01_0002u32;
        let block_msg_id;
        let processed = {
            let mut engine = a.lock_engine().expect("engine a");
            let msg_id = engine.allocate_message_id();
            block_msg_id = msg_id;
            engine
                .send_resource(
                    Target::Direct(bob),
                    msg_id,
                    block_res_id,
                    ResourceKind::Attachment,
                    PAGE_BLOCK_MIME,
                    PAGE_INDEX_BYTES,
                    3_000,
                )
                .expect("send block resource")
        };
        let processed = a.map_processed(processed).expect("map block resource");
        events.clear();
        deliver(&a, &b, &processed, 3_000, &mut events);
        if !events.iter().any(|event| {
            matches!(
                event,
                FfiEvent::ResourceReceived { mime, .. } if mime == PAGE_BLOCK_MIME
            )
        }) {
            events.extend(pump(&a, &b, 3_000, |events| {
                events.iter().any(|event| {
                    matches!(
                        event,
                        FfiEvent::ResourceReceived { mime, .. } if mime == PAGE_BLOCK_MIME
                    )
                })
            }));
        }
        let block = events
            .iter()
            .find_map(|event| match event {
                FfiEvent::ResourceReceived {
                    peer,
                    msg_id,
                    res_id,
                    mime,
                    filename,
                    data,
                    ..
                } if mime == PAGE_BLOCK_MIME => Some((
                    peer.clone(),
                    *msg_id,
                    *res_id,
                    filename.clone(),
                    data.clone(),
                )),
                _ => None,
            })
            .expect("page block resource received");
        assert_eq!(block.0, alice);
        assert_eq!(block.1, i64::from(block_msg_id));
        assert_eq!(block.2, i64::from(block_res_id));
        assert_eq!(block.3, None);
        assert_eq!(block.4.as_slice(), PAGE_INDEX_BYTES);
        assert_eq!(
            crate::pages::openmesh_page_block_id_hex(block.4.clone()),
            PAGE_INDEX_BLOCK
        );
        assert!(
            events.iter().any(|event| matches!(
                event,
                FfiEvent::ResourceProgress { peer, msg_id, res_id, mime, .. }
                    if peer == &alice
                        && *msg_id == i64::from(block_msg_id)
                        && *res_id == i64::from(block_res_id)
                        && mime.as_deref() == Some(PAGE_BLOCK_MIME)
            )),
            "page block progress must carry its mime: {events:?}"
        );
        let verification = crate::pages::openmesh_page_verify(
            crate::pages::FfiManifestInput::Envelope {
                bytes: PAGE_MANIFEST_ENVELOPE.to_vec(),
            },
            PAGE_SITE_KEY.into(),
            "index".into(),
            block.4.clone(),
        )
        .expect("verify page block received over flow C");
        assert_eq!(verification.page.block_id_hex, PAGE_INDEX_BLOCK);
    }

    #[test]
    fn state_export_import_round_trips_contacts_and_channels() {
        let a = node("alice", 8);
        let b = node("bob", 9);
        a.add_contact(b.public_identity_b64(), "Bob".into())
            .expect("contact");
        let channel = a.create_channel("family".into()).expect("create");
        let exported = a.export_state().expect("export");
        assert!(!exported.is_empty());
        // The exported blob contains channel keys, so the app must encrypt it.
        assert!(String::from_utf8_lossy(&exported).contains("psk_b64"));

        let restored = node("alice", 8);
        restored.import_state(exported.clone()).expect("import");
        assert_eq!(restored.node_id(), a.node_id());
        let round_trip = restored.export_state().expect("re-export");
        let round_trip_text = String::from_utf8_lossy(&round_trip);
        assert!(round_trip_text.contains(&b.public_identity_b64()));
        assert!(round_trip_text.contains("Bob"));
        let channels = restored.channels();
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].channel_id_hex, channel.channel_id_hex);
        assert!(channels[0].invite_url.contains("psk="));
    }

    fn config_value(node: &OpenMeshNode) -> serde_json::Value {
        serde_json::from_str(&node.config_json()).expect("config_json is JSON")
    }

    #[test]
    fn regulatory_override_defaults_disabled_and_echoes_state() {
        let a = node("a", 30);
        let config = config_value(&a);
        assert_eq!(config["regulatoryOverride"]["enabled"], false);
        assert_eq!(config["regulatoryOverride"]["acknowledged"], false);
        assert!(config["regulatoryOverride"]["dutyCyclePct"].is_null());
        assert_eq!(config["overrideActive"], false);
        // Disabled override = legal region duty for EU868.
        assert_eq!(config["effectiveDutyPct"], 10);
        assert_eq!(a.stats().effective_duty_pct, Some(10));
    }

    #[test]
    fn regulatory_override_requires_ack_only_when_exceeding() {
        let a = node("a", 31);
        let error = a
            .set_config(r#"{"regulatoryOverride":{"enabled":true,"dutyCyclePct":100}}"#.to_string())
            .unwrap_err();
        let FfiError::InvalidArgument { msg } = error else {
            panic!("expected InvalidArgument, got {error:?}");
        };
        assert!(msg.contains("acknowledg"), "message: {msg}");
        // Nothing changed.
        assert_eq!(config_value(&a)["overrideActive"], false);

        // Acknowledged exceeding override is accepted and echoed in camelCase.
        a.set_config(
            r#"{"regulatoryOverride":{"enabled":true,"acknowledged":true,"dutyCyclePct":100,"maxPowerDbm":22,"reason":"emergency"}}"#
                .to_string(),
        )
        .expect("acknowledged override");
        let config = config_value(&a);
        assert_eq!(config["regulatoryOverride"]["enabled"], true);
        assert_eq!(config["regulatoryOverride"]["acknowledged"], true);
        assert_eq!(config["regulatoryOverride"]["dutyCyclePct"], 100);
        assert_eq!(config["regulatoryOverride"]["maxPowerDbm"], 22);
        assert_eq!(config["overrideActive"], true);
        assert_eq!(config["effectiveDutyPct"], 100);
        assert_eq!(a.stats().effective_duty_pct, Some(100));

        // Safe reductions need no acknowledgement (contract §2.1 rule 3).
        let b = node("b", 32);
        b.set_config(
            r#"{"regulatoryOverride":{"enabled":true,"dutyCyclePct":5,"maxPowerDbm":15}}"#
                .to_string(),
        )
        .expect("safe reduction");
        let config = config_value(&b);
        assert_eq!(config["regulatoryOverride"]["acknowledged"], false);
        assert_eq!(config["regulatoryOverride"]["dutyCyclePct"], 5);
        assert_eq!(config["overrideActive"], true);
        assert_eq!(config["effectiveDutyPct"], 5);

        // 0 % means "no transmissions", valid without acknowledgement.
        let c = node("c", 33);
        c.set_config(r#"{"regulatoryOverride":{"enabled":true,"dutyCyclePct":0}}"#.to_string())
            .expect("zero TX override");
        assert_eq!(config_value(&c)["effectiveDutyPct"], 0);
    }

    #[test]
    fn regulatory_override_snake_case_reason_escaping_and_bounds() {
        let a = node("a", 34);
        let reason = "quote \" and backslash \\ and newline\n";
        let patch = serde_json::json!({
            "regulatory_override": {
                "enabled": true,
                "acknowledged": true,
                "duty_cycle_pct": 20,
                "reason": reason,
            }
        });
        a.set_config(patch.to_string())
            .expect("snake_case override with escaped reason");
        let config = config_value(&a);
        assert_eq!(config["regulatoryOverride"]["dutyCyclePct"], 20);
        assert_eq!(config["regulatoryOverride"]["reason"], reason);

        let error = a
            .set_config(
                serde_json::json!({"regulatoryOverride": {"frequencyKhz": 100_000}}).to_string(),
            )
            .unwrap_err();
        assert!(matches!(error, FfiError::InvalidArgument { .. }));

        let error = a
            .set_config(
                serde_json::json!({"regulatoryOverride": {"reason": "x".repeat(140)}}).to_string(),
            )
            .unwrap_err();
        let FfiError::InvalidArgument { msg } = error else {
            panic!("expected InvalidArgument");
        };
        assert!(
            msg.contains("reason") || msg.contains("120"),
            "message: {msg}"
        );

        let error = a
            .set_config(serde_json::json!({"regulatoryOverride": {"bogus": true}}).to_string())
            .unwrap_err();
        assert!(matches!(error, FfiError::InvalidArgument { .. }));
    }

    #[test]
    fn errors_are_typed_and_message_ids_are_returned() {
        let a = node("alice", 10);
        assert!(matches!(
            a.send_text(
                FfiTarget::Direct {
                    node_id_hex: "00112233445566ff".into()
                },
                "hello".into(),
                100
            ),
            Err(FfiError::UnknownPeer { .. })
        ));
        assert!(matches!(
            a.ingest_frame(vec![0u8; MAX_FRAME_LEN + 1], 100),
            Err(FfiError::PayloadTooLarge { .. })
        ));
        assert!(matches!(
            a.ingest_frame(Vec::new(), 100),
            Err(FfiError::InvalidArgument { .. })
        ));
        assert!(matches!(
            a.send_text(
                FfiTarget::Direct {
                    node_id_hex: "not-hex".into()
                },
                "hello".into(),
                100
            ),
            Err(FfiError::InvalidArgument { .. })
        ));
        assert!(matches!(
            a.mark_read(123, 100),
            Err(FfiError::UnknownPeer { .. })
        ));
        let announced = a.announce(100).expect("announce");
        assert!(announced.msg_id.is_none());
        assert!(!announced.outbound.is_empty());
    }
    #[test]
    fn voice_tiers_encode_decode_and_round_trip() {
        fn sine(duration_ms: u64) -> Vec<u8> {
            let samples = (8000 * duration_ms / 1000) as usize;
            let mut pcm = Vec::with_capacity(samples * 2);
            for index in 0..samples {
                let t = index as f64 / 8000.0;
                let value = (2.0 * std::f64::consts::PI * 440.0 * t).sin() * 12_000.0;
                pcm.extend_from_slice(&(value as i16).to_le_bytes());
            }
            pcm
        }
        for (tier, expected_bytes) in [("tiny", 175usize), ("medium", 400)] {
            let pcm = sine(1_000);
            let encoded = openmesh_voice_encode(tier.to_string(), pcm.clone()).expect("encode");
            assert_eq!(encoded.len(), expected_bytes, "{tier} 1 s payload");
            let decoded = openmesh_voice_decode(tier.to_string(), encoded).expect("decode voice");
            assert_eq!(decoded.len(), pcm.len());
            assert!(
                decoded.iter().any(|byte| *byte != 0),
                "{tier} decode silent"
            );
        }
    }

    #[test]
    fn voice_tiers_reject_high_invalid_and_empty() {
        let pcm = vec![0u8; 16_000];
        let high = openmesh_voice_encode("high".to_string(), pcm.clone()).unwrap_err();
        assert!(matches!(high, FfiError::InvalidArgument { .. }));
        let invalid = openmesh_voice_encode("wizard".to_string(), pcm.clone()).unwrap_err();
        let FfiError::InvalidArgument { msg } = invalid else {
            panic!("expected InvalidArgument");
        };
        assert!(msg.contains("unknown voice tier"));
        assert!(matches!(
            openmesh_voice_decode("high".to_string(), vec![0u8; 7]),
            Err(FfiError::InvalidArgument { .. })
        ));
        assert!(matches!(
            openmesh_voice_encode("tiny".to_string(), Vec::new()),
            Err(FfiError::InvalidArgument { .. })
        ));
        assert!(matches!(
            openmesh_voice_decode("tiny".to_string(), Vec::new()),
            Err(FfiError::InvalidArgument { .. })
        ));
    }

    #[test]
    fn voice_tiers_json_contains_all_formats() {
        let json: serde_json::Value =
            serde_json::from_str(&openmesh_voice_tiers_json()).expect("tiers JSON");
        assert_eq!(json["tiny"]["mime"], "audio/c2-1300");
        assert_eq!(json["tiny"]["mode"], "1300");
        assert_eq!(json["tiny"]["frame_ms"], 40);
        assert_eq!(json["medium"]["mime"], "audio/c2-3200");
        assert_eq!(json["medium"]["bits_per_second"], 3200);
        assert_eq!(json["high"]["mime"], "audio/ogg; codecs=opus");
        assert_eq!(json["high"]["codec"], "opus");
        assert_eq!(json["tiny"]["max_duration_s"], 30);
    }
}
