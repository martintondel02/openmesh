//! OpenMesh Backbone mode (OBB/1): authenticated TCP relay server + outbound join clients.
//!
//! Normative contract: `docs/architecture/BACKBONE.md`. The manager owns:
//! * the persisted server configuration (`<data-dir>/backbone.json`, mode 0600),
//! * the TCP listener lifecycle (live restart on bind/port/enabled changes),
//! * connected peer sessions and their accounting,
//! * the outbound `join` client with reconnect/backoff,
//! * the JSON shapes used by REST (`/api/backbone*`) and WebSocket (`backbone_status`,
//!   `backbone_peer`),
//! * the onboarding setup payload and its QR code.
//!
//! Frames received from peers are injected into the normal protocol engine exactly like frames
//! from any other transport; engine output is fanned out to peers (except the origin) plus the
//! other local transports by the core runtime.

pub mod client;
pub mod obb2;
pub mod server;
mod signing;
pub mod wire;

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{Mutex, broadcast, mpsc, watch};

use openmesh_core::{LinkId, LinkInfo, NodeId, SendMode, util};

use crate::json::event_json;
use crate::runtime::{ClientCommand, CommandKind, EngineInput, broadcast_event};
use crate::transport::{Inbound, LinkStats, TransportFrame, TransportHandle, make_link_stats};

pub use signing::BackboneSigner;

/// Upper bound on per-remote-IP handshake rate-limit entries (unique source addresses).
///
/// Without a cap, spoofed/rotating source IPs grow this map forever: entries are only pruned when
/// the same IP returns. Once full, addresses that are not already tracked are refused; expired
/// windows are reclaimed first so real peers are not locked out.
const MAX_RATE_LIMIT_ENTRIES: usize = 4096;

/// Bound a single session write so a peer that never reads cannot block the writer forever.
#[cfg(not(test))]
const SESSION_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);
#[cfg(test)]
const SESSION_WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(300);

pub use wire::{
    AuthMode, ConnectionString, ControlMsg, WireError, WireMessage, format_connection_string,
    parse_connection_string, qr_svg,
};

// ---------------------------------------------------------------------------------------------
// Configuration (`BACKBONE.md` §5)
// ---------------------------------------------------------------------------------------------

fn default_bind() -> String {
    "0.0.0.0".to_string()
}
fn default_port() -> u16 {
    9443
}
fn default_auth() -> String {
    "token".to_string()
}
fn default_max_peers() -> usize {
    32
}
fn default_backbone_name() -> String {
    "openmesh-backbone".to_string()
}
fn default_ping_interval() -> u16 {
    30
}
fn default_stats_push() -> u16 {
    30
}
fn default_true() -> bool {
    true
}
fn default_protocol() -> String {
    "v1".to_string()
}

/// OBB wire revision selected for a backbone listener or outbound link.
///
/// `V1` keeps the OBB/1 shared-token handshake byte-identical; `V2` requires the OBB/2 mutual
/// identity handshake (ADR 0016); `Auto` is the migration mode that may use OBB/1 when the peer
/// does not speak OBB/2. The default is and remains `V1` until the owner accepts OBB/2 after
/// external review.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Protocol {
    #[default]
    #[serde(rename = "v1")]
    V1,
    #[serde(rename = "v2")]
    V2,
    #[serde(rename = "auto")]
    Auto,
}

impl Protocol {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::V1 => "v1",
            Self::V2 => "v2",
            Self::Auto => "auto",
        }
    }

    /// Historical `v=` connection-string spelling (`"1"`, `"2"`, `"auto"`). The v1 spelling stays
    /// `v=1` byte-for-byte so existing OBB/1 connection strings are unchanged.
    pub fn as_wire_version(self) -> &'static str {
        match self {
            Self::V1 => "1",
            Self::V2 => "2",
            Self::Auto => "auto",
        }
    }

    /// Parse an operator-supplied protocol value (case-insensitive, trimmed).
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "v1" | "obb/1" | "1" => Some(Self::V1),
            "v2" | "obb/2" | "2" => Some(Self::V2),
            "auto" => Some(Self::Auto),
            _ => None,
        }
    }
}

/// Persisted backbone server configuration. The token is a base64url (no padding) encoding of
/// 32 random bytes; it is never returned by read APIs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct BackboneConfig {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_bind")]
    pub bind: String,
    #[serde(default = "default_port")]
    pub port: u16,
    #[serde(default = "default_auth")]
    pub auth: String,
    #[serde(default)]
    pub token: String,
    #[serde(default = "default_max_peers")]
    pub max_peers: usize,
    /// Hex node ids allowed to complete the handshake; empty means "anyone with the token".
    #[serde(default)]
    pub allowlist: Vec<String>,
    #[serde(default = "default_true")]
    pub store_forward: bool,
    #[serde(default = "default_backbone_name")]
    pub name: String,
    #[serde(default)]
    pub public_host: Option<String>,
    #[serde(default = "default_ping_interval")]
    pub ping_interval_s: u16,
    #[serde(default = "default_stats_push")]
    pub stats_push_s: u16,
    /// OBB wire revision: `"v1"` (default), `"v2"` or `"auto"`. Stored as a string so an operator
    /// typo cannot invalidate the whole file; [`BackboneConfig::clamp`] normalises it to `"v1"`.
    #[serde(default = "default_protocol")]
    pub protocol: String,
}

impl Default for BackboneConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            bind: default_bind(),
            port: default_port(),
            auth: default_auth(),
            token: String::new(),
            max_peers: default_max_peers(),
            allowlist: Vec::new(),
            store_forward: true,
            name: default_backbone_name(),
            public_host: None,
            ping_interval_s: default_ping_interval(),
            stats_push_s: default_stats_push(),
            protocol: default_protocol(),
        }
    }
}

impl BackboneConfig {
    pub fn auth_mode(&self) -> AuthMode {
        if self.auth.eq_ignore_ascii_case("open") {
            AuthMode::Open
        } else {
            AuthMode::Token
        }
    }

    pub fn token_key(&self) -> Option<[u8; 32]> {
        wire::token_key(&self.token).ok()
    }

    pub fn allowlist_ids(&self) -> Vec<NodeId> {
        self.allowlist
            .iter()
            .filter_map(|id| NodeId::from_hex(id).ok())
            .collect()
    }

    /// Selected OBB wire revision. Unknown persisted values fall back to `v1` (the safe default).
    pub fn protocol(&self) -> Protocol {
        Protocol::parse(&self.protocol).unwrap_or_default()
    }

    /// Clamp/normalize user-provided values per `BACKBONE.md` §5.
    fn clamp(&mut self) {
        if self.bind.trim().is_empty() {
            self.bind = default_bind();
        }
        // `port == 0` asks the OS for an ephemeral port (tests/automation); the bound port is
        // reported by the control API. Operator-facing values are u16 already.
        self.max_peers = self.max_peers.clamp(1, 256);
        self.name = clamp_chars(&self.name, 32);
        if self.name.is_empty() {
            self.name = default_backbone_name();
        }
        if let Some(host) = &self.public_host {
            let trimmed = clamp_chars(host, 255);
            self.public_host = (!trimmed.is_empty()).then_some(trimmed);
        }
        if !self.auth.eq_ignore_ascii_case("open") {
            self.auth = "token".to_string();
        } else {
            self.auth = "open".to_string();
        }
        self.ping_interval_s = self.ping_interval_s.clamp(5, 3600);
        self.stats_push_s = self.stats_push_s.clamp(1, 3600);
        self.protocol = self.protocol().as_str().to_string();
        self.allowlist = self
            .allowlist
            .iter()
            .filter_map(|entry| NodeId::from_hex(entry).ok().map(|id| id.to_hex()))
            .collect();
    }

    fn view(&self, running: bool, bound_port: u16, peers: usize, mode: &str) -> Value {
        let port = if bound_port != 0 {
            bound_port
        } else {
            self.port
        };
        json!({
            "enabled": self.enabled,
            "running": running,
            "bind": self.bind,
            "port": port,
            "auth": self.auth,
            "token_set": !self.token.is_empty(),
            "max_peers": self.max_peers,
            "allowlist": self.allowlist,
            "store_forward": self.store_forward,
            "name": self.name,
            "public_host": self.public_host,
            "ping_interval_s": self.ping_interval_s,
            "stats_push_s": self.stats_push_s,
            "protocol": self.protocol(),
            "mode": mode,
            "peers": peers,
        })
    }
}

fn clamp_chars(value: &str, max: usize) -> String {
    value.chars().take(max).collect()
}

// ---------------------------------------------------------------------------------------------
// Multiple outbound links (`<data-dir>/backbone-links.json`, `remote-operations.md` §3)
// ---------------------------------------------------------------------------------------------

fn default_links_version() -> u32 {
    1
}

/// One persisted outbound link. `url` embeds the bearer token, so the control API only ever
/// returns it redacted.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinkConfig {
    pub name: String,
    pub url: String,
    #[serde(default = "default_true")]
    pub enabled: bool,
}

/// `<data-dir>/backbone-links.json` (mode 0600): the outbound link list.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LinksFile {
    #[serde(default = "default_links_version")]
    pub version: u32,
    #[serde(default)]
    pub links: Vec<LinkConfig>,
}

impl Default for LinksFile {
    fn default() -> Self {
        Self {
            version: default_links_version(),
            links: Vec::new(),
        }
    }
}

fn valid_link_name(name: &str) -> bool {
    !name.is_empty()
        && name.chars().count() <= 32
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
}

/// Percent-decode one query key (`%74oken` must still be treated as `token`).
fn decoded_query_key(key: &str) -> String {
    let bytes = key.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = |byte: u8| match byte {
                b'0'..=b'9' => Some(byte - b'0'),
                b'a'..=b'f' => Some(byte - b'a' + 10),
                b'A'..=b'F' => Some(byte - b'A' + 10),
                _ => None,
            };
            if let (Some(high), Some(low)) = (hex(bytes[index + 1]), hex(bytes[index + 2])) {
                out.push(high * 16 + low);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Redact sensitive query values (`token`, and the invite secrets `psk`/`identity`/`seed`) in a
/// connection string or URL. Works regardless of parameter order or an embedded URL prefix
/// (`openmesh://backbone?token=...`), and tolerates percent-encoded key names.
pub fn redact_connection_string(url: &str) -> String {
    fn redact_part(part: &str, out: &mut String) {
        // Keep the URL prefix/scheme and everything before `?` untouched.
        let (prefix, query) = match part.split_once('?') {
            Some((prefix, query)) => (Some(prefix), query),
            None => (None, part),
        };
        if let Some(prefix) = prefix {
            out.push_str(prefix);
            out.push('?');
        }
        let (key, value) = match query.split_once('=') {
            Some((key, value)) => (key, Some(value)),
            None => (query, None),
        };
        let sensitive = matches!(
            decoded_query_key(key).to_ascii_lowercase().as_str(),
            "token" | "psk" | "identity" | "seed"
        );
        if sensitive {
            out.push_str(key);
            out.push_str("=redacted");
        } else {
            out.push_str(query);
            let _ = value;
        }
    }

    let mut out = String::with_capacity(url.len());
    for (index, part) in url.split('&').enumerate() {
        if index > 0 {
            out.push('&');
        }
        redact_part(part, &mut out);
    }
    out
}

/// One link entry as returned by `GET /api/backbone/links` / `backbone_status.links`.
fn link_view(config: &LinkConfig, runtime: Option<&Arc<ClientLink>>) -> Value {
    let connected = runtime.is_some_and(|link| link.is_connected());
    let connected_at_ms = runtime.and_then(|link| link.connected_at_ms());
    json!({
        "name": config.name,
        "mode": "client",
        "enabled": config.enabled,
        "running": runtime.is_some(),
        "connected": connected,
        "connected_at_ms": connected_at_ms,
        "attempts": runtime.map(|link| link.attempts()).unwrap_or(0),
        "last_error": runtime.and_then(|link| link.last_error()),
        "url": redact_connection_string(&config.url),
        "stats": {
            "frames_in": runtime.map(|link| link.frames_in()).unwrap_or(0),
            "frames_out": runtime.map(|link| link.frames_out()).unwrap_or(0),
            "bytes_in": runtime.map(|link| link.bytes_in()).unwrap_or(0),
            "bytes_out": runtime.map(|link| link.bytes_out()).unwrap_or(0),
        },
    })
}

/// CLI / startup overrides applied on top of the persisted configuration.
#[derive(Clone, Debug, Default)]
pub struct ConfigOverrides {
    pub enabled: Option<bool>,
    pub bind: Option<String>,
    pub port: Option<u16>,
    pub auth: Option<String>,
    pub token: Option<String>,
    pub max_peers: Option<usize>,
    pub allowlist: Option<Vec<String>>,
    pub store_forward: Option<bool>,
    pub name: Option<String>,
    pub public_host: Option<String>,
    pub ping_interval_s: Option<u16>,
    /// OBB wire revision override (`"v1"`, `"v2"` or `"auto"`).
    pub protocol: Option<String>,
}

impl ConfigOverrides {
    pub fn is_empty(&self) -> bool {
        self.enabled.is_none()
            && self.bind.is_none()
            && self.port.is_none()
            && self.auth.is_none()
            && self.token.is_none()
            && self.max_peers.is_none()
            && self.allowlist.is_none()
            && self.store_forward.is_none()
            && self.name.is_none()
            && self.public_host.is_none()
            && self.ping_interval_s.is_none()
            && self.protocol.is_none()
    }

    fn apply_to(&self, config: &mut BackboneConfig) {
        if let Some(enabled) = self.enabled {
            config.enabled = enabled;
        }
        if let Some(bind) = &self.bind {
            config.bind = bind.clone();
        }
        if let Some(port) = self.port {
            config.port = port;
        }
        if let Some(auth) = &self.auth {
            config.auth = auth.clone();
        }
        if let Some(token) = &self.token {
            config.token = token.clone();
        }
        if let Some(max_peers) = self.max_peers {
            config.max_peers = max_peers;
        }
        if let Some(allowlist) = &self.allowlist {
            config.allowlist = allowlist.clone();
        }
        if let Some(store_forward) = self.store_forward {
            config.store_forward = store_forward;
        }
        if let Some(name) = &self.name {
            config.name = name.clone();
        }
        if let Some(public_host) = &self.public_host {
            config.public_host = Some(public_host.clone());
        }
        if let Some(ping) = self.ping_interval_s {
            config.ping_interval_s = ping;
        }
        if let Some(protocol) = &self.protocol {
            config.protocol = protocol.clone();
        }
    }
}

/// Startup intent for backbone mode.
#[derive(Clone, Debug, Default)]
pub struct BackboneStartup {
    /// Start a backbone listener for this bridge run (`openmesh-bridge backbone`).
    pub enabled: bool,
    pub overrides: ConfigOverrides,
    /// Bootstrap token from `--token-file` (written to `backbone.json`).
    pub token_from_file: Option<String>,
    /// Outbound join target (`openmesh-bridge join ...`).
    pub join: Option<JoinTarget>,
    /// Explicitly requested backbone run: bind failures are fatal instead of best-effort.
    pub explicit: bool,
}

// ---------------------------------------------------------------------------------------------
// Join target (`openmesh-bridge join`)
// ---------------------------------------------------------------------------------------------

/// Parsed `openmesh://backbone?...` join target, including reconnect policy.
#[derive(Clone, Debug)]
pub struct JoinTarget {
    pub connection: ConnectionString,
    pub token_key: Option<[u8; 32]>,
    pub app: String,
    pub reconnect_min_ms: u64,
    pub reconnect_max_ms: u64,
}

impl JoinTarget {
    /// Parse a connection string into a join target.
    pub fn from_url(url: &str) -> Result<Self, String> {
        let connection = parse_connection_string(url)?;
        let token_key = match &connection.token {
            Some(token) => Some(wire::token_key(token).map_err(|e| e.to_string())?),
            None => None,
        };
        Ok(Self {
            connection,
            token_key,
            app: format!("openmesh-bridge/{}", openmesh_core::CRATE_VERSION),
            reconnect_min_ms: 1_000,
            reconnect_max_ms: 30_000,
        })
    }

    /// Override reconnect policy (used by tests and impatient operators).
    pub fn with_backoff(mut self, min_ms: u64, max_ms: u64) -> Self {
        self.reconnect_min_ms = min_ms.max(10);
        self.reconnect_max_ms = max_ms.max(self.reconnect_min_ms);
        self
    }
}

// ---------------------------------------------------------------------------------------------
// Peers and accounting
// ---------------------------------------------------------------------------------------------

/// Direction of one backbone link.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerDirection {
    Inbound,
    Outbound,
}

impl PeerDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Inbound => "inbound",
            Self::Outbound => "outbound",
        }
    }
}

/// Messages queued to a peer's writer task.
#[derive(Debug)]
pub enum PeerOut {
    /// One complete OMP/1 frame.
    Frame(Vec<u8>),
    /// A control message (ping/pong/stats/close).
    Control(ControlMsg),
    /// Graceful close with a reason.
    Close(String),
}

/// One connected backbone peer (server-side session or outbound join link).
pub struct PeerSession {
    /// Monotonic session id; guards against replacing a peer while an old task exits.
    pub session: u32,
    pub node_id: NodeId,
    pub name: String,
    pub direction: PeerDirection,
    /// Outbound link name this session belongs to (`None` for server-side peers).
    pub link: Option<String>,
    pub remote_addr: String,
    pub connected_at_ms: u64,
    pub auth: String,
    pub app_version: String,
    pub tx: mpsc::Sender<PeerOut>,
    pub frames_in: AtomicU64,
    pub frames_out: AtomicU64,
    pub bytes_in: AtomicU64,
    pub bytes_out: AtomicU64,
    pub last_seen_ms: AtomicU64,
    /// Round-trip time in milliseconds; 0 until a ping/pong completed.
    pub rtt_ms: AtomicU64,
    /// Pings we sent, keyed by nonce, for RTT measurement.
    pending_pings: std::sync::Mutex<HashMap<u32, Instant>>,
}

impl PeerSession {
    fn to_json(&self) -> Value {
        let rtt = self.rtt_ms.load(Ordering::Relaxed);
        json!({
            "node_id": self.node_id.to_hex(),
            "name": self.name,
            "direction": self.direction.as_str(),
            "link": self.link,
            "remote_addr": self.remote_addr,
            "connected_at_ms": self.connected_at_ms,
            "last_seen_ms": self.last_seen_ms.load(Ordering::Relaxed),
            "frames_in": self.frames_in.load(Ordering::Relaxed),
            "frames_out": self.frames_out.load(Ordering::Relaxed),
            "bytes_in": self.bytes_in.load(Ordering::Relaxed),
            "bytes_out": self.bytes_out.load(Ordering::Relaxed),
            "rtt_ms": (rtt > 0).then_some(rtt.min(u16::MAX as u64) as u16),
            "app_version": self.app_version,
            "auth": self.auth,
        })
    }

    fn touch(&self) {
        self.last_seen_ms.store(util::now_ms(), Ordering::Relaxed);
    }

    /// Queue one OMP frame for the peer (drops when a slow peer's queue is full).
    pub fn send_frame(&self, bytes: Vec<u8>) -> bool {
        self.tx.try_send(PeerOut::Frame(bytes)).is_ok()
    }

    /// Queue a control message for the peer.
    pub fn send_control(&self, msg: ControlMsg) {
        let _ = self.tx.try_send(PeerOut::Control(msg));
    }

    /// Ask the session to close gracefully.
    pub fn close(&self, reason: &str) {
        let _ = self.tx.try_send(PeerOut::Close(reason.to_string()));
    }
}

/// Cumulative backbone counters.
#[derive(Debug, Default)]
pub struct Totals {
    pub frames_in: AtomicU64,
    pub frames_out: AtomicU64,
    pub bytes_in: AtomicU64,
    pub bytes_out: AtomicU64,
    pub auth_failures: AtomicU64,
}

impl Totals {
    fn add_rx(&self, bytes: u64, peer: &PeerSession) {
        self.frames_in.fetch_add(1, Ordering::Relaxed);
        self.bytes_in.fetch_add(bytes, Ordering::Relaxed);
        peer.frames_in.fetch_add(1, Ordering::Relaxed);
        peer.bytes_in.fetch_add(bytes, Ordering::Relaxed);
    }

    fn add_tx(&self, bytes: u64, peer: &PeerSession) {
        self.frames_out.fetch_add(1, Ordering::Relaxed);
        self.bytes_out.fetch_add(bytes, Ordering::Relaxed);
        peer.frames_out.fetch_add(1, Ordering::Relaxed);
        peer.bytes_out.fetch_add(bytes, Ordering::Relaxed);
    }
}

/// Live state for one enabled outbound backbone link (one reconnect loop).
pub struct ClientLink {
    pub name: String,
    pub target: JoinTarget,
    pub stop: Arc<AtomicBool>,
    connected: AtomicBool,
    connected_at_ms: AtomicU64,
    attempts: AtomicU64,
    frames_in: AtomicU64,
    frames_out: AtomicU64,
    bytes_in: AtomicU64,
    bytes_out: AtomicU64,
    last_error: std::sync::Mutex<Option<String>>,
}

impl ClientLink {
    fn new(name: String, target: JoinTarget) -> Self {
        Self {
            name,
            target,
            stop: Arc::new(AtomicBool::new(false)),
            connected: AtomicBool::new(false),
            connected_at_ms: AtomicU64::new(0),
            attempts: AtomicU64::new(0),
            frames_in: AtomicU64::new(0),
            frames_out: AtomicU64::new(0),
            bytes_in: AtomicU64::new(0),
            bytes_out: AtomicU64::new(0),
            last_error: std::sync::Mutex::new(None),
        }
    }

    pub fn is_connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub fn connected_at_ms(&self) -> Option<u64> {
        let at = self.connected_at_ms.load(Ordering::Relaxed);
        (at > 0).then_some(at)
    }

    pub fn attempts(&self) -> u64 {
        self.attempts.load(Ordering::Relaxed)
    }

    pub fn frames_in(&self) -> u64 {
        self.frames_in.load(Ordering::Relaxed)
    }

    pub fn frames_out(&self) -> u64 {
        self.frames_out.load(Ordering::Relaxed)
    }

    pub fn bytes_in(&self) -> u64 {
        self.bytes_in.load(Ordering::Relaxed)
    }

    pub fn bytes_out(&self) -> u64 {
        self.bytes_out.load(Ordering::Relaxed)
    }

    pub fn last_error(&self) -> Option<String> {
        self.last_error.lock().ok().and_then(|error| error.clone())
    }

    pub fn note_error(&self, message: impl Into<String>) {
        if let Ok(mut error) = self.last_error.lock() {
            *error = Some(message.into());
        }
    }

    pub fn clear_error(&self) {
        if let Ok(mut error) = self.last_error.lock() {
            *error = None;
        }
    }

    fn begin_attempt(&self) {
        self.attempts.fetch_add(1, Ordering::Relaxed);
    }

    fn mark_connected(&self) {
        self.connected.store(true, Ordering::Relaxed);
        self.connected_at_ms
            .store(util::now_ms(), Ordering::Relaxed);
        self.clear_error();
    }

    fn mark_disconnected(&self) {
        self.connected.store(false, Ordering::Relaxed);
    }

    fn add_tx(&self, bytes: u64) {
        self.frames_out.fetch_add(1, Ordering::Relaxed);
        self.bytes_out.fetch_add(bytes, Ordering::Relaxed);
    }

    fn add_rx(&self, bytes: u64) {
        self.frames_in.fetch_add(1, Ordering::Relaxed);
        self.bytes_in.fetch_add(bytes, Ordering::Relaxed);
    }
}

struct Inner {
    config: BackboneConfig,
    configured: bool,
    server_running: bool,
    bound_port: u16,
    listener_stop: Option<watch::Sender<bool>>,
    /// Persisted outbound links (enabled and disabled), in file order.
    link_configs: Vec<LinkConfig>,
    /// Live reconnect loops for enabled links, keyed by link name.
    links: HashMap<String, Arc<ClientLink>>,
    peers: HashMap<NodeId, Arc<PeerSession>>,
    last_error: Option<String>,
    started_at_ms: Option<u64>,
    session_counter: u32,
    prev_tick: Option<(Instant, u64, u64, u64, u64)>,
    rate: HashMap<IpAddr, VecDeque<Instant>>,
}

impl Inner {
    fn mode(&self) -> &'static str {
        match (self.server_running, !self.links.is_empty()) {
            (true, true) => "server+client",
            (true, false) => "server",
            (false, true) => "client",
            (false, false) => "disabled",
        }
    }

    fn running(&self) -> bool {
        self.server_running || !self.links.is_empty()
    }

    fn link_error(&self) -> Option<String> {
        self.links.values().find_map(|link| link.last_error())
    }
}

// ---------------------------------------------------------------------------------------------
// Manager
// ---------------------------------------------------------------------------------------------

/// Backbone mode manager: owns the listener, peers, outbound client and control-surface data.
pub struct BackboneManager {
    data_dir: PathBuf,
    config_path: PathBuf,
    links_path: PathBuf,
    own_node_id: NodeId,
    /// Narrow OBB/2 signing capability (bridge identity). Never exposes the seed.
    identity: BackboneSigner,
    api_listen: SocketAddr,
    executable: PathBuf,
    serve_web: Option<PathBuf>,
    token_file: Option<PathBuf>,
    events: broadcast::Sender<Arc<str>>,
    commands: mpsc::Sender<EngineInput>,
    shutdown: watch::Receiver<bool>,
    envelopes: Arc<AtomicUsize>,
    totals: Arc<Totals>,
    inner: Mutex<Inner>,
    /// Serializes clone→persist→publish for config/link mutations.
    mutation: tokio::sync::Mutex<()>,
    tasks: std::sync::Mutex<Vec<tokio::task::JoinHandle<()>>>,
    link: AtomicU16,
    link_stats: std::sync::Mutex<Option<Arc<LinkStats>>>,
    pending_handshakes: AtomicUsize,
    running_flag: AtomicBool,
    configured_flag: AtomicBool,
}

impl BackboneManager {
    /// Create the manager for a bridge run. Does not start a listener until [`Self::startup`].
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        data_dir: PathBuf,
        own_node_id: NodeId,
        identity: BackboneSigner,
        api_listen: SocketAddr,
        executable: PathBuf,
        serve_web: Option<PathBuf>,
        token_file: Option<PathBuf>,
        events: broadcast::Sender<Arc<str>>,
        commands: mpsc::Sender<EngineInput>,
        shutdown: watch::Receiver<bool>,
        envelopes: Arc<AtomicUsize>,
    ) -> Arc<Self> {
        debug_assert_eq!(
            identity.node_id(),
            own_node_id,
            "backbone signing identity must match the bridge node id"
        );
        let manager = Arc::new(Self {
            config_path: data_dir.join("backbone.json"),
            links_path: data_dir.join("backbone-links.json"),
            data_dir,
            own_node_id,
            identity,
            api_listen,
            executable,
            serve_web,
            token_file,
            events,
            commands,
            shutdown,
            envelopes,
            totals: Arc::new(Totals::default()),
            inner: Mutex::new(Inner {
                config: BackboneConfig::default(),
                configured: false,
                server_running: false,
                bound_port: 0,
                listener_stop: None,
                link_configs: Vec::new(),
                links: HashMap::new(),
                peers: HashMap::new(),
                last_error: None,
                started_at_ms: None,
                session_counter: 0,
                prev_tick: None,
                rate: HashMap::new(),
            }),
            mutation: tokio::sync::Mutex::new(()),
            tasks: std::sync::Mutex::new(Vec::new()),
            link: AtomicU16::new(0),
            link_stats: std::sync::Mutex::new(None),
            pending_handshakes: AtomicUsize::new(0),
            running_flag: AtomicBool::new(false),
            configured_flag: AtomicBool::new(false),
        });
        let ticker = manager.clone();
        let handle = tokio::spawn(async move { ticker.ticker_loop().await });
        manager.tasks.lock().expect("backbone tasks").push(handle);
        manager
    }

    pub fn own_node_id(&self) -> NodeId {
        self.own_node_id
    }

    /// Narrow signing capability shared with the OBB/2 listener/client. Public and crate-only
    /// operations only; the seed is not reachable through this accessor.
    pub(crate) fn signing_identity(&self) -> &BackboneSigner {
        &self.identity
    }

    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    pub fn config_path(&self) -> &Path {
        &self.config_path
    }

    pub fn links_path(&self) -> &Path {
        &self.links_path
    }

    pub fn is_running(&self) -> bool {
        self.running_flag.load(Ordering::Relaxed)
    }

    pub fn is_configured(&self) -> bool {
        self.configured_flag.load(Ordering::Relaxed)
    }

    fn link_id(&self) -> LinkId {
        self.link.load(Ordering::Relaxed)
    }

    fn link_stats(&self) -> Option<Arc<LinkStats>> {
        self.link_stats.lock().expect("backbone link stats").clone()
    }

    // --- startup / shutdown -------------------------------------------------------------

    /// Load/create the configuration, apply startup intent and start the listener or client.
    pub async fn startup(self: &Arc<Self>, startup: &BackboneStartup) -> Result<(), String> {
        let loaded = self
            .load_config()
            .map_err(|e| format!("reading backbone config: {e}"))?;
        let mut config = loaded.clone().unwrap_or_default();
        let mut configured = loaded.is_some();
        if configured || startup.enabled || !startup.overrides.is_empty() || startup.join.is_some()
        {
            configured = true;
            startup.overrides.apply_to(&mut config);
            if let Some(token) = &startup.token_from_file {
                config.token = token.trim().to_string();
            }
            if startup.enabled || startup.overrides.enabled == Some(true) {
                config.enabled = true;
            }
            if config.token.is_empty() && config.auth_mode() == AuthMode::Token {
                config.token = wire::generate_token();
            }
            config.clamp();
            self.persist_config(&config)?;
        }
        {
            let mut inner = self.inner.lock().await;
            inner.config = config.clone();
            inner.configured = configured;
        }
        self.configured_flag.store(configured, Ordering::Relaxed);
        // Outbound links: a saved backbone-links.json takes precedence; an explicit CLI `join`
        // (the legacy single-link path) is imported/updated as the link named `default`.
        let mut links = self.load_links();
        let mut persist_links = !self.links_path.exists() && !links.links.is_empty();
        if let Some(join) = startup.join.clone() {
            let url = format_connection_string(&join.connection);
            match links.links.iter_mut().find(|link| link.name == "default") {
                Some(link) => {
                    link.url = url;
                    link.enabled = true;
                }
                None => links.links.push(LinkConfig {
                    name: "default".to_string(),
                    url,
                    enabled: true,
                }),
            }
            persist_links = true;
        }
        if persist_links {
            self.persist_links(&links)?;
        }
        let has_links = !links.links.is_empty();
        self.install_links(links).await;
        if has_links {
            // Saved outbound links are a valid client configuration on their own.
            configured = true;
            {
                let mut inner = self.inner.lock().await;
                inner.configured = true;
            }
            self.configured_flag.store(true, Ordering::Relaxed);
        }
        if startup.enabled || (configured && config.enabled) {
            match self.start_server().await {
                Ok(()) => {}
                Err(e) => {
                    if startup.explicit {
                        return Err(e);
                    }
                    tracing::warn!(error = %e, "could not start backbone listener from persisted config");
                }
            }
        }
        if configured {
            self.push_store_forward(config.store_forward).await;
        }
        Ok(())
    }

    /// Stop all backbone tasks (listener, client, sessions, ticker).
    pub async fn shutdown(&self) {
        {
            let mut inner = self.inner.lock().await;
            if let Some(stop) = inner.listener_stop.take() {
                let _ = stop.send(true);
            }
            for link in inner.links.values() {
                link.stop.store(true, Ordering::Relaxed);
            }
            inner.links.clear();
        }
        let handles: Vec<tokio::task::JoinHandle<()>> = self
            .tasks
            .lock()
            .expect("backbone tasks")
            .drain(..)
            .collect();
        for handle in handles {
            handle.abort();
        }
    }

    fn load_config(&self) -> std::io::Result<Option<BackboneConfig>> {
        match std::fs::read_to_string(&self.config_path) {
            Ok(text) => match serde_json::from_str::<BackboneConfig>(&text) {
                Ok(mut config) => {
                    config.clamp();
                    Ok(Some(config))
                }
                Err(e) => {
                    tracing::warn!(path = %self.config_path.display(), error = %e, "ignoring invalid backbone.json");
                    Ok(None)
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    fn persist_config(&self, config: &BackboneConfig) -> Result<(), String> {
        let body =
            serde_json::to_vec_pretty(config).map_err(|e| format!("serializing config: {e}"))?;
        crate::fsutil::write_private_atomic(&self.config_path, &body)
            .map_err(|e| format!("writing {}: {e}", self.config_path.display()))
    }

    // --- engine plumbing ------------------------------------------------------------------

    /// Register the backbone transport with the engine and return its handle.
    pub fn transport_handle(self: &Arc<Self>, link: LinkId) -> TransportHandle {
        self.link.store(link, Ordering::Relaxed);
        let stats = make_link_stats();
        *self.link_stats.lock().expect("backbone link stats") = Some(stats.clone());
        let (tx, mut rx) = mpsc::channel::<TransportFrame>(1024);
        let manager = self.clone();
        let handle = tokio::spawn(async move {
            while let Some(frame) = rx.recv().await {
                manager.dispatch_outbound(link, frame).await;
            }
        });
        self.tasks.lock().expect("backbone tasks").push(handle);
        TransportHandle {
            id: link,
            kind: "backbone",
            label: "Backbone".to_string(),
            tx,
            stats,
        }
    }

    async fn dispatch_outbound(self: &Arc<Self>, link: LinkId, frame: TransportFrame) {
        if frame.link.is_some_and(|preferred| preferred != link) {
            return;
        }
        let (peers, links): (Vec<Arc<PeerSession>>, HashMap<String, Arc<ClientLink>>) = {
            let inner = self.inner.lock().await;
            (inner.peers.values().cloned().collect(), inner.links.clone())
        };
        let direct = match frame.mode {
            SendMode::Direct(node) => peers.iter().find(|p| p.node_id == node).cloned(),
            SendMode::Flood => None,
        };
        let targets: Vec<Arc<PeerSession>> = match direct {
            Some(peer) => vec![peer],
            None => peers,
        };
        let bytes = frame.bytes;
        for peer in targets {
            if frame.exclude == Some(peer.node_id) {
                continue;
            }
            if peer.send_frame(bytes.clone()) {
                self.totals.add_tx(bytes.len() as u64, &peer);
                if let Some(stats) = self.link_stats() {
                    stats.record_tx();
                }
                if let Some(link) = peer.link.as_ref().and_then(|name| links.get(name)) {
                    link.add_tx(bytes.len() as u64);
                }
            } else {
                tracing::debug!(peer = %peer.node_id, "backbone peer queue full, dropping frame");
            }
        }
    }

    async fn forward_to_engine(&self, peer: &Arc<PeerSession>, bytes: Vec<u8>) -> bool {
        self.totals.add_rx(bytes.len() as u64, peer);
        if let Some(stats) = self.link_stats() {
            stats.record_rx(None, None);
        }
        if let Some(name) = peer.link.as_ref() {
            let link = {
                let inner = self.inner.lock().await;
                inner.links.get(name).cloned()
            };
            if let Some(link) = link {
                link.add_rx(bytes.len() as u64);
            }
        }
        let link = self.link_id();
        let inbound = Inbound {
            bytes,
            link: Some(LinkInfo {
                link,
                peer: Some(peer.node_id),
                rssi: None,
                snr: None,
            }),
        };
        self.commands
            .send(EngineInput::Inbound(inbound))
            .await
            .is_ok()
    }

    async fn push_store_forward(&self, enabled: bool) {
        let _ = self
            .commands
            .send(EngineInput::SetStoreForward(enabled))
            .await;
    }

    async fn request_announce(&self) {
        let (reply, _rx) = mpsc::unbounded_channel();
        let cmd = ClientCommand {
            id: None,
            kind: CommandKind::Announce,
        };
        let _ = self
            .commands
            .send(EngineInput::Command { cmd, reply })
            .await;
    }

    // --- peer registry --------------------------------------------------------------------

    async fn next_session_id(&self) -> u32 {
        let mut inner = self.inner.lock().await;
        inner.session_counter = inner.session_counter.wrapping_add(1).max(1);
        inner.session_counter
    }

    async fn peer_count(&self) -> usize {
        self.inner.lock().await.peers.len()
    }

    async fn server_handshake_config(&self) -> ServerHandshakeConfig {
        let inner = self.inner.lock().await;
        ServerHandshakeConfig {
            node_id: self.own_node_id,
            name: inner.config.name.clone(),
            auth: inner.config.auth_mode(),
            token: inner.config.token_key(),
            allowlist: inner.config.allowlist_ids(),
            max_peers: inner.config.max_peers,
            ping_interval_s: inner.config.ping_interval_s,
            protocol: inner.config.protocol(),
        }
    }

    async fn register_peer(&self, peer: Arc<PeerSession>) -> Option<Arc<PeerSession>> {
        let old = {
            let mut inner = self.inner.lock().await;
            inner.peers.insert(peer.node_id, peer.clone())
        };
        if let Some(old) = &old {
            if old.session != peer.session {
                old.close("replaced");
            }
        }
        self.broadcast_peer("joined", &peer);
        self.request_announce().await;
        old.filter(|old| old.session != peer.session)
    }

    async fn unregister_peer(&self, node_id: NodeId, session: u32) {
        let removed = {
            let mut inner = self.inner.lock().await;
            match inner.peers.get(&node_id) {
                Some(existing) if existing.session == session => inner.peers.remove(&node_id),
                _ => None,
            }
        };
        if let Some(peer) = removed {
            self.broadcast_peer("left", &peer);
        }
    }

    async fn set_last_error(&self, error: Option<String>) {
        self.inner.lock().await.last_error = error;
    }

    fn broadcast_peer(&self, action: &str, peer: &PeerSession) {
        broadcast_event(
            &self.events,
            event_json(
                "backbone_peer",
                Some(json!({ "action": action, "peer": peer.to_json() })),
            ),
        );
    }

    // --- listener lifecycle ---------------------------------------------------------------

    async fn start_server(self: &Arc<Self>) -> Result<(), String> {
        {
            let inner = self.inner.lock().await;
            if inner.server_running {
                return Ok(());
            }
        }
        let config = {
            let mut inner = self.inner.lock().await;
            let mut config = inner.config.clone();
            if config.auth_mode() == AuthMode::Token && config.token.is_empty() {
                config.token = wire::generate_token();
                inner.config.token = config.token.clone();
                self.persist_config(&config)?;
            }
            config
        };
        // The listener needs the bridge signing identity for OBB/2. It is shared (Arc) with the
        // engine's copy; a mismatch would mean the listener would prove a different node id.
        if self.identity.node_id() != self.own_node_id {
            return Err(
                "internal error: backbone signing identity does not match the bridge node id"
                    .to_string(),
            );
        }
        let address = format!("{}:{}", config.bind, config.port);
        let listener = tokio::net::TcpListener::bind(&address)
            .await
            .map_err(|e| format!("binding backbone listener {address}: {e}"))?;
        let bound_port = listener
            .local_addr()
            .map(|a| a.port())
            .unwrap_or(config.port);
        let (stop_tx, stop_rx) = watch::channel(false);
        let manager = self.clone();
        let shutdown = self.shutdown.clone();
        let handle = tokio::spawn(async move {
            server::accept_loop(manager, listener, stop_rx, shutdown).await;
        });
        self.tasks.lock().expect("backbone tasks").push(handle);
        {
            let mut inner = self.inner.lock().await;
            inner.server_running = true;
            inner.bound_port = bound_port;
            inner.listener_stop = Some(stop_tx);
            inner.last_error = None;
            inner.started_at_ms.get_or_insert_with(util::now_ms);
        }
        self.running_flag.store(true, Ordering::Relaxed);
        if config.protocol() != Protocol::V1 && config.auth_mode() == AuthMode::Open {
            tracing::warn!(
                protocol = config.protocol().as_str(),
                "OBB/2 refuses tokenless open mode: enable \"auth\": \"token\" or v2 handshakes will be rejected"
            );
        }
        tracing::info!(
            listen = %address,
            port = bound_port,
            protocol = config.protocol().as_str(),
            "backbone listener started"
        );
        self.push_store_forward(config.store_forward).await;
        self.broadcast_status().await;
        Ok(())
    }

    async fn stop_server(&self) {
        let peers: Vec<Arc<PeerSession>> = {
            let mut inner = self.inner.lock().await;
            if let Some(stop) = inner.listener_stop.take() {
                let _ = stop.send(true);
            }
            inner.server_running = false;
            inner.bound_port = 0;
            inner.peers.values().cloned().collect()
        };
        for peer in peers {
            if peer.direction == PeerDirection::Inbound {
                peer.close("server stopping");
            }
        }
        self.refresh_running_flag().await;
        self.broadcast_status().await;
    }

    async fn refresh_running_flag(&self) {
        let running = self.inner.lock().await.running();
        self.running_flag.store(running, Ordering::Relaxed);
    }

    // --- outbound link lifecycle (`remote-operations.md` §3) ------------------------------

    fn load_links(&self) -> LinksFile {
        match std::fs::read_to_string(&self.links_path) {
            Ok(text) => match serde_json::from_str::<LinksFile>(&text) {
                Ok(mut file) => {
                    file.version = default_links_version();
                    let mut links = Vec::with_capacity(file.links.len());
                    for mut link in file.links {
                        if !valid_link_name(&link.name) {
                            tracing::warn!(
                                path = %self.links_path.display(),
                                name = %link.name,
                                "ignoring backbone link with invalid name"
                            );
                            continue;
                        }
                        if let Err(error) = JoinTarget::from_url(&link.url) {
                            tracing::warn!(
                                path = %self.links_path.display(),
                                link = %link.name,
                                error = %error,
                                "ignoring backbone link with invalid URL"
                            );
                            continue;
                        }
                        if links
                            .iter()
                            .any(|existing: &LinkConfig| existing.name == link.name)
                        {
                            tracing::warn!(
                                link = %link.name,
                                "ignoring duplicate backbone link name"
                            );
                            continue;
                        }
                        link.url = link.url.trim().to_string();
                        links.push(link);
                    }
                    file.links = links;
                    file
                }
                Err(error) => {
                    tracing::warn!(
                        path = %self.links_path.display(),
                        error = %error,
                        "ignoring invalid backbone-links.json"
                    );
                    LinksFile::default()
                }
            },
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => LinksFile::default(),
            Err(error) => {
                tracing::warn!(
                    path = %self.links_path.display(),
                    error = %error,
                    "cannot read backbone-links.json"
                );
                LinksFile::default()
            }
        }
    }

    fn persist_links(&self, file: &LinksFile) -> Result<(), String> {
        let body = serde_json::to_vec_pretty(file)
            .map_err(|e| format!("serializing backbone links: {e}"))?;
        crate::fsutil::write_private_atomic(&self.links_path, &body)
            .map_err(|e| format!("writing {}: {e}", self.links_path.display()))
    }

    async fn install_links(self: &Arc<Self>, file: LinksFile) {
        self.stop_links().await;
        {
            let mut inner = self.inner.lock().await;
            inner.link_configs = file.links;
        }
        self.restart_links().await;
    }

    /// Start one reconnect loop per enabled link in the persisted list.
    async fn restart_links(self: &Arc<Self>) {
        let configs = {
            let inner = self.inner.lock().await;
            inner.link_configs.clone()
        };
        for config in configs {
            if !config.enabled {
                continue;
            }
            match JoinTarget::from_url(&config.url) {
                Ok(target) => self.start_link(config.name, target).await,
                Err(error) => tracing::warn!(
                    link = %config.name,
                    error = %error,
                    "cannot start backbone link with invalid URL"
                ),
            }
        }
        self.refresh_running_flag().await;
        self.broadcast_status().await;
    }

    async fn start_link(self: &Arc<Self>, name: String, target: JoinTarget) {
        let link = Arc::new(ClientLink::new(name.clone(), target));
        {
            let mut inner = self.inner.lock().await;
            if let Some(old) = inner.links.insert(name.clone(), link.clone()) {
                old.stop.store(true, Ordering::Relaxed);
                old.mark_disconnected();
            }
            inner.started_at_ms.get_or_insert_with(util::now_ms);
        }
        let manager = self.clone();
        let shutdown = self.shutdown.clone();
        let handle = tokio::spawn(async move {
            client::client_loop(manager, link, shutdown).await;
        });
        self.tasks.lock().expect("backbone tasks").push(handle);
        self.refresh_running_flag().await;
        self.broadcast_status().await;
    }

    async fn stop_link(&self, name: &str) {
        let (link, peers) = {
            let mut inner = self.inner.lock().await;
            let link = inner.links.remove(name);
            let peers: Vec<Arc<PeerSession>> = inner
                .peers
                .values()
                .filter(|peer| peer.link.as_deref() == Some(name))
                .cloned()
                .collect();
            (link, peers)
        };
        if let Some(link) = link {
            link.stop.store(true, Ordering::Relaxed);
            link.mark_disconnected();
            // Closing the session lets `client_loop` observe the stop flag immediately instead of
            // waiting for the backbone to hang up.
            for peer in peers {
                peer.close("link stopped");
            }
            tracing::info!(link = %name, "backbone outbound link stopped");
        }
        self.refresh_running_flag().await;
        self.broadcast_status().await;
    }

    async fn stop_links(&self) {
        let (links, peers) = {
            let mut inner = self.inner.lock().await;
            let links: Vec<Arc<ClientLink>> = inner.links.values().cloned().collect();
            for link in &links {
                link.stop.store(true, Ordering::Relaxed);
                link.mark_disconnected();
            }
            inner.links.clear();
            let peers: Vec<Arc<PeerSession>> = inner
                .peers
                .values()
                .filter(|peer| peer.link.is_some())
                .cloned()
                .collect();
            (links, peers)
        };
        let _ = links;
        for peer in peers {
            peer.close("link stopped");
        }
        self.refresh_running_flag().await;
    }

    /// `GET /api/backbone/links` payload: one entry per persisted link (tokens redacted).
    pub async fn links_view(&self) -> Value {
        let inner = self.inner.lock().await;
        let items: Vec<Value> = inner
            .link_configs
            .iter()
            .map(|config| link_view(config, inner.links.get(&config.name)))
            .collect();
        Value::Array(items)
    }

    async fn links_summary(&self) -> Value {
        self.links_view().await
    }

    /// `PUT /api/backbone/links/{name}` — add/update one outbound link and (re)start its loop.
    pub async fn upsert_link(self: &Arc<Self>, name: &str, body: &Value) -> Result<Value, String> {
        if !valid_link_name(name) {
            return Err(
                "link name must be 1-32 lowercase letters, digits, '-', '_' or '.'".to_string(),
            );
        }
        let Some(object) = body.as_object() else {
            return Err("link config must be a JSON object".to_string());
        };
        let Some(url) = object.get("url").and_then(|value| value.as_str()) else {
            return Err("link url is required".to_string());
        };
        let target = JoinTarget::from_url(url)?;
        let enabled = object
            .get("enabled")
            .and_then(|value| value.as_bool())
            .unwrap_or(true);
        let config = LinkConfig {
            name: name.to_string(),
            url: url.trim().to_string(),
            enabled,
        };
        let _mutation = self.mutation.lock().await;
        let mut configs = {
            let inner = self.inner.lock().await;
            inner.link_configs.clone()
        };
        match configs.iter_mut().find(|existing| existing.name == name) {
            Some(existing) => *existing = config.clone(),
            None => configs.push(config.clone()),
        }
        self.persist_links(&LinksFile {
            version: default_links_version(),
            links: configs.clone(),
        })?;
        {
            let mut inner = self.inner.lock().await;
            inner.link_configs = configs;
            inner.configured = true;
        }
        self.configured_flag.store(true, Ordering::Relaxed);
        self.stop_link(name).await;
        if enabled {
            self.start_link(config.name.clone(), target).await;
        } else {
            self.broadcast_status().await;
        }
        let inner = self.inner.lock().await;
        Ok(link_view(&config, inner.links.get(name)))
    }

    /// `DELETE /api/backbone/links/{name}` — remove a persisted link and stop its loop.
    pub async fn delete_link(self: &Arc<Self>, name: &str) -> Result<bool, String> {
        let _mutation = self.mutation.lock().await;
        let mut configs = {
            let inner = self.inner.lock().await;
            inner.link_configs.clone()
        };
        let before = configs.len();
        configs.retain(|link| link.name != name);
        if configs.len() == before {
            return Ok(false);
        }
        self.persist_links(&LinksFile {
            version: default_links_version(),
            links: configs.clone(),
        })?;
        {
            let mut inner = self.inner.lock().await;
            inner.link_configs = configs;
        }
        self.stop_link(name).await;
        Ok(true)
    }

    /// Called when one link's reconnect loop exits (stop flag or shutdown).
    pub(crate) async fn on_link_loop_exit(&self, link: &Arc<ClientLink>) {
        link.mark_disconnected();
        {
            let mut inner = self.inner.lock().await;
            if inner
                .links
                .get(&link.name)
                .is_some_and(|current| Arc::ptr_eq(current, link))
            {
                inner.links.remove(&link.name);
            }
        }
        self.refresh_running_flag().await;
        self.broadcast_status().await;
    }

    // --- status / control surface ---------------------------------------------------------

    /// Compute the live `backbone_status` payload (`WEBSOCKET-API.md` §8).
    async fn status_value(&self) -> Value {
        let (
            running,
            server_running,
            peers,
            uptime_s,
            frames_in,
            frames_out,
            bytes_in,
            bytes_out,
            auth_failures,
            last_error,
            throughput_in,
            throughput_out,
        ) = {
            let inner = self.inner.lock().await;
            let now = Instant::now();
            let frames_in = self.totals.frames_in.load(Ordering::Relaxed);
            let frames_out = self.totals.frames_out.load(Ordering::Relaxed);
            let bytes_in = self.totals.bytes_in.load(Ordering::Relaxed);
            let bytes_out = self.totals.bytes_out.load(Ordering::Relaxed);
            let (tin, tout) = match inner.prev_tick {
                Some((at, pf_in, pf_out, pb_in, pb_out)) => {
                    let elapsed = now.duration_since(at).as_secs_f64().max(0.001);
                    let _ = (pb_in, pb_out);
                    (
                        ((frames_in.saturating_sub(pf_in) as f64 * 8.0) / elapsed) as u64,
                        ((frames_out.saturating_sub(pf_out) as f64 * 8.0) / elapsed) as u64,
                    )
                }
                None => (0, 0),
            };
            let _ = (frames_in, frames_out, bytes_in, bytes_out);
            let uptime_s = inner
                .started_at_ms
                .map(|start| util::now_ms().saturating_sub(start) / 1000)
                .unwrap_or(0);
            (
                inner.running(),
                inner.server_running,
                inner.peers.len(),
                uptime_s,
                frames_in,
                frames_out,
                bytes_in,
                bytes_out,
                self.totals.auth_failures.load(Ordering::Relaxed),
                inner.last_error.clone().or_else(|| inner.link_error()),
                tin,
                tout,
            )
        };
        let _ = server_running;
        let links = self.links_summary().await;
        json!({
            "running": running,
            "peers": peers,
            "uptime_s": uptime_s,
            "frames_in": frames_in,
            "frames_out": frames_out,
            "bytes_in": bytes_in,
            "bytes_out": bytes_out,
            "throughput_in_bps": throughput_in,
            "throughput_out_bps": throughput_out,
            "store_forward_envelopes": self.envelopes.load(Ordering::Relaxed),
            "auth_failures": auth_failures,
            "last_error": last_error,
            "links": links,
        })
    }

    async fn broadcast_status(&self) {
        let status = self.status_value().await;
        broadcast_event(&self.events, event_json("backbone_status", Some(status)));
    }

    async fn ticker_loop(self: Arc<Self>) {
        let mut shutdown = self.shutdown.clone();
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(2));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                _ = shutdown.changed() => break,
                _ = ticker.tick() => {
                    let active = {
                        let mut inner = self.inner.lock().await;
                        if !inner.running() {
                            continue;
                        }
                        let frames_in = self.totals.frames_in.load(Ordering::Relaxed);
                        let frames_out = self.totals.frames_out.load(Ordering::Relaxed);
                        let bytes_in = self.totals.bytes_in.load(Ordering::Relaxed);
                        let bytes_out = self.totals.bytes_out.load(Ordering::Relaxed);
                        let (tin, tout) = if let Some((at, pf_in, pf_out, pb_in, pb_out)) = inner.prev_tick {
                            let elapsed = at.elapsed().as_secs_f64().max(0.001);
                            let _ = (pb_in, pb_out);
                            (((frames_in.saturating_sub(pf_in)) as f64 * 8.0 / elapsed) as u64,
                             ((frames_out.saturating_sub(pf_out)) as f64 * 8.0 / elapsed) as u64)
                        } else { (0, 0) };
                        inner.prev_tick = Some((Instant::now(), frames_in, frames_out, bytes_in, bytes_out));
                        let _ = (tin, tout);
                        true
                    };
                    if active {
                        self.broadcast_status().await;
                    }
                }
            }
        }
        tracing::debug!("backbone manager stopped");
    }

    /// `GET /api/backbone` payload.
    pub async fn describe(&self) -> Value {
        let configured = self.is_configured();
        if !configured {
            return json!({ "enabled": false });
        }
        let (config, running, bound_port, peers, mode) = {
            let inner = self.inner.lock().await;
            (
                inner.config.clone(),
                inner.running(),
                inner.bound_port,
                inner.peers.len(),
                inner.mode(),
            )
        };
        let uptime_s = self
            .inner
            .lock()
            .await
            .started_at_ms
            .map(|start| util::now_ms().saturating_sub(start) / 1000)
            .unwrap_or(0);
        let mut view = config.view(running, bound_port, peers, mode);
        if let Some(object) = view.as_object_mut() {
            object.insert(
                "totals".into(),
                json!({
                    "frames_in": self.totals.frames_in.load(Ordering::Relaxed),
                    "frames_out": self.totals.frames_out.load(Ordering::Relaxed),
                    "bytes_in": self.totals.bytes_in.load(Ordering::Relaxed),
                    "bytes_out": self.totals.bytes_out.load(Ordering::Relaxed),
                    "auth_failures": self.totals.auth_failures.load(Ordering::Relaxed),
                    "uptime_s": uptime_s,
                    "peers": peers,
                }),
            );
            object.insert("links".into(), self.links_summary().await);
        }
        view
    }

    /// Live `backbone_status` payload (also used by the `get_backbone` WS command).
    pub async fn status_view(&self) -> Value {
        self.status_value().await
    }

    /// `GET /api/backbone/peers` payload.
    pub async fn peers_view(&self) -> Value {
        if !self.is_configured() {
            return json!({ "enabled": false, "peers": [] });
        }
        let peers: Vec<Value> = {
            let inner = self.inner.lock().await;
            let mut peers: Vec<Arc<PeerSession>> = inner.peers.values().cloned().collect();
            peers.sort_by_key(|peer| peer.connected_at_ms);
            peers.iter().map(|peer| peer.to_json()).collect()
        };
        Value::Array(peers)
    }

    /// `POST /api/backbone/config`: partial update; returns `(config view, restarted)`.
    pub async fn update_config(self: &Arc<Self>, patch: &Value) -> Result<(Value, bool), String> {
        let Some(object) = patch.as_object() else {
            return Err("config must be a JSON object".to_string());
        };
        if !self.is_configured()
            && object.get("enabled").and_then(|v| v.as_bool()) != Some(true)
            && object.get("join_url").is_none()
        {
            return Err(
                "backbone mode is not configured; set {\"enabled\": true} to enable it".to_string(),
            );
        }
        let mut join_request: Option<String> = None;
        let mut disconnect_request: Option<String> = None;
        let (mut config, was_running, old_bind, old_port) = {
            let mut inner = self.inner.lock().await;
            inner.configured = true;
            (
                inner.config.clone(),
                inner.server_running,
                inner.config.bind.clone(),
                inner.config.port,
            )
        };
        let mut changed_store_forward = false;
        if let Some(value) = object.get("enabled").and_then(|v| v.as_bool()) {
            config.enabled = value;
        }
        if let Some(value) = object.get("bind").and_then(|v| v.as_str()) {
            config.bind = value.to_string();
        }
        if let Some(value) = object.get("port").and_then(|v| v.as_u64()) {
            config.port = u16::try_from(value).map_err(|_| "port out of range".to_string())?;
        }
        if let Some(value) = object.get("auth").and_then(|v| v.as_str()) {
            if !value.eq_ignore_ascii_case("token") && !value.eq_ignore_ascii_case("open") {
                return Err("auth must be \"token\" or \"open\"".to_string());
            }
            config.auth = value.to_string();
        }
        if let Some(value) = object.get("max_peers").and_then(|v| v.as_u64()) {
            config.max_peers =
                usize::try_from(value).map_err(|_| "max_peers out of range".to_string())?;
        }
        if let Some(value) = object.get("allowlist").and_then(|v| v.as_array()) {
            let mut allowlist = Vec::new();
            for entry in value {
                let Some(text) = entry.as_str() else {
                    return Err("allowlist entries must be node id strings".to_string());
                };
                let node = NodeId::from_hex(text)
                    .map_err(|_| format!("invalid allowlist node id {text:?}"))?;
                allowlist.push(node.to_hex());
            }
            config.allowlist = allowlist;
        }
        if let Some(value) = object.get("store_forward").and_then(|v| v.as_bool()) {
            changed_store_forward = value != config.store_forward;
            config.store_forward = value;
        }
        if let Some(value) = object.get("name").and_then(|v| v.as_str()) {
            config.name = value.to_string();
        }
        if let Some(value) = object.get("public_host") {
            config.public_host = value.as_str().map(|v| v.to_string());
        }
        if let Some(value) = object.get("ping_interval_s").and_then(|v| v.as_u64()) {
            config.ping_interval_s =
                u16::try_from(value).map_err(|_| "ping_interval_s out of range".to_string())?;
        }
        if let Some(value) = object.get("stats_push_s").and_then(|v| v.as_u64()) {
            config.stats_push_s =
                u16::try_from(value).map_err(|_| "stats_push_s out of range".to_string())?;
        }
        if let Some(value) = object.get("protocol").and_then(|v| v.as_str()) {
            if Protocol::parse(value).is_none() {
                return Err("protocol must be \"v1\", \"v2\" or \"auto\"".to_string());
            }
            config.protocol = value.trim().to_ascii_lowercase();
        }
        if let Some(value) = object.get("join_url").and_then(|v| v.as_str()) {
            join_request = Some(value.to_string());
        }
        if let Some(value) = object.get("disconnect").and_then(|v| v.as_str()) {
            disconnect_request = Some(value.to_string());
        }
        config.clamp();
        if config.auth_mode() == AuthMode::Token && config.token.is_empty() {
            config.token = wire::generate_token();
        }
        self.persist_config(&config)?;
        {
            let mut inner = self.inner.lock().await;
            inner.config = config.clone();
            inner.configured = true;
        }
        self.configured_flag.store(true, Ordering::Relaxed);

        let listener_changed = config.bind != old_bind || config.port != old_port;
        let mut restarted = false;
        if was_running && (!config.enabled || listener_changed) {
            self.stop_server().await;
            restarted = true;
        }
        if config.enabled {
            let server_running = {
                let inner = self.inner.lock().await;
                inner.server_running
            };
            if !server_running {
                self.start_server().await?;
                restarted = true;
            }
        }
        if changed_store_forward {
            self.push_store_forward(config.store_forward).await;
        }
        if let Some(url) = join_request {
            // Legacy single-link API: manage the link named `default`.
            self.upsert_link("default", &json!({ "url": url, "enabled": true }))
                .await?;
            restarted = true;
        }
        if let Some(node) = disconnect_request {
            if let Ok(node) = NodeId::from_hex(&node) {
                self.kick(node).await;
            }
        }
        self.broadcast_status().await;
        let view = self.describe().await;
        Ok((view, restarted))
    }

    /// `POST /api/backbone/token/rotate`: returns the new token once.
    pub async fn rotate_token(&self) -> Result<Option<String>, String> {
        self.rotate_token_with(false).await
    }

    /// Rotate the token; with `kick_peers`, disconnect every established peer after the rotation
    /// succeeds. Existing handshakes are authenticated already, so a rotation alone does not drop
    /// them (`BACKBONE.md` §7); kicking is the explicit way to evict them.
    pub async fn rotate_token_with(&self, kick_peers: bool) -> Result<Option<String>, String> {
        let _mutation = self.mutation.lock().await;
        if !self.is_configured() {
            return Ok(None);
        }
        let token = wire::generate_token();
        // Persist first, publish second: if the write fails the old token must stay valid in
        // memory instead of locking the operator out against an unchanged file.
        let mut config = {
            let inner = self.inner.lock().await;
            inner.config.clone()
        };
        config.token = token.clone();
        self.persist_config(&config)?;
        {
            let mut inner = self.inner.lock().await;
            inner.config.token = token.clone();
        }
        tracing::info!("backbone token rotated (old token invalid for new handshakes)");
        if kick_peers {
            // Collect the ids under the lock, then kick outside it: `kick` takes the lock itself
            // and may await on the outbound link shutdown.
            let node_ids: Vec<NodeId> = {
                let inner = self.inner.lock().await;
                inner.peers.keys().copied().collect()
            };
            let mut kicked = 0usize;
            for node_id in node_ids {
                if self.kick(node_id).await == Some(true) {
                    kicked += 1;
                }
            }
            tracing::info!(
                kicked,
                "backbone token rotated: disconnected established peers"
            );
        }
        Ok(Some(token))
    }

    /// Disconnect one peer (`DELETE /api/backbone/peers/:node_id`).
    pub async fn kick(&self, node_id: NodeId) -> Option<bool> {
        if !self.is_configured() {
            return None;
        }
        let peer = {
            let mut inner = self.inner.lock().await;
            inner.peers.remove(&node_id)
        };
        let Some(peer) = peer else {
            return Some(false);
        };
        if peer.direction == PeerDirection::Outbound {
            if let Some(name) = peer.link.clone() {
                self.stop_link(&name).await;
            }
        }
        peer.close("kicked");
        self.broadcast_peer("left", &peer);
        self.refresh_running_flag().await;
        Some(true)
    }

    /// Record a non-auth handshake failure (protocol/IO) for the panel.
    pub(crate) async fn note_handshake_error(&self, remote: SocketAddr, message: &str) {
        self.set_last_error(Some(format!("handshake from {remote} failed: {message}")))
            .await;
    }

    /// A clone of the bridge shutdown receiver for session tasks.
    pub(crate) fn shutdown_receiver(&self) -> watch::Receiver<bool> {
        self.shutdown.clone()
    }

    /// `GET /api/backbone/setup` payload (`BACKBONE.md` §8).
    pub async fn setup(&self) -> Value {
        if !self.is_configured() {
            return json!({ "enabled": false });
        }
        let (config, bound_port) = {
            let inner = self.inner.lock().await;
            (inner.config.clone(), inner.bound_port)
        };
        let port = if bound_port != 0 {
            bound_port
        } else {
            config.port
        };
        let host = config
            .public_host
            .clone()
            .or_else(detect_local_host)
            .unwrap_or_else(|| "127.0.0.1".to_string());
        let connection = ConnectionString {
            host: host.clone(),
            port,
            token: (config.auth_mode() == AuthMode::Token && !config.token.is_empty())
                .then(|| config.token.clone()),
            node: Some(self.own_node_id),
            name: Some(config.name.clone()),
            protocol: config.protocol(),
        };
        let connection_string = format_connection_string(&connection);
        let listen = format!("{}:{}", config.bind, port);
        let firewall_add = format!("sudo firewall-cmd --add-port={port}/tcp --permanent");
        let firewall_reload = "sudo firewall-cmd --reload".to_string();
        let systemd_unit = systemd_unit(
            true,
            &self.executable,
            &self.data_dir,
            self.api_listen,
            port,
            self.serve_web.as_deref(),
            self.token_file.as_deref(),
            false,
        );
        json!({
            "enabled": true,
            "listen": listen,
            "public_host": host,
            "connection_string": connection_string,
            "token_set": !config.token.is_empty(),
            "auth": config.auth,
            "protocol": config.protocol(),
            "steps": [
                {
                    "title": "Install OpenMesh",
                    "commands": ["curl -fsSL https://github.com/martintondel02/openmesh/releases/latest/download/install.sh | sh"],
                    "note": "Installs the openmesh-bridge daemon and the web panel bundle."
                },
                {
                    "title": "Start the backbone",
                    "commands": [format!("openmesh-bridge backbone --port {port} --data-dir {}", self.data_dir.display())],
                    "note": "First run generates the token and prints this same setup guide."
                },
                {
                    "title": "Open the firewall",
                    "commands": [firewall_add.clone(), firewall_reload.clone()],
                    "note": "Only the backbone TCP port (OBB/1, or OBB/2 when enabled) needs to be reachable from the internet."
                },
                crate::setup::exposure_step(port),
                {
                    "title": "Keep it running",
                    "commands": ["openmesh-bridge install-service --backbone"],
                    "note": "Installs a hardened systemd user service that survives reboots."
                },
                {
                    "title": "Connect a gateway",
                    "commands": [format!("openmesh-bridge join '{connection_string}'")],
                    "note": "Run this on any bridge that should link its local mesh to the backbone."
                }
            ],
            "exposure": crate::setup::exposure_payload(port),
            "systemd_unit": systemd_unit,
            "firewall": {
                "firewalld": [firewall_add, firewall_reload],
                "ufw": [format!("sudo ufw allow {port}/tcp"), "sudo ufw reload".to_string()]
            },
            "notes": [
                "OpenMesh payloads are end-to-end encrypted; the backbone relays ciphertext only.",
                "The token in the connection string is a bearer secret: share it over a trusted channel and rotate it if leaked.",
                "For hostile networks terminate TLS in front of the backbone port or use WireGuard/Tailscale."
            ],
            "panel_url": format!("http://{}/backbone", self.api_listen),
        })
    }

    /// `GET /api/backbone/qr.svg`.
    pub async fn setup_qr_svg(&self) -> Result<Option<String>, String> {
        if !self.is_configured() {
            return Ok(None);
        }
        let setup = self.setup().await;
        let Some(connection) = setup.get("connection_string").and_then(|v| v.as_str()) else {
            return Err("connection string is not available".to_string());
        };
        qr_svg(connection).map(Some)
    }
}

fn detect_local_host() -> Option<String> {
    let socket = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    socket.connect("8.8.8.8:80").ok()?;
    let addr = socket.local_addr().ok()?;
    Some(addr.ip().to_string())
}

/// Server-side handshake parameters resolved from the live configuration.
pub(crate) struct ServerHandshakeConfig {
    pub node_id: NodeId,
    pub name: String,
    pub auth: AuthMode,
    pub token: Option<[u8; 32]>,
    pub allowlist: Vec<NodeId>,
    pub max_peers: usize,
    pub ping_interval_s: u16,
    /// Selected OBB wire revision policy for this listener (§3b.1).
    pub protocol: Protocol,
}

impl BackboneManager {
    /// Resolve the parameters for a new inbound handshake.
    pub(crate) async fn handshake_config(&self) -> ServerHandshakeConfig {
        self.server_handshake_config().await
    }

    /// Increment the pending-handshake counter; returns `None` when over the concurrency limit.
    pub(crate) fn begin_handshake(self: &Arc<Self>) -> Option<PendingHandshakeGuard> {
        if self.pending_handshakes.load(Ordering::Relaxed) >= 30 {
            return None;
        }
        self.pending_handshakes.fetch_add(1, Ordering::Relaxed);
        Some(PendingHandshakeGuard {
            manager: self.clone(),
        })
    }

    /// Per-remote-IP handshake rate limit (`BACKBONE.md` §3: 10/minute).
    pub(crate) async fn allow_handshake_from(&self, ip: IpAddr) -> bool {
        let mut inner = self.inner.lock().await;
        let now = Instant::now();
        let window = std::time::Duration::from_secs(60);
        if !inner.rate.contains_key(&ip) && inner.rate.len() >= MAX_RATE_LIMIT_ENTRIES {
            // Reclaim windows whose timestamps have all expired before refusing the new address.
            inner.rate.retain(|_, queue| {
                while queue
                    .front()
                    .is_some_and(|at| now.duration_since(*at) > window)
                {
                    queue.pop_front();
                }
                !queue.is_empty()
            });
            if inner.rate.len() >= MAX_RATE_LIMIT_ENTRIES {
                return false;
            }
        }
        let entry = inner.rate.entry(ip).or_default();
        while entry
            .front()
            .is_some_and(|at| now.duration_since(*at) > window)
        {
            entry.pop_front();
        }
        if entry.len() >= 10 {
            return false;
        }
        entry.push_back(now);
        true
    }

    /// Count an auth failure and remember a token-free error string.
    pub(crate) async fn note_auth_failure(&self, remote: SocketAddr, reason: &str) {
        self.totals.auth_failures.fetch_add(1, Ordering::Relaxed);
        self.set_last_error(Some(format!("handshake from {remote} rejected: {reason}")))
            .await;
    }

    pub(crate) async fn peer_total(&self) -> usize {
        self.peer_count().await
    }

    pub(crate) async fn new_session_id(&self) -> u32 {
        self.next_session_id().await
    }

    /// Build a peer session record for a freshly authenticated link.
    #[allow(clippy::too_many_arguments)]
    pub(crate) async fn make_peer(
        &self,
        node_id: NodeId,
        name: String,
        direction: PeerDirection,
        link: Option<String>,
        remote_addr: String,
        auth: String,
        app_version: String,
    ) -> (Arc<PeerSession>, mpsc::Receiver<PeerOut>) {
        let session = self.next_session_id().await;
        let (tx, rx) = mpsc::channel(256);
        let peer = Arc::new(PeerSession {
            session,
            node_id,
            name,
            direction,
            link,
            remote_addr,
            connected_at_ms: util::now_ms(),
            auth,
            app_version,
            tx,
            frames_in: AtomicU64::new(0),
            frames_out: AtomicU64::new(0),
            bytes_in: AtomicU64::new(0),
            bytes_out: AtomicU64::new(0),
            last_seen_ms: AtomicU64::new(util::now_ms()),
            rtt_ms: AtomicU64::new(0),
            pending_pings: std::sync::Mutex::new(HashMap::new()),
        });
        (peer, rx)
    }

    pub(crate) async fn publish_peer(&self, peer: Arc<PeerSession>) {
        let _ = self.register_peer(peer).await;
    }

    pub(crate) async fn remove_peer(&self, node_id: NodeId, session: u32) {
        self.unregister_peer(node_id, session).await;
    }

    pub(crate) async fn inject_frame(&self, peer: &Arc<PeerSession>, bytes: Vec<u8>) -> bool {
        self.forward_to_engine(peer, bytes).await
    }
}

/// RAII guard for the pending-handshake budget.
pub(crate) struct PendingHandshakeGuard {
    manager: Arc<BackboneManager>,
}

impl Drop for PendingHandshakeGuard {
    fn drop(&mut self) {
        self.manager
            .pending_handshakes
            .fetch_sub(1, Ordering::Relaxed);
    }
}

// ---------------------------------------------------------------------------------------------
// Sessions (shared by the server listener and the outbound join client)
// ---------------------------------------------------------------------------------------------

/// Reader half of a live backbone session: plain OBB/1 framing or OBB/2 sealed records.
///
/// The enum is the only place the session loop learns the wire revision. OBB/1 arms call the
/// unchanged [`wire`] functions, so a `protocol: "v1"` session writes and reads exactly the bytes
/// it did before OBB/2 existed.
pub(crate) enum SessionReader {
    V1(OwnedReadHalf),
    V2(obb2::SealedReader<OwnedReadHalf>),
}

impl SessionReader {
    async fn recv(&mut self) -> Result<Option<WireMessage>, String> {
        match self {
            Self::V1(reader) => wire::read_message(reader).await.map_err(|e| e.to_string()),
            Self::V2(reader) => reader.recv().await.map_err(|e| e.to_string()),
        }
    }
}

/// Writer half of a live backbone session (see [`SessionReader`]).
pub(crate) enum SessionWriter {
    V1(OwnedWriteHalf),
    V2(obb2::SealedWriter<OwnedWriteHalf>),
}

impl SessionWriter {
    async fn write_frame(&mut self, bytes: &[u8]) -> Result<(), String> {
        match self {
            Self::V1(writer) => wire::write_frame(writer, bytes)
                .await
                .map_err(|e| e.to_string()),
            Self::V2(writer) => writer.send_frame(bytes).await.map_err(|e| e.to_string()),
        }
    }

    async fn write_control(&mut self, message: &ControlMsg) -> Result<(), String> {
        match self {
            Self::V1(writer) => wire::write_control(writer, message)
                .await
                .map_err(|e| e.to_string()),
            Self::V2(writer) => writer
                .send_control(message)
                .await
                .map_err(|e| e.to_string()),
        }
    }

    async fn shutdown(&mut self) {
        match self {
            Self::V1(writer) => {
                let _ = writer.shutdown().await;
            }
            Self::V2(writer) => {
                let _ = writer.shutdown().await;
            }
        }
    }
}

/// Run the post-handshake read/write loop for one peer until it closes.
pub(crate) async fn run_session(
    manager: Arc<BackboneManager>,
    peer: Arc<PeerSession>,
    reader: SessionReader,
    mut writer: SessionWriter,
    outbound_rx: mpsc::Receiver<PeerOut>,
    ping_interval_s: u16,
    mut shutdown: watch::Receiver<bool>,
) {
    let last_seen = Arc::new(AtomicU64::new(util::now_ms()));
    // One explicit stop signal breaks both halves (idle timeout, teardown, shutdown) instead of
    // relying on the peer to answer a Close control message.
    let (stop_tx, mut stop_rx) = watch::channel(false);
    let writer_stop = stop_tx.subscribe();
    let writer_stop_tx = stop_tx.clone();
    let writer = tokio::spawn(async move {
        let mut outbound_rx = outbound_rx;
        let mut writer_stop = writer_stop;
        loop {
            let message = tokio::select! {
                _ = writer_stop.changed() => break,
                message = outbound_rx.recv() => match message {
                    Some(message) => message,
                    None => break,
                },
            };
            let written = match message {
                PeerOut::Frame(bytes) => {
                    match tokio::time::timeout(SESSION_WRITE_TIMEOUT, writer.write_frame(&bytes))
                        .await
                    {
                        Ok(result) => result.is_ok(),
                        Err(_) => false,
                    }
                }
                PeerOut::Control(msg) => {
                    match tokio::time::timeout(SESSION_WRITE_TIMEOUT, writer.write_control(&msg))
                        .await
                    {
                        Ok(result) => result.is_ok(),
                        Err(_) => false,
                    }
                }
                PeerOut::Close(reason) => {
                    let _ = tokio::time::timeout(
                        SESSION_WRITE_TIMEOUT,
                        writer.write_control(&ControlMsg::Close { reason }),
                    )
                    .await;
                    writer.shutdown().await;
                    break;
                }
            };
            if !written {
                // A failed/timed-out write must also cancel the reader half.
                let _ = writer_stop_tx.send(true);
                break;
            }
        }
        writer.shutdown().await;
    });

    // Keepalive / idle enforcement task.
    let ping_peer = peer.clone();
    let ping_last_seen = last_seen.clone();
    let ping_shutdown = shutdown.clone();
    let ping_stop = stop_tx.clone();
    let ping = tokio::spawn(async move {
        let mut ping_shutdown = ping_shutdown;
        let mut ticker = tokio::time::interval(std::time::Duration::from_secs(
            ping_interval_s.clamp(5, 3600) as u64,
        ));
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut counter = rand::random::<u32>();
        loop {
            tokio::select! {
                _ = ping_shutdown.changed() => break,
                _ = ticker.tick() => {
                    if util::now_ms().saturating_sub(ping_last_seen.load(Ordering::Relaxed)) > 90_000 {
                        let _ = ping_stop.send(true);
                        ping_peer.close("idle timeout");
                        break;
                    }
                    counter = counter.wrapping_add(1);
                    if let Ok(mut pending) = ping_peer.pending_pings.lock() {
                        if pending.len() > 32 {
                            pending.clear();
                        }
                        pending.insert(counter, Instant::now());
                    }
                    ping_peer.send_control(ControlMsg::Ping { nonce: counter });
                }
            }
        }
    });

    let mut reader = reader;
    loop {
        tokio::select! {
            _ = shutdown.changed() => {
                peer.close("bridge shutting down");
                break;
            }
            _ = stop_rx.changed() => {
                // Idle timeout or another half failed; cancelling the read future closes the loop
                // even when the peer ignores Close and keeps the socket open.
                peer.close("session stopped");
                break;
            }
            message = reader.recv() => {
                match message {
                    Ok(Some(WireMessage::Frame(bytes))) => {
                        last_seen.store(util::now_ms(), Ordering::Relaxed);
                        peer.touch();
                        if !manager.inject_frame(&peer, bytes).await {
                            break;
                        }
                    }
                    Ok(Some(WireMessage::Control(control))) => {
                        last_seen.store(util::now_ms(), Ordering::Relaxed);
                        match control {
                            ControlMsg::Ping { nonce } => {
                                peer.send_control(ControlMsg::Pong { nonce, rtt_ms: None });
                            }
                            ControlMsg::Pong { nonce, .. } => {
                                let sent = peer
                                    .pending_pings
                                    .lock()
                                    .ok()
                                    .and_then(|mut pending| pending.remove(&nonce));
                                if let Some(sent) = sent {
                                    let rtt = sent.elapsed().as_millis().min(u16::MAX as u128) as u64;
                                    peer.rtt_ms.store(rtt, Ordering::Relaxed);
                                }
                            }
                            ControlMsg::Stats { .. } => {}
                            ControlMsg::Close { .. } | ControlMsg::Error { .. } => break,
                            _ => {}
                        }
                    }
                    Ok(Some(WireMessage::Unknown(_))) => {}
                    Ok(None) => break,
                    Err(error) => {
                        // Covers OBB/1 wire errors and every fatal OBB/2 session error (tamper,
                        // replay/reorder, truncation, wrong kind). The string contains no secrets.
                        tracing::debug!(peer = %peer.node_id, error = %error, "backbone session error");
                        break;
                    }
                }
            }
        }
    }
    manager.remove_peer(peer.node_id, peer.session).await;
    peer.close("session closed");
    ping.abort();
    let _ = stop_tx.send(true);
    let mut writer = writer;
    if tokio::time::timeout(std::time::Duration::from_secs(1), &mut writer)
        .await
        .is_err()
    {
        // A writer stuck on a full socket buffer must not outlive the session.
        writer.abort();
    }
    tracing::debug!(peer = %peer.node_id, direction = peer.direction.as_str(), "backbone session closed");
}

// ---------------------------------------------------------------------------------------------
// Setup / service helpers
// ---------------------------------------------------------------------------------------------

/// Render a hardened systemd unit for the bridge / backbone daemon.
///
/// `backbone_mode` selects the `backbone` subcommand; `serve_web` and `token_file` are embedded
/// in `ExecStart` when supplied. The caller decides between the user and system unit paths.
#[allow(clippy::too_many_arguments)]
pub fn systemd_unit(
    backbone_mode: bool,
    executable: impl AsRef<Path>,
    data_dir: &Path,
    api_listen: SocketAddr,
    backbone_port: u16,
    serve_web: Option<&Path>,
    token_file: Option<&Path>,
    system_unit: bool,
) -> String {
    let executable = executable.as_ref().display();
    let mut args = if backbone_mode {
        format!(
            "backbone --data-dir {} --listen {api_listen}",
            data_dir.display()
        )
    } else {
        format!("--data-dir {} --listen {api_listen}", data_dir.display())
    };
    if backbone_mode {
        args.push_str(&format!(" --port {backbone_port}"));
    }
    if let Some(path) = serve_web {
        args.push_str(&format!(" --serve-web {}", path.display()));
    }
    if let Some(path) = token_file {
        args.push_str(&format!(" --token-file {}", path.display()));
    }
    let wanted_by = if system_unit {
        "multi-user.target"
    } else {
        "default.target"
    };
    let description = if backbone_mode {
        "OpenMesh backbone bridge"
    } else {
        "OpenMesh bridge"
    };
    // The API token defaults to the user config dir (outside the data dir); keep it writable so
    // the service can create/read it under ProtectHome=read-only.
    let token_dir = match token_file {
        Some(path) => path.parent().map(Path::to_path_buf),
        None => crate::token::default_token_path()
            .parent()
            .map(Path::to_path_buf),
    };
    let mut read_write_paths = format!("ReadWritePaths={}", data_dir.display());
    if let Some(token_dir) = token_dir {
        let token_dir = token_dir.display().to_string();
        if !token_dir.is_empty() && token_dir != data_dir.display().to_string() {
            read_write_paths.push(' ');
            read_write_paths.push_str(&token_dir);
        }
    }
    let home = std::env::var("HOME").unwrap_or_else(|_| "/".to_string());
    format!(
        "[Unit]\n\
         Description={description}\n\
         After=network-online.target\n\
         Wants=network-online.target\n\
         \n\
         [Service]\n\
         Type=simple\n\
         ExecStart={executable} {args}\n\
         WorkingDirectory={home}\n\
         Restart=on-failure\n\
         RestartSec=3\n\
         NoNewPrivileges=true\n\
         ProtectSystem=strict\n\
         ProtectHome=read-only\n\
         PrivateTmp=true\n\
         {read_write_paths}\n\
         Environment=RUST_LOG=info\n\
         \n\
         [Install]\n\
         WantedBy={wanted_by}\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rate_limiter_manager() -> Arc<BackboneManager> {
        let (events, _events_rx) = broadcast::channel(1);
        let (commands, _commands_rx) = mpsc::channel(1);
        let (_shutdown_tx, shutdown) = watch::channel(false);
        let identity = openmesh_core::Identity::from_seed(&[1; 32]);
        BackboneManager::new(
            PathBuf::from("/tmp/openmesh-backbone-limiter-test"),
            identity.node_id(),
            BackboneSigner::new(identity),
            SocketAddr::from(([127, 0, 0, 1], 0)),
            PathBuf::from("openmesh-bridge"),
            None,
            None,
            events,
            commands,
            shutdown,
            Arc::new(AtomicUsize::new(0)),
        )
    }

    #[tokio::test]
    async fn handshake_rate_limiter_map_is_bounded() {
        let manager = rate_limiter_manager();
        for index in 0..MAX_RATE_LIMIT_ENTRIES {
            let value = index as u32;
            // 10.<hi>.<mid>.<lo> forms MAX_RATE_LIMIT_ENTRIES distinct addresses.
            let ip = IpAddr::from([
                10,
                ((value >> 16) & 0xff) as u8,
                ((value >> 8) & 0xff) as u8,
                (value & 0xff) as u8,
            ]);
            assert!(
                manager.allow_handshake_from(ip).await,
                "tracked address {index} ({ip}) must be allowed"
            );
        }
        assert_eq!(
            manager.inner.lock().await.rate.len(),
            MAX_RATE_LIMIT_ENTRIES,
            "the limiter map must not exceed its cap"
        );
        // A new address is refused while the map is full and nothing has expired.
        assert!(
            !manager
                .allow_handshake_from(IpAddr::from([192, 0, 2, 1]))
                .await
        );
        // Already-tracked addresses keep their budget.
        assert!(
            manager
                .allow_handshake_from(IpAddr::from([10, 0, 0, 0]))
                .await
        );
    }

    #[tokio::test]
    async fn silent_peer_write_timeout_ends_the_session() {
        let manager = rate_limiter_manager();
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .expect("listener");
        let addr = listener.local_addr().expect("addr");
        // A peer that completes TCP setup and then never reads.
        let client = tokio::spawn(async move {
            let stream = tokio::net::TcpStream::connect(addr).await.expect("connect");
            tokio::time::sleep(std::time::Duration::from_secs(10)).await;
            drop(stream);
        });
        let (stream, remote) = listener.accept().await.expect("accept");
        let (read_half, write_half) = stream.into_split();
        let (peer, outbound_rx) = manager
            .make_peer(
                NodeId::new([0x33; 8]),
                "slow".to_string(),
                PeerDirection::Inbound,
                None,
                remote.to_string(),
                "token".to_string(),
                "app".to_string(),
            )
            .await;
        manager.publish_peer(peer.clone()).await;
        assert_eq!(manager.peer_total().await, 1);
        let (_shutdown_tx, shutdown_rx) = watch::channel(false);
        let session = tokio::spawn(run_session(
            manager.clone(),
            peer.clone(),
            SessionReader::V1(read_half),
            SessionWriter::V1(write_half),
            outbound_rx,
            30,
            shutdown_rx,
        ));

        // Flood with valid-size frames until the peer's kernel buffers fill; the writer then
        // blocks on a peer that never reads and must time out and cancel the reader too.
        let flooder = {
            let peer = peer.clone();
            let manager = manager.clone();
            tokio::spawn(async move {
                for _ in 0..2000 {
                    for _ in 0..256 {
                        peer.send_frame(vec![0u8; 4000]);
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(1)).await;
                    if manager.peer_total().await == 0 {
                        break;
                    }
                }
            })
        };
        let ended = tokio::time::timeout(std::time::Duration::from_secs(5), session)
            .await
            .expect("a non-reading peer must not keep the session alive");
        assert!(ended.is_ok(), "session task should finish cleanly");
        assert_eq!(manager.peer_total().await, 0, "peer must be removed");
        flooder.abort();
        client.abort();
    }

    #[test]
    fn config_defaults_and_clamping() {
        let mut config = BackboneConfig::default();
        assert!(!config.enabled);
        assert_eq!(config.port, 9443);
        assert_eq!(config.max_peers, 32);
        config.port = 0;
        config.max_peers = 1000;
        config.name = "x".repeat(80);
        config.public_host = Some("h".repeat(400));
        config.allowlist = vec!["zzzz".into(), "0102030405060708".into()];
        config.auth = "weird".into();
        config.protocol = "nonsense".into();
        config.clamp();
        assert_eq!(config.port, 0);
        assert_eq!(config.max_peers, 256);
        assert_eq!(config.name.chars().count(), 32);
        assert_eq!(config.public_host.as_ref().unwrap().chars().count(), 255);
        assert_eq!(config.allowlist, vec!["0102030405060708".to_string()]);
        assert_eq!(config.auth, "token");
        // Unknown protocol values fall back to the safe default instead of invalidating the file.
        assert_eq!(config.protocol, "v1");
        assert_eq!(config.protocol(), Protocol::V1);
    }

    #[test]
    fn config_roundtrip_json() {
        let config = BackboneConfig {
            enabled: true,
            bind: "127.0.0.1".into(),
            port: 1234,
            auth: "open".into(),
            token: wire::generate_token(),
            max_peers: 3,
            allowlist: vec!["0102030405060708".into()],
            store_forward: false,
            name: "test-backbone".into(),
            public_host: Some("mesh.example.org".into()),
            ping_interval_s: 20,
            stats_push_s: 10,
            protocol: "v2".into(),
        };
        let text = serde_json::to_string(&config).unwrap();
        let back: BackboneConfig = serde_json::from_str(&text).unwrap();
        assert_eq!(back.token, config.token);
        assert_eq!(back.auth_mode(), AuthMode::Open);
        assert_eq!(back.port, 1234);
        assert_eq!(back.protocol(), Protocol::V2);
        assert!(text.contains("\"protocol\":\"v2\""));
    }

    #[test]
    fn config_protocol_defaults_and_legacy_files() {
        // A file written before OBB/2 has no `protocol` key: it must deserialize as v1.
        let legacy: BackboneConfig =
            serde_json::from_str(r#"{"enabled":true,"port":9443}"#).unwrap();
        assert_eq!(legacy.protocol, "v1");
        assert_eq!(legacy.protocol(), Protocol::V1);
        assert_eq!(Protocol::parse("AUTO").unwrap(), Protocol::Auto);
        assert_eq!(Protocol::parse("v2").unwrap(), Protocol::V2);
        assert!(Protocol::parse("v3").is_none());
    }

    #[test]
    fn systemd_unit_is_hardened() {
        let unit = systemd_unit(
            true,
            "/usr/local/bin/openmesh-bridge",
            Path::new("/home/u/.local/share/openmesh"),
            "127.0.0.1:8787".parse().unwrap(),
            9443,
            Some(Path::new("/usr/share/openmesh/web")),
            Some(Path::new("/etc/openmesh/bridge-token")),
            false,
        );
        assert!(unit.contains("ExecStart=/usr/local/bin/openmesh-bridge backbone"));
        assert!(unit.contains("--port 9443"));
        assert!(unit.contains("NoNewPrivileges=true"));
        assert!(unit.contains("ProtectSystem=strict"));
        assert!(unit.contains("PrivateTmp=true"));
        assert!(unit.contains("Restart=on-failure"));
        assert!(unit.contains("WantedBy=default.target"));
        assert!(unit.contains("--serve-web /usr/share/openmesh/web"));
        assert!(unit.contains("--token-file /etc/openmesh/bridge-token"));
        assert!(
            systemd_unit(
                true,
                "/bin/x",
                Path::new("/d"),
                "127.0.0.1:1".parse().unwrap(),
                9443,
                None,
                None,
                true
            )
            .contains("WantedBy=multi-user.target")
        );
    }

    #[test]
    fn join_target_parsing() {
        let token = wire::generate_token();
        let url = format!(
            "openmesh://backbone?host=mesh.example.org&port=9443&token={token}&node=0102030405060708&name=oslo"
        );
        let target = JoinTarget::from_url(&url).unwrap();
        assert_eq!(target.connection.host, "mesh.example.org");
        assert_eq!(target.connection.port, 9443);
        assert!(target.token_key.is_some());
        assert!(JoinTarget::from_url("nope").is_err());
    }
}
