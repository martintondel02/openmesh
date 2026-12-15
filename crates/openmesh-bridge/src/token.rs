//! Bridge auth token handling.
//!
//! The token is generated on first run and written to `~/.config/openmesh/bridge-token`
//! (mode 0600 on Unix). Clients present it as `Authorization: Bearer <token>` for REST or
//! `?token=<token>` on the WebSocket URL; `GET /api/health` is public.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use chacha20poly1305::{KeyInit, aead::Aead};
use rand::RngCore;

/// Default token location: `$XDG_CONFIG_HOME/openmesh/bridge-token` or `~/.config/...`.
pub fn default_token_path() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(dir).join("openmesh").join("bridge-token")
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(home)
            .join(".config")
            .join("openmesh")
            .join("bridge-token")
    } else {
        PathBuf::from(".config")
            .join("openmesh")
            .join("bridge-token")
    }
}

/// Default data directory: `$XDG_DATA_HOME/openmesh` or `~/.local/share/openmesh`.
pub fn default_data_dir() -> PathBuf {
    if let Some(dir) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(dir).join("openmesh")
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        PathBuf::from(home)
            .join(".local")
            .join("share")
            .join("openmesh")
    } else {
        PathBuf::from(".openmesh")
    }
}

/// Generate a fresh 32-byte token, hex encoded (64 characters).
pub fn generate_token() -> String {
    let mut bytes = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut bytes);
    hex::encode(bytes)
}

/// Load the token at `path`, creating it (and its parent directory) on first run.
pub fn load_or_create(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(content) => {
            let token = content.trim().to_string();
            if token.len() >= 32 {
                return Ok(token);
            }
            tracing::warn!(path = %path.display(), "token file too short, regenerating");
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => {
            return Err(e).with_context(|| format!("reading token file {}", path.display()));
        }
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)
            .with_context(|| format!("creating token dir {}", parent.display()))?;
    }
    let token = generate_token();
    std::fs::write(path, format!("{token}\n"))
        .with_context(|| format!("writing token file {}", path.display()))?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
    }
    tracing::info!(path = %path.display(), "generated new bridge API token");
    Ok(token)
}

/// Magic prefix of the encrypted identity envelope (`openmesh-identity-v2`).
const ENVELOPE_MAGIC: [u8; 8] = *b"OMSEEDV2";
/// Envelope format version.
const ENVELOPE_VERSION: u8 = 2;
/// Envelope scheme: HKDF-SHA256 derived key + XChaCha20-Poly1305.
const ENVELOPE_SCHEME: u8 = 1;
const ENVELOPE_SALT_LEN: usize = 16;
const ENVELOPE_NONCE_LEN: usize = 24;
const ENVELOPE_HEADER_LEN: usize = ENVELOPE_MAGIC.len() + 2 + ENVELOPE_SALT_LEN;
const ENVELOPE_LEN: usize = ENVELOPE_HEADER_LEN + ENVELOPE_NONCE_LEN + 32 + 16;
/// Environment variable pointing at the envelope key file (systemd `LoadCredential=` / Docker
/// secret). Contains 32 raw bytes or 64 hex characters.
pub const IDENTITY_KEY_FILE_ENV: &str = "OPENMESH_IDENTITY_KEY_FILE";
const ENVELOPE_KDF_INFO: &[u8] = b"openmesh/v1/identity-kek";

/// Read the operator-provided envelope key material, if configured.
fn identity_key_material() -> Result<Option<Vec<u8>>> {
    let Some(path) = std::env::var_os(IDENTITY_KEY_FILE_ENV).filter(|value| !value.is_empty())
    else {
        return Ok(None);
    };
    let path = PathBuf::from(path);
    let bytes =
        std::fs::read(&path).with_context(|| format!("reading identity key {}", path.display()))?;
    let material = parse_key_material(&bytes)
        .with_context(|| format!("invalid identity key {}", path.display()))?;
    Ok(Some(material))
}

/// Parse key material: 32 raw bytes or 64 hex characters (surrounding whitespace allowed).
fn parse_key_material(bytes: &[u8]) -> Result<Vec<u8>> {
    let trimmed: Vec<u8> = bytes
        .iter()
        .copied()
        .skip_while(|byte| byte.is_ascii_whitespace())
        .collect();
    let trimmed: Vec<u8> = trimmed
        .into_iter()
        .rev()
        .skip_while(|byte| byte.is_ascii_whitespace())
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect();
    if trimmed.len() == 32 {
        return Ok(trimmed);
    }
    if trimmed.len() == 64 {
        let text = std::str::from_utf8(&trimmed).context("identity key hex is not UTF-8")?;
        return hex::decode(text).context("identity key is not valid hex");
    }
    anyhow::bail!(
        "identity key must be 32 raw bytes or 64 hex characters (got {} bytes)",
        trimmed.len()
    );
}

/// Envelope header bytes, also used as AEAD associated data.
fn envelope_header(salt: &[u8; ENVELOPE_SALT_LEN]) -> [u8; ENVELOPE_HEADER_LEN] {
    let mut header = [0u8; ENVELOPE_HEADER_LEN];
    header[..8].copy_from_slice(&ENVELOPE_MAGIC);
    header[8] = ENVELOPE_VERSION;
    header[9] = ENVELOPE_SCHEME;
    header[10..].copy_from_slice(salt);
    header
}

fn envelope_key(material: &[u8], salt: &[u8; ENVELOPE_SALT_LEN]) -> Result<[u8; 32]> {
    let hkdf = hkdf::Hkdf::<sha2::Sha256>::new(Some(salt), material);
    let mut key = [0u8; 32];
    hkdf.expand(ENVELOPE_KDF_INFO, &mut key)
        .map_err(|_| anyhow::anyhow!("deriving identity envelope key"))?;
    Ok(key)
}

/// Seal the seed: encrypted envelope when key material is configured, hex plaintext otherwise.
fn seal_seed(seed: &[u8; 32], material: Option<&[u8]>) -> Result<Vec<u8>> {
    let Some(material) = material else {
        return Ok(format!("{}\n", hex::encode(seed)).into_bytes());
    };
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
        .map_err(|_| anyhow::anyhow!("encrypting identity seed"))?;
    let mut envelope = Vec::with_capacity(ENVELOPE_LEN);
    envelope.extend_from_slice(&header);
    envelope.extend_from_slice(&nonce);
    envelope.extend_from_slice(&sealed);
    Ok(envelope)
}

/// Open an encrypted envelope, returning the seed. Wrong/missing keys and tampering fail closed.
fn open_envelope(bytes: &[u8], material: &[u8]) -> Result<[u8; 32]> {
    if bytes.len() != ENVELOPE_LEN || !bytes.starts_with(&ENVELOPE_MAGIC) {
        anyhow::bail!("identity envelope has an unexpected format");
    }
    if bytes[8] != ENVELOPE_VERSION || bytes[9] != ENVELOPE_SCHEME {
        anyhow::bail!(
            "identity envelope version/scheme {} / {} is not supported",
            bytes[8],
            bytes[9]
        );
    }
    let header = envelope_header(bytes[10..ENVELOPE_HEADER_LEN].try_into()?);
    let nonce = &bytes[ENVELOPE_HEADER_LEN..ENVELOPE_HEADER_LEN + ENVELOPE_NONCE_LEN];
    let key = zeroize::Zeroizing::new(envelope_key(
        material,
        &bytes[10..ENVELOPE_HEADER_LEN].try_into()?,
    )?);
    let cipher = chacha20poly1305::XChaCha20Poly1305::new(key.as_slice().into());
    let plaintext = cipher
        .decrypt(
            chacha20poly1305::XNonce::from_slice(nonce),
            chacha20poly1305::aead::Payload {
                msg: &bytes[ENVELOPE_HEADER_LEN + ENVELOPE_NONCE_LEN..],
                aad: &header,
            },
        )
        .map_err(|_| anyhow::anyhow!("wrong key or tampered identity envelope"))?;
    let seed: [u8; 32] = plaintext
        .as_slice()
        .try_into()
        .map_err(|_| anyhow::anyhow!("identity envelope payload has the wrong length"))?;
    // The plaintext buffer is dropped here; the returned seed is the caller's responsibility.
    Ok(seed)
}

fn decode_plaintext_seed(content: &[u8]) -> Result<[u8; 32]> {
    let trimmed = std::str::from_utf8(content)
        .ok()
        .map(str::trim)
        .unwrap_or_default();
    let bytes = hex::decode(trimmed).context("identity seed is not valid hex")?;
    <[u8; 32]>::try_from(bytes.as_slice()).context("identity seed must be 32 bytes")
}

/// Load a 32-byte identity seed from `path`, creating one on first run.
///
/// Plaintext v1 hex files are migrated to the encrypted envelope when `OPENMESH_IDENTITY_KEY_FILE`
/// is configured; an unreadable or encrypted seed is never replaced by a new identity.
pub fn load_or_create_seed(path: &Path) -> Result<[u8; 32]> {
    let material = identity_key_material()?;
    load_or_create_seed_with_material(path, material.as_deref())
}

fn load_or_create_seed_with_material(path: &Path, material: Option<&[u8]>) -> Result<[u8; 32]> {
    match std::fs::read(path) {
        Ok(bytes) => {
            if bytes.starts_with(&ENVELOPE_MAGIC) {
                let Some(material) = material else {
                    anyhow::bail!(
                        "identity seed {} is encrypted; set {IDENTITY_KEY_FILE_ENV} to the key file \
                         that sealed it (the seed is never rotated automatically)",
                        path.display()
                    );
                };
                return open_envelope(&bytes, material).with_context(|| {
                    format!(
                        "decrypting identity seed {} (wrong key or tampered envelope)",
                        path.display()
                    )
                });
            }
            let seed = decode_plaintext_seed(&bytes).with_context(|| {
                format!(
                    "invalid identity seed file {}; refusing to replace an existing identity",
                    path.display()
                )
            })?;
            if material.is_some() {
                write_seed_with_material(path, &seed, material)?;
                tracing::info!(
                    path = %path.display(),
                    "migrated identity seed to the encrypted envelope"
                );
            }
            Ok(seed)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            let seed = new_seed();
            if material.is_none() {
                tracing::warn!(
                    path = %path.display(),
                    "identity seed is stored unencrypted; set {IDENTITY_KEY_FILE_ENV} to a 32-byte \
                     (or 64-hex) key file to encrypt it at rest"
                );
            }
            write_seed_with_material(path, &seed, material)?;
            Ok(seed)
        }
        Err(e) => Err(e).with_context(|| format!("reading identity seed {}", path.display())),
    }
}

fn new_seed() -> [u8; 32] {
    let mut seed = [0u8; 32];
    rand::rngs::OsRng.fill_bytes(&mut seed);
    seed
}

/// Replace the identity seed at `path` with a fresh random one (factory reset with new identity).
///
/// Writes the new seed before returning so a restart cannot resurrect the old identity. An
/// encrypted seed cannot be replaced without its key (that would silently downgrade it).
pub fn replace_seed(path: &Path) -> Result<[u8; 32]> {
    let material = identity_key_material()?;
    replace_seed_with_material(path, material.as_deref())
}

fn replace_seed_with_material(path: &Path, material: Option<&[u8]>) -> Result<[u8; 32]> {
    match std::fs::read(path) {
        Ok(existing) if existing.starts_with(&ENVELOPE_MAGIC) && material.is_none() => {
            anyhow::bail!(
                "identity seed {} is encrypted; set {IDENTITY_KEY_FILE_ENV} before rotating it",
                path.display()
            );
        }
        _ => {}
    }
    let seed = new_seed();
    write_seed_with_material(path, &seed, material)?;
    Ok(seed)
}

fn write_seed_with_material(path: &Path, seed: &[u8; 32], material: Option<&[u8]>) -> Result<()> {
    let body = seal_seed(seed, material)?;
    crate::fsutil::write_private_atomic(path, &body)
        .with_context(|| format!("writing identity seed {}", path.display()))
}

/// Persist a caller-supplied seed at `path`, preserving the configured at-rest scheme.
///
/// Used by the confirmed identity restore: it reuses the exact envelope writer (0600 atomic
/// rename, `OPENMESH_IDENTITY_KEY_FILE` sealing) instead of duplicating the format. Nothing is
/// logged; the seed and derived key buffers stay in the caller's zeroizing wrappers.
pub(crate) fn write_seed(path: &Path, seed: &[u8; 32]) -> Result<()> {
    let material = identity_key_material()?;
    write_seed_with_material(path, seed, material.as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn creates_and_reloads_token() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("nested/bridge-token");
        let first = load_or_create(&path).unwrap();
        assert_eq!(first.len(), 64);
        assert!(first.chars().all(|c| c.is_ascii_hexdigit()));
        let second = load_or_create(&path).unwrap();
        assert_eq!(first, second);
    }

    #[test]
    fn short_token_is_regenerated() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("bridge-token");
        std::fs::write(&path, "short\n").unwrap();
        let token = load_or_create(&path).unwrap();
        assert_eq!(token.len(), 64);
    }

    #[test]
    fn creates_and_reloads_identity_seed() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("identity.key");
        let a = load_or_create_seed_with_material(&path, None).unwrap();
        let b = load_or_create_seed_with_material(&path, None).unwrap();
        assert_eq!(a, b);
        assert_eq!(a, openmesh_core::Identity::from_seed(&a).seed());
    }

    #[test]
    fn invalid_identity_seed_is_preserved_and_reported() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("identity.key");
        std::fs::write(&path, "not-a-seed\n").unwrap();

        let error = match load_or_create_seed_with_material(&path, None) {
            Err(error) => error,
            Ok(_) => panic!("invalid seed must not reset identity"),
        };

        assert!(error.to_string().contains("invalid identity seed"));
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "not-a-seed\n");

        std::fs::write(&path, [0xff, 0xfe]).unwrap();
        assert!(load_or_create_seed_with_material(&path, None).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), [0xff, 0xfe]);
    }

    #[test]
    fn replace_seed_changes_the_persisted_identity() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("identity.key");
        let first = load_or_create_seed_with_material(&path, None).unwrap();
        let second = replace_seed_with_material(&path, None).unwrap();
        assert_ne!(first, second);
        assert_eq!(
            load_or_create_seed_with_material(&path, None).unwrap(),
            second
        );
        assert_ne!(
            openmesh_core::Identity::from_seed(&first).node_id(),
            openmesh_core::Identity::from_seed(&second).node_id()
        );
    }

    #[test]
    fn generate_token_is_unique() {
        assert_ne!(generate_token(), generate_token());
    }

    // --- encrypted identity envelope -------------------------------------------------------

    fn material(byte: u8) -> [u8; 32] {
        [byte; 32]
    }

    #[test]
    fn encrypted_seed_roundtrips_without_plaintext() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("nested/identity.key");
        let key = material(7);
        let seed = load_or_create_seed_with_material(&path, Some(&key)).expect("create");
        let bytes = std::fs::read(&path).unwrap();
        assert_eq!(bytes.len(), ENVELOPE_LEN);
        assert!(bytes.starts_with(&ENVELOPE_MAGIC));
        assert!(
            !bytes
                .windows(64)
                .any(|window| window == hex::encode(seed).as_bytes()),
            "plaintext seed hex must not appear on disk"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        let reloaded = load_or_create_seed_with_material(&path, Some(&key)).expect("reload");
        assert_eq!(reloaded, seed);
    }

    #[test]
    fn encrypted_seed_requires_the_key_and_is_never_rotated() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("identity.key");
        let key = material(3);
        let original = load_or_create_seed_with_material(&path, Some(&key)).expect("create");
        let on_disk = std::fs::read(&path).unwrap();
        let error = load_or_create_seed_with_material(&path, None).expect_err("no key must fail");
        let text = format!("{error:#}");
        assert!(text.contains("encrypted"), "{text}");
        assert!(text.contains(IDENTITY_KEY_FILE_ENV), "{text}");
        assert_eq!(std::fs::read(&path).unwrap(), on_disk);
        assert_ne!(
            load_or_create_seed_with_material(&path, None).ok(),
            Some(original),
            "missing key must never create a new identity"
        );
    }

    #[test]
    fn wrong_key_and_tampering_are_rejected_without_rotating() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("identity.key");
        let key = material(5);
        load_or_create_seed_with_material(&path, Some(&key)).expect("create");
        let on_disk = std::fs::read(&path).unwrap();

        let wrong = load_or_create_seed_with_material(&path, Some(&material(6)))
            .expect_err("wrong key must fail");
        assert!(format!("{wrong:#}").contains("decrypting identity seed"));
        assert_eq!(std::fs::read(&path).unwrap(), on_disk);

        let mut tampered = on_disk.clone();
        let last = tampered.len() - 1;
        tampered[last] ^= 0x01;
        std::fs::write(&path, &tampered).unwrap();
        assert!(
            load_or_create_seed_with_material(&path, Some(&key)).is_err(),
            "tampered envelope must be rejected"
        );
    }

    #[test]
    fn plaintext_seed_migrates_when_a_key_is_configured() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("identity.key");
        let seed = [0x5Au8; 32];
        std::fs::write(&path, format!("{}\n", hex::encode(seed))).unwrap();
        let loaded =
            load_or_create_seed_with_material(&path, Some(&material(9))).expect("migration");
        assert_eq!(loaded, seed, "migration must preserve the identity");
        let bytes = std::fs::read(&path).unwrap();
        assert!(bytes.starts_with(&ENVELOPE_MAGIC));
        assert_eq!(
            load_or_create_seed_with_material(&path, Some(&material(9))).unwrap(),
            seed
        );
    }

    #[test]
    fn replace_keeps_encryption_and_refuses_without_key() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("identity.key");
        let key = material(2);
        let first = load_or_create_seed_with_material(&path, Some(&key)).unwrap();
        let second = replace_seed_with_material(&path, Some(&key)).unwrap();
        assert_ne!(first, second);
        assert_eq!(
            load_or_create_seed_with_material(&path, Some(&key)).unwrap(),
            second
        );
        assert!(
            replace_seed_with_material(&path, None).is_err(),
            "rotating an encrypted seed without its key must fail"
        );
    }

    #[test]
    fn parse_key_material_accepts_raw_and_hex() {
        assert_eq!(parse_key_material(&[7u8; 32]).unwrap(), vec![7u8; 32]);
        let text = hex::encode([9u8; 32]);
        assert_eq!(
            parse_key_material(format!("  {text}\n").as_bytes()).unwrap(),
            vec![9u8; 32]
        );
        assert!(parse_key_material(b"short").is_err());
        assert!(parse_key_material(&[b'g'; 64]).is_err());
    }

    #[test]
    fn env_key_file_enables_encryption_end_to_end() {
        let dir = TempDir::new().unwrap();
        let key_path = dir.path().join("identity-key.bin");
        std::fs::write(&key_path, [4u8; 32]).unwrap();
        let seed_path = dir.path().join("identity.key");
        // Safety: this test is the only one that touches the key environment variable; the other
        // seed tests use the explicit-material variants.
        unsafe { std::env::set_var(IDENTITY_KEY_FILE_ENV, &key_path) };
        let seed = load_or_create_seed(&seed_path).expect("create with key");
        assert!(
            std::fs::read(&seed_path)
                .unwrap()
                .starts_with(&ENVELOPE_MAGIC)
        );
        unsafe { std::env::remove_var(IDENTITY_KEY_FILE_ENV) };
        let error = load_or_create_seed(&seed_path).expect_err("missing key must fail");
        assert!(format!("{error:#}").contains(IDENTITY_KEY_FILE_ENV));
        unsafe { std::env::set_var(IDENTITY_KEY_FILE_ENV, &key_path) };
        assert_eq!(load_or_create_seed(&seed_path).unwrap(), seed);
        unsafe { std::env::remove_var(IDENTITY_KEY_FILE_ENV) };
    }
}
