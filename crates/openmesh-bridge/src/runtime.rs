//! The bridge runtime: owns the protocol engine and glues it to transports, storage and the API.
//!
//! A single tokio task owns [`openmesh_core::Engine`]. Transport tasks and WebSocket command
//! handlers communicate with it through [`EngineInput`]; the engine's [`openmesh_core::Event`]s
//! are persisted, mapped to the documented JSON shapes and fanned out to API clients.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{RwLock, broadcast, mpsc};

use openmesh_core::pages::{BlockId, ManifestBody, ManifestEnvelope, PagePath, SiteKey};
use openmesh_core::regulatory;
use openmesh_core::services::caps;
use openmesh_core::{
    Ack, AckKind, AppMessage, Engine, EngineConfig, Event, Identity, MessageKind, NodeClass,
    NodeId, Processed, PublicIdentity, RelayConfig, ResourceKind, ResourceManifest, Role, Target,
    public_channel, util, wire::Frame,
};

use crate::attachments::AttachmentStore;
use crate::catalog::{CatalogAnnounce, CatalogStore, is_catalog_mime};
use crate::gateway::{AttachmentMeta, GatewayManager, GatewayMessage};
use crate::json::*;
use crate::pages::{
    BlockIngest, PAGE_FETCH_TIMEOUT_MS, PAGE_REQUEST_MIN_INTERVAL_MS, PageRead, PageRequest,
    PageRequestLimiter, PageStore, SiteIngest, block_request_text, is_block_mime, is_delta_mime,
    is_manifest_mime, is_page_resource, parse_page_request, root_request_text,
};
use crate::store::{
    ChannelRecord, ContactRecord, MessageLookup, Store, StoredAttachment, StoredMessage,
    identity_b64,
};
use crate::transport::backbone::BackboneManager;
use crate::transport::{Inbound, RadioState, TransportFrame, TransportHandle};

/// Features advertised in `hello` (documented list, extended when store-forward is enabled).
pub const FEATURES: &[&str] = &["images", "voice", "map", "groups", "store_forward", "pages"];

/// Bridge runtime configuration (persisted in the `meta` table and exposed by `config` events).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct RuntimeConfig {
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default = "default_class")]
    pub class: String,
    #[serde(default = "default_profile")]
    pub profile: String,
    #[serde(default = "default_region")]
    pub region: String,
    #[serde(default = "default_interface")]
    pub interface: String,
    #[serde(default = "default_true")]
    pub auto_announce: bool,
    #[serde(default = "default_true")]
    pub store_forward: bool,
    #[serde(default = "default_true")]
    pub position_sharing: bool,
    /// OpenWeb page-store global quota (pages.md §8.3).
    #[serde(default = "default_pages_max_bytes")]
    pub pages_max_bytes: u64,
    /// OpenWeb page-store per-site quota (pages.md §8.3).
    #[serde(default = "default_pages_per_site_bytes")]
    pub pages_per_site_bytes: u64,
    /// OpenWeb page-store site-count cap (pages.md §8.3).
    #[serde(default = "default_pages_max_sites")]
    pub pages_max_sites: usize,
    /// Whether private page sites are persisted (`pages.cache_private=false` by default).
    #[serde(default)]
    pub pages_cache_private: bool,
    /// Last position reported by the host (shared by `send_position` without an override).
    #[serde(default)]
    pub position: Option<PositionJson>,
    /// Emergency regulatory override (disabled by default; see regulatory-and-regions.md §2).
    #[serde(default)]
    pub regulatory_override: RegulatoryOverrideJson,
}

fn default_name() -> String {
    "openmesh-bridge".to_string()
}
fn default_class() -> String {
    "client".to_string()
}
fn default_profile() -> String {
    "MEDIUM_FAST".to_string()
}
fn default_region() -> String {
    "EU868".to_string()
}
fn default_interface() -> String {
    "udp".to_string()
}
fn default_true() -> bool {
    true
}
fn default_pages_max_bytes() -> u64 {
    crate::pages::DEFAULT_MAX_BYTES
}
fn default_pages_per_site_bytes() -> u64 {
    crate::pages::DEFAULT_PER_SITE_BYTES
}
fn default_pages_max_sites() -> usize {
    crate::pages::DEFAULT_MAX_SITES
}

impl Default for RuntimeConfig {
    fn default() -> Self {
        Self {
            name: default_name(),
            class: default_class(),
            profile: default_profile(),
            region: default_region(),
            interface: default_interface(),
            auto_announce: true,
            store_forward: true,
            position_sharing: true,
            pages_max_bytes: crate::pages::DEFAULT_MAX_BYTES,
            pages_per_site_bytes: crate::pages::DEFAULT_PER_SITE_BYTES,
            pages_max_sites: crate::pages::DEFAULT_MAX_SITES,
            pages_cache_private: crate::pages::DEFAULT_CACHE_PRIVATE,
            position: None,
            regulatory_override: RegulatoryOverrideJson::default(),
        }
    }
}

impl RuntimeConfig {
    pub fn profile(&self) -> &'static util::LoraProfile {
        util::PROFILES
            .iter()
            .find(|p| p.name.eq_ignore_ascii_case(&self.profile))
            .unwrap_or(&util::MEDIUM_FAST)
    }

    pub fn region(&self) -> &'static util::Region {
        util::REGIONS
            .iter()
            .find(|r| r.name.eq_ignore_ascii_case(&self.region))
            .unwrap_or(&util::REGIONS[0])
    }

    pub fn node_class(&self) -> NodeClass {
        parse_node_class(&self.class).unwrap_or(NodeClass::Client)
    }

    /// Page-store quotas and private-cache policy for this bridge configuration.
    pub fn page_store_config(&self) -> crate::pages::PageStoreConfig {
        crate::pages::PageStoreConfig {
            max_bytes: self.pages_max_bytes,
            per_site_bytes: self.pages_per_site_bytes,
            max_sites: self.pages_max_sites,
            cache_private: self.pages_cache_private,
        }
    }

    pub fn engine_config(&self) -> EngineConfig {
        let class = self.node_class();
        let mut config = match class {
            NodeClass::Repeater | NodeClass::Gateway | NodeClass::RoomServer => {
                EngineConfig::repeater(self.name.clone())
            }
            _ => EngineConfig::client(self.name.clone()),
        };
        config.class = class;
        config.accept_channels = true;
        // The bridge always talks to a radio through the companion/transport layer: use the short
        // media retry cap so failed resource storms cannot starve channel text.
        config.companion_attached = true;
        config.regulatory = self.regulatory_override.to_core();
        if matches!(class, NodeClass::Gateway) {
            config.caps |= caps::WIFI | caps::ETHERNET;
        }
        config
    }
}

/// Duty-aware resource chunk pacing interval for the bridge engine.
///
/// `batch` frames are offered per interval; each full 240 B frame costs `lora_airtime_ms` of
/// airtime, and the radio may only occupy `duty_cycle_pct` of wall time. This keeps the bridge
/// sender's chunk offers at the legal airtime rate (same helper the FFI exposes on mobile).
pub(crate) fn duty_aware_resource_pace_ms(
    profile: &util::LoraProfile,
    region: &util::Region,
    batch: u16,
) -> u64 {
    util::resource_pace_interval_ms_for_region(profile, region, batch)
}

/// A live snapshot of everything the API can answer without asking the engine task.
#[derive(Clone, Default)]
pub struct Snapshot {
    pub node_id: String,
    pub node: NodeSelfJson,
    pub radios: Vec<RadioJson>,
    pub features: Vec<String>,
    pub store: StoreCountsJson,
    pub status: StatusJson,
    pub config: ConfigJson,
    pub nodes: Vec<NodeJson>,
    pub links: Vec<LinkJson>,
}

/// Commands that need the protocol engine (mutating operations and announces).
#[derive(Clone, Debug)]
pub struct ClientCommand {
    pub id: Option<String>,
    pub kind: CommandKind,
}

#[derive(Clone, Debug)]
pub enum CommandKind {
    SendMessage(SendMessageData),
    SendGroupMessage(SendGroupMessageData),
    SendPosition(SendPositionData),
    MarkRead(MsgIdData),
    Retry(MsgIdData),
    CancelMessage(MsgIdData),
    AddContact(AddContactData),
    RemoveContact(String),
    CreateChannel(ChannelCreateData),
    JoinChannel(ChannelCreateData),
    LeaveChannel(ChannelIdData),
    /// Confirmed factory reset: clear all user data and optionally rotate the node identity.
    ResetData {
        new_identity: bool,
        activity_cleared: usize,
    },
    SetConfig(serde_json::Value),
    Announce,
    /// Explicit flow-C pull for an uncached page (pages.md §6.3).
    PageFetch {
        site: SiteKey,
        path: Option<PagePath>,
        peer: NodeId,
    },
    /// Announce one canonical site catalog on the built-in Public Mesh channel
    /// (pages-catalog.md §6/§10.1).
    PublishCatalog {
        /// Exact canonical `application/openmesh-page-catalog+cbor` bytes.
        catalog: Vec<u8>,
    },
    /// Inbound gateway webhook message (gateways, remote-operations.md §2).
    GatewayInbound(GatewayInboundData),
}

/// Injected channel message from an inbound gateway webhook.
#[derive(Clone, Debug)]
pub struct GatewayInboundData {
    pub connector_id: String,
    pub channel_id: String,
    pub text: String,
    /// Display-only attribution supplied by the adapter; never an identity claim.
    pub from: Option<String>,
    pub timestamp_ms: Option<u64>,
}

/// Input queue of the engine task.
pub enum EngineInput {
    Inbound(Inbound),
    Command {
        cmd: ClientCommand,
        reply: mpsc::UnboundedSender<Arc<str>>,
    },
    /// Toggle store-and-forward (engine relay role) — backbone `store_forward` setting.
    SetStoreForward(bool),
    Tick,
}

/// Error returned by a command forwarded to the engine task (REST/MCP friendly).
#[derive(Clone, Debug, serde::Serialize)]
pub struct CommandError {
    pub code: String,
    pub message: String,
    /// Candidate senders for `ambiguous_msg_id` (ADR-0015 §2.3); absent for every other code.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub candidates: Option<Vec<String>>,
}

impl CommandError {
    pub fn new(code: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            code: code.into(),
            message: message.into(),
            candidates: None,
        }
    }
}

/// One outstanding flow-C request (pages.md §6.3: at most one per site, 20 s timeout).
#[derive(Clone, Debug)]
pub struct PendingPageFetch {
    /// Peer asked for the manifest/block.
    pub peer: NodeId,
    /// Block requested, or `None` for the site manifest.
    pub block: Option<BlockId>,
    /// Page path that triggered the pull, for auto-chaining manifest → block.
    pub path: Option<PagePath>,
    /// Request time (for the 20 s timeout).
    pub requested_ms: u64,
    /// Earliest time the next request to the same sender may be sent (1 req/s server rule).
    pub not_before_ms: u64,
    /// False when the follow-up block request is queued but not yet on the wire.
    pub sent: bool,
}

/// Forward one mutating command to the engine task and wait for its JSON reply (10 s).
///
/// The reply envelope is `{v,type,id?,data}`; success returns `data`, engine errors become
/// [`CommandError`] with the documented code and plain-language message.
pub async fn run_command(
    shared: &Shared,
    kind: CommandKind,
) -> Result<serde_json::Value, CommandError> {
    let (reply_tx, mut reply_rx) = mpsc::unbounded_channel::<Arc<str>>();
    let command = ClientCommand { id: None, kind };
    shared
        .commands
        .send(EngineInput::Command {
            cmd: command,
            reply: reply_tx,
        })
        .await
        .map_err(|_| CommandError::new("unavailable", "bridge engine is not available"))?;
    let reply = match tokio::time::timeout(Duration::from_secs(10), reply_rx.recv()).await {
        Ok(Some(reply)) => reply,
        Ok(None) => {
            return Err(CommandError::new(
                "unavailable",
                "bridge engine closed before answering",
            ));
        }
        Err(_) => {
            return Err(CommandError::new(
                "timeout",
                "the bridge did not answer within 10 seconds",
            ));
        }
    };
    let value: serde_json::Value = serde_json::from_str(&reply)
        .map_err(|e| CommandError::new("internal", format!("invalid engine reply: {e}")))?;
    if value.get("type").and_then(|v| v.as_str()) == Some("error") {
        let data = value
            .get("data")
            .cloned()
            .unwrap_or(serde_json::Value::Null);
        let mut error = CommandError::new(
            data.get("code")
                .and_then(|v| v.as_str())
                .unwrap_or("internal"),
            data.get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("command failed"),
        );
        error.candidates = data
            .get("candidates")
            .and_then(|value| value.as_array())
            .map(|values| {
                values
                    .iter()
                    .filter_map(|value| value.as_str().map(str::to_string))
                    .collect()
            });
        return Err(error);
    }
    Ok(value.get("data").cloned().unwrap_or(serde_json::json!({})))
}

/// Queue a command without waiting for a reply (announce/mark-read style operations).
pub async fn queue_command(shared: &Shared, kind: CommandKind) -> Result<(), CommandError> {
    let (reply_tx, _reply_rx) = mpsc::unbounded_channel::<Arc<str>>();
    shared
        .commands
        .send(EngineInput::Command {
            cmd: ClientCommand { id: None, kind },
            reply: reply_tx,
        })
        .await
        .map_err(|_| CommandError::new("unavailable", "bridge engine is not available"))
}

/// Error envelope for an id used by more than one sender (ADR-0015 §2.3).
///
/// Lists every candidate sender and tells the client to retry with `src`; the bridge never picks
/// one arbitrarily.
pub fn ambiguous_msg_error_json(id: Option<&str>, msg_id: u32, senders: &[NodeId]) -> String {
    let candidates: Vec<String> = senders.iter().map(NodeId::to_hex).collect();
    let message = format!(
        "message id {msg_id} is used by {} senders; retry with src=<sender node id>",
        candidates.len()
    );
    response_json(
        "error",
        id,
        Some(json!({
            "code": "ambiguous_msg_id",
            "message": message,
            "candidates": candidates,
        })),
    )
}

/// Resolve an id-addressed command against the store, replying with the documented error when the
/// id is unknown, ambiguous or the supplied `src` is malformed (ADR-0015 §2.3).
///
/// Returns `Ok(None)` after sending an error reply; callers just return `Ok(())`.
fn resolve_message(
    store: &Store,
    id: Option<&str>,
    data: &MsgIdData,
    reply: &mpsc::UnboundedSender<Arc<str>>,
) -> Result<Option<StoredMessage>> {
    let src = match data.src.as_deref() {
        None => None,
        Some(raw) => match crate::json::parse_node_id(raw) {
            Some(node) => Some(node),
            None => {
                reply_error(
                    reply,
                    id,
                    "bad_request",
                    "src must be a 16-character hexadecimal node id",
                );
                return Ok(None);
            }
        },
    };
    match store.lookup_message(data.msg_id, src)? {
        MessageLookup::Found(record) => Ok(Some(*record)),
        MessageLookup::NotFound => {
            reply_error(reply, id, "not_found", "unknown message id");
            Ok(None)
        }
        MessageLookup::Ambiguous { msg_id, senders } => {
            let _ = reply.send(Arc::from(ambiguous_msg_error_json(id, msg_id, &senders)));
            Ok(None)
        }
    }
}

/// Signing capability for OpenWeb page manifests (ADR-0013 §9 item 6).
///
/// Holds the bridge node identity owned by the runtime so the REST authoring routes can sign a
/// canonical [`ManifestBody`] without ever exposing, copying into an API response, or logging the
/// seed. Only the public site key and detached signatures leave the normal authoring surface.
///
/// It additionally carries the v1.0 identity-backup capability: export seals the seed with a
/// passphrase in memory, restore verifies a backup and writes the new seed to the identity key
/// path. Neither operation logs or returns the seed, and restore never swaps the running engine's
/// identity (that requires a restart, see `docs/design/identity-backup.md`).
pub struct PageAuthoring {
    identity: Identity,
    site_key: SiteKey,
    backup_export_limiter: crate::identity_backup::RateLimiter,
    backup_restore_limiter: crate::identity_backup::RateLimiter,
}

impl PageAuthoring {
    /// Wrap the bridge identity. The caller keeps ownership of its own copy for the engine.
    pub fn new(identity: Identity) -> Self {
        // Compute the public site key once; the GET route never needs the signing key.
        let site_key = SiteKey::from_identity(&identity);
        Self {
            identity,
            site_key,
            backup_export_limiter: crate::identity_backup::RateLimiter::new(),
            backup_restore_limiter: crate::identity_backup::RateLimiter::new(),
        }
    }

    /// Site key derived from the identity's Ed25519 public key only (`om://` authoring address).
    pub fn site_key(&self) -> SiteKey {
        self.site_key
    }

    /// Validate and sign one canonical manifest body with the bridge identity.
    pub fn sign(&self, body: &ManifestBody) -> openmesh_core::Result<ManifestEnvelope> {
        body.sign(&self.identity)
    }

    /// Export the bridge identity as a portable, passphrase-encrypted `OMBK1` backup.
    ///
    /// The seed is copied into a zeroizing buffer for the duration of the call; the returned
    /// envelope holds no plaintext seed. Rate-limited per bridge process.
    pub fn export_identity_backup(
        &self,
        passphrase: &[u8],
        label: Option<&str>,
        created_ms: u64,
    ) -> Result<crate::identity_backup::CreatedBackup, crate::identity_backup::BackupError> {
        self.backup_export_limiter.check()?;
        let seed = zeroize::Zeroizing::new(self.identity.seed());
        crate::identity_backup::create_backup(
            &seed,
            self.identity.node_id(),
            label,
            passphrase,
            created_ms,
        )
    }

    /// Verify a backup and write its seed to `seed_path` atomically (0600, preserving the
    /// configured at-rest envelope). The running engine keeps its current identity; the caller
    /// must tell the operator that a restart is required.
    pub fn restore_identity_backup(
        &self,
        seed_path: &std::path::Path,
        backup: &[u8],
        passphrase: &[u8],
    ) -> Result<crate::identity_backup::RestoredBackup, IdentityRestoreError> {
        self.backup_restore_limiter
            .check()
            .map_err(IdentityRestoreError::Backup)?;
        let restored = crate::identity_backup::open_backup(backup, passphrase)
            .map_err(IdentityRestoreError::Backup)?;
        crate::token::write_seed(seed_path, restored.seed())
            .map_err(IdentityRestoreError::Write)?;
        Ok(restored)
    }
}

/// Failure while restoring an identity backup: either the envelope was rejected (client error) or
/// the new seed could not be persisted (server error). Neither variant carries secret material.
#[derive(Debug)]
pub enum IdentityRestoreError {
    Backup(crate::identity_backup::BackupError),
    Write(anyhow::Error),
}

impl core::fmt::Display for IdentityRestoreError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Backup(error) => write!(f, "{error}"),
            Self::Write(_) => write!(f, "could not write the restored identity seed"),
        }
    }
}

impl std::error::Error for IdentityRestoreError {}

/// Everything the API layer and transports share with the engine task.
pub struct Shared {
    pub snapshot: Arc<RwLock<Snapshot>>,
    pub store: Arc<Store>,
    pub attachments: Arc<AttachmentStore>,
    /// OpenWeb page bundle store (pages.md §8).
    pub pages: Arc<PageStore>,
    /// OpenWeb site-catalog hint store (pages-catalog.md §10.1).
    pub catalog: Arc<CatalogStore>,
    /// Bridge authoring key capability: public site key + manifest signatures, never the seed.
    pub authoring: Arc<PageAuthoring>,
    pub events: broadcast::Sender<Arc<str>>,
    pub commands: mpsc::Sender<EngineInput>,
    pub started_at_ms: u64,
    /// Backbone mode manager (server listener + outbound links + control surface).
    pub backbone: Arc<BackboneManager>,
    /// Live engine store-and-forward envelope count, surfaced in `backbone_status`.
    pub backbone_envelopes: Arc<AtomicUsize>,
    /// Authenticated webhook gateway manager (outbound worker + inbound auth).
    pub gateways: Arc<GatewayManager>,
    /// Opt-in OpenWeb mirror manager (config/state/key/scheduler/publisher).
    pub mirror: Arc<crate::mirror::MirrorManager>,
}

/// Emit one JSON event to every connected WebSocket/SSE client.
pub fn broadcast_event(events: &broadcast::Sender<Arc<str>>, json: String) {
    let _ = events.send(Arc::from(json));
}

/// Build the engine-facing config from a [`RuntimeConfig`], honouring channel state.
pub fn engine_config(config: &RuntimeConfig) -> EngineConfig {
    config.engine_config()
}

/// The engine task state.
pub struct CoreRuntime {
    pub engine: Engine,
    pub store: Arc<Store>,
    pub attachments: Arc<AttachmentStore>,
    pub pages: Arc<PageStore>,
    pub catalog: Arc<CatalogStore>,
    pub snapshot: Arc<RwLock<Snapshot>>,
    pub events: broadcast::Sender<Arc<str>>,
    pub config: RuntimeConfig,
    pub transports: Vec<TransportHandle>,
    pub started_at_ms: u64,
    pub last_announce_ms: u64,
    pub last_rssi: Option<i16>,
    pub last_snr: Option<f32>,
    /// `res_id -> (peer, msg_id)` for resources we are sending.
    pub outgoing_resources: HashMap<u32, (NodeId, u32)>,
    /// `res_id -> (peer, msg_id)` for resources we are receiving (set when the manifest arrives).
    pub incoming_resources: HashMap<u32, (NodeId, u32)>,
    /// Resource bytes that arrived before their manifest message.
    pub pending_resources: HashMap<(NodeId, u32), (ResourceManifest, Vec<u8>)>,
    pub backbone: Arc<BackboneManager>,
    pub backbone_envelopes: Arc<AtomicUsize>,
    pub gateways: Arc<GatewayManager>,
    /// Opt-in OpenWeb mirror manager (config/state/key/scheduler/publisher).
    pub mirror: Arc<crate::mirror::MirrorManager>,
    /// Message ids injected by an inbound gateway, so they are not echoed to outbound webhooks.
    pub gateway_echo: HashSet<u32>,
    /// Outstanding flow-C requests, keyed by lowercase hex site key (one per site).
    pub page_pending: HashMap<String, PendingPageFetch>,
    /// Per-sender flow-C request rate limiter (1/s, 60/min).
    pub page_request_limiter: PageRequestLimiter,
    /// Persisted identity seed path; only used by the confirmed factory reset (identity rotation).
    pub identity_seed_path: std::path::PathBuf,
    pub shutdown: tokio::sync::watch::Receiver<bool>,
}

impl CoreRuntime {
    fn node(&self) -> NodeId {
        self.engine.node_id()
    }

    fn identity(&self) -> PublicIdentity {
        self.engine.public_identity()
    }

    fn emit<T: Serialize>(&self, typ: &str, data: T) {
        broadcast_event(&self.events, event_json(typ, Some(data)));
    }

    fn node_name(&self, id: NodeId) -> String {
        self.engine
            .node_info(id)
            .map(|n| n.name)
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| id.to_hex())
    }

    /// Transmit engine output frames and apply engine events.
    pub async fn process(&mut self, processed: Processed, now: u64) {
        self.process_from(processed, now, None).await;
    }

    /// Like [`CoreRuntime::process`], but records which peer a frame came from so point-to-point
    /// transports (backbone) can avoid echoing it back.
    pub async fn process_from(&mut self, processed: Processed, now: u64, exclude: Option<NodeId>) {
        self.transmit(&processed, exclude);
        for event in processed.events {
            if let Err(e) = self.handle_event(event, now).await {
                tracing::warn!(error = %e, "failed to handle engine event");
            }
        }
    }

    /// Whether an outbound frame is a relay copy of a frame addressed to this node.
    ///
    /// Such a copy is useful to nobody: the bridge is the destination, every other node that
    /// hears the copy already saw (or deduplicates) the original, and on the paced serial link it
    /// would consume a whole 2.7 s TX slot. Measured on the bench (2026-12-16, s3): the bridge
    /// relayed the phone's page request and the phone's window ACKs back out — both addressed to
    /// the bridge — and those two relay copies delayed the page manifest past the phone's 20 s
    /// waiter. `transmit()` drops them. The bridge's own frames have `src == local`; channel
    /// frames have `dst == channel`; frames addressed to third parties are still relayed.
    fn is_self_addressed_relay(local: NodeId, frame: &Frame) -> bool {
        frame.src != local && frame.dst == local
    }

    /// Send only the frames of a processing result. Used from event handlers (sending an ACK
    /// while handling an incoming message) to avoid recursing through the async event loop.
    fn transmit(&self, processed: &Processed, exclude: Option<NodeId>) {
        for outbound in &processed.outbound {
            if Self::is_self_addressed_relay(self.node(), &outbound.frame) {
                tracing::debug!(
                    src = %outbound.frame.src,
                    dst = %outbound.frame.dst,
                    kind = ?outbound.frame.typ,
                    "dropping relay copy of a frame addressed to this node"
                );
                continue;
            }
            let bytes = match outbound.frame.encode() {
                Ok(bytes) => bytes,
                Err(e) => {
                    tracing::warn!(error = %e, "dropping unencodable outbound frame");
                    continue;
                }
            };
            // Only relayed copies of another node's frame must avoid the peer they arrived
            // from; locally originated frames (ACKs, offers, our own announces) may target that
            // same peer.
            let exclude = if outbound.frame.src == self.node() {
                None
            } else {
                exclude
            };
            let frame = TransportFrame {
                relay: outbound.frame.src != self.node(),
                bytes,
                mode: outbound.mode,
                link: outbound.link,
                exclude,
            };
            for transport in &self.transports {
                transport.send(&frame);
            }
        }
        if !processed.events.is_empty() {
            tracing::debug!(
                events = processed.events.len(),
                "events generated while handling an event (dropped)"
            );
        }
    }

    async fn handle_event(&mut self, event: Event, now: u64) -> Result<()> {
        match event {
            Event::Message(received) => self.on_direct_message(received, now).await?,
            Event::GroupMessage(received) => self.on_group_message(received, now).await?,
            Event::Ack { from, ack } => self.on_ack(from, ack, now)?,
            Event::Position {
                from,
                channel,
                position,
            } => {
                self.emit(
                    "position",
                    PositionEventJson {
                        node_id: from.to_hex(),
                        channel_id: channel.map(|c| c.to_hex()),
                        position: PositionJson::from_core(&position),
                    },
                );
            }
            Event::Telemetry { from, telemetry } => {
                self.emit(
                    "telemetry",
                    TelemetryJson {
                        node_id: from.to_hex(),
                        battery_mv: telemetry.battery_mv,
                        battery_pct: telemetry.battery_pct,
                        uptime_s: telemetry.uptime_s,
                        airtime_used_ms: telemetry.airtime_used_ms,
                        temperature_c: telemetry.temperature_c,
                        solar_mv: telemetry.solar_mv,
                        timestamp_ms: telemetry.timestamp_ms,
                    },
                );
            }
            Event::NodeSeen(info) => {
                let node = NodeJson::from_core(&info);
                if let Err(e) = self.store.put_node(&node) {
                    tracing::warn!(error = %e, "failed to persist node");
                }
                self.touch_contact(info.node_id, now);
                self.emit("node", node);
            }
            Event::StoreOffer { from, ids } => {
                self.emit(
                    "store_offer",
                    StoreOfferJson {
                        relay: from.to_hex(),
                        count: ids.len(),
                    },
                );
            }
            Event::StoreAccepted { msg_id, relay } => {
                tracing::info!(msg_id, relay = %relay, "relay accepted envelope for store-and-forward");
            }
            Event::ResourceProgress {
                peer,
                res_id,
                received,
                total,
            } => {
                self.on_resource_progress(peer, res_id, received, total, now)?;
            }
            Event::ResourceReceived {
                peer,
                channel,
                manifest,
                data,
            } => {
                self.on_resource_received(peer, channel, manifest, data, now)
                    .await?;
            }
            Event::ResourceSent { peer: _, res_id } => {
                self.on_resource_sent(res_id)?;
            }
            Event::MessageCancelled { msg_id, res_ids } => {
                self.on_message_cancelled(msg_id, res_ids)?;
            }
            Event::Error(message) => {
                tracing::warn!(message, "protocol error reported by engine");
            }
        }
        Ok(())
    }

    fn touch_contact(&self, node: NodeId, now: u64) {
        if let Ok(Some(mut contact)) = self.store.get_contact(node) {
            contact.last_seen_ms = now;
            let _ = self.store.put_contact(&contact);
        }
    }

    async fn on_direct_message(
        &mut self,
        received: openmesh_core::ReceivedMessage,
        now: u64,
    ) -> Result<()> {
        let peer = received.from;
        let msg = received.message;
        // Flow-C control requests are protocol chatter: never a chat row or bubble. v0.8 bridges
        // answer cached page requests and hide all `control` text from the message stream.
        if msg.kind == MessageKind::Control {
            if let Some(request) = parse_page_request(msg.text.as_deref().unwrap_or("")) {
                self.handle_page_request(peer, request, now);
            }
            return Ok(());
        }
        // Page MIME resources belong to the page store, never to a chat attachment bubble.
        if let Some(attachment) = msg.attachment.as_ref() {
            if is_page_resource(&attachment.mime) {
                self.incoming_resources
                    .insert(attachment.res_id, (peer, msg.id));
                return Ok(());
            }
        }
        let from_name = self.node_name(peer);
        let mut pending_res_id = None;
        let mut attachment = None;
        if let Some(a) = msg.attachment.as_ref() {
            pending_res_id = Some(a.res_id);
            attachment = Some(StoredAttachment {
                id: format!("att_pending_{}", a.res_id),
                mime: a.mime.clone(),
                size: a.size,
                sha256: hex::encode(a.sha256),
                duration_ms: a.duration_ms,
                name: a.name.clone(),
                progress: 0.0,
            });
            self.incoming_resources.insert(a.res_id, (peer, msg.id));
            tracing::debug!(
                res_id = a.res_id,
                msg_id = msg.id,
                peer = %peer,
                mime = %a.mime,
                size = a.size,
                "incoming attachment manifest recorded"
            );
        }
        let record = StoredMessage {
            msg_id: msg.id,
            peer: Some(peer),
            channel_id: None,
            channel_name: None,
            from: peer,
            to: self.node(),
            from_name: Some(from_name),
            kind: msg.kind,
            text: msg.text.clone(),
            sent_at_ms: msg.sent_at_ms,
            received_at_ms: now,
            outgoing: false,
            delivered: true,
            read: false,
            cancelled: false,
            reply_to: msg.reply_to,
            thread: msg.thread,
            attachment,
            position: msg.position.clone(),
            signature_valid: false,
            sender_key: None,
            via_store: received.via_store,
        };
        self.store.put_message(&record)?;
        // Position/telemetry messages also emit their dedicated event; avoid duplicate UI rows.
        if !matches!(record.kind, MessageKind::Position | MessageKind::Telemetry) {
            self.emit("message", record.to_message_json());
            self.forward_to_gateways(&record, true);
        }

        if let Some(res_id) = pending_res_id {
            if let Some((manifest, data)) = self.pending_resources.remove(&(peer, msg.id)) {
                let _ = res_id;
                self.complete_incoming_resource(peer, manifest, data, now)
                    .await?;
            }
        }
        Ok(())
    }

    async fn on_group_message(
        &mut self,
        received: openmesh_core::ReceivedGroupMessage,
        now: u64,
    ) -> Result<()> {
        let channel = received.channel;
        let sender = received.sender;
        let msg = received.message;
        // v0.8 hides control chatter from the chat stream (pages.md §6.3).
        if msg.kind == MessageKind::Control {
            return Ok(());
        }
        if let Some(attachment) = msg.attachment.as_ref() {
            if is_page_resource(&attachment.mime) {
                return Ok(());
            }
        }
        tracing::debug!(
            channel = %channel.to_hex(),
            sender = %sender.to_hex(),
            msg_id = msg.id,
            attachment = msg.attachment.is_some(),
            "incoming channel message"
        );
        let channel_name = self
            .store
            .get_channel(channel)?
            .map(|c| c.name)
            .or_else(|| {
                self.engine
                    .channels()
                    .into_iter()
                    .find(|(id, _)| *id == channel)
                    .map(|(_, name)| name)
            })
            .unwrap_or_else(|| channel.to_hex());
        let from_name = msg
            .sender
            .map(|s| self.node_name(s.node_id))
            .filter(|n| !n.is_empty() && n != &sender.to_hex())
            .unwrap_or_else(|| self.node_name(sender));
        // `Event::GroupMessage` is only emitted by the core after it verified the outer
        // `GroupMessage.signature` against the sender's Ed25519 key from the peer book. Per
        // PROTOCOL.md §7.3 the inner `AppMessage.sender`/`AppMessage.signature` fields are unused
        // in channel messages, and `ReceivedGroupMessage` does not carry the outer signature, so
        // the bridge must not try to re-verify those unused fields here.
        let signature_valid = true;
        let sender_key = msg
            .sender
            .as_ref()
            .map(identity_to_b64)
            .or_else(|| {
                self.engine
                    .node_info(sender)
                    .map(|n| identity_to_b64(&n.ident))
            })
            .unwrap_or_default();
        let record = StoredMessage {
            msg_id: msg.id,
            peer: None,
            channel_id: Some(channel),
            channel_name: Some(channel_name),
            from: sender,
            to: channel,
            from_name: Some(from_name),
            kind: msg.kind,
            text: msg.text.clone(),
            sent_at_ms: msg.sent_at_ms,
            received_at_ms: now,
            outgoing: false,
            delivered: true,
            read: false,
            cancelled: false,
            reply_to: msg.reply_to,
            thread: msg.thread,
            attachment: None,
            position: msg.position.clone(),
            signature_valid,
            sender_key: Some(sender_key),
            via_store: false,
        };
        self.store.put_message(&record)?;
        if !matches!(record.kind, MessageKind::Position | MessageKind::Telemetry) {
            self.emit("group_message", record.to_group_message_json());
            if !self.gateway_echo.remove(&record.msg_id) {
                self.forward_to_gateways(&record, false);
            }
        }
        Ok(())
    }

    fn on_ack(&mut self, from: NodeId, ack: Ack, _now: u64) -> Result<()> {
        let kind = match ack.kind {
            AckKind::Delivered => "delivered",
            AckKind::Read => "read",
            AckKind::ResourceWindow => "resource_window",
            AckKind::ResourceComplete => "resource_complete",
        };
        if let Some(mut record) = self.store.get_message(self.node(), ack.msg_id)? {
            let Some(changed) = apply_ack_to_record(&mut record, from, ack.kind) else {
                tracing::debug!(msg_id = ack.msg_id, %from, "ignoring ACK for non-matching stored message");
                return Ok(());
            };
            if changed {
                self.store.put_message(&record)?;
                self.emit(
                    "message_update",
                    MessageUpdateJson {
                        cancelled: None,
                        msg_id: record.msg_id,
                        src: record.from.to_hex(),
                        delivered: Some(record.delivered),
                        read: Some(record.read),
                        attachment: record.attachment.as_ref().map(StoredAttachment::to_json),
                    },
                );
            }
        }
        self.emit(
            "ack",
            AckJson {
                msg_id: ack.msg_id,
                peer: from.to_hex(),
                kind: kind.to_string(),
                at_ms: ack.timestamp_ms,
            },
        );
        Ok(())
    }

    fn on_resource_progress(
        &mut self,
        peer: NodeId,
        res_id: u32,
        received: u16,
        total: u16,
        _now: u64,
    ) -> Result<()> {
        tracing::debug!(%peer, res_id, received, total, "resource progress event");
        let (direction, msg_id, sender) =
            if let Some((_, msg_id)) = self.outgoing_resources.get(&res_id) {
                ("out", *msg_id, self.node())
            } else if let Some((_, msg_id)) = self.incoming_resources.get(&res_id) {
                ("in", *msg_id, peer)
            } else {
                tracing::debug!(res_id, "resource progress for unknown resource");
                return Ok(());
            };
        self.emit(
            "resource_progress",
            ResourceProgressJson {
                peer: peer.to_hex(),
                msg_id,
                res_id,
                received,
                total,
                direction: direction.to_string(),
            },
        );
        if total > 0 {
            if let Some(mut record) = self.store.get_message(sender, msg_id)? {
                if let Some(att) = record.attachment.as_mut() {
                    att.progress = (received as f32 / total as f32).clamp(0.0, 1.0);
                    let att_json = att.to_json();
                    self.store.put_message(&record)?;
                    self.emit(
                        "message_update",
                        MessageUpdateJson {
                            cancelled: None,
                            msg_id: record.msg_id,
                            src: record.from.to_hex(),
                            delivered: None,
                            read: None,
                            attachment: Some(att_json),
                        },
                    );
                }
            }
        }
        Ok(())
    }

    fn on_resource_sent(&mut self, res_id: u32) -> Result<()> {
        if let Some((_, msg_id)) = self.outgoing_resources.remove(&res_id) {
            if let Some(mut record) = self.store.get_message(self.node(), msg_id)? {
                if let Some(att) = record.attachment.as_mut() {
                    att.progress = 1.0;
                }
                record.delivered = true;
                self.store.put_message(&record)?;
                self.emit(
                    "message_update",
                    MessageUpdateJson {
                        cancelled: None,
                        msg_id: record.msg_id,
                        src: record.from.to_hex(),
                        delivered: Some(record.delivered),
                        read: None,
                        attachment: record.attachment.as_ref().map(StoredAttachment::to_json),
                    },
                );
            }
        }
        Ok(())
    }

    fn on_message_cancelled(&mut self, msg_id: u32, res_ids: Vec<u32>) -> Result<()> {
        for res_id in res_ids {
            self.outgoing_resources.remove(&res_id);
        }
        self.outgoing_resources.retain(|_, (_, id)| *id != msg_id);
        if let Some(mut record) = self.store.get_message(self.node(), msg_id)? {
            record.cancelled = true;
            record.delivered = false;
            self.store.put_message(&record)?;
            self.emit(
                "message_update",
                MessageUpdateJson {
                    msg_id: record.msg_id,
                    src: record.from.to_hex(),
                    delivered: Some(false),
                    read: None,
                    cancelled: Some(true),
                    attachment: record.attachment.as_ref().map(StoredAttachment::to_json),
                },
            );
        }
        tracing::debug!(
            msg_id,
            "outgoing message cancelled; retransmissions stopped"
        );
        Ok(())
    }

    async fn on_resource_received(
        &mut self,
        peer: NodeId,
        channel: Option<NodeId>,
        manifest: ResourceManifest,
        data: Vec<u8>,
        now: u64,
    ) -> Result<()> {
        tracing::debug!(
            res_id = manifest.res_id,
            msg_id = manifest.msg_id,
            kind = ?manifest.kind,
            peer = %peer,
            bytes = data.len(),
            "incoming resource completed"
        );
        if is_page_resource(&manifest.mime) {
            let public = channel
                .map(|channel| channel == openmesh_core::public_channel::PUBLIC_CHANNEL.id)
                .unwrap_or(false);
            self.ingest_page_resource(peer, &manifest, &data, public, now);
            return Ok(());
        }
        // Long text / history resources carry a CBOR application envelope that the engine has
        // already surfaced as a normal `message`/`group_message` event; only binary attachment
        // kinds carry file bytes we must store.
        if !matches!(
            manifest.kind,
            ResourceKind::Attachment | ResourceKind::Avatar
        ) {
            tracing::debug!(
                res_id = manifest.res_id,
                kind = ?manifest.kind,
                peer = %peer,
                "resource carried an application envelope (handled by the engine)"
            );
            return Ok(());
        }
        // The engine has already verified the sealed blob digest. If the application message
        // carried an AttachmentRef (plaintext sha256), cross-check the bytes against it as well.
        if let Ok(Some(record)) = self.store.get_message(peer, manifest.msg_id) {
            if let Some(att) = record.attachment.as_ref() {
                if let Ok(expected) = hex::decode(&att.sha256) {
                    if expected.len() == 32 && sha256_bytes(&data).as_slice() != expected.as_slice()
                    {
                        tracing::warn!(
                            res_id = manifest.res_id,
                            peer = %peer,
                            "attachment payload does not match the manifest sha256, refusing it"
                        );
                        return Ok(());
                    }
                }
            }
        }
        let msg_id = manifest.msg_id;
        if self.store.get_message(peer, msg_id)?.is_some() {
            self.complete_incoming_resource(peer, manifest, data, now)
                .await?;
        } else {
            tracing::debug!(msg_id, "resource arrived before its manifest message");
            self.pending_resources
                .insert((peer, msg_id), (manifest, data));
        }
        Ok(())
    }

    async fn complete_incoming_resource(
        &mut self,
        sender: NodeId,
        manifest: ResourceManifest,
        data: Vec<u8>,
        _now: u64,
    ) -> Result<()> {
        let Some(mut record) = self.store.get_message(sender, manifest.msg_id)? else {
            return Ok(());
        };
        let name = record.attachment.as_ref().and_then(|a| a.name.clone());
        let duration_ms = record.attachment.as_ref().and_then(|a| a.duration_ms);
        let meta = self
            .attachments
            .put(&manifest.mime, name.as_deref(), duration_ms, &data)
            .await
            .context("storing received resource")?;
        record.attachment = Some(StoredAttachment {
            id: meta.id.clone(),
            mime: meta.mime.clone(),
            size: meta.size as u32,
            sha256: meta.sha256.clone(),
            duration_ms,
            name,
            progress: 1.0,
        });
        self.store.put_message(&record)?;
        self.incoming_resources.remove(&manifest.res_id);
        self.emit(
            "message_update",
            MessageUpdateJson {
                cancelled: None,
                msg_id: record.msg_id,
                src: record.from.to_hex(),
                delivered: Some(record.delivered),
                read: None,
                attachment: record.attachment.as_ref().map(StoredAttachment::to_json),
            },
        );
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // OpenWeb pages: flow C and page-MIME resource ingest (pages.md §6.3/§8)
    // -----------------------------------------------------------------------------------------

    /// Emit one `page_fetch_progress` event (metadata only; never page text).
    #[allow(clippy::too_many_arguments)]
    fn emit_page_fetch_progress(
        &self,
        site: &str,
        peer: NodeId,
        stage: &str,
        block: Option<&str>,
        path: Option<&str>,
        version: Option<u64>,
        bytes: Option<usize>,
        error: Option<&str>,
    ) {
        self.emit(
            "page_fetch_progress",
            serde_json::json!({
                "site": site,
                "peer": peer.to_hex(),
                "stage": stage,
                "block": block,
                "path": path,
                "version": version,
                "bytes": bytes,
                "error": error,
            }),
        );
    }

    /// Route a verified page-MIME resource into the page store.
    fn ingest_page_resource(
        &mut self,
        peer: NodeId,
        manifest: &ResourceManifest,
        data: &[u8],
        public: bool,
        now: u64,
    ) {
        // A catalog is a hint document, not a page document or a signed manifest: branch on its
        // MIME before the delta/manifest/block checks so it is never stored as a page block. A
        // catalog is public by construction; direct and private-channel resources are rejected
        // here exactly like private page resources (pages-catalog.md §6.1/§6.4).
        if is_catalog_mime(&manifest.mime) {
            if !public {
                tracing::debug!(
                    %peer,
                    bytes = data.len(),
                    "rejected catalog resource outside the Public Mesh channel"
                );
                return;
            }
            match self.catalog.ingest(peer, data, now) {
                Ok(ingest) => tracing::debug!(
                    %peer,
                    id = %ingest.id,
                    entries = ingest.entries,
                    added = ingest.added,
                    updated = ingest.updated,
                    unchanged = ingest.unchanged,
                    stale = ingest.stale,
                    conflicts = ingest.conflicts,
                    expired = ingest.expired,
                    duplicate = ingest.duplicate,
                    rate_limited = ingest.rate_limited,
                    stored = ingest.stored,
                    "catalog resource ingested"
                ),
                Err(error) => {
                    tracing::debug!(%peer, bytes = data.len(), error = %error, "catalog resource rejected")
                }
            }
            return;
        }
        // A page delta is a container, not a content-addressed block: branch on its MIME before
        // the manifest/block checks so its own hash is never stored as a page block.
        if is_delta_mime(&manifest.mime) {
            match self.pages.ingest_delta(data, public, now) {
                Ok(ingest) => {
                    tracing::debug!(
                        %peer,
                        site = %ingest.site,
                        version = ingest.version,
                        bytes = data.len(),
                        "applied page delta resource"
                    );
                }
                Err(error) => {
                    tracing::debug!(%peer, error = %error, "page delta ingest failed");
                }
            }
            return;
        }
        if is_manifest_mime(&manifest.mime) {
            let site = match PageStore::manifest_site(data) {
                Ok(site) => site,
                Err(error) => {
                    if let Some((site_hex, _)) = self
                        .page_pending
                        .iter()
                        .find(|(_, pending)| pending.peer == peer)
                        .map(|(site, pending)| (site.clone(), pending.clone()))
                    {
                        self.page_pending.remove(&site_hex);
                        self.emit_page_fetch_progress(
                            &site_hex,
                            peer,
                            "failed",
                            None,
                            None,
                            None,
                            Some(data.len()),
                            Some(error.code()),
                        );
                    }
                    tracing::debug!(%peer, error = %error, "rejected page manifest resource");
                    return;
                }
            };
            match self
                .pages
                .ingest_manifest(data, Some(&site), public, "resource", now)
            {
                Ok(ingest) => {
                    self.emit_page_fetch_progress(
                        &ingest.site,
                        peer,
                        "verified",
                        None,
                        None,
                        Some(ingest.version),
                        Some(data.len()),
                        None,
                    );
                    self.after_manifest_ingest(&ingest, peer, now);
                }
                Err(error) => {
                    self.page_pending.remove(&site.to_hex());
                    self.emit_page_fetch_progress(
                        &site.to_hex(),
                        peer,
                        "failed",
                        None,
                        None,
                        None,
                        Some(data.len()),
                        Some(error.code()),
                    );
                    tracing::debug!(%peer, error = %error, "page manifest ingest failed");
                }
            }
            return;
        }
        if is_block_mime(&manifest.mime) {
            let block = openmesh_core::pages::block_id(data);
            match self
                .pages
                .ingest_block(block, data, Some(&manifest.mime), public, now)
            {
                Ok(ingest) => {
                    let block_hex = ingest.block.clone();
                    if let Some(site) = ingest.site.as_deref() {
                        self.emit_page_fetch_progress(
                            site,
                            peer,
                            "verified",
                            Some(&block_hex),
                            None,
                            None,
                            Some(data.len()),
                            None,
                        );
                    }
                    self.after_block_ingest(&ingest, peer, now);
                }
                Err(error) => {
                    let pending = self
                        .page_pending
                        .iter()
                        .find(|(_, pending)| pending.peer == peer && pending.block == Some(block))
                        .map(|(site, _)| site.clone());
                    if let Some(site) = pending {
                        self.page_pending.remove(&site);
                        self.emit_page_fetch_progress(
                            &site,
                            peer,
                            "failed",
                            Some(&block.to_hex()),
                            None,
                            None,
                            Some(data.len()),
                            Some(error.code()),
                        );
                    }
                    tracing::debug!(%peer, error = %error, "page block ingest failed");
                }
            }
        }
    }

    /// After a manifest arrives, request the page block that triggered the pull (auto-chain).
    fn after_manifest_ingest(&mut self, ingest: &SiteIngest, peer: NodeId, now: u64) {
        let Some(pending) = self.page_pending.get(&ingest.site).cloned() else {
            return;
        };
        if pending.peer != peer {
            return;
        }
        let Some(path) = pending.path else {
            self.page_pending.remove(&ingest.site);
            self.emit_page_fetch_progress(
                &ingest.site,
                peer,
                "verified",
                None,
                None,
                Some(ingest.version),
                None,
                None,
            );
            return;
        };
        let Ok(site) = SiteKey::from_hex(&ingest.site) else {
            self.page_pending.remove(&ingest.site);
            return;
        };
        let Some(page) = self
            .pages
            .site_detail(&site)
            .ok()
            .flatten()
            .and_then(|detail| {
                detail
                    .pages
                    .into_iter()
                    .find(|page| page.path == path.as_str())
            })
        else {
            self.page_pending.remove(&ingest.site);
            self.emit_page_fetch_progress(
                &ingest.site,
                peer,
                "failed",
                None,
                Some(path.as_str()),
                None,
                None,
                Some("not_found"),
            );
            return;
        };
        if page.available {
            self.page_pending.remove(&ingest.site);
            self.emit_page_fetch_progress(
                &ingest.site,
                peer,
                "verified",
                Some(&page.block),
                Some(path.as_str()),
                Some(ingest.version),
                None,
                None,
            );
            return;
        }
        let Ok(block) = BlockId::from_hex(&page.block) else {
            self.page_pending.remove(&ingest.site);
            return;
        };
        // The serving bridge allows at most one request per second per sender, so a follow-up
        // block request is queued until at least 1 s after the manifest request.
        let not_before = pending
            .requested_ms
            .saturating_add(PAGE_REQUEST_MIN_INTERVAL_MS)
            .max(now);
        if let Some(pending) = self.page_pending.get_mut(&ingest.site) {
            pending.block = Some(block);
            pending.not_before_ms = not_before;
            pending.sent = false;
        }
        self.emit_page_fetch_progress(
            &ingest.site,
            peer,
            "requested",
            Some(&page.block),
            Some(path.as_str()),
            Some(ingest.version),
            None,
            None,
        );
        if not_before <= now {
            self.send_pending_page_block(&ingest.site, now);
        }
    }

    /// Send a queued block request once the per-sender rate window allows it.
    fn send_pending_page_block(&mut self, site: &str, now: u64) {
        let Some(pending) = self.page_pending.get(site).cloned() else {
            return;
        };
        let Some(block) = pending.block else {
            return;
        };
        match self.send_page_control(pending.peer, block_request_text(&block), now) {
            Ok(()) => {
                if let Some(pending) = self.page_pending.get_mut(site) {
                    pending.sent = true;
                    pending.requested_ms = now;
                }
            }
            Err(error) => {
                self.page_pending.remove(site);
                self.emit_page_fetch_progress(
                    site,
                    pending.peer,
                    "failed",
                    Some(&block.to_hex()),
                    pending.path.as_ref().map(PagePath::as_str),
                    None,
                    None,
                    Some("internal"),
                );
                tracing::debug!(error = %error, "failed to send flow-C block request");
            }
        }
    }

    /// Complete the outstanding request when its block arrives.
    fn after_block_ingest(&mut self, ingest: &BlockIngest, peer: NodeId, now: u64) {
        let _ = now;
        let Some(site) = ingest.site.clone() else {
            return;
        };
        let Some(pending) = self.page_pending.get(&site).cloned() else {
            return;
        };
        if pending.peer != peer {
            return;
        }
        let Ok(block) = BlockId::from_hex(&ingest.block) else {
            return;
        };
        if pending.block != Some(block) && pending.block.is_some() {
            return;
        }
        self.page_pending.remove(&site);
        self.emit_page_fetch_progress(
            &site,
            peer,
            "verified",
            Some(&ingest.block),
            pending.path.as_ref().map(PagePath::as_str),
            None,
            None,
            None,
        );
    }

    /// Send one `MessageKind::Control` flow-C request to a peer.
    fn send_page_control(&mut self, peer: NodeId, text: String, now: u64) -> Result<()> {
        let app = AppMessage {
            id: self.new_msg_id(),
            kind: MessageKind::Control,
            sent_at_ms: now,
            text: Some(text),
            reply_to: None,
            thread: None,
            attachment: None,
            position: None,
            telemetry: None,
            sender: None,
            signature: None,
        };
        let processed = self.engine.send_message(Target::Direct(peer), app, now)?;
        self.transmit(&processed, None);
        Ok(())
    }

    /// Serve a cached manifest/block to a peer (flow C server rules: rate-limited, cached-only,
    /// public sites only, never a proxy).
    fn handle_page_request(&mut self, peer: NodeId, request: PageRequest, now: u64) {
        if !self.page_request_limiter.allow(peer, now) {
            tracing::debug!(%peer, "dropping rate-limited flow-C page request");
            return;
        }
        let response = match request {
            PageRequest::Root(site) => self.pages.serveable_manifest(&site).map(|bytes| {
                (
                    openmesh_core::pages::MIME_PAGE_MANIFEST_CBOR.to_string(),
                    bytes,
                )
            }),
            PageRequest::Block(block) => self.pages.serveable_block(&block),
        };
        let Some((mime, bytes)) = response else {
            tracing::debug!(%peer, "flow-C page request missed the local cache (silent)");
            return;
        };
        let msg_id = self.new_msg_id();
        let res_id = self.fresh_resource_id();
        match self.engine.send_resource(
            Target::Direct(peer),
            msg_id,
            res_id,
            ResourceKind::Attachment,
            &mime,
            &bytes,
            now,
        ) {
            Ok(processed) => {
                self.transmit(&processed, None);
                tracing::debug!(
                    %peer,
                    mime = %mime,
                    bytes = bytes.len(),
                    "served cached page block over flow C"
                );
            }
            Err(error) => {
                tracing::warn!(%peer, error = %error, "failed to send flow-C page response");
            }
        }
    }

    /// Send queued follow-up requests whose rate-limit delay has elapsed.
    fn advance_page_fetches(&mut self, now: u64) {
        let due: Vec<String> = self
            .page_pending
            .iter()
            .filter(|(_, pending)| {
                !pending.sent && pending.block.is_some() && pending.not_before_ms <= now
            })
            .map(|(site, _)| site.clone())
            .collect();
        for site in due {
            self.send_pending_page_block(&site, now);
        }
    }

    /// Expire flow-C requests after 20 s and tell clients there was no answer.
    fn expire_page_fetches(&mut self, now: u64) {
        let expired: Vec<(String, PendingPageFetch)> = self
            .page_pending
            .iter()
            .filter(|(_, pending)| {
                now.saturating_sub(pending.requested_ms) >= PAGE_FETCH_TIMEOUT_MS
            })
            .map(|(site, pending)| (site.clone(), pending.clone()))
            .collect();
        for (site, pending) in expired {
            self.page_pending.remove(&site);
            let block = pending.block.map(|block| block.to_hex());
            self.emit_page_fetch_progress(
                &site,
                pending.peer,
                "timeout",
                block.as_deref(),
                pending.path.as_ref().map(PagePath::as_str),
                None,
                None,
                Some("no_answer"),
            );
        }
    }

    async fn cmd_page_fetch(
        &mut self,
        id: Option<&str>,
        site: SiteKey,
        path: Option<PagePath>,
        peer: NodeId,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        now: u64,
    ) -> Result<()> {
        if self.peer_identity(peer).is_none() {
            reply_error(
                reply,
                id,
                "unknown_peer",
                "no identity for peer; wait for an announce or add a contact",
            );
            return Ok(());
        }
        let site_hex = site.to_hex();
        if !self.page_pending.contains_key(&site_hex)
            && self.page_pending.len() >= self.pages.config().max_sites
        {
            reply_error(
                reply,
                id,
                "too_many_requests",
                "too many outstanding page fetches; try again later",
            );
            return Ok(());
        }
        if let Some(pending) = self.page_pending.get(&site_hex) {
            if now.saturating_sub(pending.requested_ms) < PAGE_FETCH_TIMEOUT_MS {
                reply_error(
                    reply,
                    id,
                    "fetch_in_progress",
                    "a page request for this site is already outstanding",
                );
                return Ok(());
            }
            self.page_pending.remove(&site_hex);
        }
        let mut request_block = None;
        if let Some(path) = path.as_ref() {
            match self.pages.page_read(&site, Some(path)) {
                Ok(PageRead::Found(_)) => {
                    self.send_reply(
                        reply,
                        "page_fetch",
                        id,
                        serde_json::json!({
                            "requested": false,
                            "cached": true,
                            "site": site_hex,
                            "path": path.as_str(),
                        }),
                    );
                    return Ok(());
                }
                Ok(PageRead::BlockMissing(page)) => match BlockId::from_hex(&page.block) {
                    Ok(block) => request_block = Some(block),
                    Err(error) => {
                        reply_error(reply, id, "internal", &error.to_string());
                        return Ok(());
                    }
                },
                Ok(PageRead::UnknownSite) => {}
                Ok(PageRead::UnknownPage) => {
                    reply_error(reply, id, "not_found", "this site has no such page");
                    return Ok(());
                }
                Err(error) => {
                    reply_error(reply, id, error.code(), &error.to_string());
                    return Ok(());
                }
            }
        }
        let (text, kind, block_hex) = match request_block {
            Some(block) => (block_request_text(&block), "block", Some(block.to_hex())),
            None => (root_request_text(&site), "manifest", None),
        };
        if let Err(error) = self.send_page_control(peer, text, now) {
            reply_error(reply, id, "internal", &error.to_string());
            return Ok(());
        }
        self.page_pending.insert(
            site_hex.clone(),
            PendingPageFetch {
                peer,
                block: request_block,
                path: path.clone(),
                requested_ms: now,
                not_before_ms: now,
                sent: true,
            },
        );
        self.emit_page_fetch_progress(
            &site_hex,
            peer,
            "requested",
            block_hex.as_deref(),
            path.as_ref().map(PagePath::as_str),
            None,
            None,
            None,
        );
        self.send_reply(
            reply,
            "page_fetch",
            id,
            serde_json::json!({
                "requested": true,
                "cached": false,
                "site": site_hex,
                "peer": peer.to_hex(),
                "kind": kind,
                "block": block_hex,
                "path": path.as_ref().map(PagePath::as_str),
            }),
        );
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Application commands
    // -----------------------------------------------------------------------------------------

    pub async fn handle_command(
        &mut self,
        cmd: ClientCommand,
        reply: mpsc::UnboundedSender<Arc<str>>,
        now: u64,
    ) {
        let id = cmd.id.clone();
        let result = match cmd.kind {
            CommandKind::SendMessage(data) => {
                self.cmd_send_message(id.as_deref(), data, &reply, now)
                    .await
            }
            CommandKind::SendGroupMessage(data) => {
                self.cmd_send_group_message(id.as_deref(), data, &reply, now)
                    .await
            }
            CommandKind::SendPosition(data) => {
                self.cmd_send_position(id.as_deref(), data, &reply, now)
                    .await
            }
            CommandKind::MarkRead(data) => {
                self.cmd_mark_read(id.as_deref(), data, &reply, now).await
            }
            CommandKind::Retry(data) => self.cmd_retry(id.as_deref(), data, &reply, now).await,
            CommandKind::CancelMessage(data) => {
                self.cmd_cancel_message(id.as_deref(), data, &reply, now)
                    .await
            }
            CommandKind::AddContact(data) => self.cmd_add_contact(id.as_deref(), data, &reply, now),
            CommandKind::RemoveContact(node) => {
                self.cmd_remove_contact(id.as_deref(), node, &reply, now)
            }
            CommandKind::CreateChannel(data) => {
                self.cmd_create_channel(id.as_deref(), data, &reply, now)
            }
            CommandKind::JoinChannel(data) => {
                self.cmd_join_channel(id.as_deref(), data, &reply, now)
            }
            CommandKind::LeaveChannel(data) => {
                self.cmd_leave_channel(id.as_deref(), data, &reply, now)
            }
            CommandKind::ResetData {
                new_identity,
                activity_cleared,
            } => {
                self.cmd_reset_data(id.as_deref(), new_identity, activity_cleared, &reply, now)
                    .await
            }
            CommandKind::SetConfig(value) => {
                self.cmd_set_config(id.as_deref(), value, &reply, now).await
            }
            CommandKind::Announce => self.cmd_announce(now).await,
            CommandKind::PageFetch { site, path, peer } => {
                self.cmd_page_fetch(id.as_deref(), site, path, peer, &reply, now)
                    .await
            }
            CommandKind::PublishCatalog { catalog } => {
                self.cmd_publish_catalog(id.as_deref(), catalog, &reply, now)
                    .await
            }
            CommandKind::GatewayInbound(data) => {
                self.cmd_gateway_inbound(id.as_deref(), data, &reply, now)
                    .await
            }
        };
        if let Err(e) = result {
            tracing::warn!(error = %e, "command failed");
            reply_error(&reply, id.as_deref(), "internal", &e.to_string());
        }
    }

    fn send_reply<T: Serialize>(
        &mut self,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        typ: &str,
        id: Option<&str>,
        data: T,
    ) {
        let _ = self;
        let _ = reply.send(Arc::from(response_json(typ, id, Some(data))));
    }

    /// A fresh non-zero resource id that is not already in flight on this bridge.
    fn fresh_resource_id(&self) -> u32 {
        loop {
            let id = openmesh_core::fresh_random_resource_id();
            if id != 0 && !self.outgoing_resources.contains_key(&id) {
                return id;
            }
        }
    }

    /// Register an engine-internal long-text resource with the bridge's outgoing map.
    ///
    /// `Engine::send_message` moves an oversized message onto the resource path on its own and
    /// reports the generated `res_id` only through `Event::ResourceProgress` (`received == 0`,
    /// `total > 0`); that event carries no `msg_id`, so the caller supplies the one it sent.
    /// Without this entry, progress is treated as an unknown resource and the stored row can never
    /// be marked delivered when the receiver completes the transfer.
    fn track_outgoing_text_resource(&mut self, processed: &Processed, dest: NodeId, msg_id: u32) {
        for event in &processed.events {
            if let Event::ResourceProgress {
                res_id,
                received: 0,
                total,
                ..
            } = event
            {
                if *total > 0 {
                    self.outgoing_resources.insert(*res_id, (dest, msg_id));
                }
            }
        }
    }

    /// Largest attachment payload that can become one resource transfer on the active profile.
    fn attachment_limit(&self) -> usize {
        util::max_attachment_bytes(self.config.profile(), self.config.region())
    }

    fn new_msg_id(&self) -> u32 {
        loop {
            let id = rand::random::<u32>();
            if id == 0 {
                continue;
            }
            match self.store.get_message(self.node(), id) {
                Ok(None) => return id,
                Ok(Some(_)) => continue,
                Err(_) => return id,
            }
        }
    }

    /// Hand one stored message to the gateway manager's outbound webhook worker.
    fn forward_to_gateways(&self, record: &StoredMessage, direct: bool) {
        let message = GatewayMessage {
            channel_id: record.channel_id.map(|channel| channel.to_hex()),
            direct,
            message_id: record.msg_id,
            from: record.from.to_hex(),
            from_name: record
                .from_name
                .clone()
                .unwrap_or_else(|| record.from.to_hex()),
            text: record.text.clone(),
            timestamp_ms: record.sent_at_ms,
            attachment: record.attachment.as_ref().map(|attachment| AttachmentMeta {
                mime: attachment.mime.clone(),
                size: attachment.size,
            }),
        };
        self.gateways.enqueue(message);
    }

    fn est_airtime_ms(&self, processed: &Processed) -> u32 {
        let profile = self.config.profile();
        processed
            .outbound
            .iter()
            .map(|o| util::lora_airtime_ms(profile, o.frame.body.len() + 22))
            .sum()
    }

    async fn cmd_send_message(
        &mut self,
        id: Option<&str>,
        data: SendMessageData,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        now: u64,
    ) -> Result<()> {
        let Some(to) = parse_node_id(&data.to) else {
            reply_error(reply, id, "bad_request", "invalid node id in `to`");
            return Ok(());
        };
        if data.text.as_deref().unwrap_or("").is_empty() && data.attachment_id.is_none() {
            reply_error(reply, id, "bad_request", "text or attachment_id required");
            return Ok(());
        }
        let Some(peer_ident) = self.peer_identity(to) else {
            reply_error(
                reply,
                id,
                "unknown_peer",
                "no identity for recipient; wait for an announce or add a contact",
            );
            return Ok(());
        };
        let _ = peer_ident;
        let msg_id = self.new_msg_id();
        let mut attachment_ref = None;
        let mut stored_attachment = None;
        let mut attachment_bytes = None;
        if let Some(att_id) = data.attachment_id.as_deref() {
            if self.store.get_attachment(att_id)?.is_none() {
                reply_error(reply, id, "not_found", "unknown attachment id");
                return Ok(());
            }
            let Some((meta, bytes)) = self.attachments.read(att_id).await? else {
                reply_error(reply, id, "not_found", "attachment payload missing on disk");
                return Ok(());
            };
            let limit = self.attachment_limit();
            if bytes.len() > limit {
                // Reject before any frame, row or progress state exists: an upload can be tiny
                // enough for the HTTP store but too large to ever transfer on this radio profile.
                reply_error(
                    reply,
                    id,
                    "too_large",
                    &format!(
                        "attachment is {} bytes; this radio profile allows at most {limit}",
                        bytes.len()
                    ),
                );
                return Ok(());
            }
            let sha = hex::decode(&meta.sha256)?;
            let sha: [u8; 32] = sha.as_slice().try_into().unwrap_or([0u8; 32]);
            let chunk_bytes = 180u16;
            let chunk_count = meta.size.div_ceil(chunk_bytes as u64).min(u16::MAX as u64) as u16;
            let attachment = openmesh_core::AttachmentRef {
                res_id: self.fresh_resource_id(),
                mime: meta.mime.clone(),
                size: meta.size as u32,
                sha256: sha,
                chunk_bytes,
                chunk_count,
                duration_ms: meta.duration_ms,
                name: meta.name.clone(),
            };
            stored_attachment = Some(StoredAttachment {
                id: meta.id.clone(),
                mime: meta.mime.clone(),
                size: meta.size as u32,
                sha256: meta.sha256.clone(),
                duration_ms: meta.duration_ms,
                name: meta.name.clone(),
                progress: 0.0,
            });
            attachment_ref = Some(attachment);
            attachment_bytes = Some((meta.mime.clone(), bytes));
        }
        let kind = if attachment_ref.is_some() {
            MessageKind::Attachment
        } else {
            MessageKind::Text
        };
        let app = AppMessage {
            id: msg_id,
            kind,
            sent_at_ms: now,
            text: data.text.clone(),
            reply_to: data.reply_to,
            thread: None,
            attachment: attachment_ref.clone(),
            position: None,
            telemetry: None,
            sender: None,
            signature: None,
        };
        let target = Target::Direct(to);
        let processed = match self.engine.send_message(target, app, now) {
            Ok(p) => p,
            Err(e) => {
                reply_error(reply, id, error_code(&e), &e.to_string());
                return Ok(());
            }
        };
        let mut est = self.est_airtime_ms(&processed);
        self.track_outgoing_text_resource(&processed, to, msg_id);
        self.process(processed, now).await;
        if let (Some(attachment), Some((mime, bytes))) = (attachment_ref, attachment_bytes) {
            match self.engine.send_resource(
                target,
                msg_id,
                attachment.res_id,
                ResourceKind::Attachment,
                &mime,
                &bytes,
                now,
            ) {
                Ok(p) => {
                    est += self.est_airtime_ms(&p);
                    self.outgoing_resources
                        .insert(attachment.res_id, (to, msg_id));
                    self.process(p, now).await;
                }
                Err(e) => {
                    tracing::warn!(error = %e, "failed to start attachment transfer");
                }
            }
        }
        let record = StoredMessage {
            msg_id,
            peer: Some(to),
            channel_id: None,
            channel_name: None,
            from: self.node(),
            to,
            from_name: Some(self.config.name.clone()),
            kind,
            text: data.text,
            sent_at_ms: now,
            received_at_ms: now,
            outgoing: true,
            delivered: false,
            read: false,
            cancelled: false,
            reply_to: data.reply_to,
            thread: None,
            attachment: stored_attachment,
            position: None,
            signature_valid: true,
            sender_key: None,
            via_store: false,
        };
        self.store.put_message(&record)?;
        self.emit("message", record.to_message_json());
        self.send_reply(
            reply,
            "send_result",
            id,
            SendResultJson {
                msg_id,
                est_airtime_ms: est,
                queued: true,
            },
        );
        Ok(())
    }

    async fn cmd_send_group_message(
        &mut self,
        id: Option<&str>,
        data: SendGroupMessageData,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        now: u64,
    ) -> Result<()> {
        let Some(channel) = parse_node_id(&data.channel_id) else {
            reply_error(reply, id, "bad_request", "invalid channel_id");
            return Ok(());
        };
        let Some(channel_record) = self.store.get_channel(channel)? else {
            reply_error(reply, id, "not_found", "unknown channel");
            return Ok(());
        };
        if data.text.as_deref().unwrap_or("").is_empty() && data.attachment_id.is_none() {
            reply_error(reply, id, "bad_request", "text or attachment_id required");
            return Ok(());
        }
        if let Some(psk) = channel_record.psk_bytes() {
            // Idempotent: keeps the engine in sync if the channel was created outside the daemon.
            self.engine.add_channel(&channel_record.name, &psk);
        }
        let msg_id = self.new_msg_id();
        let mut attachment_ref = None;
        let mut stored_attachment = None;
        let mut attachment_bytes = None;
        if let Some(att_id) = data.attachment_id.as_deref() {
            if self.store.get_attachment(att_id)?.is_none() {
                reply_error(reply, id, "not_found", "unknown attachment id");
                return Ok(());
            }
            let Some((meta, bytes)) = self.attachments.read(att_id).await? else {
                reply_error(reply, id, "not_found", "attachment payload missing on disk");
                return Ok(());
            };
            let limit = self.attachment_limit();
            if bytes.len() > limit {
                // Reject before any frame, row or progress state exists: an upload can be tiny
                // enough for the HTTP store but too large to ever transfer on this radio profile.
                reply_error(
                    reply,
                    id,
                    "too_large",
                    &format!(
                        "attachment is {} bytes; this radio profile allows at most {limit}",
                        bytes.len()
                    ),
                );
                return Ok(());
            }
            let sha = hex::decode(&meta.sha256)?;
            let sha: [u8; 32] = sha.as_slice().try_into().unwrap_or([0u8; 32]);
            let chunk_bytes = 180u16;
            let chunk_count = meta.size.div_ceil(chunk_bytes as u64).min(u16::MAX as u64) as u16;
            attachment_ref = Some(openmesh_core::AttachmentRef {
                res_id: self.fresh_resource_id(),
                mime: meta.mime.clone(),
                size: meta.size as u32,
                sha256: sha,
                chunk_bytes,
                chunk_count,
                duration_ms: meta.duration_ms,
                name: meta.name.clone(),
            });
            stored_attachment = Some(StoredAttachment {
                id: meta.id.clone(),
                mime: meta.mime.clone(),
                size: meta.size as u32,
                sha256: meta.sha256.clone(),
                duration_ms: meta.duration_ms,
                name: meta.name.clone(),
                progress: 1.0,
            });
            attachment_bytes = Some((meta.mime.clone(), bytes));
        }
        let kind = if attachment_ref.is_some() {
            MessageKind::Attachment
        } else {
            MessageKind::Text
        };
        let app = AppMessage {
            id: msg_id,
            kind,
            sent_at_ms: now,
            text: data.text.clone(),
            reply_to: None,
            thread: None,
            attachment: attachment_ref.clone(),
            position: None,
            telemetry: None,
            sender: None,
            signature: None,
        };
        let target = Target::Channel(channel);
        let processed = match self.engine.send_message(target, app, now) {
            Ok(p) => p,
            Err(e) => {
                reply_error(reply, id, error_code(&e), &e.to_string());
                return Ok(());
            }
        };
        let mut est = self.est_airtime_ms(&processed);
        self.track_outgoing_text_resource(&processed, channel, msg_id);
        self.process(processed, now).await;
        if let (Some(attachment), Some((mime, bytes))) = (attachment_ref, attachment_bytes) {
            match self.engine.send_resource(
                target,
                msg_id,
                attachment.res_id,
                ResourceKind::Attachment,
                &mime,
                &bytes,
                now,
            ) {
                Ok(p) => {
                    est += self.est_airtime_ms(&p);
                    self.outgoing_resources
                        .insert(attachment.res_id, (channel, msg_id));
                    self.process(p, now).await;
                }
                Err(e) => tracing::warn!(error = %e, "failed to start group attachment transfer"),
            }
        }
        let record = StoredMessage {
            msg_id,
            peer: None,
            channel_id: Some(channel),
            channel_name: Some(channel_record.name.clone()),
            from: self.node(),
            to: channel,
            from_name: Some(self.config.name.clone()),
            kind,
            text: data.text,
            sent_at_ms: now,
            received_at_ms: now,
            outgoing: true,
            delivered: false,
            read: false,
            cancelled: false,
            reply_to: None,
            thread: None,
            attachment: stored_attachment,
            position: None,
            signature_valid: true,
            sender_key: Some(identity_to_b64(&self.identity())),
            via_store: false,
        };
        self.store.put_message(&record)?;
        self.emit("group_message", record.to_group_message_json());
        // Two-way bridging: locally originated channel messages are mirrored to configured
        // webhooks too. Direct messages stay local (connectors opt into incoming direct
        // messages with `include_direct`).
        self.forward_to_gateways(&record, false);
        self.send_reply(
            reply,
            "send_result",
            id,
            SendResultJson {
                msg_id,
                est_airtime_ms: est,
                queued: true,
            },
        );
        Ok(())
    }

    async fn cmd_gateway_inbound(
        &mut self,
        id: Option<&str>,
        data: GatewayInboundData,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        now: u64,
    ) -> Result<()> {
        let Some(channel) = parse_node_id(&data.channel_id) else {
            reply_error(reply, id, "bad_request", "invalid channel_id");
            return Ok(());
        };
        let Some(channel_record) = self.store.get_channel(channel)? else {
            reply_error(reply, id, "not_found", "unknown channel");
            return Ok(());
        };
        if let Some(psk) = channel_record.psk_bytes() {
            // Idempotent, mirrors cmd_send_group_message.
            self.engine.add_channel(&channel_record.name, &psk);
        }
        let msg_id = self.new_msg_id();
        let sent_at_ms = data.timestamp_ms.unwrap_or(now);
        let app = AppMessage {
            id: msg_id,
            kind: MessageKind::Text,
            sent_at_ms: now,
            text: Some(data.text.clone()),
            reply_to: None,
            thread: None,
            attachment: None,
            position: None,
            telemetry: None,
            sender: None,
            signature: None,
        };
        let processed = match self.engine.send_message(Target::Channel(channel), app, now) {
            Ok(processed) => processed,
            Err(error) => {
                reply_error(reply, id, error_code(&error), &error.to_string());
                return Ok(());
            }
        };
        self.track_outgoing_text_resource(&processed, channel, msg_id);
        self.process(processed, now).await;
        let from_name = match data.from.as_deref() {
            Some(from) => format!("{} ({})", data.connector_id, from),
            None => data.connector_id.clone(),
        };
        let record = StoredMessage {
            msg_id,
            peer: None,
            channel_id: Some(channel),
            channel_name: Some(channel_record.name.clone()),
            from: self.node(),
            to: channel,
            from_name: Some(from_name.chars().take(64).collect()),
            kind: MessageKind::Text,
            text: Some(data.text),
            sent_at_ms,
            received_at_ms: now,
            outgoing: true,
            delivered: false,
            read: false,
            cancelled: false,
            reply_to: None,
            thread: None,
            attachment: None,
            position: None,
            signature_valid: true,
            sender_key: Some(identity_to_b64(&self.identity())),
            via_store: false,
        };
        self.store.put_message(&record)?;
        if self.gateway_echo.len() >= 512 {
            self.gateway_echo.clear();
        }
        self.gateway_echo.insert(msg_id);
        self.emit("group_message", record.to_group_message_json());
        self.send_reply(
            reply,
            "gateway_inbound_result",
            id,
            serde_json::json!({
                "ok": true,
                "channel_id": channel.to_hex(),
                "message_id": msg_id,
            }),
        );
        Ok(())
    }

    async fn cmd_send_position(
        &mut self,
        id: Option<&str>,
        data: SendPositionData,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        now: u64,
    ) -> Result<()> {
        let position = match data.position.or(self.config.position) {
            Some(p) => p.to_core(),
            None => {
                reply_error(reply, id, "bad_request", "no position configured");
                return Ok(());
            }
        };
        let target = if let Some(to) = data.to.as_deref() {
            match parse_node_id(to) {
                Some(node) => {
                    if self.peer_identity(node).is_none() {
                        reply_error(reply, id, "unknown_peer", "no identity for recipient");
                        return Ok(());
                    }
                    Target::Direct(node)
                }
                None => {
                    reply_error(reply, id, "bad_request", "invalid node id in `to`");
                    return Ok(());
                }
            }
        } else if let Some(channel) = data.channel_id.as_deref() {
            match parse_node_id(channel) {
                Some(channel) => {
                    if self.store.get_channel(channel)?.is_none() {
                        reply_error(reply, id, "not_found", "unknown channel");
                        return Ok(());
                    }
                    Target::Channel(channel)
                }
                None => {
                    reply_error(reply, id, "bad_request", "invalid channel_id");
                    return Ok(());
                }
            }
        } else {
            reply_error(reply, id, "bad_request", "`to` or `channel_id` required");
            return Ok(());
        };
        let processed = match self.engine.send_position(target, position.clone(), now) {
            Ok(p) => p,
            Err(e) => {
                reply_error(reply, id, error_code(&e), &e.to_string());
                return Ok(());
            }
        };
        let est = self.est_airtime_ms(&processed);
        self.process(processed, now).await;
        self.emit(
            "position",
            PositionEventJson {
                node_id: self.node().to_hex(),
                channel_id: match target {
                    Target::Channel(c) => Some(c.to_hex()),
                    Target::Direct(_) => None,
                },
                position: PositionJson::from_core(&position),
            },
        );
        self.send_reply(
            reply,
            "send_result",
            id,
            QueuedResultJson {
                est_airtime_ms: est,
                queued: true,
            },
        );
        Ok(())
    }

    async fn cmd_mark_read(
        &mut self,
        id: Option<&str>,
        data: MsgIdData,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        now: u64,
    ) -> Result<()> {
        let Some(mut record) = resolve_message(&self.store, id, &data, reply)? else {
            return Ok(());
        };
        if !record.outgoing && !record.read {
            let ack = Ack {
                kind: AckKind::Read,
                msg_id: record.msg_id,
                res_id: None,
                next_expected: None,
                bitmap: None,
                timestamp_ms: now,
            };
            if let Ok(processed) = self.engine.send_ack(record.from, ack, now) {
                self.process(processed, now).await;
            }
        }
        record.read = true;
        self.store.put_message(&record)?;
        self.emit(
            "message_update",
            MessageUpdateJson {
                cancelled: None,
                msg_id: record.msg_id,
                src: record.from.to_hex(),
                delivered: Some(record.delivered),
                read: Some(true),
                attachment: None,
            },
        );
        let _ = reply;
        Ok(())
    }

    async fn cmd_retry(
        &mut self,
        id: Option<&str>,
        data: MsgIdData,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        now: u64,
    ) -> Result<()> {
        let Some(record) = resolve_message(&self.store, id, &data, reply)? else {
            return Ok(());
        };
        if !record.outgoing {
            reply_error(
                reply,
                id,
                "bad_request",
                "only outgoing messages can be retried",
            );
            return Ok(());
        }
        if record.cancelled {
            // Cancellation is terminal (WEBSOCKET-API §4.2): a retry must never put a cancelled
            // message back on air, even when the bridge still holds its attachment bytes.
            reply_error(
                reply,
                id,
                "bad_request",
                "the message was cancelled and cannot be retried",
            );
            return Ok(());
        }
        let mut attachment_ref = None;
        let mut attachment_bytes = None;
        if let Some(att) = record.attachment.as_ref() {
            if self.store.get_attachment(&att.id)?.is_some() {
                if let Some((meta, bytes)) = self.attachments.read(&att.id).await? {
                    let sha = hex::decode(&meta.sha256)?;
                    let sha: [u8; 32] = sha.as_slice().try_into().unwrap_or([0u8; 32]);
                    let chunk_bytes = 180u16;
                    let chunk_count =
                        meta.size.div_ceil(chunk_bytes as u64).min(u16::MAX as u64) as u16;
                    attachment_ref = Some(openmesh_core::AttachmentRef {
                        res_id: self.fresh_resource_id(),
                        mime: meta.mime.clone(),
                        size: meta.size as u32,
                        sha256: sha,
                        chunk_bytes,
                        chunk_count,
                        duration_ms: meta.duration_ms,
                        name: meta.name.clone(),
                    });
                    attachment_bytes = Some((meta.mime.clone(), bytes));
                }
            }
        }
        let kind = if record.attachment.is_some() {
            MessageKind::Attachment
        } else {
            MessageKind::Text
        };
        let app = AppMessage {
            id: record.msg_id,
            kind,
            sent_at_ms: now,
            text: record.text.clone(),
            reply_to: record.reply_to,
            thread: record.thread,
            attachment: attachment_ref.clone(),
            position: record.position.clone(),
            telemetry: None,
            sender: None,
            signature: None,
        };
        let target = if let Some(channel) = record.channel_id {
            Target::Channel(channel)
        } else if let Some(peer) = record.peer {
            Target::Direct(peer)
        } else {
            reply_error(reply, id, "bad_request", "message has no destination");
            return Ok(());
        };
        let processed = match self.engine.send_message(target, app, now) {
            Ok(p) => p,
            Err(e) => {
                reply_error(reply, id, error_code(&e), &e.to_string());
                return Ok(());
            }
        };
        let mut est = self.est_airtime_ms(&processed);
        self.track_outgoing_text_resource(&processed, target.address(), record.msg_id);
        self.process(processed, now).await;
        if let (Some(attachment), Some((mime, bytes))) = (attachment_ref, attachment_bytes) {
            if let Ok(p) = self.engine.send_resource(
                target,
                record.msg_id,
                attachment.res_id,
                ResourceKind::Attachment,
                &mime,
                &bytes,
                now,
            ) {
                est += self.est_airtime_ms(&p);
                let dest = match target {
                    Target::Direct(peer) => peer,
                    Target::Channel(channel) => channel,
                };
                self.outgoing_resources
                    .insert(attachment.res_id, (dest, record.msg_id));
                self.process(p, now).await;
            }
        }
        let mut record = record;
        record.delivered = false;
        record.sent_at_ms = now;
        record.received_at_ms = now;
        if let Some(att) = record.attachment.as_mut() {
            att.progress = 0.0;
        }
        self.store.put_message(&record)?;
        if record.is_group() {
            self.emit("group_message", record.to_group_message_json());
        } else {
            self.emit("message", record.to_message_json());
        }
        self.send_reply(
            reply,
            "send_result",
            id,
            SendResultJson {
                msg_id: record.msg_id,
                est_airtime_ms: est,
                queued: true,
            },
        );
        Ok(())
    }

    async fn cmd_cancel_message(
        &mut self,
        id: Option<&str>,
        data: MsgIdData,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        now: u64,
    ) -> Result<()> {
        let Some(record) = resolve_message(&self.store, id, &data, reply)? else {
            return Ok(());
        };
        if !record.outgoing {
            reply_error(
                reply,
                id,
                "bad_request",
                "only outgoing messages can be cancelled",
            );
            return Ok(());
        }
        if record.cancelled {
            self.send_reply(
                reply,
                "cancel_result",
                id,
                serde_json::json!({
                    "ok": true,
                    "cancelled": true,
                    "msg_id": record.msg_id,
                    "already_cancelled": true,
                }),
            );
            return Ok(());
        }
        if record.delivered {
            reply_error(reply, id, "bad_request", "message was already delivered");
            return Ok(());
        }
        // Stop chunk release and retransmissions in the engine (no cancellation frame is sent).
        // Outgoing messages are owned by this node; pass the resolved sender explicitly so the
        // engine's `(src, msg_id)` lookup cannot address another sender's identical id (ADR-0015).
        let (cancelled, processed) = self.engine.cancel_message_from(record.from, data.msg_id);
        if cancelled {
            self.process(processed, now).await;
        }
        // The engine has nothing in flight after a bridge restart: still settle the stored row so a
        // client cannot retry a cancelled message and the UI leaves the pending state.
        self.outgoing_resources
            .retain(|_, (_, msg_id)| *msg_id != data.msg_id);
        if let Some(mut record) = self.store.get_message(record.from, record.msg_id)? {
            if !record.cancelled {
                record.cancelled = true;
                self.store.put_message(&record)?;
                self.emit(
                    "message_update",
                    MessageUpdateJson {
                        msg_id: record.msg_id,
                        src: record.from.to_hex(),
                        delivered: Some(false),
                        read: None,
                        cancelled: Some(true),
                        attachment: record.attachment.as_ref().map(StoredAttachment::to_json),
                    },
                );
            }
        }
        self.send_reply(
            reply,
            "cancel_result",
            id,
            serde_json::json!({ "ok": true, "cancelled": true, "msg_id": data.msg_id }),
        );
        Ok(())
    }

    fn cmd_add_contact(
        &mut self,
        id: Option<&str>,
        data: AddContactData,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        now: u64,
    ) -> Result<()> {
        let Some(node) = parse_node_id(&data.node_id) else {
            reply_error(reply, id, "bad_request", "invalid node id");
            return Ok(());
        };
        let ident = match data.identity.as_deref() {
            Some(encoded) => match identity_from_b64(encoded) {
                Some(ident) => {
                    if data.verify_key && !ident.is_self_consistent() {
                        reply_error(
                            reply,
                            id,
                            "bad_request",
                            "identity keys do not match node id",
                        );
                        return Ok(());
                    }
                    if ident.node_id != node {
                        reply_error(reply, id, "bad_request", "identity does not match node id");
                        return Ok(());
                    }
                    ident
                }
                None => {
                    reply_error(reply, id, "bad_request", "identity is not valid base64");
                    return Ok(());
                }
            },
            None => match self.peer_identity(node) {
                Some(ident) => ident,
                None => {
                    reply_error(
                        reply,
                        id,
                        "unknown_peer",
                        "identity required for unknown node",
                    );
                    return Ok(());
                }
            },
        };
        self.engine.add_contact(ident, data.name.clone());
        let contact = ContactRecord {
            node_id: node,
            name: data.name.clone(),
            identity: identity_b64(&ident),
            last_seen_ms: now,
            added_at_ms: now,
        };
        self.store.put_contact(&contact)?;
        if let Ok(Some(mut node_json)) = self.node_from_store(node) {
            node_json.is_contact = true;
            if let Some(name) = data.name {
                node_json.name = name;
            }
            self.store.put_node(&node_json)?;
        }
        let contacts = contacts_json(&self.store)?;
        self.send_reply(reply, "contacts", id, contacts);
        Ok(())
    }

    fn cmd_remove_contact(
        &mut self,
        id: Option<&str>,
        node: String,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        _now: u64,
    ) -> Result<()> {
        let Some(node) = parse_node_id(&node) else {
            reply_error(reply, id, "bad_request", "invalid node id");
            return Ok(());
        };
        self.engine.remove_contact(node);
        self.store.remove_contact(node)?;
        let contacts = contacts_json(&self.store)?;
        self.send_reply(reply, "contacts", id, contacts);
        Ok(())
    }

    fn cmd_create_channel(
        &mut self,
        id: Option<&str>,
        data: ChannelCreateData,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        now: u64,
    ) -> Result<()> {
        if data.name.trim().is_empty() {
            reply_error(reply, id, "bad_request", "channel name required");
            return Ok(());
        }
        if data
            .name
            .trim()
            .eq_ignore_ascii_case(openmesh_core::PUBLIC_CHANNEL_NAME)
        {
            reply_error(
                reply,
                id,
                "reserved_name",
                "the Public Mesh channel is built in and cannot be created or replaced",
            );
            return Ok(());
        }
        let psk: [u8; 32] = match data.psk.as_deref() {
            Some(encoded) => match b64_decode(encoded).and_then(|b| <[u8; 32]>::try_from(b).ok()) {
                Some(psk) => psk,
                None => {
                    reply_error(reply, id, "bad_request", "psk must be base64 of 32 bytes");
                    return Ok(());
                }
            },
            None => rand::random::<[u8; 32]>(),
        };
        let channel_id = self.engine.add_channel(&data.name, &psk);
        let record = ChannelRecord {
            channel_id,
            name: data.name.clone(),
            psk: b64(&psk),
            created_at_ms: now,
            public: false,
        };
        self.store.put_channel(&record)?;
        self.send_reply(
            reply,
            "channel_created",
            id,
            ChannelCreatedJson {
                channel_id: channel_id.to_hex(),
                name: data.name,
                psk: b64(&psk),
                public: false,
            },
        );
        Ok(())
    }

    fn cmd_join_channel(
        &mut self,
        id: Option<&str>,
        data: ChannelCreateData,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        now: u64,
    ) -> Result<()> {
        if data.name.trim().is_empty() {
            reply_error(reply, id, "bad_request", "channel name required");
            return Ok(());
        }
        let Some(psk) = data
            .psk
            .as_deref()
            .and_then(b64_decode)
            .and_then(|b| <[u8; 32]>::try_from(b).ok())
        else {
            reply_error(reply, id, "bad_request", "psk must be base64 of 32 bytes");
            return Ok(());
        };
        if data
            .name
            .trim()
            .eq_ignore_ascii_case(openmesh_core::PUBLIC_CHANNEL_NAME)
            && psk != openmesh_core::PUBLIC_CHANNEL_PSK
        {
            reply_error(
                reply,
                id,
                "reserved_name",
                "the Public Mesh name is reserved; use the built-in public channel invite",
            );
            return Ok(());
        }
        let channel_id = self.engine.add_channel(&data.name, &psk);
        let public = channel_id == openmesh_core::PUBLIC_CHANNEL.id;
        let record = ChannelRecord {
            channel_id,
            name: data.name.clone(),
            psk: b64(&psk),
            created_at_ms: now,
            public,
        };
        self.store.put_channel(&record)?;
        let channels = channels_json(&self.store)?;
        self.send_reply(reply, "channels", id, channels);
        Ok(())
    }

    fn cmd_leave_channel(
        &mut self,
        id: Option<&str>,
        data: ChannelIdData,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        _now: u64,
    ) -> Result<()> {
        let Some(channel) = parse_node_id(&data.channel_id) else {
            reply_error(reply, id, "bad_request", "invalid channel_id");
            return Ok(());
        };
        if channel == openmesh_core::PUBLIC_CHANNEL.id {
            reply_error(
                reply,
                id,
                "forbidden",
                "the public channel cannot be left (it is built in)",
            );
            return Ok(());
        }
        self.engine.remove_channel(channel);
        self.store.remove_channel(channel)?;
        let channels = channels_json(&self.store)?;
        self.send_reply(reply, "channels", id, channels);
        Ok(())
    }

    /// Confirmed factory reset: clear messages/contacts/channels/nodes/attachments and the
    /// activity log, keep the API token + radio config, optionally rotate the node identity,
    /// recreate+join Public Mesh, announce and push fresh `hello`/`channels`/`status` WS events.
    async fn cmd_reset_data(
        &mut self,
        id: Option<&str>,
        new_identity: bool,
        activity_cleared: usize,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        now: u64,
    ) -> Result<()> {
        let old_node_id = self.engine.node_id().to_hex();
        // Clear persisted user data first; meta (config, sequence counters) is preserved and the
        // attachment payload files are removed separately.
        let counts = self.store.clear_all()?;
        let _ = self.attachments.clear_files().await?;
        // The page store is part of user data: a confirmed factory reset clears it too.
        self.pages.clear(now)?;
        self.outgoing_resources.clear();
        self.incoming_resources.clear();
        self.pending_resources.clear();
        self.gateway_echo.clear();

        let identity_changed = new_identity;
        if new_identity {
            // Persist the new seed before swapping the in-memory engine so a crash/restart cannot
            // resurrect the old identity. The API token and radio config live elsewhere and stay.
            let seed = crate::token::replace_seed(&self.identity_seed_path)?;
            let engine_config = self.config.engine_config();
            self.engine = Engine::new(Identity::from_seed(&seed), engine_config);
            self.store.set_meta_json("last_seq", &0u32)?;
        } else {
            self.engine.reset_mesh_data();
        }

        // Build the clean slate: Public Mesh exists again and is joined in the (possibly new) engine.
        let public_record = ensure_public_channel(&mut self.engine, &self.store)?;

        // Announce the new/cleared identity immediately.
        if let Ok(processed) = self.engine.announce(now) {
            self.process(processed, now).await;
            self.last_announce_ms = now;
        }
        self.refresh_snapshot().await;
        let hello = {
            let snapshot = self.snapshot.read().await;
            build_hello(&snapshot)
        };
        broadcast_event(&self.events, event_json("hello", Some(hello)));
        let channels = channels_json(&self.store)?;
        broadcast_event(&self.events, event_json("channels", Some(channels.clone())));
        {
            let snapshot = self.snapshot.read().await;
            broadcast_event(
                &self.events,
                event_json("status", Some(snapshot.status.clone())),
            );
        }
        let public_channel_json = channels
            .channels
            .iter()
            .find(|channel| channel.channel_id == public_record.channel_id.to_hex())
            .cloned()
            .unwrap_or(ChannelJson {
                channel_id: public_record.channel_id.to_hex(),
                name: public_record.name,
                psk_set: true,
                public: true,
            });
        self.send_reply(
            reply,
            "reset_data",
            id,
            json!({
                "reset": true,
                "identity_changed": identity_changed,
                "old_node_id": old_node_id,
                "node_id": self.engine.node_id().to_hex(),
                "counts": {
                    "messages": counts.messages,
                    "contacts": counts.contacts,
                    "channels": counts.channels,
                    "nodes": counts.nodes,
                    "attachments": counts.attachments,
                    "activity": activity_cleared,
                },
                "public_channel": public_channel_json,
            }),
        );
        Ok(())
    }

    async fn cmd_set_config(
        &mut self,
        id: Option<&str>,
        value: serde_json::Value,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        _now: u64,
    ) -> Result<()> {
        let Some(object) = value.as_object() else {
            reply_error(reply, id, "bad_request", "config must be an object");
            return Ok(());
        };
        let mut config = self.config.clone();
        if let Some(node) = object.get("node").and_then(|v| v.as_object()) {
            if let Some(name) = node.get("name").and_then(|v| v.as_str()) {
                if name.trim().is_empty() {
                    reply_error(reply, id, "bad_request", "node.name must not be empty");
                    return Ok(());
                }
                config.name = name.to_string();
            }
            if let Some(class) = node.get("class").and_then(|v| v.as_str()) {
                if parse_node_class(class).is_none() {
                    reply_error(reply, id, "bad_request", "unknown node class");
                    return Ok(());
                }
                config.class = class.to_string();
            }
        }
        if let Some(radio) = object.get("radio").and_then(|v| v.as_object()) {
            if let Some(profile) = radio.get("profile").and_then(|v| v.as_str()) {
                if !util::PROFILES
                    .iter()
                    .any(|p| p.name.eq_ignore_ascii_case(profile))
                {
                    reply_error(reply, id, "bad_request", "unknown radio profile");
                    return Ok(());
                }
                config.profile = profile.to_string();
            }
            if let Some(region) = radio.get("region").and_then(|v| v.as_str()) {
                if !util::REGIONS
                    .iter()
                    .any(|r| r.name.eq_ignore_ascii_case(region))
                {
                    reply_error(reply, id, "bad_request", "unknown region");
                    return Ok(());
                }
                config.region = region.to_string();
            }
        }
        if let Some(features) = object.get("features").and_then(|v| v.as_object()) {
            if let Some(v) = features.get("auto_announce").and_then(|v| v.as_bool()) {
                config.auto_announce = v;
            }
            if let Some(v) = features.get("store_forward").and_then(|v| v.as_bool()) {
                config.store_forward = v;
            }
            if let Some(v) = features.get("position_sharing").and_then(|v| v.as_bool()) {
                config.position_sharing = v;
            }
        }
        if let Some(pages) = object.get("pages").and_then(|v| v.as_object()) {
            if let Some(value) = pages.get("max_bytes").and_then(|v| v.as_u64()) {
                config.pages_max_bytes = value.max(1);
            }
            if let Some(value) = pages.get("per_site_bytes").and_then(|v| v.as_u64()) {
                config.pages_per_site_bytes = value.max(1);
            }
            if let Some(value) = pages.get("max_sites").and_then(|v| v.as_u64()) {
                config.pages_max_sites = (value as usize).max(1);
            }
            if let Some(value) = pages.get("cache_private").and_then(|v| v.as_bool()) {
                config.pages_cache_private = value;
            }
        }
        if let Some(position) = object.get("position") {
            if position.is_null() {
                config.position = None;
            } else {
                match serde_json::from_value::<PositionJson>(position.clone()) {
                    Ok(p) => config.position = Some(p),
                    Err(_) => {
                        reply_error(reply, id, "bad_request", "invalid position object");
                        return Ok(());
                    }
                }
            }
        }
        // A partial regulatory override patch (enabling/exceeding requires acknowledgement).
        if let Some(override_patch) = object.get("regulatory_override") {
            if override_patch.is_null() {
                config.regulatory_override = RegulatoryOverrideJson::default();
            } else {
                let mut merged = config.regulatory_override.clone();
                if let Err((code, message)) = merged.apply_patch(override_patch) {
                    reply_error(reply, id, code, &message);
                    return Ok(());
                }
                config.regulatory_override = merged;
            }
        }
        // Effective profile/region must be a legal combination for the region.
        let region = util::region(&config.region).unwrap_or(&util::REGIONS[0]);
        let profile = config.profile();
        let allowed_profiles: Vec<&str> = util::PROFILES
            .iter()
            .filter(|candidate| candidate.bw_khz <= region.bw_khz)
            .map(|candidate| candidate.name)
            .collect();
        if !region.allows_profile(profile) {
            reply_error(
                reply,
                id,
                "profile_not_allowed_in_region",
                &format!(
                    "profile {} uses {} kHz, which is wider than the {} kHz legal maximum in {}; allowed profiles: {}",
                    profile.name,
                    profile.bw_khz,
                    region.bw_khz,
                    region.name,
                    allowed_profiles.join(", ")
                ),
            );
            return Ok(());
        }
        // Validate the (possibly region-changed) override against the effective region.
        if let Some(frequency) = config.regulatory_override.frequency_khz {
            if !regulatory::frequency_supported(frequency) {
                reply_error(
                    reply,
                    id,
                    "regulatory_override_frequency_out_of_range",
                    &format!(
                        "frequency {frequency} kHz is outside the supported radio range {}..={} kHz",
                        regulatory::RADIO_MIN_FREQUENCY_KHZ,
                        regulatory::RADIO_MAX_FREQUENCY_KHZ
                    ),
                );
                return Ok(());
            }
        }
        if let Err(error) = regulatory::validate(region, &config.regulatory_override.to_core()) {
            reply_error(reply, id, error.code(), error.message());
            return Ok(());
        }
        self.engine.set_config(config.engine_config());
        self.config = config.clone();
        // The radio profile/region may have changed: re-derive the duty-aware chunk pacing hint.
        self.apply_resource_pace();
        self.store.set_meta_json("config", &config)?;
        self.refresh_snapshot().await;
        let snapshot = self.snapshot.read().await.clone();
        let full_config = snapshot.config.clone();
        self.send_reply(reply, "config", id, full_config);
        Ok(())
    }

    async fn cmd_announce(&mut self, now: u64) -> Result<()> {
        if let Ok(processed) = self.engine.announce(now) {
            self.process(processed, now).await;
            self.last_announce_ms = now;
        }
        Ok(())
    }

    /// Announce one canonical site catalog as an attachment resource on the built-in Public
    /// Mesh channel (pages-catalog.md §6.1). No chat message is created: the catalog is a
    /// standalone resource transfer that receivers may ignore. The request is confirm-gated,
    /// size-bounded and rate-limited by the REST layer; this command only owns the transfer.
    async fn cmd_publish_catalog(
        &mut self,
        id: Option<&str>,
        bytes: Vec<u8>,
        reply: &mpsc::UnboundedSender<Arc<str>>,
        now: u64,
    ) -> Result<()> {
        let document = match openmesh_core::pages_catalog::CatalogDocument::decode(&bytes) {
            Ok(document) => document,
            Err(error) => {
                reply_error(reply, id, "bad_request", &error.to_string());
                return Ok(());
            }
        };
        let catalog_id = match document.id() {
            Ok(catalog_id) => catalog_id.to_hex(),
            Err(error) => {
                reply_error(reply, id, "bad_request", &error.to_string());
                return Ok(());
            }
        };
        let limit = self.attachment_limit();
        if bytes.len() > limit {
            reply_error(
                reply,
                id,
                "too_large",
                &format!(
                    "catalog is {} bytes; this radio profile allows at most {limit}",
                    bytes.len()
                ),
            );
            return Ok(());
        }
        let target = Target::Channel(public_channel::PUBLIC_CHANNEL.id);
        let msg_id = self.new_msg_id();
        let res_id = self.fresh_resource_id();
        let processed = match self.engine.send_resource(
            target,
            msg_id,
            res_id,
            ResourceKind::Attachment,
            openmesh_core::pages_catalog::MIME_PAGE_CATALOG_CBOR,
            &bytes,
            now,
        ) {
            Ok(processed) => processed,
            Err(error) => {
                reply_error(reply, id, error_code(&error), &error.to_string());
                return Ok(());
            }
        };
        self.process(processed, now).await;
        self.send_reply(
            reply,
            "catalog_published",
            id,
            CatalogAnnounce {
                id: catalog_id,
                entries: document.entries.len(),
                published: true,
            },
        );
        Ok(())
    }

    /// Enable/disable store-and-forward by switching the engine between relay and client role.
    pub async fn set_store_forward(&mut self, enabled: bool) {
        let mut config = self.engine.config().clone();
        if enabled {
            config.caps |= caps::STORE;
            config.role = Role::Relay(RelayConfig {
                store_capacity: 256,
                store_ttl_ms: 72 * 3_600_000,
                max_frames_per_min: 240,
            });
        } else {
            config.caps &= !caps::STORE;
            config.role = Role::Client;
        }
        self.engine.set_config(config);
        self.refresh_snapshot().await;
    }

    fn peer_identity(&self, node: NodeId) -> Option<PublicIdentity> {
        self.engine.node_info(node).map(|n| n.ident).or_else(|| {
            self.store
                .get_contact(node)
                .ok()
                .flatten()
                .and_then(|c| c.ident())
        })
    }

    fn node_from_store(&self, node: NodeId) -> Result<Option<NodeJson>> {
        Ok(self
            .store
            .list_nodes()?
            .into_iter()
            .find(|n| n.node_id == node.to_hex()))
    }

    // -----------------------------------------------------------------------------------------
    // Tick / snapshot
    // -----------------------------------------------------------------------------------------

    /// Apply the duty-aware resource chunk pacing hint for the active profile and region.
    ///
    /// Called at startup and after every config change so `Engine` releases chunks at the radio's
    /// legal airtime rate instead of a fixed wall-clock rate (duty-cycle regions drop bursts).
    pub fn apply_resource_pace(&mut self) {
        let profile = self.config.profile();
        let region = self.config.region();
        let batch = openmesh_core::engine::RESOURCE_TX_BATCH;
        let pace_ms = duty_aware_resource_pace_ms(profile, region, batch);
        self.engine.set_resource_pace_interval_ms(pace_ms);
        tracing::info!(
            profile = profile.name,
            region = region.name,
            duty_pct = region.duty_cycle_pct.unwrap_or(100),
            batch,
            pace_ms,
            "duty-aware resource chunk pacing applied"
        );
    }

    pub async fn tick(&mut self, now: u64) {
        let processed = self.engine.tick(now);
        self.process(processed, now).await;
        self.advance_page_fetches(now);
        self.expire_page_fetches(now);
        self.page_request_limiter.prune(now);
        // OpenWeb mirroring: opt-in, off by default; the tick only schedules due entries.
        self.mirror
            .tick(now, self.config.profile(), self.config.region())
            .await;
        // Low-rate frame/ACK counters for the controlled `--log debug` ACK-uplink diagnosis.
        let stats = self.engine.stats();
        tracing::debug!(
            tx_frames = stats.tx_frames,
            rx_frames = stats.rx_frames,
            acks_rx = stats.acks_rx,
            window_acks_rx = stats.window_acks_rx,
            dedup_hits = stats.dedup_hits,
            dropped_frames = stats.dropped_frames,
            "mesh frame counters"
        );
        if self.config.auto_announce && now.saturating_sub(self.last_announce_ms) >= 1_800_000 {
            let _ = self.cmd_announce(now).await;
        }
        self.refresh_snapshot().await;
        let snapshot = self.snapshot.read().await;
        self.emit("status", snapshot.status.clone());
    }

    /// Rebuild the API snapshot from the engine + store.
    pub async fn refresh_snapshot(&mut self) {
        self.backbone_envelopes
            .store(self.engine.stats().stored_envelopes, Ordering::Relaxed);
        let snapshot = build_snapshot(SnapshotInput {
            engine: &self.engine,
            store: &self.store,
            attachments: &self.attachments,
            transports: &self.transports,
            config: &self.config,
            started_at_ms: self.started_at_ms,
            last_rssi: self.last_rssi,
            last_snr: self.last_snr,
            backbone_configured: self.backbone.is_configured(),
            backbone_running: self.backbone.is_running(),
        });
        *self.snapshot.write().await = snapshot;
    }
}

/// Apply an authenticated core ACK to its stored message, returning `None` when the row is not
/// an eligible outgoing message for this peer. Group resource ACKs may come from any member;
/// direct delivery/read ACKs must come from the direct recipient.
fn apply_ack_to_record(record: &mut StoredMessage, from: NodeId, kind: AckKind) -> Option<bool> {
    if !record.outgoing || record.cancelled {
        return None;
    }
    let expected = match record.peer {
        Some(peer) => peer == from,
        None => {
            record.channel_id.is_some()
                && matches!(kind, AckKind::ResourceWindow | AckKind::ResourceComplete)
        }
    };
    if !expected {
        return None;
    }

    let mut changed = false;
    match kind {
        AckKind::Delivered => {
            if !record.delivered {
                record.delivered = true;
                changed = true;
            }
        }
        AckKind::Read => {
            record.read = true;
            record.delivered = true;
            changed = true;
        }
        AckKind::ResourceWindow => {}
        AckKind::ResourceComplete => {
            if let Some(att) = record.attachment.as_mut() {
                att.progress = 1.0;
                changed = true;
            }
            if !record.delivered {
                record.delivered = true;
                changed = true;
            }
        }
    }
    Some(changed)
}

fn round2(v: f64) -> f64 {
    (v * 100.0).round() / 100.0
}

fn sha256_bytes(data: &[u8]) -> [u8; 32] {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(data);
    hasher.finalize().into()
}

fn error_code(err: &openmesh_core::Error) -> &'static str {
    match err {
        openmesh_core::Error::UnknownNode(_) => "unknown_peer",
        openmesh_core::Error::PayloadTooLarge { .. } => "too_large",
        openmesh_core::Error::Config(_) => "bad_request",
        openmesh_core::Error::UnsupportedVersion(_) => "bad_request",
        _ => "internal",
    }
}

/// Reply helpers shared with the API layer.
pub fn reply_error(
    reply: &mpsc::UnboundedSender<Arc<str>>,
    id: Option<&str>,
    code: &str,
    message: &str,
) {
    let _ = reply.send(Arc::from(error_json(id, code, message)));
}

// ---------------------------------------------------------------------------------------------
// Read-only API builders (used by the WebSocket handlers and SSE)
// ---------------------------------------------------------------------------------------------

pub fn build_hello(snapshot: &Snapshot) -> HelloJson {
    HelloJson {
        bridge_version: openmesh_core::CRATE_VERSION.to_string(),
        protocol: openmesh_core::VERSION_STR.to_string(),
        node: snapshot.node.clone(),
        radios: snapshot.radios.clone(),
        features: snapshot.features.clone(),
        store: snapshot.store.clone(),
    }
}

pub fn contacts_json(store: &Store) -> Result<ContactsJson> {
    let contacts = store
        .list_contacts()?
        .into_iter()
        .map(|c| ContactJson {
            node_id: c.node_id.to_hex(),
            name: c.name.clone(),
            identity: c.identity.clone(),
            last_seen_ms: c.last_seen_ms,
        })
        .collect();
    Ok(ContactsJson { contacts })
}

pub fn channels_json(store: &Store) -> Result<ChannelsJson> {
    let channels = store
        .list_channels()?
        .into_iter()
        .map(|c| ChannelJson {
            channel_id: c.channel_id.to_hex(),
            name: c.name,
            psk_set: true,
            public: c.public,
        })
        .collect();
    Ok(ChannelsJson { channels })
}

pub fn nodes_json(snapshot: &Snapshot) -> NodesJson {
    NodesJson {
        nodes: snapshot.nodes.clone(),
    }
}

pub fn stats_json(snapshot: &Snapshot) -> StatsJson {
    StatsJson {
        mesh: snapshot.status.mesh.clone(),
        links: snapshot.links.clone(),
    }
}

/// Direct-message history as the `messages` event payload.
pub fn messages_payload(
    store: &Store,
    peer: Option<&str>,
    channel: Option<&str>,
    before_ms: Option<u64>,
    limit: usize,
) -> Result<serde_json::Value> {
    let mut out = Vec::new();
    if let Some(peer) = peer {
        let Some(peer) = parse_node_id(peer) else {
            anyhow::bail!("invalid peer id");
        };
        for record in store.direct_history(peer, before_ms, limit)? {
            out.push(serde_json::to_value(record.to_message_json())?);
        }
    } else if let Some(channel) = channel {
        let Some(channel) = parse_node_id(channel) else {
            anyhow::bail!("invalid channel id");
        };
        for record in store.channel_history(channel, before_ms, limit)? {
            out.push(serde_json::to_value(record.to_group_message_json())?);
        }
    } else {
        anyhow::bail!("peer or channel required");
    }
    Ok(json!({ "messages": out }))
}

/// All messages since `since_ms` for the `sync` sequence.
pub fn sync_messages(store: &Store, since_ms: u64) -> Result<Vec<StoredMessage>> {
    store.messages_since(since_ms, 2000)
}

pub fn contact_url(ident: &PublicIdentity, name: &str) -> String {
    format!(
        "openmesh://contact?node_id={}&name={}&identity={}",
        ident.node_id.to_hex(),
        url_encode(name),
        base64_url(ident.to_bytes().as_slice())
    )
}

pub fn channel_url(channel: NodeId, name: &str, psk: &[u8; 32]) -> String {
    format!(
        "openmesh://channel?name={}&id={}&psk={}",
        url_encode(name),
        channel.to_hex(),
        base64_url(psk)
    )
}

/// Parse the query string of an `openmesh://...` URL into decoded key/value pairs.
pub fn parse_url_query(url: &str, scheme_prefix: &str) -> Option<HashMap<String, String>> {
    let rest = url.strip_prefix(scheme_prefix)?;
    let query = rest.split_once('?')?.1;
    let mut out = HashMap::new();
    for pair in query.split('&') {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(url_decode(key), url_decode(value));
    }
    Some(out)
}

fn url_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        match bytes[index] {
            b'%' if index + 2 < bytes.len() => {
                let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
                if let Some(byte) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                    out.push(byte);
                    index += 3;
                    continue;
                }
                out.push(b'%');
                index += 1;
            }
            b'+' => {
                out.push(b' ');
                index += 1;
            }
            byte => {
                out.push(byte);
                index += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).to_string()
}

/// Decode base64 in any of the alphabets the bridge/QR links may use (standard or URL-safe,
/// padded or unpadded). Invite URLs use URL-safe no-pad while the WS API uses standard.
pub fn b64_decode_any(encoded: &str) -> Option<Vec<u8>> {
    use base64::Engine as _;
    let encoded = encoded.trim();
    for engine in [
        base64::engine::general_purpose::URL_SAFE_NO_PAD,
        base64::engine::general_purpose::URL_SAFE,
        base64::engine::general_purpose::STANDARD_NO_PAD,
        base64::engine::general_purpose::STANDARD,
    ] {
        if let Ok(bytes) = engine.decode(encoded) {
            return Some(bytes);
        }
    }
    None
}

/// Parse `openmesh://channel?name=...&psk=...` (id is optional and ignored on join).
pub fn parse_channel_url(url: &str) -> Option<(String, [u8; 32])> {
    let params = parse_url_query(url, "openmesh://channel")?;
    let name = params.get("name")?.trim().to_string();
    if name.is_empty() {
        return None;
    }
    let psk: [u8; 32] = b64_decode_any(params.get("psk")?)?.try_into().ok()?;
    Some((name, psk))
}

/// Parse `openmesh://contact?node_id=...&identity=...&name=...`.
///
/// `node_id` is the canonical parameter (web client and Android app use it); the older `node=`
/// spelling, and `id=`, are accepted for compatibility with existing links.
pub fn parse_contact_url(url: &str) -> Option<(NodeId, Option<String>, PublicIdentity)> {
    let params = parse_url_query(url, "openmesh://contact")?;
    let node_hex = params
        .get("node_id")
        .or_else(|| params.get("node"))
        .or_else(|| params.get("id"))?;
    let node = parse_node_id(node_hex)?;
    let identity = PublicIdentity::from_bytes(&b64_decode_any(params.get("identity")?)?).ok()?;
    if identity.node_id != node {
        return None;
    }
    let name = params
        .get("name")
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .map(|name| name.chars().take(64).collect());
    Some((node, name, identity))
}

fn base64_url(bytes: &[u8]) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn url_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// Small helper used when loading persisted state at startup.
pub fn restore_engine_state(engine: &mut Engine, store: &Store) -> Result<()> {
    for contact in store.list_contacts()? {
        if let Some(ident) = contact.ident() {
            engine.add_contact(ident, contact.name.clone());
        }
    }
    // F18: the engine's peer book is in-memory, but `/api/nodes` is served from the persisted
    // node table. Without seeding it, a restart left every previously announced peer
    // unverifiable (`mesh.known_nodes` 0 while `/api/nodes` listed it): the peer's channel
    // messages were rejected as "unknown signer" until it re-announced or was added as a
    // contact. Seed the book from the stored identities so a peer that announced once stays
    // verifiable across restarts. `seed_peer` keeps `is_contact` false and the stored display
    // name (contacts added just above get the stored name instead of the hex placeholder).
    let mut seeded = 0usize;
    for node in store.list_nodes()? {
        let Some(ident) = identity_from_b64(&node.public_key) else {
            tracing::warn!(
                node = %node.node_id,
                "stored node has no valid public key; not seeding the peer book"
            );
            continue;
        };
        if ident.node_id.to_hex() != node.node_id || !ident.is_self_consistent() {
            tracing::warn!(
                node = %node.node_id,
                "stored node identity does not match its node id; not seeding the peer book"
            );
            continue;
        }
        if engine.seed_peer(ident, Some(node.name.as_str()), node.last_seen_ms) {
            seeded += 1;
        }
    }
    if seeded > 0 {
        tracing::debug!(seeded, "seeded the peer book from persisted nodes");
    }
    for channel in store.list_channels()? {
        if let Some(psk) = channel.psk_bytes() {
            let id = engine.add_channel(&channel.name, &psk);
            if id != channel.channel_id {
                tracing::warn!(
                    expected = %channel.channel_id,
                    derived = %id,
                    name = %channel.name,
                    "stored channel id does not match derived id"
                );
            }
        }
    }
    // Peers deduplicate frames by `(src, seq)` for 30 minutes. A bridge restart that reuses seq 0
    // while the phone app keeps running would have every new frame dropped as a duplicate on the
    // phone (frames arrive at the radio cleanly, so firmware counters look healthy), stalling any
    // in-flight transfer. Restore the persisted sequence floor before originating any frames.
    if let Some(last_seq) = store.get_meta_json::<u32>("last_seq")? {
        engine.set_sequence_floor(last_seq);
        tracing::debug!(last_seq, "restored frame sequence floor");
    }
    Ok(())
}

/// Create or repair the built-in Public Mesh channel record and join it in the engine.
///
/// Idempotent: called on bridge startup after restoring user channels and again after a confirmed
/// data reset. The record is always marked `public: true`; a user-created record with the same
/// derived id (or a stale record from an older build) is repaired. Returns the stored record.
pub fn ensure_public_channel(engine: &mut Engine, store: &Store) -> Result<ChannelRecord> {
    let public = public_channel();
    let existing = store.get_channel(public.id)?;
    let needs_repair = existing.as_ref().is_none_or(|record| {
        record.name != public.name || record.psk != b64(&public.psk) || !record.public
    });
    let record = if needs_repair {
        let record = ChannelRecord {
            channel_id: public.id,
            name: public.name.to_string(),
            psk: b64(&public.psk),
            // Preserve the original creation time if the record existed; otherwise use now.
            created_at_ms: existing.map_or_else(util::now_ms, |record| record.created_at_ms),
            public: true,
        };
        store.put_channel(&record)?;
        record
    } else {
        existing.expect("checked Some when !needs_repair")
    };
    engine.add_channel(public.name, &public.psk);
    Ok(record)
}

/// Aggregated radio link state reported by `status.radio.state`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LinkSummaryState {
    Connected,
    Connecting,
    Reconnecting,
    Disconnected,
    /// No local radio link: simulator, UDP/TCP LAN or backbone transport only.
    Virtual,
}

impl LinkSummaryState {
    /// Stable API string (also used by `hello.radios[].state`).
    fn as_str(self) -> &'static str {
        match self {
            Self::Connected => "connected",
            Self::Connecting => "connecting",
            Self::Reconnecting => "reconnecting",
            Self::Disconnected => "disconnected",
            Self::Virtual => "virtual",
        }
    }

    /// Whether the aggregate should report `connected: true` (virtual transports keep the old
    /// demo/sim behaviour and count as connected).
    fn is_connected(self) -> bool {
        matches!(self, Self::Connected | Self::Virtual)
    }
}

/// Summarise the radio link from the bridge's visible transports: `(state, last_rx_ms, attempts)`.
///
/// Serial (`--serial`) transports drive the state: connected if any is connected, else reconnecting
/// if any is, else connecting, else disconnected. `last_rx_ms` is the newest receive timestamp
/// across those links and `reconnect_attempts` the worst counter. A bridge without a serial link
/// reports `virtual` when it has any other visible transport (sim/UDP/TCP/backbone), preserving the
/// pre-existing demo/sim behaviour, and `disconnected` when it has no transports at all.
fn summarize_radio_link(transports: &[&TransportHandle]) -> (LinkSummaryState, Option<u64>, u32) {
    let serials: Vec<&&TransportHandle> =
        transports.iter().filter(|t| t.kind == "serial").collect();
    if serials.is_empty() {
        let state = if transports.is_empty() {
            LinkSummaryState::Disconnected
        } else {
            LinkSummaryState::Virtual
        };
        return (state, None, 0);
    }
    let states: Vec<RadioState> = serials.iter().map(|t| t.stats.state()).collect();
    let state = if states.contains(&RadioState::Connected) {
        LinkSummaryState::Connected
    } else if states.contains(&RadioState::Reconnecting) {
        LinkSummaryState::Reconnecting
    } else if states.contains(&RadioState::Connecting) {
        LinkSummaryState::Connecting
    } else {
        LinkSummaryState::Disconnected
    };
    let last_rx_ms = serials.iter().filter_map(|t| t.stats.last_rx_ms()).max();
    let reconnect_attempts = serials
        .iter()
        .map(|t| t.stats.reconnect_attempts())
        .max()
        .unwrap_or(0);
    (state, last_rx_ms, reconnect_attempts)
}

/// Build one `hello.radios[]` entry. Serial transports report their live link state; backbone
/// entries keep the existing `backbone_running` flag; virtual transports stay `connected: true`.
fn radio_json_for(
    transport: &TransportHandle,
    profile: &str,
    region: &str,
    backbone_running: bool,
) -> RadioJson {
    let (state, connected) = match transport.kind {
        "serial" => {
            let state = transport.stats.state();
            (state.as_str().to_string(), state == RadioState::Connected)
        }
        "backbone" => (
            if backbone_running {
                "connected".to_string()
            } else {
                "disconnected".to_string()
            },
            backbone_running,
        ),
        _ => ("virtual".to_string(), true),
    };
    RadioJson {
        id: format!("{}", transport.id),
        kind: transport.kind.to_string(),
        label: transport.label.clone(),
        connected,
        state,
        profile: profile.to_string(),
        region: region.to_string(),
    }
}

/// Inputs for building an API snapshot without owning the engine task.
pub struct SnapshotInput<'a> {
    pub engine: &'a Engine,
    pub store: &'a Arc<Store>,
    pub attachments: &'a Arc<AttachmentStore>,
    pub transports: &'a [TransportHandle],
    pub config: &'a RuntimeConfig,
    pub started_at_ms: u64,
    pub last_rssi: Option<i16>,
    pub last_snr: Option<f32>,
    /// Whether backbone mode has been configured (show the backbone "radio" when true).
    pub backbone_configured: bool,
    /// Whether the backbone listener/client is live right now.
    pub backbone_running: bool,
}

/// Build the JSON snapshot served by the API from live engine state.
pub fn build_snapshot(input: SnapshotInput<'_>) -> Snapshot {
    let SnapshotInput {
        engine,
        store,
        attachments,
        transports,
        config,
        started_at_ms,
        last_rssi,
        last_snr,
        backbone_configured,
        backbone_running,
    } = input;
    let store_counts = StoreCountsJson {
        messages: store.message_count().unwrap_or(0),
        contacts: store.contact_count().unwrap_or(0),
        channels: store.channel_count().unwrap_or(0),
    };
    let engine_stats = engine.stats();
    let uptime_ms = util::now_ms().saturating_sub(started_at_ms);
    let uptime_s = uptime_ms / 1000;
    let airtime_pct = if uptime_ms > 0 {
        (engine_stats.airtime_tx_ms as f64 / uptime_ms as f64 * 100.0).min(100.0)
    } else {
        0.0
    };
    let region = config.region();
    let override_json = config.regulatory_override.clone();
    let override_active = override_json.is_active();
    let override_warning = override_json.warning();
    let effective_power = override_json.effective_power_dbm(region);
    let effective_frequency = override_json.effective_frequency_khz(region);
    let effective_duty = override_json.effective_duty_pct(region);
    let legal = LegalRegionJson::for_region(region);
    // Radio link state: real serial link state drives it; demo/sim stays "virtual"/connected.
    let visible_transports: Vec<&TransportHandle> = transports
        .iter()
        .filter(|t| t.kind != "backbone" || backbone_configured)
        .collect();
    let (radio_state, last_rx_ms, reconnect_attempts) = summarize_radio_link(&visible_transports);
    let radio_status = RadioStatusJson {
        connected: radio_state.is_connected(),
        state: radio_state.as_str().to_string(),
        last_rx_ms,
        reconnect_attempts,
        tx_queue: 0,
        airtime_used_pct: round2(airtime_pct),
        rssi: last_rssi,
        snr: last_snr,
        frequency_mhz: effective_frequency as f64 / 1000.0,
        tx_power_dbm: effective_power,
        duty_cycle_pct: effective_duty,
        max_power_dbm: region.max_power_dbm,
        max_bw_khz: region.bw_khz,
    };
    let mesh_status = MeshStatusJson {
        tx_frames: engine_stats.tx_frames,
        rx_frames: engine_stats.rx_frames,
        forwarded: engine_stats.forwarded_frames,
        dropped: engine_stats.dropped_frames,
        known_nodes: engine_stats.known_nodes,
        stored_envelopes: engine_stats.stored_envelopes,
        duty_cycle_pct: round2(airtime_pct),
    };
    let used_bytes = store.db_bytes() + attachments.total_bytes();
    let status = StatusJson {
        uptime_s,
        radio: radio_status,
        mesh: mesh_status,
        storage: StorageStatusJson {
            used_bytes,
            db_path: store.path().display().to_string(),
        },
        regulatory_override_active: override_active,
        regulatory_override_warning: override_warning.clone(),
    };
    let node = NodeSelfJson {
        node_id: engine.node_id().to_hex(),
        name: config.name.clone(),
        class: node_class_str(config.node_class()).to_string(),
        caps: engine.config().caps,
        public_key: Some(crate::json::identity_to_b64(&engine.public_identity())),
    };
    let radios: Vec<RadioJson> = visible_transports
        .iter()
        .map(|t| {
            radio_json_for(
                t,
                config.profile().name,
                config.region().name,
                backbone_running,
            )
        })
        .collect();
    let links: Vec<LinkJson> = visible_transports
        .iter()
        .map(|t| LinkJson {
            link: t.id,
            kind: t.kind.to_string(),
            label: t.label.clone(),
            rssi: t.stats.rssi().or(last_rssi),
            snr: t.stats.snr().or(last_snr),
            tx_frames: t.stats.tx(),
            rx_frames: t.stats.rx(),
        })
        .collect();
    let channels: Vec<ConfigChannelJson> = channels_json(store)
        .map(|c| {
            c.channels
                .into_iter()
                .map(|channel| ConfigChannelJson {
                    channel_id: channel.channel_id,
                    name: channel.name,
                    psk_set: channel.psk_set,
                    public: channel.public,
                })
                .collect()
        })
        .unwrap_or_default();
    let config_json = ConfigJson {
        node: ConfigNodeJson {
            name: config.name.clone(),
            class: node_class_str(config.node_class()).to_string(),
            announce_interval_s: engine.config().announce_interval_ms / 1000,
        },
        radio: ConfigRadioJson {
            profile: config.profile().name.to_string(),
            region: config.region().name.to_string(),
            tx_power_dbm: effective_power,
            frequency_mhz: effective_frequency as f64 / 1000.0,
            interface: config.interface.clone(),
            max_power_dbm: region.max_power_dbm,
            duty_cycle_pct: region.duty_cycle_pct,
            max_bw_khz: region.bw_khz,
        },
        features: ConfigFeaturesJson {
            auto_announce: config.auto_announce,
            store_forward: config.store_forward,
            position_sharing: config.position_sharing,
        },
        channels,
        legal,
        regulatory_override: override_json,
        override_active,
        override_warning,
    };
    // Merge live engine knowledge with persisted node metadata (names, capabilities, last known
    // position). Persisted data fills the gaps that a fresh contact entry (hex name) leaves.
    let mut merged: std::collections::HashMap<String, NodeJson> = engine
        .known_nodes()
        .iter()
        .map(|info| {
            let node = NodeJson::from_core(info);
            (node.node_id.clone(), node)
        })
        .collect();
    if let Ok(stored_nodes) = store.list_nodes() {
        for stored in stored_nodes {
            match merged.get_mut(&stored.node_id) {
                Some(existing) => {
                    if existing.name == existing.node_id && !stored.name.is_empty() {
                        existing.name = stored.name.clone();
                    }
                    if existing.caps.is_empty() {
                        existing.caps = stored.caps.clone();
                    }
                    if existing.class == "client" && stored.class != "client" {
                        existing.class = stored.class.clone();
                    }
                    // A seeded/hinted peer has not announced since startup; keep the persisted
                    // hop count until its next announce refreshes it.
                    if existing.hops == 0 {
                        existing.hops = stored.hops;
                    }
                    if existing.position.is_none() {
                        existing.position = stored.position;
                    }
                    if existing.battery_pct.is_none() {
                        existing.battery_pct = stored.battery_pct;
                    }
                    if existing.rssi.is_none() {
                        existing.rssi = stored.rssi;
                    }
                    if existing.snr.is_none() {
                        existing.snr = stored.snr;
                    }
                    existing.last_seen_ms = existing.last_seen_ms.max(stored.last_seen_ms);
                    existing.is_contact |= stored.is_contact;
                }
                None => {
                    merged.insert(stored.node_id.clone(), stored);
                }
            }
        }
    }
    let mut nodes: Vec<NodeJson> = merged.into_values().collect();
    nodes.sort_by_key(|n| n.last_seen_ms);
    nodes.reverse();
    Snapshot {
        node_id: engine.node_id().to_hex(),
        node,
        radios,
        features: FEATURES.iter().map(|f| f.to_string()).collect(),
        store: store_counts,
        status,
        config: config_json,
        nodes,
        links,
    }
}

#[cfg(test)]
mod radio_state_tests {
    use super::*;
    use crate::transport::make_link_stats;
    use tokio::sync::mpsc;

    fn handle(kind: &'static str, state: RadioState) -> TransportHandle {
        let stats = make_link_stats();
        stats.set_state(state);
        TransportHandle {
            id: 1,
            kind,
            label: format!("{kind} test"),
            tx: mpsc::channel(1).0,
            stats,
        }
    }

    #[test]
    fn duty_aware_pace_matches_region_budget() {
        // MEDIUM_FAST 240 B = 611 ms airtime; batch 2 at EU868 10 % duty = 12 220 ms.
        let eu868 = util::region("EU868").expect("EU868");
        assert_eq!(
            duty_aware_resource_pace_ms(&util::MEDIUM_FAST, eu868, 2),
            12_220
        );
        // SHORT_FAST at 1 % duty: 2 x 194 ms / 0.01 = 38 800 ms.
        assert_eq!(
            duty_aware_resource_pace_ms(
                &util::SHORT_FAST,
                &util::Region {
                    name: "test-1pct",
                    freq_khz: 868_100,
                    max_power_dbm: 14,
                    duty_cycle_pct: Some(1),
                    bw_khz: 125,
                },
                2
            ),
            38_800
        );
        // Fair-use regions (no cap) use 100 % duty.
        let fair_use = util::REGIONS
            .iter()
            .find(|region| region.duty_cycle_pct.is_none())
            .expect("fair-use region");
        assert_eq!(
            duty_aware_resource_pace_ms(&util::MEDIUM_FAST, fair_use, 2),
            u64::from(util::lora_airtime_ms(&util::MEDIUM_FAST, 240)) * 2
        );
    }

    #[test]
    fn serial_link_states_map_to_api_state() {
        let connected = handle("serial", RadioState::Connected);
        assert_eq!(
            summarize_radio_link(&[&connected]),
            (LinkSummaryState::Connected, None, 0)
        );

        let reconnecting = handle("serial", RadioState::Reconnecting);
        reconnecting.stats.note_reconnect();
        reconnecting.stats.note_reconnect();
        let (state, last_rx, attempts) = summarize_radio_link(&[&reconnecting]);
        assert_eq!(state, LinkSummaryState::Reconnecting);
        assert!(!state.is_connected());
        assert_eq!(last_rx, None);
        assert_eq!(attempts, 2);

        let connecting = handle("serial", RadioState::Connecting);
        assert_eq!(
            summarize_radio_link(&[&connecting]).0,
            LinkSummaryState::Connecting
        );

        let stopped = handle("serial", RadioState::Stopped);
        assert_eq!(
            summarize_radio_link(&[&stopped]).0,
            LinkSummaryState::Disconnected
        );
    }

    #[test]
    fn last_rx_ms_comes_from_serial_receives() {
        let serial = handle("serial", RadioState::Connected);
        serial.stats.record_rx(Some(-70), Some(2.0));
        let (state, last_rx, _) = summarize_radio_link(&[&serial]);
        assert_eq!(state, LinkSummaryState::Connected);
        assert!(last_rx.expect("receive timestamp") > 0);
    }

    #[test]
    fn any_connected_serial_wins_aggregation() {
        let reconnecting = handle("serial", RadioState::Reconnecting);
        let connected = handle("serial", RadioState::Connected);
        assert_eq!(
            summarize_radio_link(&[&reconnecting, &connected]).0,
            LinkSummaryState::Connected
        );
    }

    #[test]
    fn no_transports_is_disconnected_and_non_radio_is_virtual() {
        assert_eq!(
            summarize_radio_link(&[]),
            (LinkSummaryState::Disconnected, None, 0)
        );
        let sim = handle("sim", RadioState::Connected);
        assert_eq!(
            summarize_radio_link(&[&sim]),
            (LinkSummaryState::Virtual, None, 0)
        );
        let udp = handle("udp", RadioState::Connected);
        assert_eq!(summarize_radio_link(&[&udp]).0, LinkSummaryState::Virtual);
    }

    #[test]
    fn hello_radios_serial_entry_uses_live_state() {
        let reconnecting = handle("serial", RadioState::Reconnecting);
        reconnecting.stats.note_reconnect();
        let json = radio_json_for(&reconnecting, "MEDIUM_FAST", "EU868", false);
        assert_eq!(json.kind, "serial");
        assert_eq!(json.state, "reconnecting");
        assert!(!json.connected);

        let connected = handle("serial", RadioState::Connected);
        let json = radio_json_for(&connected, "MEDIUM_FAST", "EU868", false);
        assert_eq!(json.state, "connected");
        assert!(json.connected);
    }

    #[test]
    fn hello_radios_virtual_and_backbone_entries() {
        let sim = handle("sim", RadioState::Connected);
        let json = radio_json_for(&sim, "MEDIUM_FAST", "EU868", false);
        assert_eq!(json.state, "virtual");
        assert!(json.connected);

        let backbone = handle("backbone", RadioState::Connected);
        let stopped = radio_json_for(&backbone, "MEDIUM_FAST", "EU868", false);
        assert_eq!(
            (stopped.state.as_str(), stopped.connected),
            ("disconnected", false)
        );
        let running = radio_json_for(&backbone, "MEDIUM_FAST", "EU868", true);
        assert_eq!(
            (running.state.as_str(), running.connected),
            ("connected", true)
        );
    }

    #[test]
    fn status_radio_state_strings_are_the_documented_enum() {
        for (summary, expected) in [
            (LinkSummaryState::Connected, "connected"),
            (LinkSummaryState::Connecting, "connecting"),
            (LinkSummaryState::Reconnecting, "reconnecting"),
            (LinkSummaryState::Disconnected, "disconnected"),
            (LinkSummaryState::Virtual, "virtual"),
        ] {
            assert_eq!(summary.as_str(), expected);
        }
    }
}

#[cfg(test)]
mod contact_url_format_tests {
    use super::*;

    fn identity() -> PublicIdentity {
        openmesh_core::Identity::from_seed(&[7u8; 32]).public()
    }

    #[test]
    fn contact_url_uses_node_id_and_parses_aliases() {
        let ident = identity();
        let url = contact_url(&ident, "PC Bridge");
        assert!(url.starts_with("openmesh://contact?node_id="), "{url}");
        let parsed = parse_contact_url(&url).expect("canonical url parses");
        assert_eq!(parsed.0, ident.node_id);
        assert_eq!(parsed.1.as_deref(), Some("PC Bridge"));

        // Legacy links from earlier bridge versions used `node=`; keep accepting them.
        let legacy = url.replace("node_id=", "node=");
        let parsed = parse_contact_url(&legacy).expect("legacy url parses");
        assert_eq!(parsed.0, ident.node_id);
    }
}

#[cfg(test)]
mod restart_continuity_tests {
    use super::*;
    use openmesh_core::EngineConfig;
    use tempfile::TempDir;

    /// A restarted bridge must restore its frame sequence floor: peers deduplicate by
    /// `(src, seq)` for 30 minutes, so reusing seq numbers after a restart makes a still-running
    /// phone drop every new frame as a duplicate (the bridge-restart media stall).
    #[test]
    fn restore_engine_state_restores_the_sequence_floor() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("restart.redb");
        let seed = [12u8; 32];
        let seq = {
            let store = Store::open(&path).expect("store");
            let mut first = openmesh_core::engine_from_seed(&seed, EngineConfig::client("bridge"));
            let announced = first.announce(0).expect("announce");
            assert!(!announced.outbound.is_empty());
            let seq = first.last_seq();
            assert!(seq > 0);
            store.set_meta_json("last_seq", &seq).expect("persist seq");
            seq
        };

        // Reopen the database: simulates a full bridge process restart.
        let store = Store::open(&path).expect("reopen store");
        let mut restored = openmesh_core::engine_from_seed(&seed, EngineConfig::client("bridge"));
        restore_engine_state(&mut restored, &store).expect("restore");
        assert_eq!(restored.last_seq(), seq);

        let next = restored.announce(120_000).expect("announce");
        assert!(!next.outbound.is_empty());
        assert!(
            next.outbound.iter().all(|out| out.frame.seq > seq),
            "restarted frames must use sequence numbers above the restored floor"
        );
    }
}

#[cfg(test)]
mod identity_seed_tests {
    use super::*;
    use openmesh_core::EngineConfig;
    use tempfile::TempDir;

    /// F18: `restore_engine_state` must seed the engine's peer book from the persisted node
    /// table, so a peer that announced before the restart stays verifiable: no contact, no
    /// re-announce, no identity Probe. The stored display name is kept (not the hex placeholder),
    /// and the seeded identity verifies a channel message from that peer.
    #[test]
    fn restore_engine_state_seeds_the_peer_book_from_persisted_nodes() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("restart.redb");
        let bridge_seed = [13u8; 32];
        let phone_seed = [14u8; 32];
        let psk = [5u8; 32];
        let mut phone = openmesh_core::engine_from_seed(&phone_seed, EngineConfig::client("phone"));
        let channel = phone.add_channel("Public Mesh", &psk);

        // The phone announces once; a bridge instance persists the resulting node row. That
        // bridge instance is then thrown away — the restart is a fresh engine with the same
        // identity seed and the same store, exactly like `Bridge::start`.
        {
            let store = Store::open(&path).expect("store");
            let mut before =
                openmesh_core::engine_from_seed(&bridge_seed, EngineConfig::client("bridge"));
            let announced = phone.announce(1_000).expect("phone announce");
            let mut seen = None;
            for out in announced.outbound {
                let processed = before.on_frame(out.frame, None, 1_000);
                for event in processed.events {
                    if let Event::NodeSeen(info) = event {
                        seen = Some(info);
                    }
                }
            }
            let info = seen.expect("bridge saw the phone announce");
            store
                .put_node(&NodeJson::from_core(&info))
                .expect("persist node row");
        }

        // Restart on the same store. No contact was ever added.
        let store = Store::open(&path).expect("reopen store");
        let mut restored =
            openmesh_core::engine_from_seed(&bridge_seed, EngineConfig::client("bridge"));
        restore_engine_state(&mut restored, &store).expect("restore");
        let info = restored
            .node_info(phone.node_id())
            .expect("persisted peer is seeded into the peer book");
        assert_eq!(info.ident, phone.public_identity());
        assert_eq!(info.name, "phone", "stored display name, not the hex id");
        assert!(!info.is_contact, "seeding is not a contact add");
        assert_eq!(restored.stats().known_nodes, 1);
        assert_eq!(
            store.list_nodes().expect("list nodes").len(),
            1,
            "/api/nodes and mesh.known_nodes now agree"
        );

        // The seeded peer's channel message verifies without a re-announce.
        assert_eq!(restored.add_channel("Public Mesh", &psk), channel);
        let text = "after the bridge restart";
        let sent = phone
            .send_text(Target::Channel(channel), text, 2_000)
            .expect("send channel text");
        let mut accepted = false;
        let mut probes = 0;
        for out in sent.outbound {
            let processed = restored.on_frame(out.frame, None, 2_000);
            probes += processed
                .outbound
                .iter()
                .filter(|out| out.frame.typ == openmesh_core::FrameType::Probe)
                .count();
            accepted |= processed.events.iter().any(|event| {
                matches!(event, Event::GroupMessage(group)
                    if group.message.text.as_deref() == Some(text))
            });
        }
        assert!(accepted, "the seeded peer's channel message must verify");
        assert_eq!(probes, 0, "a seeded peer needs no identity probe");
        assert_eq!(restored.stats().dropped_frames, 0);
    }
}

#[cfg(test)]
mod ack_record_binding_tests {
    use super::*;

    fn stored_direct(peer: NodeId) -> StoredMessage {
        StoredMessage {
            msg_id: 77,
            peer: Some(peer),
            channel_id: None,
            channel_name: None,
            from: NodeId([9; 8]),
            to: peer,
            from_name: None,
            kind: MessageKind::Text,
            text: Some("outgoing".into()),
            sent_at_ms: 1,
            received_at_ms: 1,
            outgoing: true,
            delivered: false,
            read: false,
            cancelled: false,
            reply_to: None,
            thread: None,
            attachment: None,
            position: None,
            signature_valid: true,
            sender_key: None,
            via_store: false,
        }
    }

    #[test]
    fn stored_rows_reject_wrong_peer_incoming_and_cancelled_acks() {
        let expected = NodeId([1; 8]);
        let wrong = NodeId([2; 8]);

        let mut wrong_peer = stored_direct(expected);
        assert_eq!(
            apply_ack_to_record(&mut wrong_peer, wrong, AckKind::Delivered),
            None
        );
        assert!(!wrong_peer.delivered && !wrong_peer.read);

        let mut incoming = stored_direct(expected);
        incoming.outgoing = false;
        assert_eq!(
            apply_ack_to_record(&mut incoming, expected, AckKind::Read),
            None
        );
        assert!(!incoming.delivered && !incoming.read);

        let mut cancelled = stored_direct(expected);
        cancelled.cancelled = true;
        assert_eq!(
            apply_ack_to_record(&mut cancelled, expected, AckKind::Delivered),
            None
        );
        assert_eq!(
            apply_ack_to_record(&mut cancelled, expected, AckKind::Read),
            None
        );
        assert!(!cancelled.delivered && !cancelled.read && cancelled.cancelled);
    }

    #[test]
    fn legitimate_recipient_transitions_delivered_then_read() {
        let recipient = NodeId([3; 8]);
        let mut record = stored_direct(recipient);
        assert_eq!(
            apply_ack_to_record(&mut record, recipient, AckKind::Delivered),
            Some(true)
        );
        assert!(record.delivered && !record.read);
        assert_eq!(
            apply_ack_to_record(&mut record, recipient, AckKind::Read),
            Some(true)
        );
        assert!(record.delivered && record.read && !record.cancelled);
    }

    #[test]
    fn group_rows_accept_resource_acks_but_not_direct_read_receipts() {
        let member = NodeId([4; 8]);
        let channel = NodeId([0x81; 8]);
        let mut record = stored_direct(member);
        record.peer = None;
        record.channel_id = Some(channel);
        record.to = channel;
        record.attachment = Some(StoredAttachment {
            id: "att".into(),
            mime: "application/octet-stream".into(),
            size: 1,
            sha256: "00".repeat(32),
            duration_ms: None,
            name: None,
            progress: 0.0,
        });
        assert_eq!(
            apply_ack_to_record(&mut record, member, AckKind::Read),
            None
        );
        assert_eq!(
            apply_ack_to_record(&mut record, member, AckKind::ResourceComplete),
            Some(true)
        );
        assert!(record.delivered);
        assert_eq!(record.attachment.as_ref().unwrap().progress, 1.0);
    }

    #[test]
    fn non_attachment_channel_rows_are_marked_delivered_by_resource_complete() {
        let member = NodeId([5; 8]);
        let channel = NodeId([0x82; 8]);
        let mut record = stored_direct(member);
        record.peer = None;
        record.channel_id = Some(channel);
        record.to = channel;
        record.attachment = None;
        assert_eq!(
            apply_ack_to_record(&mut record, member, AckKind::ResourceWindow),
            Some(false)
        );
        assert!(!record.delivered);
        assert_eq!(
            apply_ack_to_record(&mut record, member, AckKind::ResourceComplete),
            Some(true)
        );
        assert!(record.delivered);
        // A repeated completion is a no-op rather than another update event.
        assert_eq!(
            apply_ack_to_record(&mut record, member, AckKind::ResourceComplete),
            Some(false)
        );
    }
}

#[cfg(test)]
mod self_relay_filter_tests {
    use super::*;
    use openmesh_core::{BROADCAST, Flags, FrameType};

    fn frame(src: NodeId, dst: NodeId) -> Frame {
        Frame {
            typ: FrameType::Data,
            flags: Flags::empty(),
            ttl: 5,
            src,
            dst,
            seq: 1,
            body: Vec::new(),
        }
    }

    /// `transmit()` drops exactly the relay copies of frames addressed to this node: the phone's
    /// request and window ACKs to the bridge must not be relayed back out (they cost a paced TX
    /// slot and deliver to nobody new), while the bridge's own frames, channel relays and
    /// third-party relays must still go out.
    #[test]
    fn only_relay_copies_addressed_to_this_node_are_dropped() {
        let bridge = NodeId::new([0xAA; 8]);
        let phone = NodeId::new([0xBB; 8]);
        let other = NodeId::new([0xCC; 8]);
        let channel = NodeId::new([0xDD; 8]);

        // Relay copy of the phone's request / ACK addressed to the bridge: dropped.
        assert!(CoreRuntime::is_self_addressed_relay(
            bridge,
            &frame(phone, bridge)
        ));
        // The bridge's own frames (ACKs, announcements, messages) are never dropped.
        assert!(!CoreRuntime::is_self_addressed_relay(
            bridge,
            &frame(bridge, phone)
        ));
        assert!(!CoreRuntime::is_self_addressed_relay(
            bridge,
            &frame(bridge, bridge)
        ));
        // Channel frames (dst = channel id) are still relayed.
        assert!(!CoreRuntime::is_self_addressed_relay(
            bridge,
            &frame(phone, channel)
        ));
        // Frames addressed to a third party are still relayed.
        assert!(!CoreRuntime::is_self_addressed_relay(
            bridge,
            &frame(phone, other)
        ));
        // Broadcast announcements are still relayed.
        assert!(!CoreRuntime::is_self_addressed_relay(
            bridge,
            &frame(phone, BROADCAST)
        ));
    }
}
