//! OBB/2: mutually authenticated, encrypted backbone sessions (ADR 0016).
//!
//! **Status: implemented, opt-in and not externally reviewed.** OBB/2 is an alternative wire
//! revision for backbone links. OBB/1 remains the default and the reviewed transport; the live
//! listener/connector speak OBB/2 only when the operator selects `protocol: "v2"` (or `auto`
//! during migration), using the identity capability in [`super::signing`]. The OMP/1 radio wire
//! format is untouched: OBB/2 is bridge-only framing.
//!
//! ## Handshake
//!
//! ```text
//! client                                             server
//!   │ ── hello (obb/2, identity, eph, nonce) ───────▶ │
//!   │ ◀──────────── obb2_challenge (identity, eph,   │
//!   │               nonce, session, features) ────── │
//!   │ ── obb2_proof (Ed25519 sig, token MAC) ──────▶ │
//!   │ ◀──────────── obb2_welcome (Ed25519 sig) ───── │
//!   │ ── sealed records (counter 0, 1, 2, ...) ────▶ │
//! ```
//!
//! The signed transcript binds both node ids, both 32-byte nonces, both ephemeral X25519 public
//! identities, the application string, capabilities, the server-assigned session id and the
//! protocol version. The client signs `transcript || "/client"`; the server signs
//! `transcript || "/server" || client_signature`, so neither signature can be reflected and the
//! server proof is bound to the client proof. The shared token is only a *bootstrap authorization*:
//! its HMAC is checked on the same transcript, and never replaces proof of the node identity.
//!
//! The session keys are derived with HKDF-SHA256 over the ephemeral X25519 shared secret
//! (`openmesh_core::Identity::dm_key`, the same primitive used for OMP direct messages) with the
//! transcript hash and both signatures as context, yielding one key per direction.
//!
//! ## Records
//!
//! ```text
//! record  := u16 BE length L (1..=4200) || kind 0x02 (sealed) || counter u64 BE || AEAD
//! AEAD    := XChaCha20-Poly1305(key_dir, nonce = 0^4 || counter_be || 0^12,
//!                              aad = "openmesh/v1/obb2/frame" || dir || counter_be,
//!                              plaintext = inner OBB message: kind || payload)
//! ```
//!
//! Counters start at 0 in each direction and MUST increase by exactly one per record. A duplicate,
//! skipped, reordered, truncated or tampered record terminates the session. Nonce construction and
//! AAD are repeated in `docs/architecture/BACKBONE.md`; change one only with the other.
//!
//! ## Domains (new in this module — reported for ADR/spec review)
//!
//! * `openmesh/v1/obb2/handshake` — handshake transcript prefix.
//! * `openmesh/v1/obb2/token` — token MAC over the transcript.
//! * `openmesh/v1/obb2/session` — HKDF salt for the per-direction session keys.
//! * `openmesh/v1/obb2/c2s` / `openmesh/v1/obb2/s2c` — HKDF info for each direction.
//! * `openmesh/v1/obb2/frame` — AEAD associated data prefix.
//!
//! These follow the existing `openmesh/v1/...` convention but are otherwise unrelated to OMP/1
//! payload domains. They need an explicit ADR/BACKBONE.md entry before OBB/2 becomes default.
//!
//! ## Limits
//!
//! Handshake messages use the OBB length prefix, so they are bounded by
//! [`wire::MAX_OBB_MESSAGE`] (4200 bytes); each step has its own timeout. Application strings are
//! capped at [`MAX_APP_LEN`], feature lists at [`MAX_FEATURES`] entries of [`MAX_FEATURE_LEN`].
//! Server identity pinning is mandatory: a v2 client without an expected server node id refuses to
//! start. `open` (tokenless) mode is refused by OBB/2; a server without a token rejects the
//! handshake and a client without one does not connect.

use std::time::Duration;

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use rand::RngCore;
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use zeroize::{Zeroize, ZeroizeOnDrop};

use openmesh_core::{Identity, NodeId, PublicIdentity};

use super::Protocol;
use super::signing::BackboneSigner;
use super::wire::{self, ControlMsg, WireError, WireMessage};

/// Protocol string carried in the OBB/2 `hello`.
pub const OBB2_PROTO: &str = "obb/2";
/// OBB/2 wire revision.
pub const OBB2_VERSION: u16 = 2;
/// Outer record kind for a sealed OBB/2 record.
pub const KIND_SEALED: u8 = 0x02;
/// Handshake transcript domain prefix.
pub const HANDSHAKE_DOMAIN: &[u8] = b"openmesh/v1/obb2/handshake";
/// Token MAC domain prefix.
pub const TOKEN_DOMAIN: &[u8] = b"openmesh/v1/obb2/token";
/// HKDF salt for OBB/2 session keys.
pub const SESSION_KDF_SALT: &[u8] = b"openmesh/v1/obb2/session";
/// HKDF info for the client-to-server key.
pub const SESSION_INFO_C2S: &[u8] = b"openmesh/v1/obb2/c2s";
/// HKDF info for the server-to-client key.
pub const SESSION_INFO_S2C: &[u8] = b"openmesh/v1/obb2/s2c";
/// AEAD associated-data prefix for sealed records.
pub const FRAME_DOMAIN: &[u8] = b"openmesh/v1/obb2/frame";

const CLIENT_LABEL: &[u8] = b"/client";
const SERVER_LABEL: &[u8] = b"/server";
const DIRECTION_C2S: u8 = 0x01;
const DIRECTION_S2C: u8 = 0x02;

/// Maximum length of the application string in a `hello`.
pub const MAX_APP_LEN: usize = 200;
/// Maximum number of feature strings in a challenge.
pub const MAX_FEATURES: usize = 16;
/// Maximum length of one feature string.
pub const MAX_FEATURE_LEN: usize = 64;
/// Default per-step handshake timeout.
pub const HANDSHAKE_STEP_TIMEOUT: Duration = Duration::from_secs(10);

// ---------------------------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------------------------

mod bytes {
    use super::*;

    struct Bytes(Vec<u8>);

    impl<'de> Deserialize<'de> for Bytes {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            struct BytesVisitor;
            impl Visitor<'_> for BytesVisitor {
                type Value = Bytes;
                fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                    f.write_str("a CBOR byte string")
                }
                fn visit_bytes<E: de::Error>(self, v: &[u8]) -> Result<Self::Value, E> {
                    Ok(Bytes(v.to_vec()))
                }
                fn visit_byte_buf<E: de::Error>(self, v: Vec<u8>) -> Result<Self::Value, E> {
                    Ok(Bytes(v))
                }
            }
            deserializer.deserialize_byte_buf(BytesVisitor)
        }
    }

    pub fn serialize<S: Serializer>(value: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        Bytes::deserialize(deserializer).map(|bytes| bytes.0)
    }
}

/// Client `hello` for OBB/2.
///
/// Field names overlap OBB/1's `hello` so a v1 server decodes the map and rejects it on the
/// protocol string instead of failing to parse; the additional OBB/2 fields are ignored there.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Hello {
    pub proto: String,
    pub v: u16,
    #[serde(with = "bytes")]
    pub node_id: Vec<u8>,
    pub app: String,
    #[serde(with = "bytes")]
    pub nonce: Vec<u8>,
    pub caps: u16,
    /// Full 72-byte public identity (`node_id || ed25519 || x25519`).
    #[serde(with = "bytes")]
    pub identity: Vec<u8>,
    /// Full 72-byte *ephemeral* public identity used only for the X25519 exchange.
    #[serde(with = "bytes")]
    pub eph: Vec<u8>,
    /// Protocol revisions the client supports, highest first.
    pub versions: Vec<u16>,
}

/// Server challenge after a valid OBB/2 `hello`.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Challenge {
    #[serde(with = "bytes")]
    pub identity: Vec<u8>,
    #[serde(with = "bytes")]
    pub nonce: Vec<u8>,
    #[serde(with = "bytes")]
    pub eph: Vec<u8>,
    /// MUST be `"token"`; OBB/2 does not support tokenless `open` mode.
    pub auth: String,
    pub server: String,
    pub session: u32,
    pub features: Vec<String>,
    pub ping_interval_s: u16,
    pub max_frame: u16,
    pub peers_connected: u16,
}

/// Client proof: Ed25519 signature over the transcript plus the bootstrap-token MAC.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Proof {
    #[serde(with = "bytes")]
    pub signature: Vec<u8>,
    #[serde(with = "bytes")]
    pub token_mac: Vec<u8>,
}

/// Server proof.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Welcome {
    #[serde(with = "bytes")]
    pub signature: Vec<u8>,
}

/// One OBB/2 handshake control message (`kind 0x00`, canonical CBOR).
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum HandshakeMsg {
    #[serde(rename = "hello")]
    Hello(Hello),
    #[serde(rename = "obb2_challenge")]
    Challenge(Challenge),
    #[serde(rename = "obb2_proof")]
    Proof(Proof),
    #[serde(rename = "obb2_welcome")]
    Welcome(Welcome),
    #[serde(rename = "auth_failed")]
    AuthFailed { reason: String },
}

/// Decoded first client message: either an OBB/1 `hello` or an OBB/2 `hello`.
#[derive(Clone, Debug)]
pub enum HelloRevision {
    V1(ControlMsg),
    V2(Hello),
}

/// Wire revision of a first `hello`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WireRevision {
    V1,
    V2,
}

impl HelloRevision {
    pub fn revision(&self) -> WireRevision {
        match self {
            Self::V1(_) => WireRevision::V1,
            Self::V2(_) => WireRevision::V2,
        }
    }
}

/// Whether a listener configured for `protocol` may serve a hello of `revision`.
///
/// `auto` is the migration mode: it accepts OBB/1 and OBB/2. `v2` never serves OBB/1.
pub fn accepts(protocol: Protocol, revision: WireRevision) -> bool {
    match protocol {
        Protocol::V1 => revision == WireRevision::V1,
        Protocol::V2 => revision == WireRevision::V2,
        Protocol::Auto => true,
    }
}

/// Classify the CBOR body of a first `kind 0x00` message.
///
/// A v2 hello also decodes as the (field-compatible) OBB/1 `hello`, so OBB/2 is attempted first.
pub fn classify_hello(cbor: &[u8]) -> Result<HelloRevision, HandshakeError> {
    if let Ok(HandshakeMsg::Hello(hello)) = decode_handshake(cbor) {
        if hello.proto == OBB2_PROTO {
            return Ok(HelloRevision::V2(hello));
        }
    }
    match decode_control(cbor) {
        Ok(msg @ ControlMsg::Hello { .. }) => Ok(HelloRevision::V1(msg)),
        _ => Err(HandshakeError::Protocol(
            "unrecognised backbone hello".to_string(),
        )),
    }
}

// ---------------------------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------------------------

/// Handshake failures. `AuthFailed` reasons are safe to surface to the peer and the panel; they
/// never contain token material.
#[derive(Debug, thiserror::Error)]
pub enum HandshakeError {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("handshake timeout")]
    Timeout,
    #[error("protocol: {0}")]
    Protocol(String),
    #[error("authentication failed: {0}")]
    AuthFailed(String),
    #[error("OBB/2 requires a bootstrap token")]
    MissingToken,
    #[error("OBB/2 requires the expected server node id (pin)")]
    PinRequired,
    #[error("pinned server node id mismatch: expected {expected}, got {got}")]
    PinMismatch { expected: String, got: String },
    #[error("invalid identity proof")]
    BadSignature,
    #[error("claimed node id does not match the presented public identity")]
    BadIdentity,
    #[error("unsupported OBB protocol version")]
    UnsupportedVersion,
    #[error("server answered OBB/2 with OBB/1 (downgrade refused)")]
    Downgrade,
    #[error("malformed handshake message")]
    Malformed,
}

impl From<WireError> for HandshakeError {
    fn from(error: WireError) -> Self {
        match error {
            WireError::Io(error) => Self::Io(error),
            WireError::Protocol(message) => Self::Protocol(message),
            WireError::AuthFailed(reason) => Self::AuthFailed(reason),
            WireError::Timeout => Self::Timeout,
        }
    }
}

/// Sealed-session failures. Any of these MUST terminate the session.
#[derive(Debug, thiserror::Error)]
pub enum SessionError {
    #[error("i/o: {0}")]
    Io(#[from] std::io::Error),
    #[error("protocol: {0}")]
    Protocol(String),
    #[error("sealed record truncated")]
    Truncated,
    #[error("sealed record authentication failed")]
    Tamper,
    #[error("replayed sealed record: expected counter {expected}, got {got}")]
    Replay { expected: u64, got: u64 },
    #[error("out-of-order sealed record: expected counter {expected}, got {got}")]
    Reorder { expected: u64, got: u64 },
    #[error("session counter exhausted")]
    CounterExhausted,
    #[error("session timeout")]
    Timeout,
}

impl From<WireError> for SessionError {
    fn from(error: WireError) -> Self {
        match error {
            WireError::Io(error) => Self::Io(error),
            WireError::Protocol(message) => Self::Protocol(message),
            WireError::AuthFailed(reason) => Self::Protocol(format!("auth failed: {reason}")),
            WireError::Timeout => Self::Timeout,
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Session parameters and results
// ---------------------------------------------------------------------------------------------

/// Client-side OBB/2 handshake parameters.
pub struct ClientParams<'a> {
    /// Long-term node identity capability (proves the claimed node id).
    pub identity: &'a BackboneSigner,
    pub app: &'a str,
    pub caps: u16,
    /// Bootstrap token; OBB/2 refuses to connect without one.
    pub token: Option<[u8; 32]>,
    /// Expected server node id; mandatory for OBB/2.
    pub expected_server: Option<NodeId>,
    pub timeout: Duration,
}

/// Server-side OBB/2 handshake parameters.
pub struct ServerParams<'a> {
    /// Long-term node identity capability.
    pub identity: &'a BackboneSigner,
    pub server_name: &'a str,
    /// Bootstrap token; OBB/2 refuses tokenless `open` mode.
    pub token: Option<[u8; 32]>,
    pub allowlist: &'a [NodeId],
    pub max_peers: usize,
    pub peers_connected: usize,
    pub session: u32,
    pub features: &'a [&'a str],
    pub ping_interval_s: u16,
    pub max_frame: u16,
    pub timeout: Duration,
}

/// Server-side view of a completed OBB/2 handshake.
#[derive(Clone, Debug)]
pub struct ClientInfo {
    pub node_id: NodeId,
    pub app: String,
    pub caps: u16,
    pub session: u32,
    pub ping_interval_s: u16,
    pub max_frame: u16,
}

/// Client-side view of a completed OBB/2 handshake.
#[derive(Clone, Debug)]
pub struct ServerInfo {
    pub node_id: NodeId,
    pub name: String,
    pub session: u32,
    pub features: Vec<String>,
    pub ping_interval_s: u16,
    pub max_frame: u16,
    pub peers_connected: u16,
}

/// Result of a successful server handshake.
#[derive(Debug)]
pub struct ServerSession {
    pub client: ClientInfo,
    pub keys: SessionKeys,
}

/// Result of a successful client handshake.
#[derive(Debug)]
pub struct ClientSession {
    pub server: ServerInfo,
    pub keys: SessionKeys,
}

// ---------------------------------------------------------------------------------------------
// Handshake
// ---------------------------------------------------------------------------------------------

fn random_bytes<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    bytes
}

fn parse_identity(bytes: &[u8]) -> Result<PublicIdentity, HandshakeError> {
    PublicIdentity::from_bytes(bytes).map_err(|_| HandshakeError::BadIdentity)
}

fn parse_fixed<const N: usize>(bytes: &[u8]) -> Result<[u8; N], HandshakeError> {
    bytes.try_into().map_err(|_| HandshakeError::Malformed)
}

fn encode_handshake(msg: &HandshakeMsg) -> Result<Vec<u8>, HandshakeError> {
    let mut cbor = Vec::new();
    ciborium::into_writer(msg, &mut cbor)
        .map_err(|e| HandshakeError::Protocol(format!("cbor encode: {e}")))?;
    Ok(cbor)
}

/// Encode a handshake message as CBOR (without the OBB length prefix/kind byte).
///
/// Exposed for wire-conformance and negative tests (`BACKBONE.md` §3b); production code uses the
/// handshake functions directly.
pub fn encode_handshake_message(msg: &HandshakeMsg) -> Result<Vec<u8>, HandshakeError> {
    encode_handshake(msg)
}

/// Decode a handshake message from CBOR (without the OBB length prefix/kind byte).
pub fn decode_handshake_message(cbor: &[u8]) -> Result<HandshakeMsg, HandshakeError> {
    decode_handshake(cbor)
}

async fn write_handshake<W: AsyncWrite + Unpin>(
    writer: &mut W,
    msg: &HandshakeMsg,
    timeout: Duration,
) -> Result<(), HandshakeError> {
    let cbor = encode_handshake(msg)?;
    match tokio::time::timeout(
        timeout,
        wire::write_raw_message(writer, wire::KIND_CONTROL, &cbor),
    )
    .await
    {
        Err(_) => Err(HandshakeError::Timeout),
        Ok(result) => Ok(result?),
    }
}

async fn read_control_cbor<R: AsyncRead + Unpin>(
    reader: &mut R,
    timeout: Duration,
) -> Result<Vec<u8>, HandshakeError> {
    let message = match tokio::time::timeout(timeout, wire::read_raw_message(reader)).await {
        Err(_) => return Err(HandshakeError::Timeout),
        Ok(Ok(Some(message))) => message,
        Ok(Ok(None)) => {
            return Err(HandshakeError::Io(std::io::Error::new(
                std::io::ErrorKind::UnexpectedEof,
                "connection closed during handshake",
            )));
        }
        Ok(Err(error)) => return Err(error.into()),
    };
    if message.kind != wire::KIND_CONTROL {
        return Err(HandshakeError::Protocol(
            "expected a handshake control message".to_string(),
        ));
    }
    Ok(message.payload)
}

fn decode_handshake(cbor: &[u8]) -> Result<HandshakeMsg, HandshakeError> {
    ciborium::from_reader(cbor).map_err(|e| HandshakeError::Protocol(format!("cbor: {e}")))
}

fn decode_control(cbor: &[u8]) -> Result<ControlMsg, WireError> {
    ciborium::from_reader(cbor).map_err(|e| WireError::Protocol(format!("control cbor: {e}")))
}

async fn read_handshake<R: AsyncRead + Unpin>(
    reader: &mut R,
    timeout: Duration,
) -> Result<HandshakeMsg, HandshakeError> {
    let cbor = read_control_cbor(reader, timeout).await?;
    decode_handshake(&cbor)
}

fn validate_hello(
    hello: &Hello,
) -> Result<(PublicIdentity, PublicIdentity, [u8; 32]), HandshakeError> {
    if hello.proto != OBB2_PROTO {
        return Err(HandshakeError::UnsupportedVersion);
    }
    if hello.v != OBB2_VERSION || !hello.versions.contains(&OBB2_VERSION) {
        return Err(HandshakeError::UnsupportedVersion);
    }
    if hello.app.len() > MAX_APP_LEN {
        return Err(HandshakeError::Malformed);
    }
    let identity = parse_identity(&hello.identity)?;
    if !identity.is_self_consistent() {
        return Err(HandshakeError::BadIdentity);
    }
    let node_id = parse_fixed::<8>(&hello.node_id)?;
    if node_id != identity.node_id.0 {
        return Err(HandshakeError::BadIdentity);
    }
    let eph = parse_identity(&hello.eph)?;
    if !eph.is_self_consistent() {
        return Err(HandshakeError::Malformed);
    }
    let nonce = parse_fixed::<32>(&hello.nonce)?;
    Ok((identity, eph, nonce))
}

fn validate_challenge(
    challenge: &Challenge,
) -> Result<(PublicIdentity, PublicIdentity, [u8; 32]), HandshakeError> {
    if challenge.auth != "token" {
        // OBB/2 has no tokenless mode; an "open" challenge is a misconfiguration or an attack.
        return Err(HandshakeError::AuthFailed(
            "OBB/2 requires token authentication".to_string(),
        ));
    }
    if challenge.features.len() > MAX_FEATURES
        || challenge
            .features
            .iter()
            .any(|feature| feature.is_empty() || feature.len() > MAX_FEATURE_LEN)
        || challenge.server.len() > MAX_APP_LEN
        || !(241..=wire::MAX_OBB_MESSAGE as u16).contains(&challenge.max_frame)
        || !(5..=3600).contains(&challenge.ping_interval_s)
    {
        return Err(HandshakeError::Malformed);
    }
    let identity = parse_identity(&challenge.identity)?;
    if !identity.is_self_consistent() {
        return Err(HandshakeError::BadIdentity);
    }
    let eph = parse_identity(&challenge.eph)?;
    if !eph.is_self_consistent() {
        return Err(HandshakeError::Malformed);
    }
    let nonce = parse_fixed::<32>(&challenge.nonce)?;
    Ok((identity, eph, nonce))
}

/// Canonical handshake transcript (fixed field widths, length-prefixed application string).
struct Transcript<'a> {
    client: NodeId,
    server: NodeId,
    client_nonce: &'a [u8; 32],
    server_nonce: &'a [u8; 32],
    client_eph: &'a PublicIdentity,
    server_eph: &'a PublicIdentity,
    app: &'a str,
    caps: u16,
    session: u32,
}

impl Transcript<'_> {
    fn bytes(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(256);
        out.extend_from_slice(HANDSHAKE_DOMAIN);
        out.extend_from_slice(&OBB2_VERSION.to_be_bytes());
        out.extend_from_slice(&self.client.0);
        out.extend_from_slice(&self.server.0);
        out.extend_from_slice(self.client_nonce);
        out.extend_from_slice(self.server_nonce);
        out.extend_from_slice(&self.client_eph.to_bytes());
        out.extend_from_slice(&self.server_eph.to_bytes());
        let app = self.app.as_bytes();
        out.extend_from_slice(&(app.len() as u16).to_be_bytes());
        out.extend_from_slice(app);
        out.extend_from_slice(&self.caps.to_be_bytes());
        out.extend_from_slice(&self.session.to_be_bytes());
        out
    }
}

fn client_signed(transcript: &[u8]) -> Vec<u8> {
    let mut message = Vec::with_capacity(transcript.len() + CLIENT_LABEL.len());
    message.extend_from_slice(transcript);
    message.extend_from_slice(CLIENT_LABEL);
    message
}

fn server_signed_value(transcript: &[u8], client_signature: &[u8; 64]) -> Vec<u8> {
    let mut message = Vec::with_capacity(transcript.len() + SERVER_LABEL.len() + 64);
    message.extend_from_slice(transcript);
    message.extend_from_slice(SERVER_LABEL);
    message.extend_from_slice(client_signature);
    message
}

fn token_mac(token: &[u8; 32], transcript: &[u8]) -> [u8; 32] {
    let digest: [u8; 32] = Sha256::digest(transcript).into();
    let mut data = Vec::with_capacity(TOKEN_DOMAIN.len() + 32);
    data.extend_from_slice(TOKEN_DOMAIN);
    data.extend_from_slice(&digest);
    wire::hmac_sha256(token, &data)
}

fn session_keys(
    shared: &[u8; 32],
    transcript: &[u8],
    client_signature: &[u8; 64],
    server_signature: &[u8; 64],
) -> Result<SessionKeys, HandshakeError> {
    let mut context = Vec::with_capacity(transcript.len() + 128);
    context.extend_from_slice(transcript);
    context.extend_from_slice(client_signature);
    context.extend_from_slice(server_signature);
    let context: [u8; 32] = Sha256::digest(&context).into();
    let hkdf = Hkdf::<Sha256>::new(Some(SESSION_KDF_SALT), shared);
    let mut c2s = [0u8; 32];
    let mut s2c = [0u8; 32];
    let mut c2s_info = Vec::with_capacity(SESSION_INFO_C2S.len() + 32);
    c2s_info.extend_from_slice(SESSION_INFO_C2S);
    c2s_info.extend_from_slice(&context);
    let mut s2c_info = Vec::with_capacity(SESSION_INFO_S2C.len() + 32);
    s2c_info.extend_from_slice(SESSION_INFO_S2C);
    s2c_info.extend_from_slice(&context);
    hkdf.expand(&c2s_info, &mut c2s)
        .map_err(|_| HandshakeError::Protocol("hkdf c2s".to_string()))?;
    hkdf.expand(&s2c_info, &mut s2c)
        .map_err(|_| HandshakeError::Protocol("hkdf s2c".to_string()))?;
    Ok(SessionKeys {
        c2s: SessionKey {
            key: c2s,
            direction: DIRECTION_C2S,
        },
        s2c: SessionKey {
            key: s2c,
            direction: DIRECTION_S2C,
        },
    })
}

/// Run the server half of an OBB/2 handshake over an already-connected stream.
pub async fn server_handshake<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    params: &ServerParams<'_>,
) -> Result<ServerSession, HandshakeError> {
    let cbor = match read_control_cbor(stream, params.timeout).await {
        Ok(cbor) => cbor,
        Err(error) => {
            let _ = write_handshake(
                stream,
                &HandshakeMsg::AuthFailed {
                    reason: hello_reason(&error).to_string(),
                },
                params.timeout,
            )
            .await;
            return Err(error);
        }
    };
    let hello = match classify_hello(&cbor) {
        Ok(HelloRevision::V2(hello)) => hello,
        Ok(HelloRevision::V1(_)) => {
            return reject(
                stream,
                "unsupported_version",
                "OBB/2 listener received an OBB/1 hello",
            )
            .await;
        }
        Err(error) => {
            let _ = write_handshake(
                stream,
                &HandshakeMsg::AuthFailed {
                    reason: hello_reason(&error).to_string(),
                },
                params.timeout,
            )
            .await;
            return Err(error);
        }
    };
    server_handshake_with_hello(stream, params, hello).await
}

fn hello_reason(error: &HandshakeError) -> &'static str {
    match error {
        HandshakeError::UnsupportedVersion | HandshakeError::Downgrade => "unsupported_version",
        HandshakeError::BadIdentity => "bad_identity",
        _ => "malformed",
    }
}

/// Run the server half of an OBB/2 handshake when the caller already decoded the `hello`
/// (needed by the protocol-selecting accept loop).
pub async fn server_handshake_with_hello<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    params: &ServerParams<'_>,
    hello: Hello,
) -> Result<ServerSession, HandshakeError> {
    let (client_identity, client_eph, client_nonce) = match validate_hello(&hello) {
        Ok(valid) => valid,
        Err(error) => {
            let _ = write_handshake(
                stream,
                &HandshakeMsg::AuthFailed {
                    reason: hello_reason(&error).to_string(),
                },
                params.timeout,
            )
            .await;
            return Err(error);
        }
    };

    // OBB/2 never accepts tokenless mode: the token is the bootstrap authorization.
    let Some(token) = params.token else {
        return reject(stream, "bad_token", "OBB/2 requires a server token").await;
    };
    if params.peers_connected >= params.max_peers {
        return reject(stream, "max_peers", "server at capacity").await;
    }
    if !params.allowlist.is_empty() && !params.allowlist.contains(&client_identity.node_id) {
        return reject(stream, "not_allowlisted", "peer is not allowlisted").await;
    }

    let server_nonce: [u8; 32] = random_bytes();
    let ephemeral = Identity::generate();
    let server_eph = ephemeral.public();
    write_handshake(
        stream,
        &HandshakeMsg::Challenge(Challenge {
            identity: params.identity.public().to_bytes().to_vec(),
            nonce: server_nonce.to_vec(),
            eph: server_eph.to_bytes().to_vec(),
            auth: "token".to_string(),
            server: params.server_name.to_string(),
            session: params.session,
            features: params
                .features
                .iter()
                .map(|feature| feature.to_string())
                .collect(),
            ping_interval_s: params.ping_interval_s,
            max_frame: params.max_frame,
            peers_connected: (params.peers_connected + 1).min(u16::MAX as usize) as u16,
        }),
        params.timeout,
    )
    .await?;

    let proof = match read_handshake(stream, params.timeout).await? {
        HandshakeMsg::Proof(proof) => proof,
        HandshakeMsg::AuthFailed { reason } => return Err(HandshakeError::AuthFailed(reason)),
        _ => return Err(HandshakeError::Protocol("expected obb2_proof".to_string())),
    };
    let client_signature = parse_fixed::<64>(&proof.signature)?;
    let received_mac = parse_fixed::<32>(&proof.token_mac)?;

    let transcript = Transcript {
        client: client_identity.node_id,
        server: params.identity.node_id(),
        client_nonce: &client_nonce,
        server_nonce: &server_nonce,
        client_eph: &client_eph,
        server_eph: &server_eph,
        app: &hello.app,
        caps: hello.caps,
        session: params.session,
    }
    .bytes();

    let expected_mac = token_mac(&token, &transcript);
    if !wire::constant_time_eq(&received_mac, &expected_mac) {
        return reject(stream, "bad_token", "bootstrap token proof mismatch").await;
    }
    if client_identity
        .verify(&client_signed(&transcript), &client_signature)
        .is_err()
    {
        return reject(stream, "bad_signature", "client identity proof failed").await;
    }

    let server_signature = params
        .identity
        .sign(&server_signed_value(&transcript, &client_signature));
    write_handshake(
        stream,
        &HandshakeMsg::Welcome(Welcome {
            signature: server_signature.to_vec(),
        }),
        params.timeout,
    )
    .await?;

    let shared = zeroize::Zeroizing::new(
        ephemeral
            .dm_key(&client_eph)
            .map_err(|_| HandshakeError::Protocol("key agreement failed".to_string()))?,
    );
    let keys = session_keys(&shared, &transcript, &client_signature, &server_signature)?;

    Ok(ServerSession {
        client: ClientInfo {
            node_id: client_identity.node_id,
            app: hello.app,
            caps: hello.caps,
            session: params.session,
            ping_interval_s: params.ping_interval_s,
            max_frame: params.max_frame,
        },
        keys,
    })
}

async fn reject<T, S: AsyncWrite + Unpin>(
    stream: &mut S,
    reason: &str,
    detail: &str,
) -> Result<T, HandshakeError> {
    let _ = write_handshake(
        stream,
        &HandshakeMsg::AuthFailed {
            reason: reason.to_string(),
        },
        HANDSHAKE_STEP_TIMEOUT,
    )
    .await;
    Err(HandshakeError::AuthFailed(format!("{reason}: {detail}")))
}

/// Send an OBB/2 `auth_failed` control message without running a handshake.
///
/// The map is `{"type":"auth_failed","reason":...}`, which also decodes as the OBB/1 rejection
/// control message, so a v1 peer that offered OBB/2 receives a parseable `unsupported_version`
/// instead of a bare EOF. Reasons never contain token material.
pub async fn send_auth_failed<S: AsyncWrite + Unpin>(
    stream: &mut S,
    reason: &str,
) -> Result<(), HandshakeError> {
    write_handshake(
        stream,
        &HandshakeMsg::AuthFailed {
            reason: reason.to_string(),
        },
        HANDSHAKE_STEP_TIMEOUT,
    )
    .await
}

/// Run the client half of an OBB/2 handshake.
pub async fn client_handshake<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    params: &ClientParams<'_>,
) -> Result<ClientSession, HandshakeError> {
    let Some(token) = params.token else {
        return Err(HandshakeError::MissingToken);
    };
    let Some(expected_server) = params.expected_server else {
        return Err(HandshakeError::PinRequired);
    };
    if params.app.len() > MAX_APP_LEN {
        return Err(HandshakeError::Malformed);
    }

    let client_nonce: [u8; 32] = random_bytes();
    let ephemeral = Identity::generate();
    let client_eph = ephemeral.public();
    let client_identity = params.identity.public();
    write_handshake(
        stream,
        &HandshakeMsg::Hello(Hello {
            proto: OBB2_PROTO.to_string(),
            v: OBB2_VERSION,
            node_id: client_identity.node_id.0.to_vec(),
            app: params.app.to_string(),
            nonce: client_nonce.to_vec(),
            caps: params.caps,
            identity: client_identity.to_bytes().to_vec(),
            eph: client_eph.to_bytes().to_vec(),
            versions: vec![OBB2_VERSION],
        }),
        params.timeout,
    )
    .await?;

    // A downgrade attempt (a v1 challenge in response to a v2 hello) must be refused, not parsed
    // as a weaker handshake. `read_server_message` distinguishes the two revisions.
    let cbor = read_control_cbor(stream, params.timeout).await?;
    let challenge = match decode_handshake(&cbor) {
        Ok(HandshakeMsg::Challenge(challenge)) => challenge,
        Ok(HandshakeMsg::AuthFailed { reason }) => return Err(HandshakeError::AuthFailed(reason)),
        Ok(_) => {
            return Err(HandshakeError::Protocol(
                "expected obb2_challenge".to_string(),
            ));
        }
        Err(_) => match decode_control(&cbor) {
            Ok(ControlMsg::Challenge { .. }) => return Err(HandshakeError::Downgrade),
            Ok(ControlMsg::AuthFailed { reason }) => {
                return Err(HandshakeError::AuthFailed(reason));
            }
            Ok(ControlMsg::Error { code, message }) => {
                return Err(HandshakeError::AuthFailed(format!("{code}: {message}")));
            }
            _ => {
                return Err(HandshakeError::Protocol(
                    "expected obb2_challenge".to_string(),
                ));
            }
        },
    };
    let (server_identity, server_eph, server_nonce) = validate_challenge(&challenge)?;
    if server_identity.node_id != expected_server {
        return Err(HandshakeError::PinMismatch {
            expected: expected_server.to_hex(),
            got: server_identity.node_id.to_hex(),
        });
    }

    let transcript = Transcript {
        client: client_identity.node_id,
        server: server_identity.node_id,
        client_nonce: &client_nonce,
        server_nonce: &server_nonce,
        client_eph: &client_eph,
        server_eph: &server_eph,
        app: params.app,
        caps: params.caps,
        session: challenge.session,
    }
    .bytes();
    let client_signature = params.identity.sign(&client_signed(&transcript));
    let mac = token_mac(&token, &transcript);
    write_handshake(
        stream,
        &HandshakeMsg::Proof(Proof {
            signature: client_signature.to_vec(),
            token_mac: mac.to_vec(),
        }),
        params.timeout,
    )
    .await?;

    let cbor = read_control_cbor(stream, params.timeout).await?;
    let server_signature = match decode_handshake(&cbor) {
        Ok(HandshakeMsg::Welcome(welcome)) => parse_fixed::<64>(&welcome.signature)?,
        Ok(HandshakeMsg::AuthFailed { reason }) => return Err(HandshakeError::AuthFailed(reason)),
        Ok(_) => {
            return Err(HandshakeError::Protocol(
                "expected obb2_welcome".to_string(),
            ));
        }
        Err(_) => {
            return Err(HandshakeError::Protocol(
                "expected obb2_welcome".to_string(),
            ));
        }
    };
    if server_identity
        .verify(
            &server_signed_value(&transcript, &client_signature),
            &server_signature,
        )
        .is_err()
    {
        return Err(HandshakeError::BadSignature);
    }

    let shared = zeroize::Zeroizing::new(
        ephemeral
            .dm_key(&server_eph)
            .map_err(|_| HandshakeError::Protocol("key agreement failed".to_string()))?,
    );
    let keys = session_keys(&shared, &transcript, &client_signature, &server_signature)?;

    Ok(ClientSession {
        server: ServerInfo {
            node_id: server_identity.node_id,
            name: challenge.server,
            session: challenge.session,
            features: challenge.features,
            ping_interval_s: challenge.ping_interval_s,
            max_frame: challenge.max_frame,
            peers_connected: challenge.peers_connected,
        },
        keys,
    })
}

/// True when an `auto` client may retry the same target as OBB/1 after this failure.
///
/// Only "the peer does not speak OBB/2" outcomes qualify. Pin, identity, token and allowlist
/// failures are never downgraded: retrying them over OBB/1 would turn an authentication failure
/// into a weaker connection.
pub fn allows_v1_fallback(error: &HandshakeError) -> bool {
    match error {
        HandshakeError::UnsupportedVersion | HandshakeError::Downgrade => true,
        HandshakeError::AuthFailed(reason) => {
            reason == "unsupported_version" || reason == "server_full"
        }
        HandshakeError::Io(error) => error.kind() == std::io::ErrorKind::UnexpectedEof,
        _ => false,
    }
}

// ---------------------------------------------------------------------------------------------
// Sealed session
// ---------------------------------------------------------------------------------------------

/// One direction's session key. Zeroized on drop and never printed.
#[derive(Zeroize, ZeroizeOnDrop)]
pub struct SessionKey {
    key: [u8; 32],
    direction: u8,
}

impl core::fmt::Debug for SessionKey {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("SessionKey(<redacted>)")
    }
}

impl SessionKey {
    fn nonce(counter: u64) -> [u8; 24] {
        // XChaCha20-Poly1305 nonce: four zero bytes, the 64-bit record counter, twelve zero
        // bytes. Each direction has a fresh random key per session, so the counter is the only
        // varying input and never repeats (overflow is a hard error).
        let mut nonce = [0u8; 24];
        nonce[4..12].copy_from_slice(&counter.to_be_bytes());
        nonce
    }

    fn aad(&self, counter: u64) -> [u8; FRAME_DOMAIN.len() + 9] {
        let mut aad = [0u8; FRAME_DOMAIN.len() + 9];
        aad[..FRAME_DOMAIN.len()].copy_from_slice(FRAME_DOMAIN);
        aad[FRAME_DOMAIN.len()] = self.direction;
        aad[FRAME_DOMAIN.len() + 1..].copy_from_slice(&counter.to_be_bytes());
        aad
    }

    fn seal(&self, counter: u64, plaintext: &[u8]) -> Result<Vec<u8>, SessionError> {
        let cipher = XChaCha20Poly1305::new((&self.key).into());
        cipher
            .encrypt(
                XNonce::from_slice(&Self::nonce(counter)),
                Payload {
                    msg: plaintext,
                    aad: &self.aad(counter),
                },
            )
            .map_err(|_| SessionError::Tamper)
    }

    fn open(&self, counter: u64, sealed: &[u8]) -> Result<Vec<u8>, SessionError> {
        let cipher = XChaCha20Poly1305::new((&self.key).into());
        cipher
            .decrypt(
                XNonce::from_slice(&Self::nonce(counter)),
                Payload {
                    msg: sealed,
                    aad: &self.aad(counter),
                },
            )
            .map_err(|_| SessionError::Tamper)
    }
}

/// Per-direction keys produced by a handshake.
pub struct SessionKeys {
    c2s: SessionKey,
    s2c: SessionKey,
}

impl SessionKeys {
    /// Split for a client: returns `(send, receive)`.
    pub fn into_client(self) -> (SessionKey, SessionKey) {
        (self.c2s, self.s2c)
    }

    /// Split for a server: returns `(send, receive)`.
    pub fn into_server(self) -> (SessionKey, SessionKey) {
        (self.s2c, self.c2s)
    }
}

impl core::fmt::Debug for SessionKeys {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("SessionKeys(<redacted>)")
    }
}

/// Sealed writer for one direction of an OBB/2 session.
pub struct SealedWriter<W> {
    inner: W,
    key: SessionKey,
    counter: u64,
}

impl<W: AsyncWrite + Unpin> SealedWriter<W> {
    pub fn new(inner: W, key: SessionKey) -> Self {
        Self {
            inner,
            key,
            counter: 0,
        }
    }

    /// Seal one inner OBB message (`kind || payload`) into a full length-prefixed record.
    ///
    /// The counter advances only when sealing succeeds. Exposed so tests (and future recording
    /// tools) can replay/truncate records deliberately.
    pub fn seal_record(&mut self, message: &[u8]) -> Result<Vec<u8>, SessionError> {
        if message.is_empty() {
            return Err(SessionError::Protocol("empty OBB message".to_string()));
        }
        // Validate the inner size BEFORE using the counter: a rejected record must not leave the
        // counter ready for reuse with a different plaintext (nonce reuse).
        let max_inner = wire::MAX_OBB_MESSAGE - 1 - 8 - openmesh_core::crypto::TAG_LEN;
        if message.len() > max_inner {
            return Err(SessionError::Protocol(
                "sealed record too large".to_string(),
            ));
        }
        let sealed = self.key.seal(self.counter, message)?;
        let mut payload = Vec::with_capacity(8 + sealed.len());
        payload.extend_from_slice(&self.counter.to_be_bytes());
        payload.extend_from_slice(&sealed);
        let mut record = Vec::with_capacity(3 + payload.len());
        record.extend_from_slice(&((payload.len() + 1) as u16).to_be_bytes());
        record.push(KIND_SEALED);
        record.extend_from_slice(&payload);
        if record.len() > wire::MAX_OBB_MESSAGE + 2 {
            return Err(SessionError::Protocol(
                "sealed record too large".to_string(),
            ));
        }
        self.counter = self
            .counter
            .checked_add(1)
            .ok_or(SessionError::CounterExhausted)?;
        Ok(record)
    }

    /// Seal and write one message.
    pub async fn write_record(&mut self, message: &[u8]) -> Result<(), SessionError> {
        let record = self.seal_record(message)?;
        self.inner.write_all(&record).await?;
        self.inner.flush().await?;
        Ok(())
    }

    /// Seal and write one OMP/1 frame (OBB `kind 0x01` inside the seal).
    pub async fn send_frame(&mut self, frame: &[u8]) -> Result<(), SessionError> {
        let message =
            wire::encode_frame(frame).map_err(|error| SessionError::Protocol(error.to_string()))?;
        self.write_record(&message).await
    }

    /// Seal and write one control message (OBB `kind 0x00` inside the seal).
    pub async fn send_control(&mut self, control: &ControlMsg) -> Result<(), SessionError> {
        let message = wire::encode_control(control)
            .map_err(|error| SessionError::Protocol(error.to_string()))?;
        self.write_record(&message).await
    }

    pub async fn shutdown(&mut self) -> std::io::Result<()> {
        self.inner.shutdown().await
    }

    /// Write a record previously produced by [`Self::seal_record`].
    ///
    /// This is a test/tooling seam for replay, reorder, tamper and truncation tests. It does not
    /// seal anything and MUST NOT be used to bypass the counter in a live session.
    pub async fn write_raw_record(&mut self, record: &[u8]) -> Result<(), SessionError> {
        self.inner.write_all(record).await?;
        self.inner.flush().await?;
        Ok(())
    }
}

/// Sealed reader for one direction of an OBB/2 session.
pub struct SealedReader<R> {
    inner: R,
    key: SessionKey,
    next_counter: u64,
}

impl<R: AsyncRead + Unpin> SealedReader<R> {
    pub fn new(inner: R, key: SessionKey) -> Self {
        Self {
            inner,
            key,
            next_counter: 0,
        }
    }

    /// Read and open one record. `Ok(None)` is a clean EOF.
    pub async fn recv(&mut self) -> Result<Option<WireMessage>, SessionError> {
        let Some(message) = wire::read_raw_message(&mut self.inner).await? else {
            return Ok(None);
        };
        if message.kind != KIND_SEALED {
            return Err(SessionError::Protocol(
                "expected a sealed OBB/2 record".to_string(),
            ));
        }
        if message.payload.len() < 8 + openmesh_core::crypto::TAG_LEN {
            return Err(SessionError::Truncated);
        }
        let counter = u64::from_be_bytes(
            message.payload[..8]
                .try_into()
                .expect("checked payload length"),
        );
        if counter < self.next_counter {
            return Err(SessionError::Replay {
                expected: self.next_counter,
                got: counter,
            });
        }
        if counter > self.next_counter {
            return Err(SessionError::Reorder {
                expected: self.next_counter,
                got: counter,
            });
        }
        let plaintext = self.key.open(counter, &message.payload[8..])?;
        self.next_counter = counter
            .checked_add(1)
            .ok_or(SessionError::CounterExhausted)?;
        wire::decode_message_bytes(&plaintext)
            .map(Some)
            .map_err(Into::into)
    }

    /// [`Self::recv`] with a caller-provided idle deadline (used by tests; the live session uses
    /// the existing 90 s keepalive/idle task).
    pub async fn recv_timeout(
        &mut self,
        timeout: Duration,
    ) -> Result<Option<WireMessage>, SessionError> {
        match tokio::time::timeout(timeout, self.recv()).await {
            Err(_) => Err(SessionError::Timeout),
            Ok(result) => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counter_nonce_and_aad_are_deterministic_and_distinct() {
        assert_eq!(SessionKey::nonce(0), [0u8; 24]);
        let mut expected = [0u8; 24];
        expected[4..12].copy_from_slice(&7u64.to_be_bytes());
        assert_eq!(SessionKey::nonce(7), expected);
        let c2s = SessionKey {
            key: [1u8; 32],
            direction: DIRECTION_C2S,
        };
        let s2c = SessionKey {
            key: [1u8; 32],
            direction: DIRECTION_S2C,
        };
        assert_ne!(c2s.aad(0), s2c.aad(0));
        assert_ne!(c2s.aad(0), c2s.aad(1));
    }

    #[test]
    fn only_absence_of_v2_and_server_full_allow_v1_fallback() {
        assert!(allows_v1_fallback(&HandshakeError::UnsupportedVersion));
        assert!(allows_v1_fallback(&HandshakeError::Downgrade));
        assert!(allows_v1_fallback(&HandshakeError::AuthFailed(
            "server_full".into()
        )));
        assert!(!allows_v1_fallback(&HandshakeError::PinRequired));
        assert!(!allows_v1_fallback(&HandshakeError::PinMismatch {
            expected: "a".into(),
            got: "b".into()
        }));
        assert!(!allows_v1_fallback(&HandshakeError::BadSignature));
        assert!(!allows_v1_fallback(&HandshakeError::MissingToken));
        assert!(!allows_v1_fallback(&HandshakeError::AuthFailed(
            "bad_token".into()
        )));
    }

    #[test]
    fn hello_classification_separates_revisions() {
        let identity = Identity::from_seed(&[9u8; 32]);
        let eph = Identity::generate();
        let hello = HandshakeMsg::Hello(Hello {
            proto: OBB2_PROTO.into(),
            v: OBB2_VERSION,
            node_id: identity.node_id().0.to_vec(),
            app: "test".into(),
            nonce: [3u8; 32].to_vec(),
            caps: 0,
            identity: identity.public().to_bytes().to_vec(),
            eph: eph.public().to_bytes().to_vec(),
            versions: vec![OBB2_VERSION],
        });
        let cbor = encode_handshake(&hello).unwrap();
        assert!(matches!(
            classify_hello(&cbor).unwrap(),
            HelloRevision::V2(_)
        ));

        let mut v1 = Vec::new();
        ciborium::into_writer(
            &ControlMsg::Hello {
                proto: "obb/1".into(),
                v: 1,
                node_id: identity.node_id().0.to_vec(),
                app: "test".into(),
                nonce: [3u8; 16].to_vec(),
                caps: 0,
            },
            &mut v1,
        )
        .unwrap();
        assert!(matches!(
            classify_hello(&v1).unwrap(),
            HelloRevision::V1(ControlMsg::Hello { .. })
        ));
    }
}
