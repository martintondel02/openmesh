//! Mirror configuration/state persistence and the dedicated mirror key (pages-mirroring.md §2,
//! §6.1, §7.1).
//!
//! * The config and the metadata-only state live in `<data-dir>/pages-mirror.json` (mode 0600):
//!   config keys at the top level and a `state` object alongside them. Unknown top-level keys are
//!   ignored by the config parser, as §2.2 requires.
//! * The dedicated Ed25519 mirror key lives in `<data-dir>/pages-mirror.key` (mode 0600). It is
//!   sealed with the operator key from `OPENMESH_IDENTITY_KEY_FILE` using the ADR-0014
//!   XChaCha20-Poly1305 envelope construction. Without an operator key the bridge refuses to
//!   create a mirror key; there is no plaintext fallback.
//! * Page text and fetched HTML never appear in this state. Validators (ETag/Last-Modified) and
//!   the raw source hash are local audit metadata and are never signed or logged with values.

use std::collections::BTreeMap;
use std::fmt;
use std::path::{Path, PathBuf};

use chacha20poly1305::{KeyInit, aead::Aead};
use rand::RngCore;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use openmesh_core::Identity;
use openmesh_core::pages::SiteKey;

use crate::mirror::config::{MIRROR_CONFIG_FILE, MIRROR_KEY_FILE, MirrorConfig};

const STATE_VERSION: u32 = 1;
const ENVELOPE_MAGIC: [u8; 8] = *b"OMMIRROR";
const ENVELOPE_VERSION: u8 = 1;
const ENVELOPE_SCHEME: u8 = 1;
const ENVELOPE_SALT_LEN: usize = 16;
const ENVELOPE_NONCE_LEN: usize = 24;
const ENVELOPE_HEADER_LEN: usize = ENVELOPE_MAGIC.len() + 2 + ENVELOPE_SALT_LEN;
const ENVELOPE_LEN: usize = ENVELOPE_HEADER_LEN + ENVELOPE_NONCE_LEN + 32 + 16;
const ENVELOPE_KDF_INFO: &[u8] = b"openmesh/v1/mirror-kek";

/// Environment variable naming the operator key file (the same one as the identity seed).
pub const OPERATOR_KEY_FILE_ENV: &str = "OPENMESH_IDENTITY_KEY_FILE";

/// A stable mirror state/key error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MirrorStateError {
    /// Stable machine-readable code.
    pub code: &'static str,
    /// Plain-language detail (never contains key material or page text).
    pub message: String,
}

impl MirrorStateError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl fmt::Display for MirrorStateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MirrorStateError {}

/// One locally retained signed mirror manifest record (current or previous).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PublishedManifest {
    /// Manifest version.
    pub version: u64,
    /// Publication time from the signed body.
    pub updated_ms: u64,
    /// `SHA-256(body_bytes)` as lowercase hex.
    pub body_hash: String,
    /// Exact canonical-CBOR body bytes as lowercase hex (for unchanged-set comparison).
    pub body_hex: String,
    /// Exact signed `ManifestEnvelope` bytes as lowercase hex (cache-clear republish).
    pub envelope_hex: String,
    /// Number of pages in this version.
    pub page_count: usize,
    /// Sum of declared page bytes.
    pub page_bytes: u64,
    /// When this version was stored locally.
    pub stored_ms: u64,
}

impl PublishedManifest {
    /// Decode the retained signed envelope bytes.
    pub fn envelope(&self) -> Option<Vec<u8>> {
        decode_hex(&self.envelope_hex)
    }

    /// Decode the retained canonical body bytes.
    pub fn body(&self) -> Option<Vec<u8>> {
        decode_hex(&self.body_hex)
    }
}

/// Per-entry local metadata. Nothing here is signed or ever published as page text.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MirrorEntryState {
    /// Config id.
    pub id: String,
    /// Page path.
    pub path: String,
    /// Canonical source URL (public provenance; no query/credentials by policy).
    pub source_url: String,
    /// Last completed refresh attempt.
    pub last_checked_ms: u64,
    /// Last successful fetch (200/304).
    pub last_success_ms: u64,
    /// Next scheduled check.
    pub next_check_ms: u64,
    /// Stable last error code, never a body.
    pub last_error: Option<String>,
    /// Consecutive failed attempts.
    pub consecutive_failures: u32,
    /// SHA-256 of the last fetched raw HTML (local audit only).
    pub source_sha256: Option<String>,
    /// Last source body size in bytes.
    pub source_bytes: u64,
    /// Last published page size in bytes.
    pub output_bytes: u64,
    /// Conditional-GET validator (local only).
    pub etag: Option<String>,
    /// Conditional-GET validator (local only).
    pub last_modified: Option<String>,
    /// Source answered 404/410; the saved copy is kept and labelled.
    pub source_gone: bool,
    /// Seven consecutive failures reached; show "source unavailable".
    pub stale: bool,
    /// Last published mirror version that included this entry.
    pub published_version: u64,
    /// Last published body hash that included this entry.
    pub published_body_hash: Option<String>,
    /// Last manual refresh time (for the per-entry 60 s floor).
    pub manual_last_ms: u64,
}

/// A staged takedown awaiting its purge deadline.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TakedownState {
    /// When the courtesy version was published (or the entry removed if publishing failed).
    pub since_ms: u64,
    /// When the site and its blocks may be purged.
    pub purge_after_ms: u64,
    /// The removed entry's source URL, kept as provenance for the courtesy version.
    pub source_url: String,
    /// Courtesy version, when a key was available to sign it.
    pub version: Option<u64>,
}

/// Metadata-only mirror state (persisted next to the config).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MirrorState {
    /// State schema version.
    pub state_version: u32,
    /// Public 64-hex mirror site key, once created.
    pub mirror_site_key: Option<String>,
    /// Persistent last published mirror version (independent of the page cache).
    pub version_counter: u64,
    /// Current signed manifest record.
    pub published: Option<PublishedManifest>,
    /// Previous signed manifest record (max_versions=2).
    pub previous: Option<PublishedManifest>,
    /// Per-entry metadata keyed by id.
    pub entries: BTreeMap<String, MirrorEntryState>,
    /// Staged takedown, when one is pending.
    pub takedown: Option<TakedownState>,
    /// Rolling manual-refresh timestamps (global budget).
    pub manual_refresh_history_ms: Vec<u64>,
}

impl Default for MirrorState {
    fn default() -> Self {
        Self {
            state_version: STATE_VERSION,
            mirror_site_key: None,
            version_counter: 0,
            published: None,
            previous: None,
            entries: BTreeMap::new(),
            takedown: None,
            manual_refresh_history_ms: Vec::new(),
        }
    }
}

impl MirrorState {
    /// Look up one entry's metadata.
    pub fn entry(&self, id: &str) -> Option<&MirrorEntryState> {
        self.entries.get(id)
    }

    /// Look up one entry's metadata mutably, creating a default record.
    pub fn entry_mut(&mut self, id: &str) -> &mut MirrorEntryState {
        self.entries
            .entry(id.to_string())
            .or_insert_with(|| MirrorEntryState {
                id: id.to_string(),
                ..MirrorEntryState::default()
            })
    }

    /// Keep the per-entry records in sync with the configured entry ids (orphans are retained
    /// until an explicit purge so a staged takedown keeps its provenance).
    pub fn sync_config(&mut self, config: &MirrorConfig) {
        for entry in &config.entries {
            let state = self.entry_mut(&entry.id);
            state.id = entry.id.clone();
            state.path = entry.path.clone();
            state.source_url = entry.source_url.clone();
        }
    }

    /// Recover the version counter from a cached site record if local state lost it.
    pub fn recover_counter(&mut self, cached_version: Option<u64>) {
        if let Some(cached_version) = cached_version {
            self.version_counter = self.version_counter.max(cached_version);
        }
        if let Some(published) = &self.published {
            self.version_counter = self.version_counter.max(published.version);
        }
        if let Some(previous) = &self.previous {
            self.version_counter = self.version_counter.max(previous.version);
        }
    }

    /// Record one newly published version and retain at most `max_versions` records.
    pub fn record_manifest(&mut self, published: PublishedManifest, max_versions: usize) {
        self.version_counter = self.version_counter.max(published.version);
        self.previous = self.published.take();
        self.published = Some(published);
        if max_versions <= 1 {
            self.previous = None;
        }
    }

    /// Drop a purged entry's metadata.
    pub fn remove_entry(&mut self, id: &str) {
        self.entries.remove(id);
    }

    /// `true` when the current retained envelope still covers this entry path.
    pub fn published_covers(&self, path: &str) -> bool {
        self.published
            .as_ref()
            .and_then(|published| published.body())
            .and_then(|body| openmesh_core::services::cbor_from_bytes::<Vec<u8>>(&body).ok())
            .is_some_and(|_| {
                self.entries
                    .values()
                    .any(|entry| entry.path == path && entry.published_version > 0)
            })
    }
}

/// Config + state as stored on disk.
#[derive(Clone, Debug)]
pub struct MirrorFile {
    /// Validated configuration.
    pub config: MirrorConfig,
    /// Metadata-only state.
    pub state: MirrorState,
}

/// Load `<data-dir>/pages-mirror.json`, returning the disabled default when it does not exist.
///
/// A malformed document is an error: the caller keeps the previous working config (at startup it
/// stays disabled) rather than applying a partial one.
pub fn load_mirror_file(
    data_dir: &Path,
    default_operator: &str,
) -> Result<MirrorFile, MirrorStateError> {
    let path = data_dir.join(MIRROR_CONFIG_FILE);
    let bytes = match std::fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(MirrorFile {
                config: MirrorConfig::disabled_for(default_operator),
                state: MirrorState::default(),
            });
        }
        Err(error) => {
            return Err(MirrorStateError::new(
                "config_unreadable",
                format!("cannot read {}: {error}", path.display()),
            ));
        }
    };
    let value: Value = serde_json::from_slice(&bytes).map_err(|error| {
        MirrorStateError::new(
            "invalid_config",
            format!("mirror config is not valid JSON: {error}"),
        )
    })?;
    let Value::Object(mut object) = value else {
        return Err(MirrorStateError::new(
            "invalid_config",
            "mirror config must be a JSON object",
        ));
    };
    let state_value = object.remove("state");
    let config: MirrorConfig = serde_json::from_value(Value::Object(object)).map_err(|error| {
        MirrorStateError::new(
            "invalid_config",
            format!("mirror config has a malformed known key: {error}"),
        )
    })?;
    let config = config.validate(default_operator).map_err(|error| {
        MirrorStateError::new(
            "invalid_config",
            format!(
                "mirror config validation failed ({}): {}",
                error.code, error.message
            ),
        )
    })?;
    let state = match state_value {
        Some(value) => serde_json::from_value(value).map_err(|error| {
            MirrorStateError::new(
                "invalid_state",
                format!("mirror state is malformed: {error}"),
            )
        })?,
        None => MirrorState::default(),
    };
    if state.state_version != STATE_VERSION {
        return Err(MirrorStateError::new(
            "invalid_state",
            format!(
                "mirror state version {} is not supported",
                state.state_version
            ),
        ));
    }
    Ok(MirrorFile { config, state })
}

/// Write config + state atomically with mode 0600.
pub fn save_mirror_file(
    data_dir: &Path,
    config: &MirrorConfig,
    state: &MirrorState,
) -> Result<(), MirrorStateError> {
    let path = data_dir.join(MIRROR_CONFIG_FILE);
    let mut object = match serde_json::to_value(config) {
        Ok(Value::Object(object)) => object,
        Ok(_) | Err(_) => {
            return Err(MirrorStateError::new(
                "invalid_config",
                "mirror config could not be serialized",
            ));
        }
    };
    let state_value = serde_json::to_value(state).map_err(|error| {
        MirrorStateError::new(
            "invalid_state",
            format!("mirror state could not be serialized: {error}"),
        )
    })?;
    object.insert("state".to_string(), state_value);
    let body = serde_json::to_vec_pretty(&Value::Object(object)).map_err(|error| {
        MirrorStateError::new(
            "invalid_state",
            format!("mirror config could not be encoded: {error}"),
        )
    })?;
    crate::fsutil::write_private_atomic(&path, &body).map_err(|error| {
        MirrorStateError::new(
            "state_write_failed",
            format!("cannot write {}: {error}", path.display()),
        )
    })
}

/// Build a state JSON object without touching disk (tests and the REST payload).
pub fn state_object(config: &MirrorConfig, state: &MirrorState) -> Map<String, Value> {
    match serde_json::to_value(config) {
        Ok(Value::Object(mut object)) => {
            if let Ok(value) = serde_json::to_value(state) {
                object.insert("state".to_string(), value);
            }
            object
        }
        _ => Map::new(),
    }
}

fn decode_hex(value: &str) -> Option<Vec<u8>> {
    if value.is_empty() || value.len() % 2 != 0 {
        return None;
    }
    hex::decode(value).ok()
}

/// The dedicated mirror signing key (never the node identity seed).
#[derive(Clone)]
pub struct MirrorKey {
    identity: Identity,
}

impl fmt::Debug for MirrorKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MirrorKey")
            .field("site", &self.site_hex())
            .finish_non_exhaustive()
    }
}

impl MirrorKey {
    fn from_seed(seed: &[u8; 32]) -> Self {
        Self {
            identity: Identity::from_seed(seed),
        }
    }

    /// The mirror site public key.
    pub fn site(&self) -> SiteKey {
        SiteKey::from_identity(&self.identity)
    }

    /// Public 64-hex site key (safe to expose).
    pub fn site_hex(&self) -> String {
        self.site().to_hex()
    }

    /// Borrow the signing identity (never exposed through the API).
    pub fn identity(&self) -> &Identity {
        &self.identity
    }
}

/// File-backed mirror key store.
#[derive(Clone, Debug)]
pub struct MirrorKeyStore {
    path: PathBuf,
    operator_key_path: Option<PathBuf>,
}

impl MirrorKeyStore {
    /// Use `<data-dir>/pages-mirror.key` and an explicit operator key file (tests).
    pub fn new(data_dir: &Path, operator_key_path: Option<PathBuf>) -> Self {
        Self {
            path: data_dir.join(MIRROR_KEY_FILE),
            operator_key_path,
        }
    }

    /// Use the environment's operator key file (`OPENMESH_IDENTITY_KEY_FILE`).
    pub fn from_env(data_dir: &Path) -> Self {
        let operator_key_path = std::env::var_os(OPERATOR_KEY_FILE_ENV)
            .filter(|value| !value.is_empty())
            .map(PathBuf::from);
        Self::new(data_dir, operator_key_path)
    }

    /// Path of the sealed mirror key file.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// True when an operator key file is configured (the mirror key can be created/opened).
    pub fn has_operator_key(&self) -> bool {
        self.operator_key_path.is_some()
    }

    /// Load the mirror key if it exists. A sealed key without the operator key fails closed.
    pub fn load(&self) -> Result<Option<MirrorKey>, MirrorStateError> {
        let bytes = match std::fs::read(&self.path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(MirrorStateError::new(
                    "key_unreadable",
                    format!("cannot read {}: {error}", self.path.display()),
                ));
            }
        };
        if !bytes.starts_with(&ENVELOPE_MAGIC) {
            return Err(MirrorStateError::new(
                "key_plaintext",
                format!(
                    "{} is not a sealed mirror key; refusing a plaintext mirror secret",
                    self.path.display()
                ),
            ));
        }
        let material = self.operator_key_material()?.ok_or_else(|| {
            MirrorStateError::new(
                "operator_key_required",
                format!(
                    "the mirror key is sealed; set {OPERATOR_KEY_FILE_ENV} to the key file that \
                     sealed it"
                ),
            )
        })?;
        let seed = zeroize::Zeroizing::new(open_envelope(&bytes, &material)?);
        Ok(Some(MirrorKey::from_seed(&seed)))
    }

    /// Load or create the mirror key. Creation requires the operator key file (fail closed).
    pub fn load_or_create(&self) -> Result<MirrorKey, MirrorStateError> {
        if let Some(key) = self.load()? {
            return Ok(key);
        }
        let material = self.operator_key_material()?.ok_or_else(|| {
            MirrorStateError::new(
                "operator_key_required",
                format!(
                    "refusing to create a plaintext mirror key; set {OPERATOR_KEY_FILE_ENV} to a \
                     32-byte (or 64-hex) operator key file"
                ),
            )
        })?;
        let mut seed = zeroize::Zeroizing::new([0u8; 32]);
        rand::rngs::OsRng.fill_bytes(seed.as_mut());
        let envelope = seal_envelope(&seed, &material)?;
        crate::fsutil::write_private_atomic(&self.path, &envelope).map_err(|error| {
            MirrorStateError::new(
                "key_write_failed",
                format!("cannot write {}: {error}", self.path.display()),
            )
        })?;
        Ok(MirrorKey::from_seed(&seed))
    }

    fn operator_key_material(&self) -> Result<Option<Vec<u8>>, MirrorStateError> {
        let Some(path) = &self.operator_key_path else {
            return Ok(None);
        };
        let bytes = std::fs::read(path).map_err(|error| {
            MirrorStateError::new(
                "operator_key_unreadable",
                format!("cannot read operator key {}: {error}", path.display()),
            )
        })?;
        parse_key_material(&bytes).map(Some).map_err(|error| {
            MirrorStateError::new(
                "operator_key_invalid",
                format!("invalid operator key {}: {error}", path.display()),
            )
        })
    }
}

fn parse_key_material(bytes: &[u8]) -> Result<Vec<u8>, &'static str> {
    let trimmed = bytes.trim_ascii();
    if trimmed.len() == 32 {
        return Ok(trimmed.to_vec());
    }
    if trimmed.len() == 64 {
        let text = std::str::from_utf8(trimmed).map_err(|_| "key is not UTF-8 hex")?;
        return hex::decode(text).map_err(|_| "key is not valid hex");
    }
    Err("key must be 32 raw bytes or 64 hex characters")
}

fn envelope_header(salt: &[u8; ENVELOPE_SALT_LEN]) -> [u8; ENVELOPE_HEADER_LEN] {
    let mut header = [0u8; ENVELOPE_HEADER_LEN];
    header[..8].copy_from_slice(&ENVELOPE_MAGIC);
    header[8] = ENVELOPE_VERSION;
    header[9] = ENVELOPE_SCHEME;
    header[10..].copy_from_slice(salt);
    header
}

fn envelope_key(
    material: &[u8],
    salt: &[u8; ENVELOPE_SALT_LEN],
) -> Result<[u8; 32], MirrorStateError> {
    let hkdf = hkdf::Hkdf::<sha2::Sha256>::new(Some(salt), material);
    let mut key = [0u8; 32];
    hkdf.expand(ENVELOPE_KDF_INFO, &mut key)
        .map_err(|_| MirrorStateError::new("key_invalid", "cannot derive mirror key"))?;
    Ok(key)
}

fn seal_envelope(seed: &[u8; 32], material: &[u8]) -> Result<Vec<u8>, MirrorStateError> {
    let mut salt = [0u8; ENVELOPE_SALT_LEN];
    let mut nonce = [0u8; ENVELOPE_NONCE_LEN];
    rand::rngs::OsRng.fill_bytes(&mut salt);
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let header = envelope_header(&salt);
    let key = zeroize::Zeroizing::new(envelope_key(material, &salt)?);
    let cipher = chacha20poly1305::XChaCha20Poly1305::new(key.as_slice().into());
    let sealed = cipher
        .encrypt(
            chacha20poly1305::XNonce::from_slice(&nonce),
            chacha20poly1305::aead::Payload {
                msg: seed,
                aad: &header,
            },
        )
        .map_err(|_| MirrorStateError::new("key_invalid", "cannot seal the mirror key"))?;
    let mut envelope = Vec::with_capacity(ENVELOPE_LEN);
    envelope.extend_from_slice(&header);
    envelope.extend_from_slice(&nonce);
    envelope.extend_from_slice(&sealed);
    Ok(envelope)
}

fn open_envelope(bytes: &[u8], material: &[u8]) -> Result<[u8; 32], MirrorStateError> {
    if bytes.len() != ENVELOPE_LEN {
        return Err(MirrorStateError::new(
            "key_invalid",
            "mirror key envelope has an unexpected length",
        ));
    }
    if bytes[8] != ENVELOPE_VERSION || bytes[9] != ENVELOPE_SCHEME {
        return Err(MirrorStateError::new(
            "key_invalid",
            "mirror key envelope version/scheme is not supported",
        ));
    }
    let salt: [u8; ENVELOPE_SALT_LEN] = bytes[10..ENVELOPE_HEADER_LEN]
        .try_into()
        .map_err(|_| MirrorStateError::new("key_invalid", "mirror key envelope salt"))?;
    let header = envelope_header(&salt);
    let nonce = &bytes[ENVELOPE_HEADER_LEN..ENVELOPE_HEADER_LEN + ENVELOPE_NONCE_LEN];
    let key = zeroize::Zeroizing::new(envelope_key(material, &salt)?);
    let cipher = chacha20poly1305::XChaCha20Poly1305::new(key.as_slice().into());
    let plaintext = cipher
        .decrypt(
            chacha20poly1305::XNonce::from_slice(nonce),
            chacha20poly1305::aead::Payload {
                msg: &bytes[ENVELOPE_HEADER_LEN + ENVELOPE_NONCE_LEN..],
                aad: &header,
            },
        )
        .map_err(|_| {
            MirrorStateError::new(
                "key_wrong",
                "wrong operator key or tampered mirror key envelope",
            )
        })?;
    plaintext
        .as_slice()
        .try_into()
        .map_err(|_| MirrorStateError::new("key_invalid", "mirror key has the wrong length"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn write_operator_key(dir: &TempDir) -> PathBuf {
        let path = dir.path().join("operator.key");
        std::fs::write(&path, [0x42u8; 32]).unwrap();
        path
    }

    #[test]
    fn state_roundtrips_atomically_with_mode_0600() {
        let dir = TempDir::new().unwrap();
        let mut config = MirrorConfig::disabled_for("bridge");
        config.allow_hosts = vec!["example.org".into()];
        config.entries.push(crate::mirror::config::MirrorEntry {
            id: "index".into(),
            path: "index".into(),
            source_url: "https://example.org/".into(),
            enabled: true,
            refresh_s: 0,
        });
        let config = config.validate("bridge").unwrap();
        let mut state = MirrorState {
            version_counter: 7,
            ..MirrorState::default()
        };
        state.entry_mut("index").last_success_ms = 1234;
        save_mirror_file(dir.path(), &config, &state).unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(dir.path().join(MIRROR_CONFIG_FILE))
                .unwrap()
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o600);
        }

        let loaded = load_mirror_file(dir.path(), "bridge").unwrap();
        assert_eq!(loaded.config.entries[0].source_url, "https://example.org/");
        assert_eq!(loaded.state.version_counter, 7);
        assert_eq!(loaded.state.entries["index"].last_success_ms, 1234);
    }

    #[test]
    fn invalid_config_and_state_fail_closed() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join(MIRROR_CONFIG_FILE),
            br#"{"version":2,"enabled":false}"#,
        )
        .unwrap();
        assert_eq!(
            load_mirror_file(dir.path(), "bridge").unwrap_err().code,
            "invalid_config"
        );

        std::fs::write(
            dir.path().join(MIRROR_CONFIG_FILE),
            br#"{"version":1,"enabled":false,"state":{"state_version":99}}"#,
        )
        .unwrap();
        assert_eq!(
            load_mirror_file(dir.path(), "bridge").unwrap_err().code,
            "invalid_state"
        );
    }

    #[test]
    fn mirror_key_requires_operator_key_and_is_sealed() {
        let dir = TempDir::new().unwrap();
        let store = MirrorKeyStore::new(dir.path(), None);
        assert_eq!(
            store.load_or_create().unwrap_err().code,
            "operator_key_required"
        );
        assert!(!dir.path().join(MIRROR_KEY_FILE).exists());

        let operator = write_operator_key(&dir);
        let store = MirrorKeyStore::new(dir.path(), Some(operator.clone()));
        let key = store.load_or_create().unwrap();
        let site = key.site_hex();
        assert_eq!(site.len(), 64);
        let bytes = std::fs::read(dir.path().join(MIRROR_KEY_FILE)).unwrap();
        assert!(bytes.starts_with(&ENVELOPE_MAGIC));
        assert!(!bytes.windows(32).any(|window| window == [0x42u8; 32]));

        // Reload with the same operator key is stable.
        let again = store.load_or_create().unwrap();
        assert_eq!(again.site_hex(), site);

        // A different operator key fails closed.
        let other = dir.path().join("other.key");
        std::fs::write(&other, [0x24u8; 32]).unwrap();
        let wrong = MirrorKeyStore::new(dir.path(), Some(other));
        assert_eq!(wrong.load().unwrap_err().code, "key_wrong");

        // No operator key at all: the sealed key cannot be opened.
        let none = MirrorKeyStore::new(dir.path(), None);
        assert_eq!(none.load().unwrap_err().code, "operator_key_required");
    }

    #[test]
    fn plaintext_mirror_key_is_refused() {
        let dir = TempDir::new().unwrap();
        std::fs::write(
            dir.path().join(MIRROR_KEY_FILE),
            format!("{}\n", hex::encode([7u8; 32])),
        )
        .unwrap();
        let store = MirrorKeyStore::new(dir.path(), Some(write_operator_key(&dir)));
        assert_eq!(store.load().unwrap_err().code, "key_plaintext");
    }

    #[test]
    fn version_counter_is_independent_of_cache_and_recovers() {
        let mut state = MirrorState::default();
        assert_eq!(state.version_counter, 0);
        state.recover_counter(Some(5));
        assert_eq!(state.version_counter, 5);
        state.record_manifest(
            PublishedManifest {
                version: 6,
                ..PublishedManifest::default()
            },
            2,
        );
        state.record_manifest(
            PublishedManifest {
                version: 7,
                ..PublishedManifest::default()
            },
            2,
        );
        assert_eq!(state.version_counter, 7);
        assert_eq!(state.published.as_ref().unwrap().version, 7);
        assert_eq!(state.previous.as_ref().unwrap().version, 6);
        state.record_manifest(
            PublishedManifest {
                version: 8,
                ..PublishedManifest::default()
            },
            1,
        );
        assert!(state.previous.is_none());
        assert_eq!(state.version_counter, 8);
    }
}
