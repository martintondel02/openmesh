//! OpenWeb mirroring (ADR-0019, `docs/design/pages-mirroring.md`).
//!
//! The bridge half of accepted ADR-0019: an opt-in, operator-curated HTTPS → sanitized OMPage
//! mirror with a dedicated Ed25519 key, signed provenance, a conditional refresh scheduler and
//! metadata-only REST/audit surfaces. Nothing here fetches on startup or from page content: the
//! scheduler only runs when the validated config is enabled and an entry is due.

pub mod config;
pub mod fetch;
pub mod sanitize;
pub mod state;

use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use serde::Serialize;
use sha2::{Digest, Sha256};
use tokio::sync::broadcast;
use tokio::task::JoinSet;

use openmesh_core::pages::{
    Block, BlockId, CalloutVariant, ManifestBody, ManifestEnvelope, MirrorMetadata, MirrorPage,
    Page, PageEntry, PagePath, SiteKey,
};
use openmesh_core::services::cbor_from_bytes;
use openmesh_core::util::{self, LoraProfile, Region};

use crate::activity::ActivityLog;
use crate::pages::{PageError, PageStore};

use self::config::{MIRROR_SANITIZER, MirrorConfig, MirrorEntry, source_host};
use self::fetch::{Conditional, FetchError, FetchOutcome, MirrorFetcher, fetch_source};
use self::sanitize::{SanitizeOptions, SanitizedPage, sanitize_html};
use self::state::{
    MirrorEntryState, MirrorKey, MirrorKeyStore, MirrorState, MirrorStateError, PublishedManifest,
    TakedownState, load_mirror_file, save_mirror_file,
};

/// Stable refresh outcome reported by the manual-refresh route and internal scheduler.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RefreshEntryResult {
    /// Entry id.
    pub id: String,
    /// Page path.
    pub path: String,
    /// `published`, `unchanged`, `not_modified` or `failed`.
    pub status: String,
    /// Mirror version after the attempt, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<u64>,
    /// Stable error code, never page text.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// Source bytes consumed.
    pub source_bytes: u64,
    /// Published page bytes for this entry.
    pub output_bytes: u64,
    /// Attempt duration in milliseconds.
    pub duration_ms: u64,
}

/// Manual/scheduled refresh response.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RefreshReport {
    /// Always true when the request was accepted.
    pub ok: bool,
    /// `true` for an explicit manual refresh.
    pub manual: bool,
    /// Number of entries attempted.
    pub queued: usize,
    /// Number of entries that published a changed version.
    pub changed: usize,
    /// Number of entries whose signed page set stayed unchanged (including `304`).
    pub unchanged: usize,
    /// Number of entries that failed.
    pub failed: usize,
    /// Per-entry metadata-only results.
    pub results: Vec<RefreshEntryResult>,
}

/// One fetched and sanitized entry, ready for the publish step.
#[derive(Clone, Debug)]
struct FetchedEntry {
    id: String,
    path: String,
    duration_ms: u64,
    source_sha256: Option<String>,
    source_bytes: u64,
    etag: Option<String>,
    last_modified: Option<String>,
    sanitized: Option<SanitizedPage>,
    not_modified: bool,
    error: Option<FetchError>,
}

/// One page ready for the manifest: its signed entry plus exact bytes.
#[derive(Clone, Debug)]
struct PreparedPage {
    entry: PageEntry,
    bytes: Vec<u8>,
}

/// Result of the publish step.
enum PublishOutcome {
    Unchanged { version: u64 },
    Republished { version: u64 },
    Published { version: u64, changed_pages: usize },
}

/// A stable mirror error with an HTTP status.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MirrorError {
    /// Stable machine-readable code.
    pub code: &'static str,
    /// Plain-language detail; never page text, source bodies or secrets.
    pub message: String,
    /// HTTP status for the REST layer.
    pub status: u16,
    /// Optional retry hint in milliseconds (`429`).
    pub retry_after_ms: Option<u64>,
}

impl MirrorError {
    fn new(code: &'static str, message: impl Into<String>, status: u16) -> Self {
        Self {
            code,
            message: message.into(),
            status,
            retry_after_ms: None,
        }
    }

    fn conflict(code: &'static str, message: impl Into<String>) -> Self {
        Self::new(code, message, 409)
    }

    fn from_config(error: config::MirrorConfigError) -> Self {
        Self::new(error.code, error.message, 400)
    }

    fn from_state(error: MirrorStateError) -> Self {
        let status = match error.code {
            "operator_key_required" | "key_wrong" | "key_plaintext" | "key_invalid" => 409,
            "config_unreadable" | "state_write_failed" => 500,
            _ => 400,
        };
        Self::new(error.code, error.message, status)
    }

    fn from_page(error: PageError) -> Self {
        Self::new(error.code(), error.to_string(), error.status())
    }

    fn from_fetch(error: FetchError) -> Self {
        let status = match error.code {
            "too_large" => 413,
            "timeout" | "network" | "dns" | "tls" | "http_status" => 502,
            "blocked_host" | "blocked_address" | "invalid_url" | "invalid_redirect" => 400,
            _ => 502,
        };
        let mut mirror = Self::new(error.code, error.message, status);
        mirror.retry_after_ms = error.retry_after_s.map(|seconds| seconds * 1000);
        mirror
    }
}

impl std::fmt::Display for MirrorError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MirrorError {}

struct Inner {
    config: MirrorConfig,
    state: MirrorState,
    key: Option<MirrorKey>,
    load_error: Option<MirrorStateError>,
    key_error: Option<MirrorStateError>,
    in_flight: BTreeSet<String>,
}

/// The bridge mirror manager: config/state/key ownership, scheduler and publisher.
pub struct MirrorManager {
    data_dir: PathBuf,
    bridge_name: String,
    pages: Arc<PageStore>,
    activity: Arc<ActivityLog>,
    #[allow(dead_code)]
    events: broadcast::Sender<Arc<str>>,
    fetcher: Arc<dyn MirrorFetcher>,
    key_store: MirrorKeyStore,
    inner: tokio::sync::Mutex<Inner>,
    tasks: tokio::sync::Mutex<JoinSet<FetchedEntry>>,
}

impl MirrorManager {
    /// Load config/state/key from the data directory and create the manager.
    pub fn load(
        data_dir: PathBuf,
        pages: Arc<PageStore>,
        activity: Arc<ActivityLog>,
        events: broadcast::Sender<Arc<str>>,
        fetcher: Arc<dyn MirrorFetcher>,
        bridge_name: String,
        operator_key_path: Option<PathBuf>,
    ) -> Arc<Self> {
        let key_store = MirrorKeyStore::new(&data_dir, operator_key_path);
        let (config, mut state, load_error) = match load_mirror_file(&data_dir, &bridge_name) {
            Ok(file) => (file.config, file.state, None),
            Err(error) => {
                tracing::warn!(code = error.code, "mirror config/state rejected: {error}");
                (
                    MirrorConfig::disabled_for(&bridge_name),
                    MirrorState::default(),
                    Some(error),
                )
            }
        };
        let (key, key_error) = match key_store.load() {
            Ok(key) => (key, None),
            Err(error) => {
                tracing::warn!(code = error.code, "mirror key unavailable: {error}");
                (None, Some(error))
            }
        };
        if let Some(key) = &key {
            let site = key.site_hex();
            match &state.mirror_site_key {
                Some(existing) if existing != &site => {
                    // A key rotation is a new mirror address, never a version bump on the old
                    // site. The old site remains cached until the operator purges it.
                    state.published = None;
                    state.previous = None;
                    state.version_counter = 0;
                }
                _ => state.mirror_site_key = Some(site),
            }
        }
        if let Some(site_key) = state
            .mirror_site_key
            .as_deref()
            .and_then(|value| SiteKey::from_hex(value).ok())
        {
            let cached = pages.site_detail(&site_key).ok().flatten();
            state.recover_counter(cached.as_ref().map(|detail| detail.version));
            if state.published.is_none() {
                if let Some(envelope) = pages.serveable_manifest(&site_key) {
                    if let Ok(verified) =
                        openmesh_core::pages::verify_manifest(&envelope, &site_key)
                    {
                        let body = ManifestEnvelope::from_bytes(&envelope)
                            .ok()
                            .map(|envelope| envelope.body)
                            .unwrap_or_default();
                        let page_bytes = verified
                            .body
                            .pages
                            .iter()
                            .map(|page| page.size as u64)
                            .sum();
                        state.published = Some(PublishedManifest {
                            version: verified.body.version,
                            updated_ms: verified.body.updated_ms,
                            body_hash: verified.body_hash.to_hex(),
                            body_hex: hex::encode(&body),
                            envelope_hex: hex::encode(&envelope),
                            page_count: verified.body.pages.len(),
                            page_bytes,
                            stored_ms: util::now_ms(),
                        });
                    }
                }
            }
        }
        Arc::new(Self {
            data_dir,
            bridge_name,
            pages,
            activity,
            events,
            fetcher,
            key_store,
            inner: tokio::sync::Mutex::new(Inner {
                config,
                state,
                key,
                load_error,
                key_error,
                in_flight: BTreeSet::new(),
            }),
            tasks: tokio::sync::Mutex::new(JoinSet::new()),
        })
    }

    /// Current validated config (clone).
    pub async fn config(&self) -> MirrorConfig {
        self.inner.lock().await.config.clone()
    }

    /// Stable load error, when the persisted config/state was rejected.
    pub async fn load_error(&self) -> Option<MirrorStateError> {
        self.inner.lock().await.load_error.clone()
    }

    /// Stable key error, when the sealed key could not be opened.
    pub async fn key_error(&self) -> Option<MirrorStateError> {
        self.inner.lock().await.key_error.clone()
    }

    /// `GET /api/pages/mirror`: redacted config + public mirror key + summary.
    pub async fn config_payload(&self) -> serde_json::Value {
        let inner = self.inner.lock().await;
        let config_value = serde_json::to_value(&inner.config).unwrap_or(serde_json::Value::Null);
        let site_key = inner
            .key
            .as_ref()
            .map(MirrorKey::site_hex)
            .or_else(|| inner.state.mirror_site_key.clone());
        let published = inner.state.published.as_ref();
        serde_json::json!({
            // Top-level convenience aliases: the CLI reads these without unwrapping `config`.
            "enabled": self.effective_enabled(&inner),
            "mirror_site_key": site_key,
            "version_counter": inner.state.version_counter,
            "operator": inner.config.operator,
            "config": config_value,
            "mirror": {
                "site_key": site_key.clone(),
                "address": site_key.as_ref().map(|key| format!("om://{key}")),
                "sanitizer": MIRROR_SANITIZER,
                "enabled": self.effective_enabled(&inner),
                "key_present": inner.key.is_some(),
                "pinned": inner.config.limits.pin,
                "version_counter": inner.state.version_counter,
                "published_version": published.map(|published| published.version),
                "published_body_hash": published.map(|published| published.body_hash.clone()),
                "published_pages": published.map(|published| published.page_count),
                "published_bytes": published.map(|published| published.page_bytes),
                "takedown": inner.state.takedown,
                "load_error": inner.load_error.as_ref().map(|error| serde_json::json!({
                    "code": error.code, "message": error.message,
                })),
                "key_error": inner.key_error.as_ref().map(|error| serde_json::json!({
                    "code": error.code, "message": error.message,
                })),
            },
            "summary": self.summary_locked(&inner),
        })
    }

    /// `GET /api/pages/mirror/state`: per-entry metadata only.
    pub async fn state_payload(&self) -> serde_json::Value {
        let inner = self.inner.lock().await;
        let site_key = inner
            .state
            .mirror_site_key
            .clone()
            .or_else(|| inner.key.as_ref().map(MirrorKey::site_hex));
        let entries: Vec<serde_json::Value> = inner
            .config
            .entries
            .iter()
            .map(|entry| {
                let state = inner.state.entry(&entry.id);
                let empty = MirrorEntryState::default();
                let state = state.unwrap_or(&empty);
                serde_json::json!({
                    "id": entry.id,
                    "path": entry.path,
                    "source_url": entry.source_url,
                    "enabled": entry.enabled,
                    "refresh_s": entry.refresh_s,
                    "last_checked_ms": state.last_checked_ms,
                    "last_success_ms": state.last_success_ms,
                    "next_check_ms": state.next_check_ms,
                    "version": state.published_version,
                    "published_version": state.published_version,
                    "published_body_hash": state.published_body_hash,
                    "consecutive_failures": state.consecutive_failures,
                    "stale": state.stale,
                    "source_gone": state.source_gone,
                    "last_error": state.last_error,
                    "source_sha256": state.source_sha256,
                    "source_bytes": state.source_bytes,
                    "output_bytes": state.output_bytes,
                    "etag_present": state.etag.is_some(),
                    "last_modified_present": state.last_modified.is_some(),
                })
            })
            .collect();
        serde_json::json!({
            "mirror_site_key": site_key,
            "address": site_key.as_ref().map(|key| format!("om://{key}")),
            "version_counter": inner.state.version_counter,
            "published_version": inner.state.published.as_ref().map(|published| published.version),
            "published_body_hash": inner.state.published.as_ref().map(|published| published.body_hash.clone()),
            "published_pages": inner.state.published.as_ref().map(|published| published.page_count),
            "published_bytes": inner.state.published.as_ref().map(|published| published.page_bytes),
            "takedown": inner.state.takedown,
            "entries": entries,
            "enabled": self.effective_enabled(&inner),
            "load_error": inner.load_error.as_ref().map(|error| serde_json::json!({
                "code": error.code, "message": error.message,
            })),
            "key_error": inner.key_error.as_ref().map(|error| serde_json::json!({
                "code": error.code, "message": error.message,
            })),
        })
    }

    fn effective_enabled(&self, inner: &Inner) -> bool {
        inner.config.enabled
            && inner.key.is_some()
            && inner.load_error.is_none()
            && inner.key_error.is_none()
    }

    fn summary_locked(&self, inner: &Inner) -> serde_json::Value {
        let enabled_entries = inner
            .config
            .entries
            .iter()
            .filter(|entry| entry.enabled)
            .count();
        let last_checked_ms = inner
            .state
            .entries
            .values()
            .map(|entry| entry.last_checked_ms)
            .max()
            .unwrap_or(0);
        let next_check_ms = inner
            .config
            .entries
            .iter()
            .filter(|entry| entry.enabled)
            .filter_map(|entry| {
                inner
                    .state
                    .entry(&entry.id)
                    .map(|state| state.next_check_ms)
            })
            .min()
            .unwrap_or(0);
        let stale_entries = inner
            .state
            .entries
            .values()
            .filter(|entry| entry.stale)
            .count();
        let source_gone_entries = inner
            .state
            .entries
            .values()
            .filter(|entry| entry.source_gone)
            .count();
        let source_bytes: u64 = inner
            .state
            .entries
            .values()
            .map(|entry| entry.source_bytes)
            .sum();
        let output_bytes: u64 = inner
            .state
            .entries
            .values()
            .map(|entry| entry.output_bytes)
            .sum();
        serde_json::json!({
            "entries": inner.config.entries.len(),
            "enabled_entries": enabled_entries,
            "last_checked_ms": last_checked_ms,
            "next_check_ms": next_check_ms,
            "stale_entries": stale_entries,
            "source_gone_entries": source_gone_entries,
            "source_bytes": source_bytes,
            "output_bytes": output_bytes,
            "published_version": inner.state.published.as_ref().map(|published| published.version),
            "version_counter": inner.state.version_counter,
        })
    }

    /// Replace the config (confirmed `PUT /api/pages/mirror`).
    pub async fn apply_config(
        &self,
        now: u64,
        config: MirrorConfig,
    ) -> Result<serde_json::Value, MirrorError> {
        let config = config
            .validate(&self.bridge_name)
            .map_err(MirrorError::from_config)?;
        let mut inner = self.inner.lock().await;
        let previous = inner.config.clone();
        let removed: Vec<MirrorEntry> = previous
            .entries
            .iter()
            .filter(|entry| !config.entries.iter().any(|next| next.id == entry.id))
            .cloned()
            .collect();
        if removed.iter().any(|entry| entry.path == "index") && !config.entries.is_empty() {
            return Err(MirrorError::conflict(
                "index_required",
                "cannot remove the index mirror entry while other entries remain; add a new \
                 index entry first",
            ));
        }
        let enabling = config.enabled && !previous.enabled;
        if !removed.is_empty() && inner.state.published.is_some() && inner.key.is_none() {
            return Err(MirrorError::conflict(
                "operator_key_required",
                "a staged takedown needs the mirror signing key; add the operator key file                  before removing entries",
            ));
        }
        if config.enabled {
            if inner.key.is_none() {
                let key = self
                    .key_store
                    .load_or_create()
                    .map_err(MirrorError::from_state)?;
                inner.state.mirror_site_key = Some(key.site_hex());
                inner.key = Some(key);
                inner.key_error = None;
            }
            if inner.state.takedown.is_some() && !removed.is_empty() {
                // A new config supersedes a pending courtesy takedown only if it still has
                // entries; the old site is left for the purge deadline otherwise.
            }
        }
        let enabled_now = config.enabled;
        let rollback_config = inner.config.clone();
        let rollback_state = inner.state.clone();
        inner.config = config;
        let config_snapshot = inner.config.clone();
        inner.state.sync_config(&config_snapshot);
        // A source URL or page path change invalidates the validators and any retained page:
        // the next refresh must fetch the new source rather than relabel the old bytes.
        let changed_entries: Vec<MirrorEntry> = inner
            .config
            .entries
            .iter()
            .filter(|entry| {
                previous
                    .entry(&entry.id)
                    .is_none_or(|old| old.source_url != entry.source_url || old.path != entry.path)
            })
            .cloned()
            .collect();
        for entry in &changed_entries {
            let state = inner.state.entry_mut(&entry.id);
            state.etag = None;
            state.last_modified = None;
            state.next_check_ms = now;
            state.published_version = 0;
            state.published_body_hash = None;
            state.output_bytes = 0;
        }
        if enabled_now {
            let entries = inner.config.entries.clone();
            for entry in &entries {
                if entry.enabled {
                    let state = inner.state.entry_mut(&entry.id);
                    if state.next_check_ms == 0 {
                        // Initial fetch after enabling (or after adding an entry).
                        state.next_check_ms = now;
                    }
                }
            }
        }
        inner.load_error = None;
        save_mirror_file(&self.data_dir, &inner.config, &inner.state)
            .map_err(MirrorError::from_state)?;
        let entries = inner.config.entries.len();
        let enabled_entries = inner
            .config
            .entries
            .iter()
            .filter(|entry| entry.enabled)
            .count();
        if enabled_now && (enabling || !removed.is_empty()) {
            self.activity.record(
                "mirror",
                "PUT",
                "/api/pages/mirror",
                format!("mirror enabled for {enabled_entries} entries"),
                true,
                None,
            );
        } else {
            self.activity.record(
                "mirror",
                "PUT",
                "/api/pages/mirror",
                format!("mirror config updated ({entries} entries, enabled={enabled_now})"),
                true,
                None,
            );
        }
        drop(inner);

        if !removed.is_empty() {
            for entry in removed {
                if let Err(error) = self.finish_removed_entry(now, &entry, false, None).await {
                    let mut inner = self.inner.lock().await;
                    inner.config = rollback_config;
                    inner.state = rollback_state;
                    let _ = save_mirror_file(&self.data_dir, &inner.config, &inner.state);
                    return Err(error);
                }
            }
        }
        Ok(self.config_payload().await)
    }

    /// Disable/remove one entry (`DELETE /api/pages/mirror/entries/{id}`).
    pub async fn remove_entry(
        &self,
        now: u64,
        id: &str,
        purge: bool,
    ) -> Result<serde_json::Value, MirrorError> {
        let entry = {
            let inner = self.inner.lock().await;
            inner.config.entry(id).cloned().ok_or_else(|| {
                MirrorError::new("not_found", format!("unknown mirror entry '{id}'"), 404)
            })?
        };
        if !purge {
            let inner = self.inner.lock().await;
            if entry.path == "index" && inner.config.entries.len() > 1 {
                return Err(MirrorError::conflict(
                    "index_required",
                    "cannot remove the index mirror entry while other entries remain; add a new \
                     index entry first",
                ));
            }
            if inner.key.is_none() {
                return Err(MirrorError::conflict(
                    "operator_key_required",
                    "a staged takedown needs the mirror signing key; retry with ?purge=true for \
                     an immediate local purge",
                ));
            }
        }
        let mut inner = self.inner.lock().await;
        let rollback_config = inner.config.clone();
        let rollback_state = inner.state.clone();
        inner.config.entries.retain(|entry| entry.id != id);
        let config_snapshot = inner.config.clone();
        inner.state.sync_config(&config_snapshot);
        save_mirror_file(&self.data_dir, &inner.config, &inner.state)
            .map_err(MirrorError::from_state)?;
        let site_key = inner
            .state
            .mirror_site_key
            .clone()
            .or_else(|| inner.key.as_ref().map(MirrorKey::site_hex));
        let has_key = inner.key.is_some();
        drop(inner);
        self.activity.record(
            "mirror",
            "DELETE",
            &format!("/api/pages/mirror/entries/{id}"),
            format!(
                "mirror entry {} -> {} removed ({})",
                entry.id,
                entry.path,
                if purge {
                    "immediate purge"
                } else {
                    "staged takedown"
                }
            ),
            true,
            None,
        );
        let outcome = self
            .finish_removed_entry(now, &entry, purge, site_key.as_ref().map(|_| has_key))
            .await;
        match outcome {
            Ok(outcome) => Ok(outcome),
            Err(error) => {
                let mut inner = self.inner.lock().await;
                inner.config = rollback_config;
                inner.state = rollback_state;
                let _ = save_mirror_file(&self.data_dir, &inner.config, &inner.state);
                Err(error)
            }
        }
    }

    async fn finish_removed_entry(
        &self,
        now: u64,
        entry: &MirrorEntry,
        purge: bool,
        has_key: Option<bool>,
    ) -> Result<serde_json::Value, MirrorError> {
        let mut inner = self.inner.lock().await;
        let site_key = inner
            .state
            .mirror_site_key
            .clone()
            .or_else(|| inner.key.as_ref().map(MirrorKey::site_hex));
        let site = site_key
            .as_deref()
            .and_then(|value| SiteKey::from_hex(value).ok());
        let key_available = has_key.unwrap_or(inner.key.is_some());
        if purge {
            if let Some(site) = &site {
                let _ = self
                    .pages
                    .delete_site(site, now)
                    .map_err(MirrorError::from_page)?;
            }
            inner.state.takedown = None;
            inner.state.remove_entry(&entry.id);
            inner.state.published = None;
            inner.state.previous = None;
            save_mirror_file(&self.data_dir, &inner.config, &inner.state)
                .map_err(MirrorError::from_state)?;
            self.activity.record(
                "mirror",
                "PURGE",
                "/api/pages/mirror",
                format!("mirror site purged (entry {})", entry.id),
                true,
                None,
            );
            return Ok(serde_json::json!({
                "ok": true,
                "id": entry.id,
                "removed": true,
                "purge": true,
                "takedown": false,
                "site_purged": site.is_some(),
            }));
        }
        if !key_available {
            return Err(MirrorError::conflict(
                "operator_key_required",
                "a staged takedown needs the mirror signing key; retry with ?purge=true",
            ));
        }
        let removal_index = inner
            .config
            .entries
            .iter()
            .find(|entry| entry.path == "index")
            .map(|entry| entry.path.clone())
            .unwrap_or_else(|| "index".to_string());
        let version = if inner.config.entries.is_empty() {
            // Publish one courtesy tombstone at `index`, then purge after the grace period.
            let page = Page::new(vec![
                Block::Callout {
                    variant: CalloutVariant::Info,
                    title: Some("Mirrored copy".to_string()),
                    text: format!(
                        "This mirrored copy of {}. It was removed by the operator and is no \
                         longer maintained.",
                        source_host(&entry.source_url).unwrap_or("the source")
                    ),
                },
                Block::Paragraph {
                    text: "This mirror entry was removed. Peers that cached an older copy may \
                           keep showing it until their cache expires."
                        .to_string(),
                },
            ]);
            let bytes = page.to_cbor().map_err(|error| {
                MirrorError::new("internal", format!("takedown page: {error}"), 500)
            })?;
            let block = openmesh_core::pages::block_id(&bytes);
            let size = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
            let page_path = PagePath::parse("index").map_err(|error| {
                MirrorError::new("internal", format!("takedown path: {error}"), 500)
            })?;
            let entry_page = PageEntry {
                path: page_path.clone(),
                title: "Mirror removed".to_string(),
                block,
                size,
            };
            let mirror = MirrorMetadata {
                operator: inner.config.operator.clone(),
                sanitizer: MIRROR_SANITIZER.to_string(),
                pages: vec![MirrorPage {
                    path: page_path.clone(),
                    source_url: entry.source_url.clone(),
                }],
            };
            self.publish_locked(
                &mut inner,
                now,
                PROFILE_MEDIUM_FAST,
                REGION_EU868,
                MirrorPublishRequest {
                    pages: vec![(page_path, bytes, entry_page)],
                    mirror: Some(mirror),
                    index: "index".to_string(),
                    takedown_note: true,
                },
            )
            .await?
            .version()
        } else {
            // Republish the remaining pages through the normal page-set path.
            self.publish_locked(
                &mut inner,
                now,
                PROFILE_MEDIUM_FAST,
                REGION_EU868,
                MirrorPublishRequest {
                    pages: Vec::new(),
                    mirror: None,
                    index: removal_index,
                    takedown_note: false,
                },
            )
            .await?
            .version()
        };
        let grace_ms = inner
            .config
            .limits
            .takedown_grace_days
            .saturating_mul(24 * 60 * 60 * 1000);
        inner.state.takedown = Some(TakedownState {
            since_ms: now,
            purge_after_ms: now.saturating_add(grace_ms),
            source_url: entry.source_url.clone(),
            version: Some(version),
        });
        inner.state.remove_entry(&entry.id);
        save_mirror_file(&self.data_dir, &inner.config, &inner.state)
            .map_err(MirrorError::from_state)?;
        self.activity.record(
            "mirror",
            "TAKEDOWN",
            "/api/pages/mirror",
            format!("mirror entry removed; staged takedown v{version}"),
            true,
            None,
        );
        Ok(serde_json::json!({
            "ok": true,
            "id": entry.id,
            "removed": true,
            "purge": false,
            "version": version,
            "takedown": true,
            "takedown_state": inner.state.takedown,
        }))
    }

    /// Manual refresh (`POST /api/pages/mirror/refresh`, confirmed and rate-limited).
    pub async fn refresh(
        &self,
        now: u64,
        id: Option<&str>,
        profile: &'static LoraProfile,
        region: &'static Region,
    ) -> Result<RefreshReport, MirrorError> {
        let mut inner = self.inner.lock().await;
        if inner.load_error.is_some() {
            return Err(MirrorError::conflict(
                "config_invalid",
                "mirror config/state is invalid; fix it with PUT /api/pages/mirror",
            ));
        }
        if !self.effective_enabled(&inner) {
            return Err(MirrorError::conflict(
                "mirror_disabled",
                "mirroring is disabled or its key is unavailable",
            ));
        }
        let entries: Vec<MirrorEntry> = match id {
            Some(id) => {
                let entry = inner.config.entry(id).cloned().ok_or_else(|| {
                    MirrorError::new("not_found", format!("unknown mirror entry '{id}'"), 404)
                })?;
                if !entry.enabled {
                    return Err(MirrorError::conflict(
                        "entry_disabled",
                        format!("mirror entry '{id}' is disabled"),
                    ));
                }
                vec![entry]
            }
            None => inner
                .config
                .entries
                .iter()
                .filter(|entry| entry.enabled)
                .cloned()
                .collect(),
        };
        if entries.is_empty() {
            return Err(MirrorError::conflict(
                "no_enabled_entries",
                "no enabled mirror entry to refresh",
            ));
        }
        let limits = inner.config.limits.clone();
        let concurrency = limits.max_concurrent_fetches.max(1);
        if inner.in_flight.len() + entries.len() > concurrency {
            return Err(MirrorError::new(
                "busy",
                "another mirror fetch is in flight; retry shortly",
                409,
            ));
        }
        if entries
            .iter()
            .any(|entry| inner.in_flight.contains(&entry.id))
        {
            return Err(MirrorError::new(
                "busy",
                "one of these mirror entries is already being refreshed",
                409,
            ));
        }
        // Rate limits are checked and consumed before the first request so a caller cannot
        // hammer the route; failed attempts also count against the budget. The global budget
        // counts entry refreshes, not HTTP requests (one request can refresh several entries).
        let hour_ago = now.saturating_sub(60 * 60 * 1000);
        inner
            .state
            .manual_refresh_history_ms
            .retain(|timestamp| *timestamp > hour_ago);
        if inner
            .state
            .manual_refresh_history_ms
            .len()
            .saturating_add(entries.len())
            > limits.max_manual_refreshes_per_hour
        {
            return Err(MirrorError {
                code: "rate_limited",
                message: "the global manual-refresh budget for this hour is exhausted".into(),
                status: 429,
                retry_after_ms: Some(60_000),
            });
        }
        for entry in &entries {
            let last = inner
                .state
                .entry(&entry.id)
                .map(|state| state.manual_last_ms)
                .unwrap_or(0);
            let min_interval = limits.manual_refresh_min_interval_s.saturating_mul(1000);
            if last != 0 && now.saturating_sub(last) < min_interval {
                return Err(MirrorError {
                    code: "rate_limited",
                    message: format!(
                        "mirror entry '{}' was refreshed less than {} s ago",
                        entry.id, limits.manual_refresh_min_interval_s
                    ),
                    status: 429,
                    retry_after_ms: Some(min_interval.saturating_sub(now.saturating_sub(last))),
                });
            }
        }
        for entry in &entries {
            let state = inner.state.entry_mut(&entry.id);
            state.manual_last_ms = now;
            inner.in_flight.insert(entry.id.clone());
        }
        inner.state.manual_refresh_history_ms.push(now);
        save_mirror_file(&self.data_dir, &inner.config, &inner.state)
            .map_err(MirrorError::from_state)?;
        let config = inner.config.clone();
        let conditionals: BTreeMap<String, Conditional> = entries
            .iter()
            .map(|entry| {
                let state = inner.state.entry(&entry.id);
                (
                    entry.id.clone(),
                    Conditional {
                        etag: state.and_then(|state| state.etag.clone()),
                        last_modified: state.and_then(|state| state.last_modified.clone()),
                    },
                )
            })
            .collect();
        drop(inner);
        let mut fetched_entries = Vec::with_capacity(entries.len());
        for entry in &entries {
            let conditional = conditionals.get(&entry.id).cloned().unwrap_or_default();
            fetched_entries.push(
                fetch_entry(
                    self.fetcher.clone(),
                    config.clone(),
                    entry.clone(),
                    conditional,
                    profile,
                    region,
                    false,
                )
                .await,
            );
        }
        let results = self
            .process_fetches(now, fetched_entries, profile, region, true)
            .await;
        {
            let mut inner = self.inner.lock().await;
            for entry in &entries {
                inner.in_flight.remove(&entry.id);
            }
        }
        let queued = results.len();
        let changed = results
            .iter()
            .filter(|result| result.status == "published")
            .count();
        let unchanged = results
            .iter()
            .filter(|result| matches!(result.status.as_str(), "unchanged" | "not_modified"))
            .count();
        let failed = results
            .iter()
            .filter(|result| result.status == "failed")
            .count();
        Ok(RefreshReport {
            ok: failed == 0,
            manual: true,
            queued,
            changed,
            unchanged,
            failed,
            results,
        })
    }

    /// Runtime-tick scheduler: purge due takedowns, collect finished fetches, spawn due ones.
    pub async fn tick(&self, now: u64, profile: &'static LoraProfile, region: &'static Region) {
        self.purge_if_due(now).await;
        let completed: Vec<FetchedEntry> = {
            let mut tasks = self.tasks.lock().await;
            let mut completed = Vec::new();
            while let Some(result) = tasks.try_join_next() {
                match result {
                    Ok(fetched) => completed.push(fetched),
                    Err(error) => {
                        tracing::warn!(error = %error, "mirror fetch task failed");
                    }
                }
            }
            completed
        };
        if !completed.is_empty() {
            let ids: Vec<String> = completed.iter().map(|fetched| fetched.id.clone()).collect();
            self.process_fetches(now, completed, profile, region, false)
                .await;
            let mut inner = self.inner.lock().await;
            for id in ids {
                inner.in_flight.remove(&id);
            }
        }
        let mut inner = self.inner.lock().await;
        if !self.effective_enabled(&inner) {
            return;
        }
        let limits = inner.config.limits.clone();
        let available = limits
            .max_concurrent_fetches
            .max(1)
            .saturating_sub(inner.in_flight.len());
        if available == 0 {
            return;
        }
        let due: Vec<MirrorEntry> = inner
            .config
            .entries
            .iter()
            .filter(|entry| entry.enabled && !inner.in_flight.contains(&entry.id))
            .filter(|entry| {
                inner
                    .state
                    .entry(&entry.id)
                    .map(|state| state.next_check_ms == 0 || state.next_check_ms <= now)
                    .unwrap_or(true)
            })
            .take(available)
            .cloned()
            .collect();
        if due.is_empty() {
            return;
        }
        let config = inner.config.clone();
        for entry in due {
            let conditional = inner
                .state
                .entry(&entry.id)
                .map(|state| Conditional {
                    etag: state.etag.clone(),
                    last_modified: state.last_modified.clone(),
                })
                .unwrap_or_default();
            inner.in_flight.insert(entry.id.clone());
            let fetcher = self.fetcher.clone();
            let config = config.clone();
            let entry_clone = entry.clone();
            let mut tasks = self.tasks.lock().await;
            tasks.spawn(async move {
                fetch_entry(
                    fetcher,
                    config,
                    entry_clone,
                    conditional,
                    profile,
                    region,
                    false,
                )
                .await
            });
        }
    }

    /// Abort queued fetch tasks during bridge shutdown.
    pub async fn shutdown(&self) {
        self.tasks.lock().await.abort_all();
    }

    /// Await every in-flight fetch and process it (test/CLI convenience).
    pub async fn wait_idle(
        &self,
        profile: &'static LoraProfile,
        region: &'static Region,
    ) -> Vec<RefreshEntryResult> {
        let mut fetched_entries = Vec::new();
        let mut ids = Vec::new();
        loop {
            let joined = {
                let mut tasks = self.tasks.lock().await;
                if tasks.is_empty() {
                    None
                } else {
                    Some(tasks.join_next().await)
                }
            };
            let Some(joined) = joined else {
                break;
            };
            match joined {
                Some(Ok(fetched)) => {
                    ids.push(fetched.id.clone());
                    fetched_entries.push(fetched);
                }
                Some(Err(error)) => {
                    tracing::warn!(error = %error, "mirror fetch task failed");
                    let mut inner = self.inner.lock().await;
                    inner.in_flight.clear();
                }
                None => break,
            }
        }
        if fetched_entries.is_empty() {
            return Vec::new();
        }
        let results = self
            .process_fetches(util::now_ms(), fetched_entries, profile, region, false)
            .await;
        let mut inner = self.inner.lock().await;
        for id in ids {
            inner.in_flight.remove(&id);
        }
        results
    }

    async fn purge_if_due(&self, now: u64) {
        let mut inner = self.inner.lock().await;
        let Some(takedown) = inner.state.takedown.clone() else {
            return;
        };
        if takedown.purge_after_ms > now {
            return;
        }
        let site = inner
            .state
            .mirror_site_key
            .clone()
            .or_else(|| inner.key.as_ref().map(MirrorKey::site_hex))
            .and_then(|value| SiteKey::from_hex(&value).ok());
        if let Some(site) = &site {
            match self.pages.delete_site(site, now) {
                Ok(_) => {}
                Err(error) => {
                    tracing::warn!(%error, "mirror purge failed");
                    return;
                }
            }
        }
        inner.state.published = None;
        inner.state.previous = None;
        inner.state.takedown = None;
        let _ = save_mirror_file(&self.data_dir, &inner.config, &inner.state);
        self.activity.record(
            "mirror",
            "PURGE",
            "/api/pages/mirror",
            "mirror site purged after takedown grace period",
            true,
            None,
        );
    }

    async fn process_fetches(
        &self,
        now: u64,
        fetched_entries: Vec<FetchedEntry>,
        profile: &'static LoraProfile,
        region: &'static Region,
        manual: bool,
    ) -> Vec<RefreshEntryResult> {
        let mut inner = self.inner.lock().await;
        let site_key = inner
            .state
            .mirror_site_key
            .clone()
            .or_else(|| inner.key.as_ref().map(MirrorKey::site_hex));
        let site_present = site_key
            .as_deref()
            .and_then(|value| SiteKey::from_hex(value).ok())
            .is_some_and(|site| self.pages.site_detail(&site).ok().flatten().is_some());
        let published_version = inner
            .state
            .published
            .as_ref()
            .map(|published| published.version);
        let mut results: Vec<RefreshEntryResult> = Vec::new();
        let mut pending_pages: BTreeMap<String, SanitizedPage> = BTreeMap::new();
        let mut pending_meta: Vec<(String, String, u64, u64, u64)> = Vec::new();
        for fetched in fetched_entries {
            let refresh_s = inner
                .config
                .entry(&fetched.id)
                .map(|entry| entry.refresh_s)
                .unwrap_or(inner.config.limits.default_refresh_s);
            let min_refresh_s = inner.config.limits.min_refresh_s;
            {
                let entry_state = inner.state.entry_mut(&fetched.id);
                entry_state.last_checked_ms = now;
                entry_state.source_bytes = fetched.source_bytes;
                entry_state.source_sha256 = fetched.source_sha256.clone();
                if let Some(error) = &fetched.error {
                    entry_state.last_error = Some(error.code.to_string());
                    entry_state.consecutive_failures =
                        entry_state.consecutive_failures.saturating_add(1);
                    entry_state.stale = entry_state.consecutive_failures >= 7;
                    if error.status == Some(404) || error.status == Some(410) {
                        entry_state.source_gone = true;
                    }
                    entry_state.next_check_ms = next_failure_ms(
                        now,
                        refresh_s,
                        min_refresh_s,
                        entry_state.consecutive_failures,
                        error.retry_after_s,
                    );
                } else {
                    entry_state.last_error = None;
                    entry_state.consecutive_failures = 0;
                    entry_state.stale = false;
                    entry_state.last_success_ms = now;
                    entry_state.source_gone = false;
                    if let Some(etag) = fetched.etag.clone() {
                        entry_state.etag = Some(etag);
                    }
                    if let Some(last_modified) = fetched.last_modified.clone() {
                        entry_state.last_modified = Some(last_modified);
                    }
                    if fetched.not_modified {
                        if !site_present {
                            // A cache clear removed the blocks the 304 refers to. Force one
                            // unconditional fetch so the same version can be republished.
                            entry_state.etag = None;
                            entry_state.last_modified = None;
                            entry_state.next_check_ms = now.saturating_add(1_000);
                        } else {
                            entry_state.next_check_ms =
                                next_success_ms(now, refresh_s, min_refresh_s, &fetched.id);
                        }
                    }
                }
            }
            if let Some(error) = &fetched.error {
                results.push(RefreshEntryResult {
                    id: fetched.id,
                    path: fetched.path,
                    status: "failed".to_string(),
                    version: None,
                    error: Some(error.code.to_string()),
                    source_bytes: fetched.source_bytes,
                    output_bytes: 0,
                    duration_ms: fetched.duration_ms,
                });
                continue;
            }
            if fetched.not_modified {
                results.push(RefreshEntryResult {
                    id: fetched.id,
                    path: fetched.path,
                    status: "not_modified".to_string(),
                    version: None,
                    error: None,
                    source_bytes: fetched.source_bytes,
                    output_bytes: 0,
                    duration_ms: fetched.duration_ms,
                });
                continue;
            }
            let Some(sanitized) = fetched.sanitized else {
                let code = "sanitizer";
                {
                    let entry_state = inner.state.entry_mut(&fetched.id);
                    entry_state.last_error = Some(code.to_string());
                    entry_state.consecutive_failures =
                        entry_state.consecutive_failures.saturating_add(1);
                    entry_state.stale = entry_state.consecutive_failures >= 7;
                    entry_state.next_check_ms = next_failure_ms(
                        now,
                        refresh_s,
                        min_refresh_s,
                        entry_state.consecutive_failures,
                        None,
                    );
                }
                results.push(RefreshEntryResult {
                    id: fetched.id,
                    path: fetched.path,
                    status: "failed".to_string(),
                    version: None,
                    error: Some(code.to_string()),
                    source_bytes: fetched.source_bytes,
                    output_bytes: 0,
                    duration_ms: fetched.duration_ms,
                });
                continue;
            };
            let output_bytes = sanitized.bytes.len() as u64;
            inner.state.entry_mut(&fetched.id).output_bytes = output_bytes;
            pending_meta.push((
                fetched.id.clone(),
                fetched.path.clone(),
                fetched.source_bytes,
                output_bytes,
                fetched.duration_ms,
            ));
            pending_pages.insert(fetched.path.clone(), sanitized);
            results.push(RefreshEntryResult {
                id: fetched.id,
                path: fetched.path,
                status: "pending".to_string(),
                version: None,
                error: None,
                source_bytes: fetched.source_bytes,
                output_bytes,
                duration_ms: fetched.duration_ms,
            });
        }
        let mut changed_pages_summary = 0usize;
        if !pending_pages.is_empty() {
            let mut pages = Vec::with_capacity(pending_pages.len());
            for (path, sanitized) in pending_pages {
                let Ok(page_path) = PagePath::parse(&path) else {
                    continue;
                };
                let size = u32::try_from(sanitized.bytes.len()).unwrap_or(u32::MAX);
                pages.push((
                    page_path.clone(),
                    sanitized.bytes,
                    PageEntry {
                        path: page_path,
                        title: sanitized.title,
                        block: sanitized.block_id,
                        size,
                    },
                ));
            }
            let index = inner
                .config
                .entries
                .iter()
                .find(|entry| entry.path == "index")
                .map(|entry| entry.path.clone())
                .unwrap_or_else(|| "index".to_string());
            let publish = self
                .publish_locked(
                    &mut inner,
                    now,
                    profile,
                    region,
                    MirrorPublishRequest {
                        pages,
                        mirror: None,
                        index,
                        takedown_note: false,
                    },
                )
                .await;
            match publish {
                Ok(outcome) => {
                    let version = outcome.version();
                    let (status, changed_pages) = match outcome {
                        PublishOutcome::Published { changed_pages, .. } => {
                            ("published", changed_pages)
                        }
                        PublishOutcome::Republished { .. } | PublishOutcome::Unchanged { .. } => {
                            ("unchanged", 0)
                        }
                    };
                    let body_hash = inner
                        .state
                        .published
                        .as_ref()
                        .map(|published| published.body_hash.clone());
                    for (id, _path, _, _, _) in &pending_meta {
                        let refresh_s = inner
                            .config
                            .entry(id)
                            .map(|entry| entry.refresh_s)
                            .unwrap_or(inner.config.limits.default_refresh_s);
                        let min_refresh_s = inner.config.limits.min_refresh_s;
                        let entry_state = inner.state.entry_mut(id);
                        entry_state.next_check_ms =
                            next_success_ms(now, refresh_s, min_refresh_s, id);
                        entry_state.published_version = version;
                        if let Some(body_hash) = &body_hash {
                            entry_state.published_body_hash = Some(body_hash.clone());
                        }
                    }
                    for result in &mut results {
                        if result.status == "pending" {
                            result.status = status.to_string();
                            result.version = Some(version);
                        }
                    }
                    changed_pages_summary = changed_pages;
                }
                Err(error) => {
                    let code = error.code;
                    for (id, _path, _, _, _) in &pending_meta {
                        let refresh_s = inner
                            .config
                            .entry(id)
                            .map(|entry| entry.refresh_s)
                            .unwrap_or(inner.config.limits.default_refresh_s);
                        let min_refresh_s = inner.config.limits.min_refresh_s;
                        let entry_state = inner.state.entry_mut(id);
                        entry_state.last_error = Some(code.to_string());
                        entry_state.consecutive_failures =
                            entry_state.consecutive_failures.saturating_add(1);
                        entry_state.stale = entry_state.consecutive_failures >= 7;
                        entry_state.next_check_ms = next_failure_ms(
                            now,
                            refresh_s,
                            min_refresh_s,
                            entry_state.consecutive_failures,
                            None,
                        );
                    }
                    for result in &mut results {
                        if result.status == "pending" {
                            result.status = "failed".to_string();
                            result.error = Some(code.to_string());
                        }
                    }
                }
            }
        }
        let _ = save_mirror_file(&self.data_dir, &inner.config, &inner.state);
        drop(inner);
        let version_for_summary = results
            .iter()
            .find_map(|result| result.version)
            .or(published_version)
            .unwrap_or(0);
        for result in &results {
            let summary = match result.status.as_str() {
                "failed" => format!(
                    "mirror refresh failed: {} (entry {})",
                    result.error.as_deref().unwrap_or("internal"),
                    result.id
                ),
                "not_modified" => format!(
                    "mirror refresh v{}: 0 changed, not modified (entry {}, {} ms)",
                    version_for_summary, result.id, result.duration_ms
                ),
                _ => format!(
                    "mirror refresh v{}: {} changed (entry {}, {} bytes, {} ms{})",
                    result.version.unwrap_or(version_for_summary),
                    changed_pages_summary,
                    result.id,
                    result.output_bytes,
                    result.duration_ms,
                    if manual { ", manual" } else { "" }
                ),
            };
            self.activity.record(
                "mirror",
                "REFRESH",
                "/api/pages/mirror/refresh",
                summary,
                result.status != "failed",
                result.error.clone(),
            );
        }
        results
    }

    /// Build/compare/sign/publish the full page set. The caller holds the inner lock.
    async fn publish_locked(
        &self,
        inner: &mut Inner,
        now: u64,
        profile: &'static LoraProfile,
        region: &'static Region,
        request: MirrorPublishRequest,
    ) -> Result<PublishOutcome, MirrorError> {
        let site = inner.key.as_ref().map(MirrorKey::site).ok_or_else(|| {
            MirrorError::conflict("operator_key_required", "mirror signing key is unavailable")
        })?;
        let config = inner.config.clone();
        let published_body = inner
            .state
            .published
            .as_ref()
            .and_then(|published| published.body())
            .and_then(|body| cbor_from_bytes::<ManifestBody>(&body).ok());
        let mut prepared: BTreeMap<String, PreparedPage> = BTreeMap::new();
        if let Some(published_body) = &published_body {
            let published_mirror = published_body.mirror.as_ref();
            for page in &published_body.pages {
                let Some(entry) = config.entry_by_path(page.path.as_str()) else {
                    continue;
                };
                // Never reuse bytes from an older source URL under new signed provenance. A
                // changed source is refetched below (or omitted if the entry is disabled).
                let same_source = published_mirror
                    .and_then(|mirror| mirror.source_url(&page.path))
                    .is_some_and(|source_url| source_url == entry.source_url);
                if same_source {
                    prepared.insert(
                        page.path.as_str().to_string(),
                        PreparedPage {
                            entry: page.clone(),
                            bytes: Vec::new(),
                        },
                    );
                }
            }
        }
        for (path, bytes, entry) in request.pages {
            prepared.insert(path.as_str().to_string(), PreparedPage { entry, bytes });
        }
        // A version must include every enabled configured entry. On the first publish (or after a
        // new entry was added) the entry may not have a page yet; fetch it before publishing so a
        // single refresh run cannot produce a partial site that would immediately bump again.
        let configured = config.entries.clone();
        for entry in configured {
            if prepared.contains_key(&entry.path) || !entry.enabled {
                continue;
            }
            let conditional = inner
                .state
                .entry(&entry.id)
                .map(|state| Conditional {
                    etag: state.etag.clone(),
                    last_modified: state.last_modified.clone(),
                })
                .unwrap_or_default();
            let mut fetched = fetch_entry(
                self.fetcher.clone(),
                config.clone(),
                entry.clone(),
                conditional.clone(),
                profile,
                region,
                false,
            )
            .await;
            if fetched.not_modified && fetched.sanitized.is_none() {
                fetched = fetch_entry(
                    self.fetcher.clone(),
                    config.clone(),
                    entry.clone(),
                    Conditional::default(),
                    profile,
                    region,
                    true,
                )
                .await;
            }
            if let Some(sanitized) = fetched.sanitized {
                let page_path = PagePath::parse(&entry.path).map_err(|error| {
                    MirrorError::new("internal", format!("page path: {error}"), 500)
                })?;
                let size = u32::try_from(sanitized.bytes.len()).unwrap_or(u32::MAX);
                prepared.insert(
                    entry.path.clone(),
                    PreparedPage {
                        entry: PageEntry {
                            path: page_path,
                            title: sanitized.title,
                            block: sanitized.block_id,
                            size,
                        },
                        bytes: sanitized.bytes,
                    },
                );
                let state = inner.state.entry_mut(&entry.id);
                state.last_success_ms = now;
                state.last_checked_ms = now;
                state.source_bytes = fetched.source_bytes;
                state.etag = fetched.etag;
                state.last_modified = fetched.last_modified;
                state.source_sha256 = fetched.source_sha256;
            } else if let Some(error) = fetched.error {
                return Err(MirrorError::from_fetch(error));
            } else {
                return Err(MirrorError::new(
                    "source_unavailable",
                    format!("cannot prepare mirror page '{}': sanitizer", entry.path),
                    502,
                ));
            }
        }
        // Read existing blocks from the page store; refetch enabled entries whose block vanished
        // (cache clear) and drop disabled entries that cannot be reconstructed without a fetch.
        let paths: Vec<String> = prepared.keys().cloned().collect();
        for path in paths {
            let Some(page) = prepared.get(&path) else {
                continue;
            };
            if !page.bytes.is_empty() {
                continue;
            }
            match self.pages.block_read(&site, &page.entry.block) {
                Ok(crate::pages::BlockRead::Found(content)) => {
                    if let Some(page) = prepared.get_mut(&path) {
                        page.bytes = content.bytes;
                    }
                }
                _ => {
                    let Some(entry) = config.entry_by_path(&path).cloned() else {
                        prepared.remove(&path);
                        continue;
                    };
                    if !entry.enabled {
                        prepared.remove(&path);
                        continue;
                    }
                    let fetched = fetch_entry(
                        self.fetcher.clone(),
                        config.clone(),
                        entry.clone(),
                        Conditional::default(),
                        profile,
                        region,
                        true,
                    )
                    .await;
                    if let Some(sanitized) = fetched.sanitized {
                        let page_path = PagePath::parse(&entry.path).map_err(|error| {
                            MirrorError::new("internal", format!("page path: {error}"), 500)
                        })?;
                        let size = u32::try_from(sanitized.bytes.len()).unwrap_or(u32::MAX);
                        prepared.insert(
                            path.clone(),
                            PreparedPage {
                                entry: PageEntry {
                                    path: page_path,
                                    title: sanitized.title,
                                    block: sanitized.block_id,
                                    size,
                                },
                                bytes: sanitized.bytes,
                            },
                        );
                        let state = inner.state.entry_mut(&entry.id);
                        state.last_success_ms = now;
                        state.last_checked_ms = now;
                        state.source_bytes = fetched.source_bytes;
                        state.etag = fetched.etag;
                        state.last_modified = fetched.last_modified;
                        state.source_sha256 = fetched.source_sha256;
                    } else if let Some(error) = fetched.error {
                        return Err(MirrorError::from_fetch(error));
                    } else {
                        return Err(MirrorError::new(
                            "source_unavailable",
                            format!("cannot rebuild mirror page '{path}': sanitizer"),
                            502,
                        ));
                    }
                }
            }
        }
        if prepared.is_empty() {
            return Err(MirrorError::conflict(
                "index_unavailable",
                "no mirror page is available to publish",
            ));
        }
        let index = request.index;
        let index_path = PagePath::parse(&index)
            .map_err(|error| MirrorError::new("internal", format!("index path: {error}"), 500))?;
        if !prepared.contains_key(index_path.as_str()) {
            return Err(MirrorError::conflict(
                "index_unavailable",
                format!("the index page '{index}' is not available to publish"),
            ));
        }
        let pages: Vec<PageEntry> = prepared.values().map(|page| page.entry.clone()).collect();
        let mirror = match request.mirror {
            Some(mirror) => Some(mirror),
            None => {
                let mut mirror_pages = Vec::with_capacity(pages.len());
                for page in &pages {
                    let entry = config.entry_by_path(page.path.as_str()).ok_or_else(|| {
                        MirrorError::new(
                            "internal",
                            "mirror page has no configured provenance entry",
                            500,
                        )
                    })?;
                    mirror_pages.push(MirrorPage {
                        path: page.path.clone(),
                        source_url: entry.source_url.clone(),
                    });
                }
                mirror_pages.sort_by(|left, right| left.path.as_str().cmp(right.path.as_str()));
                Some(MirrorMetadata {
                    operator: config.operator.clone(),
                    sanitizer: MIRROR_SANITIZER.to_string(),
                    pages: mirror_pages,
                })
            }
        };
        let published_version = inner
            .state
            .published
            .as_ref()
            .map(|published| published.version);
        let published_updated = inner
            .state
            .published
            .as_ref()
            .map(|published| published.updated_ms);
        let compare_version =
            published_version.unwrap_or_else(|| inner.state.version_counter.saturating_add(1));
        let compare_updated = published_updated.unwrap_or(now);
        let candidate = ManifestBody {
            v: 1,
            site,
            version: compare_version,
            updated_ms: compare_updated,
            index: index_path.clone(),
            channel: None,
            pages: pages.clone(),
            assets: Vec::new(),
            mirror: mirror.clone(),
        };
        let candidate_bytes = candidate.canonical_bytes();
        if let Some(published) = &inner.state.published {
            if published.body().as_deref() == Some(candidate_bytes.as_slice()) {
                if self.pages.site_detail(&site).ok().flatten().is_none() {
                    let envelope = published.envelope().ok_or_else(|| {
                        MirrorError::new("internal", "stored mirror envelope is invalid", 500)
                    })?;
                    let blocks: Vec<(BlockId, Vec<u8>)> = prepared
                        .values()
                        .map(|page| (page.entry.block, page.bytes.clone()))
                        .collect();
                    self.pages
                        .publish_bundle_with_source(
                            &envelope,
                            blocks,
                            true,
                            config.limits.pin,
                            "mirror",
                            now,
                        )
                        .map_err(MirrorError::from_page)?;
                    return Ok(PublishOutcome::Republished {
                        version: published.version,
                    });
                }
                return Ok(PublishOutcome::Unchanged {
                    version: published.version,
                });
            }
        }
        let version = inner
            .state
            .version_counter
            .max(published_version.unwrap_or(0))
            .saturating_add(1);
        let body = ManifestBody {
            version,
            updated_ms: now,
            ..candidate
        };
        let envelope = body
            .sign(inner.key.as_ref().expect("key checked").identity())
            .map_err(|error| {
                let code = if error.to_string().contains("too large") {
                    "manifest_too_large"
                } else {
                    "manifest_invalid"
                };
                MirrorError::new(code, format!("cannot sign mirror manifest: {error}"), 413)
            })?;
        let blocks: Vec<(BlockId, Vec<u8>)> = prepared
            .values()
            .map(|page| (page.entry.block, page.bytes.clone()))
            .collect();
        let envelope_bytes = envelope.to_bytes();
        let outcome = self
            .pages
            .publish_bundle_with_source(
                &envelope_bytes,
                blocks,
                true,
                config.limits.pin,
                "mirror",
                now,
            )
            .map_err(MirrorError::from_page)?;
        let changed_pages = published_body
            .as_ref()
            .map(|published| {
                published
                    .pages
                    .iter()
                    .filter(|old| {
                        !pages.iter().any(|new| {
                            new.path == old.path
                                && new.block == old.block
                                && new.title == old.title
                                && new.size == old.size
                        })
                    })
                    .count()
                    + pages
                        .iter()
                        .filter(|new| !published.pages.iter().any(|old| old.path == new.path))
                        .count()
            })
            .unwrap_or(pages.len());
        let body_hash = openmesh_core::pages::block_id(&envelope.body).to_hex();
        let page_bytes: u64 = pages.iter().map(|page| page.size as u64).sum();
        inner.state.record_manifest(
            PublishedManifest {
                version,
                updated_ms: now,
                body_hash,
                body_hex: hex::encode(&envelope.body),
                envelope_hex: hex::encode(&envelope_bytes),
                page_count: pages.len(),
                page_bytes,
                stored_ms: now,
            },
            config.limits.max_versions,
        );
        let body_hash_for_entries = inner
            .state
            .published
            .as_ref()
            .map(|published| published.body_hash.clone());
        for page in &pages {
            if let Some(entry) = config.entry_by_path(page.path.as_str()) {
                let state = inner.state.entry_mut(&entry.id);
                state.published_version = version;
                state.published_body_hash = body_hash_for_entries.clone();
                state.output_bytes = page.size as u64;
            }
        }
        inner.state.version_counter = inner.state.version_counter.max(outcome.version);
        let _ = save_mirror_file(&self.data_dir, &inner.config, &inner.state);
        self.activity.record(
            "mirror",
            "PUBLISH",
            "/api/pages/mirror",
            format!(
                "mirror published v{version} ({} pages, {page_bytes} bytes, {changed_pages} changed)",
                pages.len()
            ),
            true,
            None,
        );
        Ok(PublishOutcome::Published {
            version,
            changed_pages,
        })
    }
}

impl PublishOutcome {
    fn version(&self) -> u64 {
        match self {
            Self::Unchanged { version }
            | Self::Republished { version }
            | Self::Published { version, .. } => *version,
        }
    }
}

struct MirrorPublishRequest {
    pages: Vec<(PagePath, Vec<u8>, PageEntry)>,
    mirror: Option<MirrorMetadata>,
    index: String,
    #[allow(dead_code)]
    takedown_note: bool,
}

fn fetch_entry(
    fetcher: Arc<dyn MirrorFetcher>,
    config: MirrorConfig,
    entry: MirrorEntry,
    conditional: Conditional,
    profile: &'static LoraProfile,
    region: &'static Region,
    force_unconditional: bool,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = FetchedEntry> + Send>> {
    Box::pin(async move {
        let started = Instant::now();
        let conditional = if force_unconditional {
            Conditional::default()
        } else {
            conditional
        };
        let user_agent = user_agent(&config);
        let result = fetch_source(
            fetcher.as_ref(),
            &entry.source_url,
            &config.allow_hosts,
            &conditional,
            config.limits.max_redirects,
            config.limits.timeout_ms,
            config.limits.max_source_bytes,
            &user_agent,
        )
        .await;
        let mut fetched = FetchedEntry {
            id: entry.id.clone(),
            path: entry.path.clone(),
            duration_ms: started.elapsed().as_millis() as u64,
            source_sha256: None,
            source_bytes: 0,
            etag: conditional.etag.clone(),
            last_modified: conditional.last_modified.clone(),
            sanitized: None,
            not_modified: false,
            error: None,
        };
        match result {
            Ok(FetchOutcome::NotModified) => {
                fetched.not_modified = true;
            }
            Ok(FetchOutcome::Modified {
                body,
                etag,
                last_modified,
                charset,
            }) => {
                fetched.source_bytes = body.len() as u64;
                fetched.source_sha256 = Some(sha256_hex(&body));
                fetched.etag = etag;
                fetched.last_modified = last_modified;
                let max_output = config.effective_max_output(profile, region);
                let options = SanitizeOptions {
                    page_path: entry.path.clone(),
                    source_url: entry.source_url.clone(),
                    operator: config.operator.clone(),
                    same_site: config
                        .entries
                        .iter()
                        .map(|entry| (entry.source_url.clone(), entry.path.clone()))
                        .collect(),
                    max_output_bytes: max_output,
                };
                match sanitize_html(&body, charset.as_deref(), &options) {
                    Ok(sanitized) => fetched.sanitized = Some(sanitized),
                    Err(error) => {
                        fetched.error = Some(FetchError::new(error.code, error.message));
                    }
                }
            }
            Err(error) => fetched.error = Some(error),
        }
        fetched
    })
}

fn user_agent(config: &MirrorConfig) -> String {
    let base = format!("openmesh-mirror/{}", openmesh_core::CRATE_VERSION);
    let contact = config.contact.trim();
    if contact.is_empty() {
        base
    } else {
        format!("{base} (+{contact})")
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    hex::encode(digest)
}

fn jitter_fraction(entry_id: &str, now: u64) -> u64 {
    let digest = Sha256::digest(format!("{entry_id}:{now}").as_bytes());
    let mut bytes = [0u8; 8];
    bytes.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(bytes) % 200
}

fn next_success_ms(now: u64, refresh_s: u64, min_refresh_s: u64, entry_id: &str) -> u64 {
    let base = refresh_s.saturating_mul(1000);
    let fraction = jitter_fraction(entry_id, now);
    let offset = base.saturating_mul(fraction) / 1000; // 0..=19.9 %
    let jittered = if fraction >= 100 {
        base.saturating_add(offset.saturating_sub(base / 10))
    } else {
        base.saturating_sub(base / 10).saturating_add(offset)
    };
    let floor = min_refresh_s.saturating_mul(1000);
    now.saturating_add(jittered.max(floor))
}

fn next_failure_ms(
    now: u64,
    refresh_s: u64,
    min_refresh_s: u64,
    failures: u32,
    retry_after_s: Option<u64>,
) -> u64 {
    let floor = min_refresh_s.saturating_mul(1000);
    let base = 60_000u64
        .saturating_mul(1u64 << failures.min(6))
        .min(refresh_s.saturating_mul(1000))
        .max(floor);
    let retry = retry_after_s
        .map(|seconds| seconds.saturating_mul(1000).min(24 * 60 * 60 * 1000))
        .unwrap_or(0);
    now.saturating_add(base.max(retry))
}

/// Static profile/region for the recovery fetches that publish_locked may need.
const PROFILE_MEDIUM_FAST: &LoraProfile = &util::MEDIUM_FAST;
const REGION_EU868: &Region = &util::REGIONS[0];
