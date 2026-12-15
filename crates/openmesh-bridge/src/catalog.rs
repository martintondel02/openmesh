//! OpenWeb site-catalog hint store (v0.9): Public Mesh catalogs as untrusted, clearable hints.
//!
//! Normative contract: `docs/design/pages-catalog.md` §6/§10 and ADR-0013 §7. A catalog is an
//! ordinary `application/openmesh-page-catalog+cbor` attachment resource received on the built-in
//! Public Mesh channel. Nothing here verifies or signs anything: the signed site manifest remains
//! the only provenance for site content, so every stored field is a hint.
//!
//! # Storage choice: durable, small and clearable
//!
//! Hints are persisted in `<data-dir>/pages/catalog.redb` (entries plus a bounded processed-document
//! table) instead of being session-only. A catalog can be re-announced, so durability is not needed
//! for correctness, but a durable list makes the discovery surface stable across a bridge restart
//! and matches the "clearable public list" wording of pages-catalog.md §8. The table is separate
//! from the page store and never affects cached sites or pages: [`CatalogStore::clear`] drops only
//! hints. Every write is a small redb transaction; the store is capped so a hostile publisher
//! cannot grow it without bound.
//!
//! # Merge, dedupe and rate semantics
//!
//! * The canonical document id (`SHA-256` of the canonical bytes) is remembered for a bounded
//!   number of documents; an identical replay is dropped before merging (pages-catalog.md §6.3.1).
//! * Per entry: expired entries are skipped, a lower `version` than the tracked entry is stale and
//!   rejected, an identical entry at the same version updates only `last_seen_ms`, a different
//!   entry at the same version is a conflict and the tracked entry wins, and a strictly greater
//!   version replaces the entry (§6.3.2–6.3.5).
//! * Ingest is limited per source node (chosen bridge defaults from §10.1: one catalog per five
//!   minutes and at most twelve per hour). A denied document consumes no slot. The core
//!   [`AnnounceLimiter`] (keyed by site key, burst 2, one per five minutes) gates *publishing*.
//! * The store keeps at most [`CatalogStoreConfig::max_entries`] site hints, at most
//!   [`CatalogStoreConfig::max_entries_per_source`] per source origin and at most
//!   [`CatalogStoreConfig::max_sources`] source windows; eviction is deterministic
//!   (least-recently-seen, then smallest site key).
//!
//! No document or entry body is ever logged: diagnostics carry only id, site keys, versions and
//! counts ([`CatalogIngest`]).

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use anyhow::{Context, Result as AnyResult};
use redb::{Database, ReadableTable, ReadableTableMetadata, TableDefinition};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use openmesh_core::NodeId;
use openmesh_core::pages::SiteKey;
use openmesh_core::pages_catalog::{
    AnnounceLimiter, CatalogDocument, CatalogEntry, MIME_PAGE_CATALOG_CBOR, catalog_limits,
};

/// Default maximum number of tracked site hints (bridge hint-store bound).
pub const DEFAULT_MAX_ENTRIES: usize = 256;
/// Default maximum number of hints one source origin may occupy.
pub const DEFAULT_MAX_ENTRIES_PER_SOURCE: usize = 32;
/// Default maximum number of source-node windows kept by the ingest rate limiter.
pub const DEFAULT_MAX_SOURCES: usize = 256;
/// Default maximum number of remembered catalog document ids (replay dedupe bound).
pub const DEFAULT_MAX_DOCUMENTS: usize = 512;
/// Chosen per-source ingest interval: one catalog per five minutes (pages-catalog.md §10.1).
pub const DEFAULT_SOURCE_INTERVAL_MS: u64 = catalog_limits::ANNOUNCE_INTERVAL_MS;
/// Chosen per-source ingest ceiling: twelve catalogs per hour (pages-catalog.md §10.1).
pub const DEFAULT_SOURCE_MAX_PER_HOUR: usize = 12;
/// Default number of entries returned by `GET /api/pages/catalog`.
pub const DEFAULT_LIST_LIMIT: usize = 50;
/// Maximum number of entries one catalog list response may return.
pub const MAX_LIST_LIMIT: usize = 200;
/// Maximum raw `POST /api/pages/catalog/announce` body (base64 + JSON overhead).
pub const MAX_ANNOUNCE_BODY_BYTES: usize = 16 * 1024;

const HOUR_MS: u64 = 60 * 60 * 1_000;

const ENTRIES: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog_entries");
const DOCUMENTS: TableDefinition<&str, &[u8]> = TableDefinition::new("catalog_documents");

/// Bridge catalog-store bounds and ingest-rate defaults.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogStoreConfig {
    /// Maximum tracked site hints.
    pub max_entries: usize,
    /// Maximum tracked hints per source origin (`"manual"` counts as one origin).
    pub max_entries_per_source: usize,
    /// Maximum source-node windows kept by the ingest limiter.
    pub max_sources: usize,
    /// Maximum remembered document ids (replay dedupe).
    pub max_documents: usize,
    /// Minimum time between two accepted catalogs from one source node (0 disables).
    pub source_interval_ms: u64,
    /// Maximum accepted catalogs from one source node per rolling hour.
    pub source_max_per_hour: usize,
}

impl Default for CatalogStoreConfig {
    fn default() -> Self {
        Self {
            max_entries: DEFAULT_MAX_ENTRIES,
            max_entries_per_source: DEFAULT_MAX_ENTRIES_PER_SOURCE,
            max_sources: DEFAULT_MAX_SOURCES,
            max_documents: DEFAULT_MAX_DOCUMENTS,
            source_interval_ms: DEFAULT_SOURCE_INTERVAL_MS,
            source_max_per_hour: DEFAULT_SOURCE_MAX_PER_HOUR,
        }
    }
}

/// A catalog-store error with the HTTP status the bridge maps it to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CatalogError {
    /// Malformed document, unknown format version or an invalid request.
    BadRequest(String),
    /// The document or announce body exceeds a hard size bound.
    TooLarge(String),
    /// Stale/conflicting announce against a tracked hint.
    Conflict(String),
    /// Publishing is locally rate-limited.
    RateLimited {
        /// Lower-bound wait before retrying, in milliseconds.
        retry_after_ms: u64,
    },
    /// Local storage failure.
    Internal(String),
}

impl CatalogError {
    /// HTTP status code for this error.
    pub fn status(&self) -> u16 {
        match self {
            Self::BadRequest(_) => 400,
            Self::TooLarge(_) => 413,
            Self::Conflict(_) => 409,
            Self::RateLimited { .. } => 429,
            Self::Internal(_) => 500,
        }
    }

    /// Stable machine-readable error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::BadRequest(_) => "bad_request",
            Self::TooLarge(_) => "too_large",
            Self::Conflict(_) => "conflict",
            Self::RateLimited { .. } => "rate_limited",
            Self::Internal(_) => "internal",
        }
    }

    fn message(&self) -> &str {
        match self {
            Self::BadRequest(message)
            | Self::TooLarge(message)
            | Self::Conflict(message)
            | Self::Internal(message) => message,
            Self::RateLimited { .. } => "catalog announce is rate-limited",
        }
    }
}

impl fmt::Display for CatalogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for CatalogError {}

fn db_err(error: impl fmt::Display) -> CatalogError {
    CatalogError::Internal(format!("catalog store: {error}"))
}

/// Map a core catalog error onto the bridge's status classes (413 for size, 400 otherwise).
fn core_error(error: openmesh_core::Error) -> CatalogError {
    use openmesh_core::Error;
    match error {
        Error::PayloadTooLarge { size, max } => {
            CatalogError::TooLarge(format!("catalog is {size} bytes; the hard limit is {max}"))
        }
        Error::UnsupportedVersion(version) => {
            CatalogError::BadRequest(format!("unsupported catalog format version {version}"))
        }
        Error::Malformed(message) => {
            CatalogError::BadRequest(format!("malformed catalog: {message}"))
        }
        Error::Codec(message) => CatalogError::BadRequest(format!("malformed catalog: {message}")),
        other => CatalogError::BadRequest(format!("invalid catalog: {other}")),
    }
}

/// Decode a catalog resource or announce body with the core limits.
pub fn decode_catalog(bytes: &[u8]) -> Result<CatalogDocument, CatalogError> {
    if bytes.len() > catalog_limits::MAX_CATALOG_BYTES {
        return Err(CatalogError::TooLarge(format!(
            "catalog is {} bytes; the hard limit is {}",
            bytes.len(),
            catalog_limits::MAX_CATALOG_BYTES
        )));
    }
    CatalogDocument::decode(bytes).map_err(core_error)
}

/// One tracked site hint plus bridge bookkeeping.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredCatalogEntry {
    /// The untrusted hint itself.
    pub entry: CatalogEntry,
    /// `"announce"` for a Public Mesh catalog, `"manual"` for a locally announced selection.
    pub source: String,
    /// Lowercase hex source node for a mesh announce; absent for a local/manual announce.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_node: Option<String>,
    /// Lowercase hex id of the catalog document that last changed or re-confirmed the hint.
    pub document: String,
    /// When this site hint was first stored.
    pub first_seen_ms: u64,
    /// When this site hint was last seen in an accepted catalog.
    pub last_seen_ms: u64,
}

/// API/WS view of one tracked hint (no source-node id; hint fields only).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntryView {
    /// Lowercase hex site key.
    pub site_key: String,
    /// Author-asserted manifest version (`0` = unknown).
    pub version: u64,
    /// Untrusted display title.
    pub title: String,
    /// Author-asserted page count.
    pub pages: u32,
    /// Author-asserted page-document bytes.
    pub bytes: u32,
    /// Author-asserted site update time.
    pub updated_ms: u64,
    /// Optional author-asserted expiry.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
    /// Optional public home-channel hint (lowercase hex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// Optional untrusted description.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// `"announce"` (Public Mesh) or `"manual"` (local announce).
    pub source: String,
    /// First time this site hint was stored.
    pub first_seen_ms: u64,
    /// Last time this site hint was seen in an accepted catalog.
    pub last_seen_ms: u64,
    /// Not expired and within the seven-day default freshness window.
    pub fresh: bool,
}

impl StoredCatalogEntry {
    /// Render the REST/WS view at `now_ms`.
    pub fn view(&self, now_ms: u64) -> CatalogEntryView {
        CatalogEntryView {
            site_key: self.entry.site.to_hex(),
            version: self.entry.version,
            title: self.entry.title.clone(),
            pages: self.entry.pages,
            bytes: self.entry.bytes,
            updated_ms: self.entry.updated_ms,
            expires_ms: self.entry.expires_ms,
            channel: self.entry.channel.map(|channel| channel.to_hex()),
            description: self.entry.description.clone(),
            source: self.source.clone(),
            first_seen_ms: self.first_seen_ms,
            last_seen_ms: self.last_seen_ms,
            fresh: self
                .entry
                .is_fresh(now_ms, catalog_limits::DEFAULT_MAX_AGE_MS),
        }
    }
}

/// `GET /api/pages/catalog` payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogList {
    /// Newest `last_seen_ms` across the tracked hints, or `0` when the catalog is empty.
    pub updated_ms: u64,
    /// Tracked hints, newest `last_seen_ms` first, then ascending site key.
    pub entries: Vec<CatalogEntryView>,
}

/// `POST /api/pages/catalog/announce` payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogAnnounce {
    /// Canonical document id (`SHA-256`, lowercase hex) of the announced catalog.
    pub id: String,
    /// Number of entries in the announced document.
    pub entries: usize,
    /// True once the resource transfer has been queued on the Public Mesh channel.
    pub published: bool,
}

/// `page_catalog` WS event payload.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEvent {
    /// Canonical document id (lowercase hex).
    pub id: String,
    /// Receive time in Unix milliseconds.
    pub received_ms: u64,
    /// Tracked views for the document's site keys, in canonical (ascending site key) order.
    pub entries: Vec<CatalogEntryView>,
}

/// What one catalog ingest changed, by category (diagnostics only).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogIngest {
    /// Canonical document id (lowercase hex).
    pub id: String,
    /// Entries in the received document.
    pub entries: usize,
    /// New site hints stored.
    pub added: usize,
    /// Tracked hints replaced by a strictly greater version.
    pub updated: usize,
    /// Identical entries at the tracked version (`last_seen_ms` refreshed).
    pub unchanged: usize,
    /// Entries older than the tracked version; rejected.
    pub stale: usize,
    /// Same version but different metadata; the tracked entry won.
    pub conflicts: usize,
    /// Entries already expired at receive time; skipped.
    pub expired: usize,
    /// The identical document was already processed and was dropped.
    pub duplicate: bool,
    /// The per-source ingest limiter denied the document.
    pub rate_limited: bool,
    /// Lower-bound retry wait when `rate_limited` is set.
    pub retry_after_ms: u64,
    /// Number of site hints tracked after the merge (or before, when dropped).
    pub stored: usize,
}

/// Bounded per-source-node ingest limiter (chosen bridge defaults from pages-catalog.md §10.1).
///
/// It is deterministic (the caller injects `now_ms`), session-local (a restart resets courtesy
/// limits, which is fine: they dampen abuse, they are not authorization) and bounded by
/// [`CatalogStoreConfig::max_sources`]. The core [`AnnounceLimiter`] is keyed by *site key* and is
/// used for publishing; this limiter is keyed by *source node* because that is the abuse axis for
/// unsolicited ingest.
#[derive(Debug, Default)]
pub struct SourceLimiter {
    windows: HashMap<NodeId, Vec<u64>>,
}

impl SourceLimiter {
    /// Create an empty limiter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Number of tracked source windows.
    pub fn tracked_sources(&self) -> usize {
        self.windows.len()
    }

    /// Whether `source` may deliver one catalog at `now_ms`.
    ///
    /// Returns `Ok(())` and records the attempt when allowed, or `Err(retry_after_ms)` when the
    /// interval or hourly ceiling is hit. A denied attempt is not recorded.
    pub fn allow(
        &mut self,
        source: NodeId,
        now_ms: u64,
        interval_ms: u64,
        max_per_hour: usize,
        max_sources: usize,
    ) -> Result<(), u64> {
        let max_per_hour = max_per_hour.max(1);
        self.windows
            .retain(|_, stamps| stamps.iter().any(|at| now_ms.saturating_sub(*at) < HOUR_MS));
        if !self.windows.contains_key(&source) && self.windows.len() >= max_sources.max(1) {
            let oldest = self
                .windows
                .iter()
                .map(|(node, stamps)| (*node, stamps.iter().copied().max().unwrap_or(0)))
                .min_by_key(|(node, last)| (*last, *node))
                .map(|(node, _)| node);
            if let Some(node) = oldest {
                self.windows.remove(&node);
            }
        }
        let stamps = self.windows.entry(source).or_default();
        if let Some(last) = stamps.iter().copied().max() {
            let elapsed = now_ms.saturating_sub(last);
            if elapsed < interval_ms {
                return Err(interval_ms - elapsed);
            }
        }
        if stamps.len() >= max_per_hour {
            let oldest = stamps.iter().copied().min().unwrap_or(now_ms);
            return Err(oldest.saturating_add(HOUR_MS).saturating_sub(now_ms).max(1));
        }
        stamps.push(now_ms);
        Ok(())
    }
}

/// Durable, clearable OpenWeb catalog hint store.
pub struct CatalogStore {
    dir: PathBuf,
    db: Database,
    config: CatalogStoreConfig,
    events: Option<broadcast::Sender<Arc<str>>>,
    write_lock: Mutex<()>,
    sources: Mutex<SourceLimiter>,
    announce: Mutex<AnnounceLimiter>,
}

impl CatalogStore {
    /// Open (or create) the catalog hint store under `<data-dir>/pages/catalog.redb`.
    pub fn open(
        data_dir: &Path,
        config: CatalogStoreConfig,
        events: Option<broadcast::Sender<Arc<str>>>,
    ) -> AnyResult<Self> {
        let dir = data_dir.join("pages");
        std::fs::create_dir_all(&dir)
            .with_context(|| format!("creating catalog dir {}", dir.display()))?;
        let db_path = dir.join("catalog.redb");
        let db = Database::create(&db_path)
            .with_context(|| format!("opening catalog database {}", db_path.display()))?;
        {
            let txn = db.begin_write()?;
            {
                txn.open_table(ENTRIES)?;
                txn.open_table(DOCUMENTS)?;
            }
            txn.commit()?;
        }
        Ok(Self {
            dir,
            db,
            config: CatalogStoreConfig {
                max_entries: config.max_entries.max(1),
                max_entries_per_source: config.max_entries_per_source.max(1),
                max_sources: config.max_sources.max(1),
                max_documents: config.max_documents.max(1),
                source_interval_ms: config.source_interval_ms,
                source_max_per_hour: config.source_max_per_hour.max(1),
            },
            events,
            write_lock: Mutex::new(()),
            sources: Mutex::new(SourceLimiter::new()),
            announce: Mutex::new(AnnounceLimiter::with_defaults()),
        })
    }

    /// The catalog store directory (`<data-directory>/pages`).
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The active bounds.
    pub fn config(&self) -> &CatalogStoreConfig {
        &self.config
    }

    fn emit(&self, id: &str, received_ms: u64, entries: &[CatalogEntryView]) {
        if let Some(events) = &self.events {
            let data = CatalogEvent {
                id: id.to_string(),
                received_ms,
                entries: entries.to_vec(),
            };
            let _ = events.send(Arc::from(crate::json::event_json(
                "page_catalog",
                Some(data),
            )));
        }
    }

    fn write_lock(&self) -> Result<std::sync::MutexGuard<'_, ()>, CatalogError> {
        self.write_lock
            .lock()
            .map_err(|_| CatalogError::Internal("catalog store lock poisoned".into()))
    }

    fn read_entries(&self) -> Result<BTreeMap<SiteKey, StoredCatalogEntry>, CatalogError> {
        let txn = self.db.begin_read().map_err(db_err)?;
        let table = txn.open_table(ENTRIES).map_err(db_err)?;
        let mut entries = BTreeMap::new();
        for item in table.iter().map_err(db_err)? {
            let (key, value) = item.map_err(db_err)?;
            let site = SiteKey::from_hex(key.value())
                .map_err(|error| CatalogError::Internal(format!("catalog site key: {error}")))?;
            let stored: StoredCatalogEntry = serde_json::from_slice(value.value())
                .map_err(|error| CatalogError::Internal(format!("catalog entry: {error}")))?;
            entries.insert(site, stored);
        }
        Ok(entries)
    }

    fn document_seen(&self, id: &str) -> Result<bool, CatalogError> {
        let txn = self.db.begin_read().map_err(db_err)?;
        let table = txn.open_table(DOCUMENTS).map_err(db_err)?;
        Ok(table.get(id).map_err(db_err)?.is_some())
    }

    fn remember_document(
        &self,
        txn: &redb::WriteTransaction,
        id: &str,
        now_ms: u64,
    ) -> Result<(), CatalogError> {
        let mut table = txn.open_table(DOCUMENTS).map_err(db_err)?;
        if table.len().map_err(db_err)? >= self.config.max_documents as u64 {
            let oldest = table
                .iter()
                .map_err(db_err)?
                .filter_map(|item| {
                    let (key, value) = item.ok()?;
                    let stored = value.value();
                    let at = <[u8; 8]>::try_from(stored).ok()?;
                    Some((key.value().to_string(), u64::from_be_bytes(at)))
                })
                .min_by(|(left_key, left_at), (right_key, right_at)| {
                    left_at.cmp(right_at).then_with(|| left_key.cmp(right_key))
                });
            if let Some((key, _)) = oldest {
                table.remove(key.as_str()).map_err(db_err)?;
            }
        }
        let encoded = now_ms.to_be_bytes();
        table.insert(id, encoded.as_slice()).map_err(db_err)?;
        Ok(())
    }

    /// Merge one document into `tracked` and apply the entry/source caps.
    ///
    /// The caller supplies the source tag (`"announce"` or `"manual"`), the optional source node
    /// and the canonical document id. The merge keys downgrade protection on the per-site
    /// `version` exactly as pages-catalog.md §6.3 describes.
    fn merge_into(
        &self,
        tracked: &mut BTreeMap<SiteKey, StoredCatalogEntry>,
        document: &CatalogDocument,
        now_ms: u64,
        source: &str,
        source_node: Option<&str>,
        document_id: &str,
    ) -> CatalogIngest {
        let mut report = CatalogIngest {
            id: document_id.to_string(),
            entries: document.entries.len(),
            ..CatalogIngest::default()
        };
        for entry in &document.entries {
            if entry.is_expired(now_ms) {
                report.expired += 1;
                continue;
            }
            match tracked.get(&entry.site) {
                Some(current) if entry.version < current.entry.version => {
                    report.stale += 1;
                }
                Some(current) if entry.version == current.entry.version => {
                    if current.entry == *entry {
                        report.unchanged += 1;
                        let mut refreshed = current.clone();
                        refreshed.last_seen_ms = now_ms;
                        tracked.insert(entry.site, refreshed);
                    } else {
                        // First-seen metadata wins at an equal version; only a greater version
                        // may rewrite a hint (the catalog analogue of manifest equivocation).
                        report.conflicts += 1;
                    }
                }
                Some(current) => {
                    let mut updated = current.clone();
                    updated.entry = entry.clone();
                    updated.source = source.to_string();
                    updated.source_node = source_node.map(str::to_string);
                    updated.document = document_id.to_string();
                    updated.last_seen_ms = now_ms;
                    tracked.insert(entry.site, updated);
                    report.updated += 1;
                }
                None => {
                    let candidate = StoredCatalogEntry {
                        entry: entry.clone(),
                        source: source.to_string(),
                        source_node: source_node.map(str::to_string),
                        document: document_id.to_string(),
                        first_seen_ms: now_ms,
                        last_seen_ms: now_ms,
                    };
                    let origin = origin_of(&candidate);
                    while count_origin(tracked, &origin) >= self.config.max_entries_per_source {
                        let Some(victim) = least_recent(tracked, Some(&origin)) else {
                            break;
                        };
                        tracked.remove(&victim);
                    }
                    while tracked.len() >= self.config.max_entries {
                        let Some(victim) = least_recent(tracked, None) else {
                            break;
                        };
                        tracked.remove(&victim);
                    }
                    tracked.insert(entry.site, candidate);
                    report.added += 1;
                }
            }
        }
        report.stored = tracked.len();
        report
    }

    fn write_entries(
        &self,
        txn: &redb::WriteTransaction,
        before: &BTreeSet<SiteKey>,
        tracked: &BTreeMap<SiteKey, StoredCatalogEntry>,
    ) -> Result<(), CatalogError> {
        let mut table = txn.open_table(ENTRIES).map_err(db_err)?;
        for site in before {
            if !tracked.contains_key(site) {
                table.remove(site.to_hex().as_str()).map_err(db_err)?;
            }
        }
        for (site, stored) in tracked {
            let body = serde_json::to_vec(stored)
                .map_err(|error| CatalogError::Internal(format!("catalog entry: {error}")))?;
            table
                .insert(site.to_hex().as_str(), body.as_slice())
                .map_err(db_err)?;
        }
        Ok(())
    }

    /// Ingest one catalog resource received from `source` on the Public Mesh channel.
    ///
    /// The caller is responsible for the channel policy: only a catalog that arrived on the
    /// built-in Public Mesh channel may reach this method (direct and private-channel catalogs are
    /// rejected in the runtime before decode). Invalid/oversize documents are errors; a duplicate,
    /// rate-limited or all-expired document is a no-op with the corresponding flags.
    pub fn ingest(
        &self,
        source: NodeId,
        bytes: &[u8],
        now_ms: u64,
    ) -> Result<CatalogIngest, CatalogError> {
        let document = decode_catalog(bytes)?;
        let id = document.id().map_err(core_error)?.to_hex();
        let _guard = self.write_lock()?;
        if self.document_seen(&id)? {
            let stored = self.read_entries()?.len();
            return Ok(CatalogIngest {
                id,
                entries: document.entries.len(),
                duplicate: true,
                stored,
                ..CatalogIngest::default()
            });
        }
        let retry = {
            let mut sources = self.sources.lock().map_err(|_| {
                CatalogError::Internal("catalog source limiter lock poisoned".into())
            })?;
            sources.allow(
                source,
                now_ms,
                self.config.source_interval_ms,
                self.config.source_max_per_hour,
                self.config.max_sources,
            )
        };
        if let Err(retry_after_ms) = retry {
            let stored = self.read_entries()?.len();
            return Ok(CatalogIngest {
                id,
                entries: document.entries.len(),
                rate_limited: true,
                retry_after_ms,
                stored,
                ..CatalogIngest::default()
            });
        }

        let mut tracked = self.read_entries()?;
        let before: BTreeSet<SiteKey> = tracked.keys().copied().collect();
        let report = self.merge_into(
            &mut tracked,
            &document,
            now_ms,
            "announce",
            Some(&source.to_hex()),
            &id,
        );
        let txn = self.db.begin_write().map_err(db_err)?;
        {
            self.write_entries(&txn, &before, &tracked)?;
            self.remember_document(&txn, &id, now_ms)?;
        }
        txn.commit().map_err(db_err)?;
        let entries: Vec<CatalogEntryView> = document
            .entries
            .iter()
            .filter_map(|entry| tracked.get(&entry.site).map(|stored| stored.view(now_ms)))
            .collect();
        self.emit(&id, now_ms, &entries);
        Ok(report)
    }

    /// List tracked hints, optionally only fresh ones, sorted newest-seen first.
    pub fn list(
        &self,
        fresh_only: bool,
        limit: usize,
        now_ms: u64,
    ) -> Result<CatalogList, CatalogError> {
        let tracked = self.read_entries()?;
        let updated_ms = tracked
            .values()
            .map(|stored| stored.last_seen_ms)
            .max()
            .unwrap_or(0);
        let mut entries: Vec<CatalogEntryView> = tracked
            .values()
            .map(|stored| stored.view(now_ms))
            .filter(|view| !fresh_only || view.fresh)
            .collect();
        entries.sort_by(|left, right| {
            right
                .last_seen_ms
                .cmp(&left.last_seen_ms)
                .then_with(|| left.site_key.cmp(&right.site_key))
        });
        entries.truncate(limit.min(MAX_LIST_LIMIT));
        Ok(CatalogList {
            updated_ms,
            entries,
        })
    }

    /// Whether a stored hint exists for this lowercase-hex site key.
    pub fn has_hint(&self, site_hex: &str) -> Result<bool, CatalogError> {
        let Ok(site) = SiteKey::from_hex(site_hex) else {
            return Ok(false);
        };
        Ok(self.read_entries()?.contains_key(&site))
    }

    /// Lowercase-hex site keys that have a stored hint (used to mark `GET /api/pages/sites`).
    pub fn hinted_sites(&self) -> Result<HashSet<String>, CatalogError> {
        Ok(self.read_entries()?.keys().map(SiteKey::to_hex).collect())
    }

    /// Check an outgoing announce against tracked hints and the per-site announce limiter.
    ///
    /// A stale or same-version-different entry is a conflict: the tracked hint wins and the
    /// announce is refused before anything is published. Denied attempts consume no token; the
    /// caller only calls [`Self::record_announce`] after the resource was queued successfully.
    pub fn prepare_announce(
        &self,
        document: &CatalogDocument,
        now_ms: u64,
    ) -> Result<(), CatalogError> {
        let tracked = self.read_entries()?;
        for entry in &document.entries {
            let Some(current) = tracked.get(&entry.site) else {
                continue;
            };
            if entry.version < current.entry.version {
                return Err(CatalogError::Conflict(format!(
                    "catalog entry for site {} is version {}, older than the tracked version {}",
                    entry.site.to_hex(),
                    entry.version,
                    current.entry.version
                )));
            }
            if entry.version == current.entry.version && current.entry != *entry {
                return Err(CatalogError::Conflict(format!(
                    "catalog entry for site {} differs from the tracked hint at version {} \
                     (equivocation rejected)",
                    entry.site.to_hex(),
                    entry.version
                )));
            }
        }
        let limiter = self
            .announce
            .lock()
            .map_err(|_| CatalogError::Internal("catalog announce limiter lock poisoned".into()))?;
        if document
            .entries
            .iter()
            .any(|entry| limiter.tokens(&entry.site, now_ms) == 0)
        {
            return Err(CatalogError::RateLimited {
                retry_after_ms: catalog_limits::ANNOUNCE_INTERVAL_MS,
            });
        }
        Ok(())
    }

    /// Record a successfully queued announce: consume one token per site and track the entries.
    ///
    /// Local selections are stored with `source: "manual"` so the user can see what was announced;
    /// the document id is remembered so an echo of the same catalog is a duplicate. This emits no
    /// WS event (the event reports a *received* catalog, not our own announce).
    pub fn record_announce(
        &self,
        document: &CatalogDocument,
        now_ms: u64,
    ) -> Result<CatalogAnnounce, CatalogError> {
        let id = document.id().map_err(core_error)?.to_hex();
        let _guard = self.write_lock()?;
        {
            let mut limiter = self.announce.lock().map_err(|_| {
                CatalogError::Internal("catalog announce limiter lock poisoned".into())
            })?;
            for entry in &document.entries {
                limiter.allow(&entry.site, now_ms);
            }
        }
        let mut tracked = self.read_entries()?;
        let before: BTreeSet<SiteKey> = tracked.keys().copied().collect();
        let report = self.merge_into(&mut tracked, document, now_ms, "manual", None, &id);
        let txn = self.db.begin_write().map_err(db_err)?;
        {
            self.write_entries(&txn, &before, &tracked)?;
            self.remember_document(&txn, &id, now_ms)?;
        }
        txn.commit().map_err(db_err)?;
        Ok(CatalogAnnounce {
            id,
            entries: report.entries,
            published: true,
        })
    }

    /// Drop every hint and processed-document id. Cached sites and pages are never touched.
    ///
    /// Returns the number of hints that were cleared.
    pub fn clear(&self) -> Result<usize, CatalogError> {
        let _guard = self.write_lock()?;
        let cleared = self.read_entries()?.len();
        let txn = self.db.begin_write().map_err(db_err)?;
        {
            let mut table = txn.open_table(ENTRIES).map_err(db_err)?;
            while table.pop_first().map_err(db_err)?.is_some() {}
        }
        {
            let mut table = txn.open_table(DOCUMENTS).map_err(db_err)?;
            while table.pop_first().map_err(db_err)?.is_some() {}
        }
        txn.commit().map_err(db_err)?;
        self.sources
            .lock()
            .map_err(|_| CatalogError::Internal("catalog source limiter lock poisoned".into()))?
            .windows
            .clear();
        if let Ok(mut limiter) = self.announce.lock() {
            *limiter = AnnounceLimiter::with_defaults();
        }
        Ok(cleared)
    }
}

fn origin_of(stored: &StoredCatalogEntry) -> String {
    stored
        .source_node
        .clone()
        .unwrap_or_else(|| "manual".to_string())
}

fn count_origin(tracked: &BTreeMap<SiteKey, StoredCatalogEntry>, origin: &str) -> usize {
    tracked
        .values()
        .filter(|stored| origin_of(stored) == origin)
        .count()
}

fn least_recent(
    tracked: &BTreeMap<SiteKey, StoredCatalogEntry>,
    origin: Option<&str>,
) -> Option<SiteKey> {
    tracked
        .iter()
        .filter(|(_, stored)| origin.is_none_or(|origin| origin_of(stored) == origin))
        .min_by_key(|(site, stored)| (stored.last_seen_ms, **site))
        .map(|(site, _)| *site)
}

/// Whether a MIME carries a canonical-CBOR site catalog (pages-catalog.md §4.1).
///
/// This MUST be checked before [`crate::pages::is_block_mime`]/`is_manifest_mime`/`is_delta_mime`:
/// a catalog is neither a page document nor a signed manifest, and its own hash is never a page
/// block id.
pub fn is_catalog_mime(mime: &str) -> bool {
    mime == MIME_PAGE_CATALOG_CBOR
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(byte: u8) -> SiteKey {
        SiteKey::from_bytes([byte; 32])
    }

    #[test]
    fn source_limiter_is_interval_and_hour_bounded() {
        let mut limiter = SourceLimiter::new();
        let peer = NodeId::new([1; 8]);
        assert_eq!(limiter.allow(peer, 0, 1_000, 2, 8), Ok(()));
        assert_eq!(limiter.allow(peer, 500, 1_000, 2, 8), Err(500));
        assert_eq!(limiter.allow(peer, 1_000, 1_000, 2, 8), Ok(()));
        assert!(limiter.allow(peer, 2_000, 0, 2, 8).is_err());
        assert_eq!(limiter.tracked_sources(), 1);
    }

    #[test]
    fn catalog_mime_is_distinct_from_page_and_manifest_mimes() {
        assert!(is_catalog_mime(MIME_PAGE_CATALOG_CBOR));
        assert!(crate::pages::is_page_resource(MIME_PAGE_CATALOG_CBOR));
        assert!(!crate::pages::is_block_mime(MIME_PAGE_CATALOG_CBOR));
        assert!(!crate::pages::is_manifest_mime(MIME_PAGE_CATALOG_CBOR));
        assert!(!is_catalog_mime(openmesh_core::pages::MIME_PAGE_CBOR));
    }

    #[test]
    fn eviction_prefers_least_recent_then_smallest_site() {
        let now = 1_000;
        let mut tracked = BTreeMap::new();
        for byte in [3u8, 1, 2] {
            tracked.insert(
                site(byte),
                StoredCatalogEntry {
                    entry: CatalogEntry {
                        site: site(byte),
                        version: 1,
                        title: format!("site {byte}"),
                        pages: 1,
                        bytes: 10,
                        updated_ms: now,
                        expires_ms: None,
                        channel: None,
                        description: None,
                    },
                    source: "announce".into(),
                    source_node: Some("aa".into()),
                    document: "doc".into(),
                    first_seen_ms: now,
                    last_seen_ms: now,
                },
            );
        }
        assert_eq!(least_recent(&tracked, None), Some(site(1)));
    }
}
