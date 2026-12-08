//! Attachment storage: metadata in redb, bytes on disk under `<data_dir>/attachments/`.
//!
//! Uploads are raw bytes (`POST /api/attachments`), addressed by an opaque id and served back
//! with their stored content type. The 32 MiB cap lives here so every entry point enforces it.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use crate::store::{AttachmentMeta, Store};

/// Maximum attachment size accepted by the bridge (32 MiB).
pub const MAX_ATTACHMENT_BYTES: usize = 32 * 1024 * 1024;
const MAX_MIME_BYTES: usize = 255;
const DEFAULT_MIME: &str = "application/octet-stream";

/// Validate and normalize a Content-Type value before it can reach an HTTP response header.
///
/// This accepts a regular `type/subtype` plus optional token or quoted-string parameters (for
/// example `audio/ogg; codecs=opus`). ASCII-only, bounded input with RFC token separators keeps
/// CR/LF and other controls from becoming response headers while preserving normal media types.
pub(crate) fn validate_mime(mime: &str) -> Result<String> {
    if mime.len() > MAX_MIME_BYTES
        || !mime.is_ascii()
        || mime.bytes().any(|byte| {
            byte == b'\r' || byte == b'\n' || (byte < 0x20 && byte != b'\t') || byte == 0x7f
        })
    {
        anyhow::bail!("invalid attachment content type");
    }
    let mime = mime.trim();
    if mime.is_empty() {
        return Ok(DEFAULT_MIME.to_string());
    }

    let mut parts = mime.split(';');
    let essence = parts.next().unwrap_or("").trim();
    let Some((kind, subtype)) = essence.split_once('/') else {
        anyhow::bail!("invalid attachment content type");
    };
    if !is_token(kind.trim()) || !is_token(subtype.trim()) {
        anyhow::bail!("invalid attachment content type");
    }

    for parameter in parts {
        let Some((name, value)) = parameter.trim().split_once('=') else {
            anyhow::bail!("invalid attachment content type");
        };
        let name = name.trim();
        let value = value.trim();
        if !is_token(name) || (!is_token(value) && !is_quoted_string(value)) {
            anyhow::bail!("invalid attachment content type");
        }
    }
    Ok(mime.to_string())
}

/// Whether a stored attachment may be rendered inline by a browser.
///
/// Images (except SVG, which can execute script when navigated directly), audio, video and PDF
/// are displayable; everything else (HTML, XML, SVG, scripts, unknown types) is forced to download
/// so a remote peer cannot get active content rendered from the bridge origin.
pub(crate) fn safe_inline_mime(mime: &str) -> bool {
    let essence = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    if essence == "image/svg+xml" || essence == "application/xhtml+xml" {
        return false;
    }
    essence.starts_with("image/")
        || essence.starts_with("audio/")
        || essence.starts_with("video/")
        || essence == "application/pdf"
}

fn is_token(value: &str) -> bool {
    !value.is_empty()
        && value.bytes().all(|byte| {
            byte.is_ascii_alphanumeric()
                || matches!(
                    byte,
                    b'!' | b'#'
                        | b'$'
                        | b'%'
                        | b'&'
                        | b'\''
                        | b'*'
                        | b'+'
                        | b'-'
                        | b'.'
                        | b'^'
                        | b'_'
                        | b'`'
                        | b'|'
                        | b'~'
                )
        })
}

fn is_quoted_string(value: &str) -> bool {
    let bytes = value.as_bytes();
    if bytes.len() < 2 || bytes[0] != b'"' || bytes[bytes.len() - 1] != b'"' {
        return false;
    }
    let inner = &bytes[1..bytes.len() - 1];
    let mut index = 0;
    while index < inner.len() {
        match inner[index] {
            b'\\' => {
                index += 1;
                if index >= inner.len() || !is_quoted_char(inner[index]) {
                    return false;
                }
            }
            b'"' => return false,
            byte if is_quoted_char(byte) => {}
            _ => return false,
        }
        index += 1;
    }
    true
}

fn is_quoted_char(byte: u8) -> bool {
    byte == b'\t' || (0x20..=0x7e).contains(&byte)
}

/// On-disk attachment store.
pub struct AttachmentStore {
    dir: PathBuf,
    store: Arc<Store>,
}

impl AttachmentStore {
    pub fn open(data_dir: &Path, store: Arc<Store>) -> Result<Self> {
        let dir = data_dir.join("attachments");
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("creating attachment dir {}", dir.display()))?;
        Ok(Self { dir, store })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn file_path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.bin"))
    }

    /// Store `bytes`; returns the existing metadata when the same content is already stored.
    ///
    /// The early return is only used when the stored payload file still exists with the expected
    /// size. Re-uploading identical bytes after a lost/truncated file repairs it through the normal
    /// temp+rename path, so attachments cannot stay permanently unreadable.
    pub async fn put(
        &self,
        mime: &str,
        name: Option<&str>,
        duration_ms: Option<u32>,
        bytes: &[u8],
    ) -> Result<AttachmentMeta> {
        if bytes.len() > MAX_ATTACHMENT_BYTES {
            anyhow::bail!(
                "attachment too large: {} > {} bytes",
                bytes.len(),
                MAX_ATTACHMENT_BYTES
            );
        }
        let mime = validate_mime(mime)?;
        let mut hasher = Sha256::new();
        hasher.update(bytes);
        let digest: [u8; 32] = hasher.finalize().into();
        let sha_hex = hex::encode(digest);
        let id = format!("att_{}", &sha_hex[..12]);

        if let Some(existing) = self.store.get_attachment(&id)? {
            if existing.sha256 == sha_hex && self.payload_intact(&existing).await {
                return Ok(existing);
            }
        }

        let path = self.file_path(&id);
        let tmp = self.dir.join(format!(
            ".{id}.tmp-{}-{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        tokio::fs::write(&tmp, bytes)
            .await
            .with_context(|| format!("writing attachment temp file {}", tmp.display()))?;
        tokio::fs::rename(&tmp, &path)
            .await
            .with_context(|| format!("renaming attachment into place {}", path.display()))?;

        let meta = AttachmentMeta {
            id,
            mime,
            size: bytes.len() as u64,
            sha256: sha_hex,
            name: name.map(|n| n.to_string()),
            duration_ms,
            created_at_ms: openmesh_core::util::now_ms(),
        };
        self.store.put_attachment(&meta)?;
        Ok(meta)
    }

    /// Whether the payload file exists as a regular file with the metadata's expected size.
    async fn payload_intact(&self, meta: &AttachmentMeta) -> bool {
        match tokio::fs::metadata(self.file_path(&meta.id)).await {
            Ok(metadata) => metadata.is_file() && metadata.len() == meta.size,
            Err(_) => false,
        }
    }

    pub fn meta(&self, id: &str) -> Result<Option<AttachmentMeta>> {
        self.store.get_attachment(id)
    }

    /// Read metadata and raw bytes for `id`.
    pub async fn read(&self, id: &str) -> Result<Option<(AttachmentMeta, Vec<u8>)>> {
        let Some(meta) = self.store.get_attachment(id)? else {
            return Ok(None);
        };
        let path = self.file_path(id);
        match tokio::fs::read(&path).await {
            Ok(bytes) => {
                let mut meta = meta;
                meta.mime = validate_mime(&meta.mime).unwrap_or_else(|_| DEFAULT_MIME.to_string());
                Ok(Some((meta, bytes)))
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("reading attachment {}", path.display())),
        }
    }

    /// Remove every payload file in the attachment directory (confirmed factory reset).
    ///
    /// Metadata is cleared separately through [`Store::clear_all`]; this only deletes bytes. Returns
    /// the number of files removed.
    pub async fn clear_files(&self) -> Result<usize> {
        let mut removed = 0usize;
        let mut entries = match tokio::fs::read_dir(&self.dir).await {
            Ok(entries) => entries,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(0),
            Err(e) => {
                return Err(e)
                    .with_context(|| format!("reading attachment dir {}", self.dir.display()));
            }
        };
        while let Some(entry) = entries.next_entry().await? {
            if entry.file_type().await?.is_file() {
                tokio::fs::remove_file(entry.path()).await?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Total bytes of attachment payloads on disk.
    pub fn total_bytes(&self) -> u64 {
        let Ok(entries) = std::fs::read_dir(&self.dir) else {
            return 0;
        };
        entries
            .filter_map(|e| e.ok())
            .filter_map(|e| e.metadata().ok())
            .filter(|m| m.is_file())
            .map(|m| m.len())
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn temp_store() -> (TempDir, Arc<Store>, AttachmentStore) {
        let dir = TempDir::new().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("test.redb")).unwrap());
        let attachments = AttachmentStore::open(dir.path(), store.clone()).unwrap();
        (dir, store, attachments)
    }

    #[tokio::test]
    async fn put_read_roundtrip_with_content_type() {
        let (_dir, _store, attachments) = temp_store();
        let bytes = b"fake jpeg bytes".to_vec();
        let meta = attachments
            .put("image/jpeg", Some("trail.jpg"), None, &bytes)
            .await
            .unwrap();
        assert!(meta.id.starts_with("att_"));
        assert_eq!(meta.id.len(), 4 + 12);
        assert_eq!(meta.size, bytes.len() as u64);
        assert_eq!(meta.sha256.len(), 64);
        let (got_meta, got) = attachments.read(&meta.id).await.unwrap().unwrap();
        assert_eq!(got_meta.mime, "image/jpeg");
        assert_eq!(got, bytes);
    }

    #[tokio::test]
    async fn duplicate_content_reuses_id() {
        let (_dir, store, attachments) = temp_store();
        let a = attachments
            .put("image/png", None, None, b"same")
            .await
            .unwrap();
        let b = attachments
            .put("image/png", Some("other.png"), None, b"same")
            .await
            .unwrap();
        assert_eq!(a.id, b.id);
        assert_eq!(store.attachment_count().unwrap(), 1);
    }

    #[tokio::test]
    async fn missing_attachment_is_none() {
        let (_dir, _store, attachments) = temp_store();
        assert!(
            attachments
                .read("att_ffffffffffff")
                .await
                .unwrap()
                .is_none()
        );
        assert!(attachments.meta("att_ffffffffffff").unwrap().is_none());
    }

    #[tokio::test]
    async fn size_cap_is_enforced() {
        let (_dir, _store, attachments) = temp_store();
        let too_big = vec![0u8; MAX_ATTACHMENT_BYTES + 1];
        assert!(
            attachments
                .put("application/octet-stream", None, None, &too_big)
                .await
                .is_err()
        );
    }

    #[tokio::test]
    async fn invalid_mime_cannot_reach_storage_or_response_headers() {
        let (_dir, store, attachments) = temp_store();
        let invalid = vec![
            "text/plain\r\nX-OpenMesh-Test: injected".to_string(),
            "\r\nimage/png\r\n".to_string(),
            "text/plain\0".to_string(),
            "not-a-mime".to_string(),
            "text/".to_string(),
            "text/plain; charset".to_string(),
            "text/plain; charset=\"unterminated".to_string(),
            format!("text/{}", "a".repeat(MAX_MIME_BYTES)),
        ];
        for mime in invalid {
            assert!(
                attachments
                    .put(&mime, None, None, b"payload")
                    .await
                    .is_err(),
                "accepted unsafe content type {mime:?}"
            );
        }
        assert_eq!(store.attachment_count().unwrap(), 0);
    }

    #[tokio::test]
    async fn normal_and_parameterized_mime_values_remain_supported() {
        let (_dir, _store, attachments) = temp_store();
        let image = attachments
            .put("image/jpeg", None, None, b"jpeg")
            .await
            .unwrap();
        let audio = attachments
            .put("audio/ogg; codecs=opus", None, None, b"opus")
            .await
            .unwrap();
        let quoted = attachments
            .put("text/plain; charset=\"utf-8\"", None, None, b"text")
            .await
            .unwrap();
        assert_eq!(image.mime, "image/jpeg");
        assert_eq!(audio.mime, "audio/ogg; codecs=opus");
        assert_eq!(quoted.mime, "text/plain; charset=\"utf-8\"");
    }

    #[tokio::test]
    async fn legacy_invalid_mime_falls_back_when_read() {
        let (_dir, store, attachments) = temp_store();
        let id = "att_0123456789ab";
        store
            .put_attachment(&AttachmentMeta {
                id: id.to_string(),
                mime: "text/plain\r\nX-OpenMesh-Test: injected".to_string(),
                size: 7,
                sha256: "ab".repeat(32),
                name: None,
                duration_ms: None,
                created_at_ms: 1,
            })
            .unwrap();
        tokio::fs::write(attachments.file_path(id), b"payload")
            .await
            .unwrap();

        let (meta, bytes) = attachments.read(id).await.unwrap().unwrap();
        assert_eq!(meta.mime, DEFAULT_MIME);
        assert_eq!(bytes, b"payload");
    }

    #[tokio::test]
    async fn reupload_repairs_a_missing_payload() {
        let (_dir, _store, attachments) = temp_store();
        let bytes = b"recoverable attachment".to_vec();
        let meta = attachments
            .put("image/webp", None, None, &bytes)
            .await
            .unwrap();
        tokio::fs::remove_file(attachments.file_path(&meta.id))
            .await
            .unwrap();
        assert!(attachments.read(&meta.id).await.unwrap().is_none());

        let repaired = attachments
            .put("image/webp", None, None, &bytes)
            .await
            .unwrap();
        assert_eq!(repaired.id, meta.id);
        let (got_meta, got) = attachments.read(&meta.id).await.unwrap().unwrap();
        assert_eq!(got_meta.mime, "image/webp");
        assert_eq!(got, bytes);
    }

    #[tokio::test]
    async fn reupload_repairs_a_truncated_payload() {
        let (_dir, _store, attachments) = temp_store();
        let bytes = b"correct attachment bytes".to_vec();
        let meta = attachments
            .put("application/octet-stream", None, None, &bytes)
            .await
            .unwrap();
        // Simulate a torn write: the row says `size` but the file is shorter.
        tokio::fs::write(attachments.file_path(&meta.id), b"short")
            .await
            .unwrap();

        let repaired = attachments
            .put("application/octet-stream", None, None, &bytes)
            .await
            .unwrap();
        assert_eq!(repaired.id, meta.id);
        assert_eq!(repaired.size, bytes.len() as u64);
        let (_, got) = attachments.read(&meta.id).await.unwrap().unwrap();
        assert_eq!(got, bytes);
    }

    #[tokio::test]
    async fn total_bytes_counts_payloads() {
        let (_dir, _store, attachments) = temp_store();
        attachments
            .put("text/plain", None, None, b"abc")
            .await
            .unwrap();
        attachments
            .put("text/plain", None, None, b"defgh")
            .await
            .unwrap();
        assert_eq!(attachments.total_bytes(), 8);
    }
}
