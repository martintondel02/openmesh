//! Portable, passphrase-encrypted identity backups (`OMBK1`, v1.0).
//!
//! The node identity is a 32-byte seed. A backup is a small binary envelope:
//!
//! ```text
//! "OMBK1" (5) || header_len:u32 big-endian (4) || canonical-CBOR header || ciphertext (48)
//! ```
//!
//! The header carries the KDF parameters, a 16-byte salt, the 24-byte XChaCha20 nonce, the
//! creation time, the node id and an optional label. The ciphertext is the seed sealed with
//! XChaCha20-Poly1305 under an Argon2id-derived key; the AEAD associated data is
//! `b"openmesh/v1/identity-backup" || header`. Changing the header (including the salt, nonce,
//! node id or label) therefore fails authentication instead of silently changing the identity.
//!
//! Normative contract: `docs/design/identity-backup.md`. This module never logs, formats or
//! returns the seed except through [`RestoredBackup`] (crate-internal) and never derives a new
//! identity. Wrong passphrases and tampering are indistinguishable by design (the AEAD failure is
//! the same); callers must present both as "wrong passphrase or damaged file".

use std::collections::VecDeque;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use argon2::{Algorithm, Argon2, Params, Version};
use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use rand::RngCore;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use zeroize::Zeroizing;

use openmesh_core::{Identity, NodeId};

/// Envelope magic. Also the first bytes of every exported `.ombk` file.
pub const MAGIC: &[u8; 5] = b"OMBK1";
/// Format string echoed by the export API.
pub const FORMAT: &str = "OMBK1";
/// AEAD associated-data domain, prepended to the exact header bytes.
pub const AAD_DOMAIN: &[u8] = b"openmesh/v1/identity-backup";
/// The only supported KDF name in v1.
pub const KDF_NAME: &str = "argon2id";

/// OWASP-recommended Argon2id defaults (KiB, passes, lanes).
pub const DEFAULT_M_COST_KIB: u32 = 19_456;
pub const DEFAULT_T_COST: u32 = 2;
pub const DEFAULT_P_COST: u32 = 1;

pub const SALT_LEN: usize = 16;
pub const NONCE_LEN: usize = 24;
pub const SEED_LEN: usize = 32;
pub const TAG_LEN: usize = 16;

/// Header length prefix plus the largest accepted header.
pub const MAX_HEADER_BYTES: usize = 1024;
/// Largest accepted `OMBK1` envelope (magic 5 + length 4 + header + seed 32 + tag 16).
pub const MAX_BACKUP_BYTES: usize = 5 + 4 + MAX_HEADER_BYTES + SEED_LEN + TAG_LEN;

pub const MIN_PASSPHRASE_BYTES: usize = 8;
pub const MAX_PASSPHRASE_BYTES: usize = 256;
pub const MAX_LABEL_CHARS: usize = 64;

/// Restore-time Argon2id caps: a hostile backup must stay bounded in CPU and memory.
pub const MIN_M_COST_KIB: u32 = 8_192;
pub const MAX_M_COST_KIB: u32 = 262_144; // 256 MiB
pub const MIN_T_COST: u32 = 1;
pub const MAX_T_COST: u32 = 10;
pub const MIN_P_COST: u32 = 1;
pub const MAX_P_COST: u32 = 8;

/// Operations allowed per route per rolling window (per bridge process).
pub const RATE_LIMIT: usize = 8;
pub const RATE_WINDOW: Duration = Duration::from_secs(60);

/// Typed, client-safe backup errors. `Display` never includes the seed, passphrase or ciphertext.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BackupError {
    /// Envelope or request larger than the documented maximum.
    TooLarge,
    /// Not an `OMBK1` envelope, truncated, or a non-canonical header.
    Malformed(&'static str),
    /// The header declares an unsupported format version.
    UnsupportedVersion(u8),
    /// The header declares a KDF other than `argon2id`.
    UnsupportedKdf,
    /// KDF parameters (or salt/nonce/tag lengths) outside the documented bounds.
    BadParams(&'static str),
    /// The supplied passphrase violates the length bounds.
    BadPassphrase(&'static str),
    /// AEAD authentication failed: wrong passphrase or a tampered envelope.
    AuthenticationFailed,
    /// The decrypted seed does not derive the node id named in the authenticated header.
    IdentityMismatch,
    /// Too many attempts; retry after the reported delay.
    RateLimited { retry_after_ms: u64 },
    /// The platform crypto operation failed (never contains secret material).
    Crypto,
}

impl core::fmt::Display for BackupError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::TooLarge => write!(f, "the identity backup is too large"),
            Self::Malformed(reason) => write!(f, "invalid identity backup: {reason}"),
            Self::UnsupportedVersion(version) => {
                write!(f, "identity backup version {version} is not supported")
            }
            Self::UnsupportedKdf => write!(f, "the identity backup uses an unsupported KDF"),
            Self::BadParams(reason) => write!(f, "invalid identity backup parameters: {reason}"),
            Self::BadPassphrase(reason) => write!(f, "invalid passphrase: {reason}"),
            Self::AuthenticationFailed => write!(f, "wrong passphrase or tampered backup"),
            Self::IdentityMismatch => write!(f, "the backup seed does not match its node id"),
            Self::RateLimited { retry_after_ms } => {
                write!(f, "too many attempts; retry in {retry_after_ms} ms")
            }
            Self::Crypto => write!(f, "identity backup cryptography failed"),
        }
    }
}

impl std::error::Error for BackupError {}

/// Canonical-CBOR header. Field order is the RFC 8949 deterministic map order for these keys
/// (length-first, then bytewise): v, kdf, salt, label, nonce, m_cost, p_cost, t_cost, node_id,
/// created_ms. `ciborium` serializes a struct in declaration order, so the declaration order is
/// the wire contract; [`encode_header`]/[`decode_header`] enforce it by re-encoding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BackupHeader {
    pub v: u8,
    pub kdf: String,
    #[serde(
        serialize_with = "serialize_bytes",
        deserialize_with = "deserialize_bytes"
    )]
    pub salt: Vec<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    #[serde(
        serialize_with = "serialize_bytes",
        deserialize_with = "deserialize_bytes"
    )]
    pub nonce: Vec<u8>,
    pub m_cost: u32,
    pub p_cost: u32,
    pub t_cost: u32,
    pub node_id: NodeId,
    pub created_ms: u64,
}

/// Argon2id cost parameters carried by the header (and echoed by the export API).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Argon2Params {
    pub m_cost: u32,
    pub t_cost: u32,
    pub p_cost: u32,
}

impl Argon2Params {
    /// OWASP-recommended defaults for a new backup.
    pub const OWASP: Self = Self {
        m_cost: DEFAULT_M_COST_KIB,
        t_cost: DEFAULT_T_COST,
        p_cost: DEFAULT_P_COST,
    };
}

/// Result of a successful export. The envelope is the only secret-bearing value; the seed never
/// leaves this module.
#[derive(Clone, Debug)]
pub struct CreatedBackup {
    pub bytes: Vec<u8>,
    pub node_id: NodeId,
    pub created_ms: u64,
    pub m_cost: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    pub salt: Vec<u8>,
    pub label: Option<String>,
}

/// Result of opening a backup. The seed is zeroized on drop and is only used by the bridge to
/// write the identity key file; it is never part of an API response or activity entry.
#[derive(Debug)]
pub struct RestoredBackup {
    pub(crate) seed: Zeroizing<[u8; SEED_LEN]>,
    pub node_id: NodeId,
    pub created_ms: u64,
    pub m_cost: u32,
    pub t_cost: u32,
    pub p_cost: u32,
    pub salt: Vec<u8>,
    pub label: Option<String>,
}

impl RestoredBackup {
    /// The recovered seed, for the identity-key writer only.
    pub(crate) fn seed(&self) -> &[u8; SEED_LEN] {
        &self.seed
    }
}

/// Rolling-window attempt limiter shared by one bridge's export/restore capability.
#[derive(Debug, Default)]
pub struct RateLimiter {
    attempts: Mutex<VecDeque<Instant>>,
}

impl RateLimiter {
    pub fn new() -> Self {
        Self::default()
    }

    /// Record one attempt. Returns [`BackupError::RateLimited`] (without recording) at the cap.
    pub fn check(&self) -> Result<(), BackupError> {
        let now = Instant::now();
        let mut attempts = self
            .attempts
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while let Some(front) = attempts.front() {
            if now.duration_since(*front) >= RATE_WINDOW {
                attempts.pop_front();
            } else {
                break;
            }
        }
        if attempts.len() >= RATE_LIMIT {
            let waited = now.duration_since(*attempts.front().unwrap_or(&now));
            let retry = RATE_WINDOW.saturating_sub(waited);
            return Err(BackupError::RateLimited {
                retry_after_ms: u64::try_from(retry.as_millis()).unwrap_or(u64::MAX).max(1),
            });
        }
        attempts.push_back(now);
        Ok(())
    }
}

/// Create a backup with the OWASP defaults. Passphrase bytes are borrowed; buffers derived from
/// them are zeroized before returning.
pub fn create_backup(
    seed: &[u8; SEED_LEN],
    node_id: NodeId,
    label: Option<&str>,
    passphrase: &[u8],
    created_ms: u64,
) -> Result<CreatedBackup, BackupError> {
    create_backup_with_params(
        seed,
        node_id,
        label,
        passphrase,
        created_ms,
        Argon2Params::OWASP,
    )
}

/// Create a backup with explicit Argon2id parameters (tests and future format migrations).
pub fn create_backup_with_params(
    seed: &[u8; SEED_LEN],
    node_id: NodeId,
    label: Option<&str>,
    passphrase: &[u8],
    created_ms: u64,
    params: Argon2Params,
) -> Result<CreatedBackup, BackupError> {
    validate_passphrase(passphrase)?;
    validate_param_bounds(params.m_cost, params.t_cost, params.p_cost)?;
    let label = validate_label(label)?;

    let mut salt = [0u8; SALT_LEN];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    let mut nonce = [0u8; NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut nonce);

    let header = BackupHeader {
        v: 1,
        kdf: KDF_NAME.to_string(),
        salt: salt.to_vec(),
        label: label.clone(),
        nonce: nonce.to_vec(),
        m_cost: params.m_cost,
        p_cost: params.p_cost,
        t_cost: params.t_cost,
        node_id,
        created_ms,
    };
    let header_bytes = encode_header(&header)?;
    let key = derive_key(
        passphrase,
        &salt,
        params.m_cost,
        params.t_cost,
        params.p_cost,
    )?;
    let cipher = XChaCha20Poly1305::new(key.as_slice().into());
    let sealed = cipher
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: seed,
                aad: &aad(&header_bytes),
            },
        )
        .map_err(|_| BackupError::Crypto)?;
    if sealed.len() != SEED_LEN + TAG_LEN {
        return Err(BackupError::Crypto);
    }

    let mut bytes = Vec::with_capacity(4 + MAGIC.len() + header_bytes.len() + sealed.len());
    bytes.extend_from_slice(MAGIC);
    bytes.extend_from_slice(
        &u32::try_from(header_bytes.len())
            .map_err(|_| BackupError::TooLarge)?
            .to_be_bytes(),
    );
    bytes.extend_from_slice(&header_bytes);
    bytes.extend_from_slice(&sealed);
    if bytes.len() > MAX_BACKUP_BYTES {
        return Err(BackupError::TooLarge);
    }

    Ok(CreatedBackup {
        bytes,
        node_id,
        created_ms,
        m_cost: params.m_cost,
        t_cost: params.t_cost,
        p_cost: params.p_cost,
        salt: salt.to_vec(),
        label,
    })
}

/// Open and verify a backup. The seed is returned zeroized-on-drop; nothing is written here.
pub fn open_backup(bytes: &[u8], passphrase: &[u8]) -> Result<RestoredBackup, BackupError> {
    if bytes.len() > MAX_BACKUP_BYTES {
        return Err(BackupError::TooLarge);
    }
    validate_passphrase(passphrase)?;
    let header_bytes = split_envelope(bytes)?;
    let header = decode_header(header_bytes)?;
    if header.v != 1 {
        return Err(BackupError::UnsupportedVersion(header.v));
    }
    if header.kdf != KDF_NAME {
        return Err(BackupError::UnsupportedKdf);
    }
    validate_param_bounds(header.m_cost, header.t_cost, header.p_cost)?;
    let salt: &[u8; SALT_LEN] = header
        .salt
        .as_slice()
        .try_into()
        .map_err(|_| BackupError::BadParams("salt must be 16 bytes"))?;
    let nonce: &[u8; NONCE_LEN] = header
        .nonce
        .as_slice()
        .try_into()
        .map_err(|_| BackupError::BadParams("nonce must be 24 bytes"))?;
    let key = derive_key(
        passphrase,
        salt,
        header.m_cost,
        header.t_cost,
        header.p_cost,
    )?;
    let ciphertext = &bytes[MAGIC.len() + 4 + header_bytes.len()..];
    let cipher = XChaCha20Poly1305::new(key.as_slice().into());
    let plaintext = cipher
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad: &aad(header_bytes),
            },
        )
        .map_err(|_| BackupError::AuthenticationFailed)?;
    let plaintext = Zeroizing::new(plaintext);
    let seed: [u8; SEED_LEN] = plaintext
        .as_slice()
        .try_into()
        .map_err(|_| BackupError::Malformed("seed payload must be 32 bytes"))?;
    let seed = Zeroizing::new(seed);
    // The header is authenticated, so a mismatch is an inconsistency worth rejecting explicitly.
    if Identity::from_seed(&seed).node_id() != header.node_id {
        return Err(BackupError::IdentityMismatch);
    }
    Ok(RestoredBackup {
        seed,
        node_id: header.node_id,
        created_ms: header.created_ms,
        m_cost: header.m_cost,
        t_cost: header.t_cost,
        p_cost: header.p_cost,
        salt: header.salt,
        label: header.label,
    })
}

/// Serialize a `Vec<u8>` as one CBOR byte string instead of an array of small integers.
fn serialize_bytes<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_bytes(bytes)
}

/// Accept only a CBOR byte string, so v1 has exactly one canonical spelling for salt/nonce.
fn deserialize_bytes<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
    struct BytesVisitor;
    impl<'de> serde::de::Visitor<'de> for BytesVisitor {
        type Value = Vec<u8>;

        fn expecting(&self, formatter: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            formatter.write_str("a CBOR byte string")
        }

        fn visit_bytes<E: serde::de::Error>(self, value: &[u8]) -> Result<Vec<u8>, E> {
            Ok(value.to_vec())
        }

        fn visit_byte_buf<E: serde::de::Error>(self, value: Vec<u8>) -> Result<Vec<u8>, E> {
            Ok(value)
        }
    }
    deserializer.deserialize_bytes(BytesVisitor)
}

fn validate_passphrase(passphrase: &[u8]) -> Result<(), BackupError> {
    if passphrase.len() < MIN_PASSPHRASE_BYTES {
        return Err(BackupError::BadPassphrase(
            "use at least 8 characters for the backup passphrase",
        ));
    }
    if passphrase.len() > MAX_PASSPHRASE_BYTES {
        return Err(BackupError::BadPassphrase(
            "the backup passphrase must be at most 256 bytes",
        ));
    }
    Ok(())
}

fn validate_param_bounds(m_cost: u32, t_cost: u32, p_cost: u32) -> Result<(), BackupError> {
    if !(MIN_M_COST_KIB..=MAX_M_COST_KIB).contains(&m_cost) {
        return Err(BackupError::BadParams(
            "Argon2 memory cost is outside 8192..=262144 KiB",
        ));
    }
    if !(MIN_T_COST..=MAX_T_COST).contains(&t_cost) {
        return Err(BackupError::BadParams(
            "Argon2 iteration count is outside 1..=10",
        ));
    }
    if !(MIN_P_COST..=MAX_P_COST).contains(&p_cost) {
        return Err(BackupError::BadParams(
            "Argon2 parallelism is outside 1..=8",
        ));
    }
    Ok(())
}

fn validate_label(label: Option<&str>) -> Result<Option<String>, BackupError> {
    let Some(label) = label.map(str::trim).filter(|label| !label.is_empty()) else {
        return Ok(None);
    };
    if label.chars().count() > MAX_LABEL_CHARS {
        return Err(BackupError::BadParams(
            "the backup label must be at most 64 characters",
        ));
    }
    if label.chars().any(char::is_control) {
        return Err(BackupError::BadParams(
            "the backup label must not contain control characters",
        ));
    }
    Ok(Some(label.to_string()))
}

fn derive_key(
    passphrase: &[u8],
    salt: &[u8; SALT_LEN],
    m_cost: u32,
    t_cost: u32,
    p_cost: u32,
) -> Result<Zeroizing<[u8; 32]>, BackupError> {
    let params = Params::new(m_cost, t_cost, p_cost, Some(SEED_LEN))
        .map_err(|_| BackupError::BadParams("invalid Argon2id parameters"))?;
    let argon2 = Argon2::new(Algorithm::Argon2id, Version::V0x13, params);
    let mut key = Zeroizing::new([0u8; 32]);
    argon2
        .hash_password_into(passphrase, salt, key.as_mut())
        .map_err(|_| BackupError::Crypto)?;
    Ok(key)
}

fn aad(header_bytes: &[u8]) -> Vec<u8> {
    let mut aad = Vec::with_capacity(AAD_DOMAIN.len() + header_bytes.len());
    aad.extend_from_slice(AAD_DOMAIN);
    aad.extend_from_slice(header_bytes);
    aad
}

fn encode_header(header: &BackupHeader) -> Result<Vec<u8>, BackupError> {
    let mut bytes = Vec::new();
    ciborium::into_writer(header, &mut bytes).map_err(|_| BackupError::Crypto)?;
    if bytes.len() > MAX_HEADER_BYTES {
        return Err(BackupError::TooLarge);
    }
    Ok(bytes)
}

fn decode_header(bytes: &[u8]) -> Result<BackupHeader, BackupError> {
    let header: BackupHeader = ciborium::from_reader(bytes)
        .map_err(|_| BackupError::Malformed("header is not valid CBOR"))?;
    // RFC 8949 deterministic encoding: reject duplicate keys, reordered maps and non-shortest
    // encodings instead of accepting a second spelling of the same header.
    if encode_header(&header)? != bytes {
        return Err(BackupError::Malformed("header is not canonical CBOR"));
    }
    if validate_label(header.label.as_deref())? != header.label {
        return Err(BackupError::Malformed("backup label is not normalised"));
    }
    Ok(header)
}

fn split_envelope(bytes: &[u8]) -> Result<&[u8], BackupError> {
    if bytes.len() < MAGIC.len() + 4 {
        return Err(BackupError::Malformed("envelope is truncated"));
    }
    if !bytes.starts_with(MAGIC) {
        return Err(BackupError::Malformed("envelope magic is not OMBK1"));
    }
    let len_offset = MAGIC.len();
    let header_len = u32::from_be_bytes(
        bytes[len_offset..len_offset + 4]
            .try_into()
            .map_err(|_| BackupError::Malformed("header length is truncated"))?,
    ) as usize;
    if header_len == 0 || header_len > MAX_HEADER_BYTES {
        return Err(BackupError::Malformed("header length is out of bounds"));
    }
    let expected = len_offset + 4 + header_len + SEED_LEN + TAG_LEN;
    if bytes.len() != expected {
        return Err(BackupError::Malformed(
            "envelope length does not match its header",
        ));
    }
    Ok(&bytes[len_offset + 4..len_offset + 4 + header_len])
}

#[cfg(test)]
mod tests {
    use super::*;

    const PASS: &[u8] = b"correct horse battery staple";

    fn fast(seed: &[u8; SEED_LEN], label: Option<&str>) -> Result<CreatedBackup, BackupError> {
        create_backup_with_params(
            seed,
            Identity::from_seed(seed).node_id(),
            label,
            PASS,
            1_767_500_000_000,
            Argon2Params {
                m_cost: 8_192,
                t_cost: 2,
                p_cost: 1,
            },
        )
    }

    #[test]
    fn roundtrip_keeps_seed_node_id_label_and_parameters() {
        let seed = [7u8; 32];
        let created = fast(&seed, Some("phone backup")).expect("create");
        assert!(created.bytes.starts_with(MAGIC));
        let header_len = u32::from_be_bytes(created.bytes[5..9].try_into().unwrap()) as usize;
        assert_eq!(created.bytes.len(), 9 + header_len + 48);
        let restored = open_backup(&created.bytes, PASS).expect("open");
        assert_eq!(restored.seed(), &seed);
        assert_eq!(restored.node_id, Identity::from_seed(&seed).node_id());
        assert_eq!(restored.created_ms, 1_767_500_000_000);
        assert_eq!(restored.label.as_deref(), Some("phone backup"));
        assert_eq!(
            (restored.m_cost, restored.t_cost, restored.p_cost),
            (8_192, 2, 1)
        );
        assert_eq!(restored.salt.len(), SALT_LEN);
    }

    #[test]
    fn default_parameters_match_the_owasp_baseline() {
        let seed = [3u8; 32];
        let created = create_backup(&seed, Identity::from_seed(&seed).node_id(), None, PASS, 42)
            .expect("create");
        assert_eq!(created.m_cost, DEFAULT_M_COST_KIB);
        assert_eq!(created.t_cost, DEFAULT_T_COST);
        assert_eq!(created.p_cost, DEFAULT_P_COST);
        let header = decode_header(split_envelope(&created.bytes).unwrap()).unwrap();
        assert_eq!(header.v, 1);
        assert_eq!(header.kdf, "argon2id");
        assert_eq!(header.salt.len(), SALT_LEN);
        assert_eq!(header.nonce.len(), NONCE_LEN);
        assert_eq!(header.label, None);
    }

    #[test]
    fn wrong_passphrase_is_one_typed_authentication_error() {
        let seed = [1u8; 32];
        let created = fast(&seed, None).unwrap();
        assert_eq!(
            open_backup(&created.bytes, b"not the right passphrase").unwrap_err(),
            BackupError::AuthenticationFailed
        );
        // The same typed failure covers a tampered ciphertext: the UI must not pretend to know
        // which of the two happened.
        let mut tampered = created.bytes.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        assert_eq!(
            open_backup(&tampered, PASS).unwrap_err(),
            BackupError::AuthenticationFailed
        );
    }

    #[test]
    fn header_and_ciphertext_tampering_is_rejected() {
        let seed = [9u8; 32];
        let created = fast(&seed, Some("label")).unwrap();
        let header = decode_header(split_envelope(&created.bytes).unwrap()).unwrap();

        // Salt byte: changes the derived key -> AEAD failure.
        let mut salt_tamper = created.bytes.clone();
        let salt_at = salt_tamper
            .windows(SALT_LEN)
            .position(|window| window == header.salt.as_slice())
            .expect("salt bytes in the canonical header");
        salt_tamper[salt_at] ^= 0x01;
        assert_eq!(
            open_backup(&salt_tamper, PASS).unwrap_err(),
            BackupError::AuthenticationFailed
        );

        // Label text: authenticated as AAD -> AEAD failure, not a silently renamed identity.
        let mut label_tamper = created.bytes.clone();
        let label_at = label_tamper
            .windows(5)
            .position(|window| window == b"label")
            .expect("label key in canonical header");
        // Key bytes ("label"), then the CBOR text length byte, then the first label character.
        label_tamper[label_at + 7] ^= 0x01;
        assert_eq!(
            open_backup(&label_tamper, PASS).unwrap_err(),
            BackupError::AuthenticationFailed
        );

        // Node id text: authenticated; changing it cannot change the identity.
        let node_hex = header.node_id.to_hex();
        let mut node_tamper = created.bytes.clone();
        let at = node_tamper
            .windows(node_hex.len())
            .position(|window| window == node_hex.as_bytes())
            .unwrap();
        node_tamper[at] = if node_tamper[at] == b'0' { b'1' } else { b'0' };
        assert_eq!(
            open_backup(&node_tamper, PASS).unwrap_err(),
            BackupError::AuthenticationFailed
        );

        // Magic/length damage is a structural error rather than an authentication error.
        let mut magic = created.bytes.clone();
        magic[0] = b'X';
        assert!(matches!(
            open_backup(&magic, PASS).unwrap_err(),
            BackupError::Malformed(_)
        ));
        assert!(matches!(
            open_backup(&created.bytes[..created.bytes.len() - 1], PASS).unwrap_err(),
            BackupError::Malformed(_)
        ));
    }

    #[test]
    fn unsupported_version_and_kdf_are_typed() {
        let seed = [4u8; 32];
        let created = fast(&seed, None).unwrap();
        let header_start = MAGIC.len() + 4;

        let mut newer = created.bytes.clone();
        // Canonical header starts with the map, then the 1-byte key "v", then its 1-byte value.
        assert_eq!(newer[header_start + 1], 0x61);
        assert_eq!(newer[header_start + 2], b'v');
        assert_eq!(newer[header_start + 3], 1);
        newer[header_start + 3] = 2;
        assert_eq!(
            open_backup(&newer, PASS).unwrap_err(),
            BackupError::UnsupportedVersion(2)
        );

        let mut other_kdf = created.bytes.clone();
        let at = other_kdf
            .windows(KDF_NAME.len())
            .position(|window| window == KDF_NAME.as_bytes())
            .unwrap();
        other_kdf[at] = b'b';
        assert_eq!(
            open_backup(&other_kdf, PASS).unwrap_err(),
            BackupError::UnsupportedKdf
        );
    }

    #[test]
    fn non_canonical_headers_and_bad_bounds_are_rejected() {
        let seed = [5u8; 32];
        let created = fast(&seed, None).unwrap();
        let header_bytes = split_envelope(&created.bytes).unwrap();
        let value: ciborium::Value = ciborium::from_reader(header_bytes).unwrap();
        let mut reordered = value;
        if let ciborium::Value::Map(entries) = &mut reordered {
            entries.reverse();
        }
        let mut non_canonical = Vec::new();
        ciborium::into_writer(&reordered, &mut non_canonical).unwrap();
        let mut envelope = Vec::new();
        envelope.extend_from_slice(MAGIC);
        envelope.extend_from_slice(&(non_canonical.len() as u32).to_be_bytes());
        envelope.extend_from_slice(&non_canonical);
        envelope.extend_from_slice(&created.bytes[created.bytes.len() - 48..]);
        assert!(matches!(
            open_backup(&envelope, PASS).unwrap_err(),
            BackupError::Malformed(_)
        ));

        // A header with a short salt is a structural parameter error.
        let mut header = decode_header(header_bytes).unwrap();
        header.salt.truncate(8);
        let short = encode_header(&header).unwrap();
        let mut envelope = Vec::new();
        envelope.extend_from_slice(MAGIC);
        envelope.extend_from_slice(&(short.len() as u32).to_be_bytes());
        envelope.extend_from_slice(&short);
        envelope.extend_from_slice(&created.bytes[created.bytes.len() - 48..]);
        assert_eq!(
            open_backup(&envelope, PASS).unwrap_err(),
            BackupError::BadParams("salt must be 16 bytes")
        );
    }

    #[test]
    fn passphrase_label_and_size_bounds_are_enforced() {
        let seed = [6u8; 32];
        assert!(matches!(
            create_backup(
                &seed,
                Identity::from_seed(&seed).node_id(),
                None,
                b"short",
                1
            )
            .unwrap_err(),
            BackupError::BadPassphrase(_)
        ));
        let long = vec![b'x'; MAX_PASSPHRASE_BYTES + 1];
        assert!(matches!(
            create_backup(&seed, Identity::from_seed(&seed).node_id(), None, &long, 1).unwrap_err(),
            BackupError::BadPassphrase(_)
        ));
        let long_label = "x".repeat(MAX_LABEL_CHARS + 1);
        assert!(matches!(
            create_backup(
                &seed,
                Identity::from_seed(&seed).node_id(),
                Some(&long_label),
                PASS,
                1
            )
            .unwrap_err(),
            BackupError::BadParams(_)
        ));
        assert_eq!(
            open_backup(&vec![0u8; MAX_BACKUP_BYTES + 1], PASS).unwrap_err(),
            BackupError::TooLarge
        );
    }

    #[test]
    fn rate_limiter_caps_attempts_and_reports_a_retry() {
        let limiter = RateLimiter::new();
        for _ in 0..RATE_LIMIT {
            limiter.check().expect("within the window");
        }
        match limiter.check().unwrap_err() {
            BackupError::RateLimited { retry_after_ms } => {
                assert!(retry_after_ms > 0);
                assert!(retry_after_ms <= RATE_WINDOW.as_millis() as u64);
            }
            other => panic!("expected rate limit, got {other:?}"),
        }
    }
}
