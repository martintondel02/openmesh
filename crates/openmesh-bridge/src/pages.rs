//! OpenWeb page store: signed manifests, content-addressed blocks, quotas and flow-C requests.
//!
//! Normative contract: `docs/design/pages.md` §6.3/§8/§10.3 and ADR-0013 (accepted).
//!
//! The store persists the exact signed manifest-envelope bytes plus the verified manifest
//! metadata in `<data-dir>/pages/sites.redb`, and page/asset blocks as
//! `<data-dir>/pages/blocks/<sha256>.bin`. It follows the attachment-store pattern: content
//! addressing, deduplication, temp-file + fsync + rename, and bounded reads.
//!
//! Integrity rules (pages.md §5.4) are enforced *before* anything is written:
//!
//! * the envelope signature, site key and structure are checked with
//!   [`openmesh_core::pages::verify_manifest`];
//! * every block is checked against the manifest entry with
//!   [`openmesh_core::pages::verify_block`];
//! * rollbacks and same-version equivocation are classified with
//!   [`openmesh_core::pages::VerifiedManifest::version_state`] and refused without overwriting the
//!   cached copy.
//!
//! Quotas (pages.md §8.3, owner sign-off): 64 MiB global, 1 MiB per site, 1 024 sites, LRU by
//! `last_used_ms`. Published/author sites are pinned and exempt up to 25 % of the global quota.
//! Private sites are session-only (`in_memory`) unless `pages.cache_private` is enabled.
//!
//! Flow C (pages.md §6.3) is an application convention on the existing `MessageKind::Control`
//! kind; this module only owns the request grammar, the per-sender rate limiter and the
//! serve-cached-only lookups. The runtime owns sending/receiving and the 20 s timeout.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use anyhow::{Context, Result as AnyResult};
use redb::{Database, ReadableTable, TableDefinition};
use serde::{Deserialize, Serialize};
use tokio::sync::broadcast;

use openmesh_core::NodeId;
use openmesh_core::pages::{
    BlockId, CachedManifestVersion, ManifestBody, ManifestEnvelope, ManifestVersionState,
    MirrorMetadata, Page, PageEncoding, PagePath, SiteKey, VerifiedManifest, block_id,
    is_page_mime, limits, verify_block, verify_manifest,
};
use openmesh_core::pages_delta::{MIME_PAGE_DELTA_CBOR, PageDelta, delta_limits};
use openmesh_core::services::cbor_from_bytes;

/// Global page-store quota (pages.md §8.3, owner sign-off).
pub const DEFAULT_MAX_BYTES: u64 = 64 * 1024 * 1024;
/// Per-site page-store quota (pages.md §8.3, owner sign-off).
pub const DEFAULT_PER_SITE_BYTES: u64 = 1024 * 1024;
/// Maximum number of cached site records (pages.md §8.3, owner sign-off).
pub const DEFAULT_MAX_SITES: usize = 1024;
/// Default private-page caching policy (`pages.cache_private=false`).
pub const DEFAULT_CACHE_PRIVATE: bool = false;
/// Fraction of the global quota that pinned/author sites may occupy (pages.md §8.3).
pub const PINNED_QUOTA_FRACTION: u64 = 4; // 1/4 = 25 %
/// Unreferenced blocks stay readable briefly after a manifest update (pages.md §8.2).
pub const UNREFERENCED_GRACE_MS: u64 = 60_000;
/// Client timeout for one flow-C request (pages.md §6.3, owner sign-off item 6).
pub const PAGE_FETCH_TIMEOUT_MS: u64 = 20_000;
/// One flow-C request per sender per second (pages.md §6.3).
pub const PAGE_REQUEST_MIN_INTERVAL_MS: u64 = 1_000;
/// At most 60 flow-C requests per sender per minute (pages.md §6.3).
pub const PAGE_REQUEST_MAX_PER_MINUTE: usize = 60;
/// Control-message prefix for a flow-C request (`"OM/page/1 root <site>"`).
pub const PAGE_REQUEST_PREFIX: &str = "OM/page/1";
/// Maximum raw publish request body accepted by the HTTP layer (JSON + base64 overhead).
pub const MAX_PUBLISH_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Maximum raw `POST /api/pages/delta` body accepted by the HTTP layer (JSON + base64 overhead).
///
/// A decoded delta is bounded by [`delta_limits::MAX_DELTA_BYTES`] (4 KiB); 16 KiB leaves room
/// for base64 (4/3) and the small JSON envelope without becoming an unbounded upload path.
pub const MAX_DELTA_BODY_BYTES: usize = 16 * 1024;

const SITES: TableDefinition<&str, &[u8]> = TableDefinition::new("page_sites");
const MANIFESTS: TableDefinition<&str, &[u8]> = TableDefinition::new("page_manifests");
const BLOCKS: TableDefinition<&str, &[u8]> = TableDefinition::new("page_blocks");
const META: TableDefinition<&str, &[u8]> = TableDefinition::new("page_meta");

const STATS_KEY: &str = "cache_stats";

/// Page-store configuration (operator defaults in pages.md §8.3).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageStoreConfig {
    /// Global payload quota in bytes.
    pub max_bytes: u64,
    /// Per-site payload quota in bytes.
    pub per_site_bytes: u64,
    /// Maximum cached site records.
    pub max_sites: usize,
    /// Whether private sites may be persisted (`pages.cache_private`).
    pub cache_private: bool,
}

impl Default for PageStoreConfig {
    fn default() -> Self {
        Self {
            max_bytes: DEFAULT_MAX_BYTES,
            per_site_bytes: DEFAULT_PER_SITE_BYTES,
            max_sites: DEFAULT_MAX_SITES,
            cache_private: DEFAULT_CACHE_PRIVATE,
        }
    }
}

/// A page-store error with the HTTP status the bridge maps it to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PageError {
    /// Malformed request, invalid address/path or failed signature/hash verification.
    BadRequest(String),
    /// Unknown site, page or block.
    NotFound(String),
    /// A size limit (body, manifest, per-site or global quota) was exceeded.
    TooLarge(String),
    /// Rollback / same-version equivocation.
    Conflict(String),
    /// Local storage failure.
    Internal(String),
}

impl PageError {
    /// HTTP status code for this error.
    pub fn status(&self) -> u16 {
        match self {
            Self::BadRequest(_) => 400,
            Self::NotFound(_) => 404,
            Self::TooLarge(_) => 413,
            Self::Conflict(_) => 409,
            Self::Internal(_) => 500,
        }
    }

    /// Stable machine-readable error code.
    pub fn code(&self) -> &'static str {
        match self {
            Self::BadRequest(_) => "bad_request",
            Self::NotFound(_) => "not_found",
            Self::TooLarge(_) => "too_large",
            Self::Conflict(_) => "conflict",
            Self::Internal(_) => "internal",
        }
    }

    fn message(&self) -> &str {
        match self {
            Self::BadRequest(message)
            | Self::NotFound(message)
            | Self::TooLarge(message)
            | Self::Conflict(message)
            | Self::Internal(message) => message,
        }
    }
}

impl fmt::Display for PageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.message())
    }
}

impl std::error::Error for PageError {}

fn db_err(error: impl fmt::Display) -> PageError {
    PageError::Internal(format!("page store: {error}"))
}

/// One stored page entry plus reader diagnostics (pages.md §4.5).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageDiagnostics {
    /// Unknown block types skipped by the reader (never a page failure).
    pub unsupported_blocks: usize,
    /// Indices of link blocks with blocked (non-`om:`) targets.
    pub blocked_links: Vec<usize>,
    /// Decoder error code when the block hash verified but the document did not decode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parse_error: Option<String>,
}

/// One page entry in a cached site.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageRecord {
    /// Same-site page path.
    pub path: String,
    /// Display title from the signed manifest.
    pub title: String,
    /// Lowercase hex block id.
    pub block: String,
    /// Byte length declared by the manifest.
    pub size: u32,
    /// Transport MIME once the block is present.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    /// Reader diagnostics; unknown blocks never fail the page.
    #[serde(default)]
    pub diagnostics: PageDiagnostics,
}

/// One asset entry in a cached site (reserved; empty in v0.8).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetRecord {
    /// Lowercase hex block id.
    pub block: String,
    /// Asset MIME from the signed manifest.
    pub mime: String,
    /// Byte length declared by the manifest.
    pub size: u32,
}

/// Persisted metadata for one site version.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SiteRecord {
    /// Lowercase hex site key.
    pub site: String,
    /// Manifest version.
    pub version: u64,
    /// `SHA-256(body_bytes)` as lowercase hex.
    pub body_hash: String,
    /// Author-asserted update time.
    pub updated_ms: u64,
    /// Root page path.
    pub index: String,
    /// Optional home-channel hint (lowercase hex).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// Page entries.
    pub pages: Vec<PageRecord>,
    /// Asset entries.
    #[serde(default)]
    pub assets: Vec<AssetRecord>,
    /// Encoded envelope size.
    pub envelope_size: u32,
    /// Payload bytes currently stored for this site.
    pub bytes: u64,
    /// True when this site was ingested from a private channel/direct message.
    pub private: bool,
    /// True for locally published/author sites (pinned exemption).
    pub pinned: bool,
    /// LRU marker.
    pub last_used_ms: u64,
    /// When this version was stored.
    pub stored_at_ms: u64,
    /// `"publish"`, `"resource"` or `"flow-c"`.
    pub source: String,
    /// Signed mirror provenance from the manifest (ADR-0019), when this is a mirrored site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<MirrorMetadata>,
}

impl SiteRecord {
    fn page(&self, path: &PagePath) -> Option<&PageRecord> {
        self.pages.iter().find(|page| page.path == path.as_str())
    }

    fn referenced_blocks(&self) -> Vec<&str> {
        self.pages
            .iter()
            .map(|page| page.block.as_str())
            .chain(self.assets.iter().map(|asset| asset.block.as_str()))
            .collect()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct BlockRecord {
    size: u64,
    unreferenced_since_ms: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct CacheStats {
    evictions: u64,
    evicted_bytes: u64,
    recent_evictions: Vec<EvictionRecord>,
}

/// One recent LRU eviction, stored as metadata only (never page text).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct EvictionRecord {
    /// Lowercase hex site key.
    pub site: String,
    /// Payload bytes freed.
    pub bytes: u64,
    /// Why the site was evicted.
    pub reason: String,
    /// When it happened.
    pub at_ms: u64,
}

/// Private session-only site (never written to disk with `cache_private=false`).
#[derive(Clone, Debug)]
struct SessionSite {
    record: SiteRecord,
    /// Exact signed envelope bytes, kept so a private delta can verify its cached base.
    envelope: Vec<u8>,
    blocks: HashMap<String, Vec<u8>>,
}

#[derive(Default)]
struct SessionState {
    sites: HashMap<String, SessionSite>,
    bytes: u64,
}

/// Snapshot of one page's bytes and metadata.
#[derive(Clone, Debug)]
pub struct PageContent {
    /// Lowercase hex site key.
    pub site: String,
    /// Manifest version.
    pub version: u64,
    /// Page path.
    pub path: String,
    /// Display title.
    pub title: String,
    /// Lowercase hex block id.
    pub block: String,
    /// Transport MIME.
    pub mime: String,
    /// Exact transported bytes.
    pub bytes: Vec<u8>,
    /// True when the bytes came from a private session site.
    pub private: bool,
    /// Reader diagnostics.
    pub diagnostics: PageDiagnostics,
}

/// Snapshot of one manifest-referenced block (page document or image asset).
#[derive(Clone, Debug)]
pub struct BlockContent {
    /// Lowercase hex site key.
    pub site: String,
    /// Manifest version.
    pub version: u64,
    /// Lowercase hex block id.
    pub block: String,
    /// MIME from the signed manifest (image asset MIME, or the page transport MIME).
    pub mime: String,
    /// Byte length of `bytes`.
    pub size: u64,
    /// Exact transported bytes, re-hashed before this value is returned.
    pub bytes: Vec<u8>,
    /// True when the block belongs to a private session-only site.
    pub private: bool,
    /// True when the block is an image asset rather than a page document.
    pub asset: bool,
}

/// Result of looking up a content-addressed block for one site.
#[derive(Clone, Debug)]
pub enum BlockRead {
    /// The site references the block and the bytes are present and verified.
    Found(BlockContent),
    /// The site is not cached.
    UnknownSite,
    /// The block is not referenced by this site or its bytes are not cached.
    UnknownBlock,
}

/// Result of looking up a page without triggering a fetch.
#[derive(Clone, Debug)]
pub enum PageRead {
    /// The block is present and verified.
    Found(PageContent),
    /// The site is not cached.
    UnknownSite,
    /// The site is cached but the path is not in its manifest.
    UnknownPage,
    /// The manifest lists the page but the block is not cached.
    BlockMissing(PageSummary),
}

/// Serialisable page summary for REST/WS clients.
#[derive(Clone, Debug, Serialize)]
pub struct PageSummary {
    /// Page path.
    pub path: String,
    /// Display title.
    pub title: String,
    /// Lowercase hex block id.
    pub block: String,
    /// Declared byte length.
    pub size: u32,
    /// Transport MIME once cached.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mime: Option<String>,
    /// Whether the block is cached and readable.
    pub available: bool,
    /// Reader diagnostics.
    pub diagnostics: PageDiagnostics,
}

/// Serialisable site summary for `GET /api/pages/sites`.
#[derive(Clone, Debug, Serialize)]
pub struct SiteSummary {
    /// Lowercase hex site key.
    pub site: String,
    /// Manifest version.
    pub version: u64,
    /// Root page path.
    pub index: String,
    /// Author-asserted update time.
    pub updated_ms: u64,
    /// Number of pages.
    pub pages: usize,
    /// Number of cached blocks.
    pub blocks: usize,
    /// Payload bytes.
    pub bytes: u64,
    /// True for private sites.
    pub private: bool,
    /// True for locally published/author sites.
    pub pinned: bool,
    /// LRU marker.
    pub last_used_ms: u64,
    /// False when the site only exists in the private session cache.
    pub persisted: bool,
    /// `"catalog"` when a stored catalog hint matches this site (unverified discovery).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
}

/// Serialisable detailed site view for `GET /api/pages/sites/:key`.
#[derive(Clone, Debug, Serialize)]
pub struct SiteDetail {
    /// Lowercase hex site key.
    pub site: String,
    /// Manifest version.
    pub version: u64,
    /// Root page path.
    pub index: String,
    /// Author-asserted update time.
    pub updated_ms: u64,
    /// Home-channel hint, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub channel: Option<String>,
    /// Envelope size in bytes.
    pub manifest_bytes: usize,
    /// Payload bytes.
    pub bytes: u64,
    /// True for private sites.
    pub private: bool,
    /// True for locally published/author sites.
    pub pinned: bool,
    /// LRU marker.
    pub last_used_ms: u64,
    /// False when the site only exists in the private session cache.
    pub persisted: bool,
    /// Page entries with availability and diagnostics.
    pub pages: Vec<PageSummary>,
    /// Asset entries.
    pub assets: Vec<AssetRecord>,
    /// `"mirror"` when this site was published by the opt-in OpenWeb mirror (ADR-0019).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    /// Signed mirror provenance from the manifest, when present.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub mirror: Option<MirrorMetadata>,
}

/// Serialisable private-session accounting.
#[derive(Clone, Debug, Default, Serialize)]
pub struct SessionReport {
    /// Private sites kept in memory for this session.
    pub sites: usize,
    /// Private blocks kept in memory for this session.
    pub blocks: usize,
    /// Private payload bytes kept in memory for this session.
    pub bytes: u64,
}

/// `GET /api/pages/cache` payload.
#[derive(Clone, Debug, Serialize)]
pub struct CacheReport {
    /// Persisted payload bytes.
    pub bytes: u64,
    /// Persisted signed-envelope bytes.
    pub manifest_bytes: u64,
    /// Persisted site count.
    pub sites: usize,
    /// Persisted block count.
    pub blocks: usize,
    /// Global quota.
    pub max_bytes: u64,
    /// Per-site quota.
    pub per_site_bytes: u64,
    /// Maximum site count.
    pub max_sites: usize,
    /// `pages.cache_private`.
    pub cache_private: bool,
    /// Total LRU evictions since the cache was last cleared.
    pub evictions: u64,
    /// Total bytes freed by evictions.
    pub evicted_bytes: u64,
    /// Bounded recent-eviction metadata.
    pub recent_evictions: Vec<EvictionRecord>,
    /// Session-only private accounting.
    pub session_private: SessionReport,
}

/// Result of a manifest ingest.
#[derive(Clone, Debug)]
pub struct SiteIngest {
    /// Lowercase hex site key.
    pub site: String,
    /// Manifest version.
    pub version: u64,
    /// True when the site is private.
    pub private: bool,
    /// False when the site lives only in the session cache.
    pub persisted: bool,
    /// True when the identical version/body was already cached.
    pub unchanged: bool,
    /// Page count.
    pub pages: usize,
    /// Payload bytes now attached to the site.
    pub bytes: u64,
    /// Blocks referenced by the manifest but not yet cached.
    pub missing_blocks: Vec<String>,
}

/// Result of a block ingest.
#[derive(Clone, Debug)]
pub struct BlockIngest {
    /// Lowercase hex block id.
    pub block: String,
    /// First referencing site, when the block is part of a cached manifest.
    pub site: Option<String>,
    /// True when bytes are now cached (disk or session).
    pub stored: bool,
    /// True when the block belongs to a private site.
    pub private: bool,
    /// Transport MIME inferred from the page document.
    pub mime: Option<String>,
}

/// `POST /api/pages/publish` result.
#[derive(Clone, Debug, Serialize)]
pub struct PublishOutcome {
    /// Always true on success.
    pub ok: bool,
    /// Lowercase hex site key.
    pub site: String,
    /// Manifest version.
    pub version: u64,
    /// Root page path.
    pub index: String,
    /// True for private sites.
    pub private: bool,
    /// False when the site lives only in the session cache.
    pub persisted: bool,
    /// True when the identical version/body was already cached.
    pub unchanged: bool,
    /// Number of page entries.
    pub pages: usize,
    /// Number of cached blocks.
    pub blocks: usize,
    /// Payload bytes stored for the site.
    pub bytes: u64,
    /// Sites evicted while making room.
    pub evicted: usize,
    /// Block ids supplied but not referenced by the manifest (ignored).
    pub ignored_blocks: Vec<String>,
}

/// Page-level diff reported by a successful delta application.
#[derive(Clone, Debug, Serialize)]
pub struct DeltaApplied {
    /// Page paths whose manifest entry changed, in target order.
    pub updated: Vec<String>,
    /// Page paths present only in the target, in target order.
    pub added: Vec<String>,
    /// Page paths present only in the cached base, in base order.
    pub removed: Vec<String>,
    /// Target block ids reused from the cache, sorted ascending (lowercase hex).
    pub reused: Vec<String>,
    /// Base block ids no longer referenced by the target (evictable after the grace period).
    pub stale: Vec<String>,
}

/// `POST /api/pages/delta` result (pages-deltas.md §6.2/§8.4).
#[derive(Clone, Debug, Serialize)]
pub struct DeltaIngest {
    /// Always true on success.
    pub ok: bool,
    /// Lowercase hex site key.
    pub site: String,
    /// New cached manifest version.
    pub version: u64,
    /// Root page path of the target manifest.
    pub index: String,
    /// Page-level change list and the reused/stale block sets.
    pub applied: DeltaApplied,
    /// Canonical delta envelope bytes that were applied (the wire payload size).
    pub bytes: u64,
}

/// One flow-C request parsed from a `MessageKind::Control` text body.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageRequest {
    /// `OM/page/1 root <site-key>`
    Root(SiteKey),
    /// `OM/page/1 block <block-id>`
    Block(BlockId),
}

/// Parse a flow-C request body (pages.md §6.3). Returns `None` for unrelated control text.
pub fn parse_page_request(text: &str) -> Option<PageRequest> {
    let mut parts = text.split_whitespace();
    if parts.next()? != PAGE_REQUEST_PREFIX {
        return None;
    }
    match parts.next()? {
        "root" => {
            let site = SiteKey::from_hex(parts.next()?).ok()?;
            if parts.next().is_some() {
                return None;
            }
            Some(PageRequest::Root(site))
        }
        "block" => {
            let block = BlockId::from_hex(parts.next()?).ok()?;
            if parts.next().is_some() {
                return None;
            }
            Some(PageRequest::Block(block))
        }
        _ => None,
    }
}

/// The exact request text for a site's manifest (≤ 80 characters).
pub fn root_request_text(site: &SiteKey) -> String {
    format!("{PAGE_REQUEST_PREFIX} root {}", site.to_hex())
}

/// The exact request text for one block (≤ 80 characters).
pub fn block_request_text(block: &BlockId) -> String {
    format!("{PAGE_REQUEST_PREFIX} block {}", block.to_hex())
}

/// Per-sender flow-C rate limiter: 1 request/s and at most 60 requests/min.
#[derive(Debug, Default)]
pub struct PageRequestLimiter {
    windows: HashMap<NodeId, Vec<u64>>,
}

impl PageRequestLimiter {
    /// Create an empty limiter.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether a request from `sender` at `now_ms` may be served.
    pub fn allow(&mut self, sender: NodeId, now_ms: u64) -> bool {
        let window = self.windows.entry(sender).or_default();
        window.retain(|at| now_ms.saturating_sub(*at) <= 60_000);
        if let Some(last) = window.last() {
            if now_ms.saturating_sub(*last) < PAGE_REQUEST_MIN_INTERVAL_MS {
                return false;
            }
        }
        if window.len() >= PAGE_REQUEST_MAX_PER_MINUTE {
            return false;
        }
        window.push(now_ms);
        true
    }

    /// Drop sender windows with no request in the last minute (bounds memory).
    pub fn prune(&mut self, now_ms: u64) {
        self.windows
            .retain(|_, window| window.iter().any(|at| now_ms.saturating_sub(*at) <= 60_000));
    }
}

/// Durable OpenWeb page store.
pub struct PageStore {
    dir: PathBuf,
    blocks_dir: PathBuf,
    db: Database,
    config: PageStoreConfig,
    events: Option<broadcast::Sender<std::sync::Arc<str>>>,
    write_lock: Mutex<()>,
    session: Mutex<SessionState>,
}

impl PageStore {
    /// Open (or create) the page store under `<data_dir>/pages/`.
    pub fn open(
        data_dir: &Path,
        config: PageStoreConfig,
        events: Option<broadcast::Sender<std::sync::Arc<str>>>,
    ) -> AnyResult<Self> {
        let dir = data_dir.join("pages");
        let blocks_dir = dir.join("blocks");
        std::fs::create_dir_all(&blocks_dir)
            .with_context(|| format!("creating page block dir {}", blocks_dir.display()))?;
        let db_path = dir.join("sites.redb");
        let db = Database::create(&db_path)
            .with_context(|| format!("opening page database {}", db_path.display()))?;
        {
            let txn = db.begin_write()?;
            {
                txn.open_table(SITES)?;
                txn.open_table(MANIFESTS)?;
                txn.open_table(BLOCKS)?;
                txn.open_table(META)?;
            }
            txn.commit()?;
        }
        let store = Self {
            dir,
            blocks_dir,
            db,
            config,
            events,
            write_lock: Mutex::new(()),
            session: Mutex::new(SessionState::default()),
        };
        store.cleanup_temp_files();
        // Drop blocks that no cached manifest references and finish interrupted writes.
        store
            .gc_blocks(openmesh_core::util::now_ms(), true)
            .map_err(anyhow::Error::msg)?;
        Ok(store)
    }

    /// The page store directory (`<data-dir>/pages`).
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// The active configuration.
    pub fn config(&self) -> &PageStoreConfig {
        &self.config
    }

    /// Broadcast one additive WS event (metadata only; never page text).
    fn emit<T: Serialize>(&self, typ: &str, data: T) {
        if let Some(events) = &self.events {
            let json = crate::json::event_json(typ, Some(data));
            let _ = events.send(std::sync::Arc::from(json));
        }
    }

    // -----------------------------------------------------------------------------------------
    // Redb helpers
    // -----------------------------------------------------------------------------------------

    fn read_site(&self, site: &str) -> Result<Option<SiteRecord>, PageError> {
        let txn = self.db.begin_read().map_err(db_err)?;
        let table = txn.open_table(SITES).map_err(db_err)?;
        match table.get(site).map_err(db_err)? {
            Some(value) => serde_json::from_slice(value.value())
                .map(Some)
                .map_err(|error| PageError::Internal(format!("page site record: {error}"))),
            None => Ok(None),
        }
    }

    fn read_manifest(&self, site: &str) -> Result<Option<Vec<u8>>, PageError> {
        let txn = self.db.begin_read().map_err(db_err)?;
        let table = txn.open_table(MANIFESTS).map_err(db_err)?;
        Ok(table
            .get(site)
            .map_err(db_err)?
            .map(|value| value.value().to_vec()))
    }

    fn read_sites(&self) -> Result<Vec<SiteRecord>, PageError> {
        let txn = self.db.begin_read().map_err(db_err)?;
        let table = txn.open_table(SITES).map_err(db_err)?;
        let mut sites = Vec::new();
        for item in table.iter().map_err(db_err)? {
            let (_, value) = item.map_err(db_err)?;
            sites.push(
                serde_json::from_slice(value.value())
                    .map_err(|error| PageError::Internal(format!("page site record: {error}")))?,
            );
        }
        Ok(sites)
    }

    fn read_block(&self, block: &str) -> Result<Option<BlockRecord>, PageError> {
        let txn = self.db.begin_read().map_err(db_err)?;
        let table = txn.open_table(BLOCKS).map_err(db_err)?;
        match table.get(block).map_err(db_err)? {
            Some(value) => serde_json::from_slice(value.value())
                .map(Some)
                .map_err(|error| PageError::Internal(format!("page block record: {error}"))),
            None => Ok(None),
        }
    }

    fn read_blocks(&self) -> Result<Vec<(String, BlockRecord)>, PageError> {
        let txn = self.db.begin_read().map_err(db_err)?;
        let table = txn.open_table(BLOCKS).map_err(db_err)?;
        let mut blocks = Vec::new();
        for item in table.iter().map_err(db_err)? {
            let (key, value) = item.map_err(db_err)?;
            let record = serde_json::from_slice(value.value())
                .map_err(|error| PageError::Internal(format!("page block record: {error}")))?;
            blocks.push((key.value().to_string(), record));
        }
        Ok(blocks)
    }

    fn read_stats(&self) -> Result<CacheStats, PageError> {
        let txn = self.db.begin_read().map_err(db_err)?;
        let table = txn.open_table(META).map_err(db_err)?;
        match table.get(STATS_KEY).map_err(db_err)? {
            Some(value) => serde_json::from_slice(value.value())
                .map_err(|error| PageError::Internal(format!("page cache stats: {error}"))),
            None => Ok(CacheStats::default()),
        }
    }

    fn write_site_txn(
        txn: &redb::WriteTransaction,
        record: &SiteRecord,
        envelope: &[u8],
    ) -> Result<(), PageError> {
        let body = serde_json::to_vec(record)
            .map_err(|error| PageError::Internal(format!("page site record: {error}")))?;
        let mut table = txn.open_table(SITES).map_err(db_err)?;
        table
            .insert(record.site.as_str(), body.as_slice())
            .map_err(db_err)?;
        let mut manifests = txn.open_table(MANIFESTS).map_err(db_err)?;
        manifests
            .insert(record.site.as_str(), envelope)
            .map_err(db_err)?;
        Ok(())
    }

    fn remove_site_txn(txn: &redb::WriteTransaction, site: &str) -> Result<(), PageError> {
        let mut table = txn.open_table(SITES).map_err(db_err)?;
        table.remove(site).map_err(db_err)?;
        let mut manifests = txn.open_table(MANIFESTS).map_err(db_err)?;
        manifests.remove(site).map_err(db_err)?;
        Ok(())
    }

    fn write_block_record_txn(
        txn: &redb::WriteTransaction,
        block: &str,
        record: &BlockRecord,
    ) -> Result<(), PageError> {
        let body = serde_json::to_vec(record)
            .map_err(|error| PageError::Internal(format!("page block record: {error}")))?;
        let mut table = txn.open_table(BLOCKS).map_err(db_err)?;
        table.insert(block, body.as_slice()).map_err(db_err)?;
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Session (private) helpers
    // -----------------------------------------------------------------------------------------

    fn session_lock(&self) -> Result<std::sync::MutexGuard<'_, SessionState>, PageError> {
        self.session
            .lock()
            .map_err(|_| PageError::Internal("page session cache lock poisoned".into()))
    }

    fn site_any(&self, site: &str) -> Result<Option<SiteRecord>, PageError> {
        if let Some(record) = self.read_site(site)? {
            return Ok(Some(record));
        }
        Ok(self
            .session_lock()?
            .sites
            .get(site)
            .map(|session| session.record.clone()))
    }

    fn all_site_records(&self) -> Result<Vec<(SiteRecord, bool)>, PageError> {
        let mut out: Vec<(SiteRecord, bool)> = self
            .read_sites()?
            .into_iter()
            .map(|record| (record, true))
            .collect();
        for session in self.session_lock()?.sites.values() {
            out.push((session.record.clone(), false));
        }
        Ok(out)
    }

    fn disk_block_size(&self, block: &str) -> Result<Option<u64>, PageError> {
        let Some(record) = self.read_block(block)? else {
            return Ok(None);
        };
        let path = self.block_path(block);
        match std::fs::metadata(&path) {
            Ok(meta) if meta.is_file() && meta.len() == record.size => Ok(Some(record.size)),
            _ => Ok(None),
        }
    }

    fn block_bytes_any(
        &self,
        site: &SiteRecord,
        block: &str,
    ) -> Result<Option<Vec<u8>>, PageError> {
        if !site.private {
            return self.read_block_file(block);
        }
        if let Some(bytes) = self
            .session_lock()?
            .sites
            .get(&site.site)
            .and_then(|session| session.blocks.get(block).cloned())
        {
            return Ok(Some(bytes));
        }
        self.read_block_file(block)
    }

    fn block_path(&self, block: &str) -> PathBuf {
        // Content addresses are 64 lowercase hex characters; anything else (e.g. a corrupted
        // local row) must never become a path component.
        if validate_block_id_hex(block).is_ok() {
            self.blocks_dir.join(format!("{block}.bin"))
        } else {
            self.blocks_dir.join(".invalid-block")
        }
    }

    fn read_block_file(&self, block: &str) -> Result<Option<Vec<u8>>, PageError> {
        // `block` is always a validated 64-hex content address: it cannot traverse paths.
        let Some(record) = self.read_block(block)? else {
            return Ok(None);
        };
        if record.size
            > self
                .config
                .per_site_bytes
                .max(limits::MAX_MANIFEST_ENVELOPE_BYTES as u64)
        {
            return Err(PageError::Internal(
                "cached page block exceeds the per-site quota".into(),
            ));
        }
        let path = self.block_path(block);
        match std::fs::read(&path) {
            Ok(bytes) if bytes.len() as u64 == record.size => Ok(Some(bytes)),
            Ok(_) => Ok(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(PageError::Internal(format!(
                "reading page block {}: {error}",
                path.display()
            ))),
        }
    }

    fn session_bytes_for(&self, blocks: &HashMap<String, Vec<u8>>) -> u64 {
        blocks.values().map(|bytes| bytes.len() as u64).sum()
    }

    fn insert_session_site(
        &self,
        record: SiteRecord,
        envelope: Vec<u8>,
        blocks: HashMap<String, Vec<u8>>,
    ) -> Result<(), PageError> {
        let mut session = self.session_lock()?;
        let site = record.site.clone();
        let new_bytes = self.session_bytes_for(&blocks);
        let old_bytes = session
            .sites
            .get(&site)
            .map(|old| self.session_bytes_for(&old.blocks))
            .unwrap_or(0);
        let projected = session
            .bytes
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
        if projected > self.config.max_bytes || session.sites.len() > self.config.max_sites {
            // Evict least-recently-used session sites until the new one fits.
            while session
                .bytes
                .saturating_sub(old_bytes)
                .saturating_add(new_bytes)
                > self.config.max_bytes
                || (session.sites.len() >= self.config.max_sites
                    && !session.sites.contains_key(&site))
            {
                let victim = session
                    .sites
                    .iter()
                    .filter(|(key, _)| **key != site)
                    .min_by_key(|(key, value)| (value.record.last_used_ms, (*key).clone()))
                    .map(|(key, _)| key.clone());
                let Some(victim) = victim else {
                    return Err(PageError::TooLarge(
                        "private session page cache has no room for this site".into(),
                    ));
                };
                if let Some(removed) = session.sites.remove(&victim) {
                    session.bytes = session
                        .bytes
                        .saturating_sub(self.session_bytes_for(&removed.blocks));
                }
            }
        }
        session.bytes = session
            .bytes
            .saturating_sub(old_bytes)
            .saturating_add(new_bytes);
        session.sites.insert(
            site,
            SessionSite {
                record,
                envelope,
                blocks,
            },
        );
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Block files, GC and eviction
    // -----------------------------------------------------------------------------------------

    fn write_block_file(&self, block: &str, bytes: &[u8]) -> Result<(), PageError> {
        let path = self.block_path(block);
        if let Ok(meta) = std::fs::metadata(&path) {
            if meta.is_file() && meta.len() == bytes.len() as u64 {
                return Ok(());
            }
        }
        let tmp = self.blocks_dir.join(format!(
            ".{block}.tmp-{}-{}",
            std::process::id(),
            rand::random::<u32>()
        ));
        let mut file = std::fs::File::create(&tmp).map_err(|error| {
            PageError::Internal(format!("writing page block {}: {error}", tmp.display()))
        })?;
        file.write_all(bytes).map_err(|error| {
            PageError::Internal(format!("writing page block {}: {error}", tmp.display()))
        })?;
        file.sync_all().map_err(|error| {
            PageError::Internal(format!("syncing page block {}: {error}", tmp.display()))
        })?;
        drop(file);
        std::fs::rename(&tmp, &path).map_err(|error| {
            PageError::Internal(format!("renaming page block {}: {error}", path.display()))
        })?;
        Ok(())
    }

    fn cleanup_temp_files(&self) {
        let Ok(entries) = std::fs::read_dir(&self.blocks_dir) else {
            return;
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.starts_with('.') && name.contains(".tmp-") {
                let _ = std::fs::remove_file(entry.path());
            }
        }
    }

    /// Remove persisted blocks that no manifest references (with a grace period unless forced).
    fn gc_blocks(&self, now: u64, force: bool) -> Result<u64, PageError> {
        let mut referenced: HashSet<String> = self
            .read_sites()?
            .iter()
            .flat_map(|site| site.referenced_blocks().into_iter().map(str::to_string))
            .collect();
        // Private session sites keep both their in-memory blocks and any shared on-disk copies
        // alive until the session site is dropped.
        for site in self.session_lock()?.sites.values() {
            for block in site.record.referenced_blocks() {
                referenced.insert(block.to_string());
            }
            for block in site.blocks.keys() {
                referenced.insert(block.clone());
            }
        }
        let blocks = self.read_blocks()?;
        let mut freed = 0u64;
        let txn = self.db.begin_write().map_err(db_err)?;
        {
            let mut table = txn.open_table(BLOCKS).map_err(db_err)?;
            for (block, record) in blocks {
                if referenced.contains(&block) {
                    if record.unreferenced_since_ms != 0 {
                        let body = serde_json::to_vec(&BlockRecord {
                            size: record.size,
                            unreferenced_since_ms: 0,
                        })
                        .map_err(|error| {
                            PageError::Internal(format!("page block record: {error}"))
                        })?;
                        table
                            .insert(block.as_str(), body.as_slice())
                            .map_err(db_err)?;
                    }
                    continue;
                }
                let expired = force
                    || (record.unreferenced_since_ms != 0
                        && now.saturating_sub(record.unreferenced_since_ms)
                            >= UNREFERENCED_GRACE_MS);
                if expired {
                    table.remove(block.as_str()).map_err(db_err)?;
                    let _ = std::fs::remove_file(self.block_path(&block));
                    freed = freed.saturating_add(record.size);
                } else if record.unreferenced_since_ms == 0 {
                    let body = serde_json::to_vec(&BlockRecord {
                        size: record.size,
                        unreferenced_since_ms: now.max(1),
                    })
                    .map_err(|error| PageError::Internal(format!("page block record: {error}")))?;
                    table
                        .insert(block.as_str(), body.as_slice())
                        .map_err(db_err)?;
                }
            }
        }
        txn.commit().map_err(db_err)?;
        Ok(freed)
    }

    fn used_bytes(&self) -> Result<u64, PageError> {
        Ok(self
            .read_blocks()?
            .iter()
            .map(|(_, block)| block.size)
            .sum())
    }

    fn record_eviction(&self, record: &SiteRecord, bytes: u64, reason: &str, now: u64) {
        let mut stats = self.read_stats().unwrap_or_default();
        stats.evictions = stats.evictions.saturating_add(1);
        stats.evicted_bytes = stats.evicted_bytes.saturating_add(bytes);
        stats.recent_evictions.push(EvictionRecord {
            site: record.site.clone(),
            bytes,
            reason: reason.to_string(),
            at_ms: now,
        });
        if stats.recent_evictions.len() > 32 {
            let excess = stats.recent_evictions.len() - 32;
            stats.recent_evictions.drain(0..excess);
        }
        if let Ok(txn) = self.db.begin_write() {
            if let Ok(body) = serde_json::to_vec(&stats) {
                if let Ok(mut table) = txn.open_table(META) {
                    let _ = table.insert(STATS_KEY, body.as_slice());
                }
            }
            let _ = txn.commit();
        }
    }

    fn site_unique_bytes(&self, record: &SiteRecord) -> u64 {
        let mut seen = HashSet::new();
        let mut total = 0u64;
        for block in record.referenced_blocks() {
            if seen.insert(block) {
                if let Ok(Some(size)) = self.disk_block_size(block) {
                    total = total.saturating_add(size);
                }
            }
        }
        total
    }

    /// Evict least-recently-used sites until `new_bytes` fit under the global quota.
    ///
    /// Unpinned sites are evicted first; pinned sites are only touched once their live bytes
    /// exceed the protected 25 % share (pages.md §8.3). Returns the number of evicted sites.
    fn ensure_capacity(
        &self,
        new_bytes: u64,
        exclude: Option<&str>,
        now: u64,
    ) -> Result<usize, PageError> {
        if new_bytes > self.config.max_bytes {
            return Err(PageError::TooLarge(format!(
                "page bundle is {new_bytes} bytes; the global page cache quota is {}",
                self.config.max_bytes
            )));
        }
        let mut evicted = 0usize;
        loop {
            let used = self.used_bytes()?;
            if used.saturating_add(new_bytes) <= self.config.max_bytes {
                break;
            }
            let candidates: Vec<SiteRecord> = self
                .read_sites()?
                .into_iter()
                .filter(|site| exclude != Some(site.site.as_str()))
                .collect();
            if candidates.is_empty() {
                return Err(PageError::TooLarge(format!(
                    "page cache is full ({} bytes) and no evictable site remains",
                    self.config.max_bytes
                )));
            }
            let pinned_bytes: u64 = candidates
                .iter()
                .filter(|site| site.pinned)
                .map(|site| self.site_unique_bytes(site))
                .sum();
            let unpinned = candidates
                .iter()
                .filter(|site| !site.pinned)
                .min_by_key(|site| (site.last_used_ms, site.site.clone()));
            let victim = match unpinned {
                Some(site) => site.clone(),
                None if pinned_bytes > self.config.max_bytes / PINNED_QUOTA_FRACTION => candidates
                    .iter()
                    .min_by_key(|site| (site.last_used_ms, site.site.clone()))
                    .cloned()
                    .ok_or_else(|| {
                        PageError::TooLarge("page cache quota cannot be satisfied".into())
                    })?,
                None => {
                    return Err(PageError::TooLarge(format!(
                        "page cache is full ({} bytes); pinned/author sites hold the protected \
                         25 % share",
                        self.config.max_bytes
                    )));
                }
            };
            let freed = self.site_unique_bytes(&victim);
            let txn = self.db.begin_write().map_err(db_err)?;
            Self::remove_site_txn(&txn, &victim.site)?;
            txn.commit().map_err(db_err)?;
            self.gc_blocks(now, true)?;
            self.record_eviction(&victim, freed.max(1), "lru", now);
            evicted += 1;
        }
        // The site-count cap is metadata-only; evict LRU unpinned sites the same way. Updating
        // an existing site does not add a record, so only enforce the cap for a new site.
        let adding_new = match exclude {
            Some(site) => self.read_site(site)?.is_none(),
            None => true,
        };
        while adding_new && self.read_sites()?.len() >= self.config.max_sites {
            let candidates: Vec<SiteRecord> = self
                .read_sites()?
                .into_iter()
                .filter(|site| exclude != Some(site.site.as_str()))
                .collect();
            let victim = candidates
                .iter()
                .filter(|site| !site.pinned)
                .min_by_key(|site| (site.last_used_ms, site.site.clone()))
                .or_else(|| {
                    candidates
                        .iter()
                        .min_by_key(|site| (site.last_used_ms, site.site.clone()))
                })
                .cloned();
            let Some(victim) = victim else {
                return Err(PageError::TooLarge(format!(
                    "page cache already holds the maximum of {} sites",
                    self.config.max_sites
                )));
            };
            let freed = self.site_unique_bytes(&victim);
            let txn = self.db.begin_write().map_err(db_err)?;
            Self::remove_site_txn(&txn, &victim.site)?;
            txn.commit().map_err(db_err)?;
            self.gc_blocks(now, true)?;
            self.record_eviction(&victim, freed.max(1), "site_limit", now);
            evicted += 1;
        }
        Ok(evicted)
    }

    // -----------------------------------------------------------------------------------------
    // Page documents
    // -----------------------------------------------------------------------------------------

    /// Decode a page document through the reader path and collect diagnostics.
    fn analyse_page(bytes: &[u8], hint: Option<&str>) -> (Option<String>, PageDiagnostics) {
        let hinted = hint.and_then(|mime| PageEncoding::from_mime(mime).ok());
        let mut encoding = hinted;
        let mut decoded = if let Some(encoding) = encoding {
            Page::decode(bytes, encoding)
        } else {
            Page::from_cbor(bytes).or_else(|_| Page::from_json(bytes))
        };
        if decoded.is_err() && encoding.is_some() {
            // The hint was wrong; try the other wire encodings before diagnosing.
            encoding = None;
            decoded = Page::from_cbor(bytes).or_else(|_| Page::from_json(bytes));
        }
        match decoded {
            Ok(page) => {
                // With no transport hint, classify the bytes that actually decoded so a JSON page is
                // not mislabelled as CBOR (the store serves diagnostics from here).
                let resolved = encoding.unwrap_or_else(|| {
                    if Page::from_cbor(bytes).is_ok() {
                        PageEncoding::Cbor
                    } else {
                        PageEncoding::Json
                    }
                });
                let mime = resolved.mime().to_string();
                (
                    Some(mime),
                    PageDiagnostics {
                        unsupported_blocks: page.unsupported_blocks(),
                        blocked_links: page.blocked_links(),
                        parse_error: None,
                    },
                )
            }
            Err(error) => (
                hint.filter(|mime| is_page_mime(mime)).map(str::to_string),
                PageDiagnostics {
                    unsupported_blocks: 0,
                    blocked_links: Vec::new(),
                    parse_error: Some(format!("{error}").chars().take(200).collect()),
                },
            ),
        }
    }

    /// The site key of a signed manifest envelope, without trusting it (verification is separate).
    pub fn manifest_site(envelope_bytes: &[u8]) -> Result<SiteKey, PageError> {
        if envelope_bytes.len() > limits::MAX_MANIFEST_ENVELOPE_BYTES {
            return Err(PageError::TooLarge(
                "manifest envelope is larger than the 2 KiB hard limit".into(),
            ));
        }
        let envelope = ManifestEnvelope::from_bytes(envelope_bytes).map_err(|error| {
            PageError::BadRequest(format!("invalid manifest envelope: {error}"))
        })?;
        let body: ManifestBody = cbor_from_bytes(&envelope.body)
            .map_err(|error| PageError::BadRequest(format!("invalid manifest body: {error}")))?;
        Ok(body.site)
    }

    fn verify_envelope(
        envelope_bytes: &[u8],
        expected: Option<&SiteKey>,
        cached: Option<&CachedManifestVersion>,
    ) -> Result<VerifiedManifest, PageError> {
        let site = Self::manifest_site(envelope_bytes)?;
        if let Some(expected) = expected {
            if *expected != site {
                return Err(PageError::BadRequest(
                    "manifest site key does not match the requested address".into(),
                ));
            }
        }
        let verified = verify_manifest(envelope_bytes, &site).map_err(|error| {
            PageError::BadRequest(format!("manifest verification failed: {error}"))
        })?;
        let state = verified.version_state(cached);
        match state {
            ManifestVersionState::FirstContact
            | ManifestVersionState::Newer
            | ManifestVersionState::SameVersion => {}
            ManifestVersionState::Rollback => {
                return Err(PageError::Conflict(
                    "manifest version is older than the cached copy (rollback rejected)".into(),
                ));
            }
            ManifestVersionState::Equivocation => {
                return Err(PageError::Conflict(
                    "site published two different versions with the same number (equivocation \
                     rejected; cached copy kept)"
                        .into(),
                ));
            }
        }
        Ok(verified)
    }

    fn build_record(
        verified: &VerifiedManifest,
        envelope_size: usize,
        private: bool,
        pinned: bool,
        source: &str,
        now: u64,
        previous: Option<&SiteRecord>,
    ) -> SiteRecord {
        let pages = verified
            .body
            .pages
            .iter()
            .map(|entry| {
                let previous_page = previous.and_then(|record| {
                    record
                        .pages
                        .iter()
                        .find(|page| page.path == entry.path.as_str())
                });
                PageRecord {
                    path: entry.path.as_str().to_string(),
                    title: entry.title.clone(),
                    block: entry.block.to_hex(),
                    size: entry.size,
                    mime: previous_page.and_then(|page| page.mime.clone()),
                    diagnostics: previous_page
                        .map(|page| page.diagnostics.clone())
                        .unwrap_or_default(),
                }
            })
            .collect();
        let assets = verified
            .body
            .assets
            .iter()
            .map(|entry| AssetRecord {
                block: entry.block.to_hex(),
                mime: entry.mime.clone(),
                size: entry.size,
            })
            .collect();
        SiteRecord {
            site: verified.body.site.to_hex(),
            version: verified.body.version,
            body_hash: verified.body_hash.to_hex(),
            updated_ms: verified.body.updated_ms,
            index: verified.body.index.as_str().to_string(),
            channel: verified.body.channel.map(|channel| channel.to_hex()),
            pages,
            assets,
            envelope_size: envelope_size as u32,
            bytes: 0,
            private,
            pinned,
            last_used_ms: now,
            stored_at_ms: now,
            source: source.to_string(),
            mirror: verified.body.mirror.clone(),
        }
    }

    fn update_record_bytes(&self, record: &mut SiteRecord) -> Result<(), PageError> {
        let mut seen = HashSet::new();
        let mut total = 0u64;
        for page in &record.pages {
            if !seen.insert(page.block.clone()) {
                continue;
            }
            if let Some(size) = self.disk_block_size(&page.block)? {
                total = total.saturating_add(size);
            }
        }
        for asset in &record.assets {
            if !seen.insert(asset.block.clone()) {
                continue;
            }
            if let Some(size) = self.disk_block_size(&asset.block)? {
                total = total.saturating_add(size);
            }
        }
        record.bytes = total;
        Ok(())
    }

    // -----------------------------------------------------------------------------------------
    // Ingest
    // -----------------------------------------------------------------------------------------

    /// Ingest one signed manifest envelope.
    ///
    /// `expected_site` is used for a flow-C root response (the requested address); unsolicited
    /// flow-B pushes derive it from the signed body and remain untrusted until the signature
    /// verifies. `source_public` is true only for the Public Mesh channel or a local publish.
    pub fn ingest_manifest(
        &self,
        envelope_bytes: &[u8],
        expected_site: Option<&SiteKey>,
        source_public: bool,
        source: &str,
        now: u64,
    ) -> Result<SiteIngest, PageError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| PageError::Internal("page store lock poisoned".into()))?;
        if envelope_bytes.len() > limits::MAX_MANIFEST_ENVELOPE_BYTES {
            return Err(PageError::TooLarge(format!(
                "manifest envelope is {} bytes; the hard limit is {}",
                envelope_bytes.len(),
                limits::MAX_MANIFEST_ENVELOPE_BYTES
            )));
        }
        let site_probe = Self::manifest_site(envelope_bytes)?;
        let existing = self.site_any(&site_probe.to_hex())?;
        let cached = existing.as_ref().map(|record| CachedManifestVersion {
            version: record.version,
            body_hash: BlockId::from_hex(&record.body_hash).unwrap_or(BlockId::from_bytes([0; 32])),
        });
        let verified = Self::verify_envelope(envelope_bytes, expected_site, cached.as_ref())?;
        let site = verified.body.site.to_hex();
        let state = verified.version_state(cached.as_ref());

        if state == ManifestVersionState::SameVersion {
            let mut missing = Vec::new();
            let record = existing.unwrap_or_else(|| {
                Self::build_record(
                    &verified,
                    envelope_bytes.len(),
                    true,
                    false,
                    source,
                    now,
                    None,
                )
            });
            for page in &record.pages {
                if self.disk_block_size(&page.block)?.is_none()
                    && !self
                        .session_lock()?
                        .sites
                        .get(&site)
                        .map(|session| session.blocks.contains_key(&page.block))
                        .unwrap_or(false)
                {
                    missing.push(page.block.clone());
                }
            }
            return Ok(SiteIngest {
                persisted: self.read_site(&site)?.is_some(),
                site,
                version: record.version,
                private: record.private,
                unchanged: true,
                pages: record.pages.len(),
                bytes: record.bytes,
                missing_blocks: missing,
            });
        }

        let effective_public =
            source_public || existing.as_ref().is_some_and(|record| !record.private);
        let private = !effective_public;
        let mut record = Self::build_record(
            &verified,
            envelope_bytes.len(),
            private,
            false,
            source,
            now,
            existing.as_ref(),
        );
        if let Some(previous) = &existing {
            record.pinned = previous.pinned;
            // Preserve known page MIME/diagnostics across a version bump when the block survives.
            for page in &mut record.pages {
                if let Some(old) = previous.pages.iter().find(|old| old.path == page.path) {
                    if old.block == page.block {
                        page.mime = old.mime.clone();
                        page.diagnostics = old.diagnostics.clone();
                    }
                }
            }
        }

        let declared_bytes: u64 = {
            let mut seen = HashSet::new();
            record
                .pages
                .iter()
                .map(|page| (page.block.as_str(), page.size as u64))
                .chain(
                    record
                        .assets
                        .iter()
                        .map(|asset| (asset.block.as_str(), asset.size as u64)),
                )
                .filter(|(block, _)| seen.insert(*block))
                .map(|(_, size)| size)
                .sum()
        };
        if declared_bytes > self.config.per_site_bytes {
            return Err(PageError::TooLarge(format!(
                "site declares {declared_bytes} bytes; the per-site quota is {}",
                self.config.per_site_bytes
            )));
        }

        if private && !self.config.cache_private {
            self.update_record_bytes(&mut record)?;
            self.insert_session_site(record.clone(), envelope_bytes.to_vec(), HashMap::new())?;
            self.emit("page_site", &record);
            let report = self.cache_report()?;
            self.emit("page_cache", report);
            return Ok(SiteIngest {
                site,
                version: record.version,
                private: true,
                persisted: false,
                unchanged: false,
                pages: record.pages.len(),
                bytes: record.bytes,
                missing_blocks: record
                    .referenced_blocks()
                    .iter()
                    .map(|s| s.to_string())
                    .collect(),
            });
        }

        // Persisting: migrate any session blocks for this site first, then replace atomically.
        let session_blocks = self
            .session_lock()?
            .sites
            .get(&site)
            .map(|session| session.blocks.clone())
            .unwrap_or_default();
        for page in &mut record.pages {
            if let Some(bytes) = session_blocks.get(&page.block) {
                let (mime, diagnostics) = Self::analyse_page(bytes, page.mime.as_deref());
                page.mime = mime;
                page.diagnostics = diagnostics;
            }
        }
        if !session_blocks.is_empty() {
            self.ensure_capacity(
                session_blocks
                    .values()
                    .map(|bytes| bytes.len() as u64)
                    .sum(),
                Some(&site),
                now,
            )?;
            for (block, bytes) in &session_blocks {
                self.write_block_file(block, bytes)?;
            }
        }
        self.update_record_bytes(&mut record)?;
        let txn = self.db.begin_write().map_err(db_err)?;
        {
            let mut blocks = txn.open_table(BLOCKS).map_err(db_err)?;
            for (block, bytes) in &session_blocks {
                let body = serde_json::to_vec(&BlockRecord {
                    size: bytes.len() as u64,
                    unreferenced_since_ms: 0,
                })
                .map_err(|error| PageError::Internal(format!("page block record: {error}")))?;
                blocks
                    .insert(block.as_str(), body.as_slice())
                    .map_err(db_err)?;
            }
        }
        Self::write_site_txn(&txn, &record, envelope_bytes)?;
        txn.commit().map_err(db_err)?;
        self.session_lock()?.sites.remove(&site);
        let _ = self.gc_blocks(now, false)?;
        self.emit("page_site", &record);
        let report = self.cache_report()?;
        self.emit("page_cache", report);
        Ok(SiteIngest {
            site,
            version: record.version,
            private: record.private,
            persisted: true,
            unchanged: false,
            pages: record.pages.len(),
            bytes: record.bytes,
            missing_blocks: record
                .pages
                .iter()
                .filter(|page| self.disk_block_size(&page.block).ok().flatten().is_none())
                .map(|page| page.block.clone())
                .collect(),
        })
    }

    /// Ingest one page/asset block. Unreferenced blocks are ignored and dropped.
    pub fn ingest_block(
        &self,
        block: BlockId,
        bytes: &[u8],
        mime_hint: Option<&str>,
        source_public: bool,
        now: u64,
    ) -> Result<BlockIngest, PageError> {
        verify_block(bytes, &block).map_err(|error| {
            PageError::BadRequest(format!("block verification failed: {error}"))
        })?;
        if bytes.len() as u64 > self.config.per_site_bytes {
            return Err(PageError::TooLarge(format!(
                "page block is {} bytes; the per-site quota is {}",
                bytes.len(),
                self.config.per_site_bytes
            )));
        }
        let block_hex = block.to_hex();
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| PageError::Internal("page store lock poisoned".into()))?;
        let sites = self.all_site_records()?;
        let referencing: Vec<(SiteRecord, bool)> = sites
            .into_iter()
            .filter(|(record, _)| record.referenced_blocks().contains(&block_hex.as_str()))
            .collect();
        if referencing.is_empty() {
            return Ok(BlockIngest {
                block: block_hex,
                site: None,
                stored: false,
                private: true,
                mime: None,
            });
        }
        for (record, _) in &referencing {
            for page in record.pages.iter().filter(|page| page.block == block_hex) {
                if page.size as usize != bytes.len() {
                    return Err(PageError::BadRequest(format!(
                        "block {} is {} bytes but the manifest declares {}",
                        block_hex,
                        bytes.len(),
                        page.size
                    )));
                }
            }
            for asset in record
                .assets
                .iter()
                .filter(|asset| asset.block == block_hex)
            {
                if asset.size as usize != bytes.len() {
                    return Err(PageError::BadRequest(format!(
                        "block {} is {} bytes but the manifest declares {}",
                        block_hex,
                        bytes.len(),
                        asset.size
                    )));
                }
            }
        }
        let public = source_public || referencing.iter().any(|(record, _)| !record.private);
        let private = !public;
        let (mime, diagnostics) = Self::analyse_page(bytes, mime_hint);
        let primary = referencing
            .iter()
            .find(|(record, _)| !record.private)
            .or_else(|| referencing.first())
            .map(|(record, _)| record.site.clone());

        if private && !self.config.cache_private {
            let mut session = self.session_lock()?;
            let mut updated_sites = Vec::new();
            let mut added_bytes = 0u64;
            for (record, _) in &referencing {
                let Some(session_site) = session.sites.get_mut(&record.site) else {
                    continue;
                };
                let previous = session_site
                    .blocks
                    .insert(block_hex.clone(), bytes.to_vec());
                added_bytes = added_bytes.saturating_add(
                    (bytes.len() as u64)
                        .saturating_sub(previous.map(|old| old.len() as u64).unwrap_or(0)),
                );
                session_site.record.bytes = session_site
                    .blocks
                    .values()
                    .map(|bytes| bytes.len() as u64)
                    .sum();
                if let Some(page) = session_site
                    .record
                    .pages
                    .iter_mut()
                    .find(|page| page.block == block_hex)
                {
                    page.mime = mime.clone();
                    page.diagnostics = diagnostics.clone();
                }
                updated_sites.push(session_site.record.clone());
            }
            session.bytes = session.bytes.saturating_add(added_bytes);
            drop(session);
            for record in &updated_sites {
                self.emit("page_site", record);
            }
            if !updated_sites.is_empty() {
                let report = self.cache_report()?;
                self.emit("page_cache", report);
            }
            return Ok(BlockIngest {
                block: block_hex,
                site: primary,
                stored: !updated_sites.is_empty(),
                private: true,
                mime,
            });
        }

        let mut updated: Vec<(SiteRecord, Vec<u8>)> = Vec::new();
        for (record, persisted) in &referencing {
            if !*persisted {
                continue;
            }
            let mut record = record.clone();
            for page in &mut record.pages {
                if page.block == block_hex {
                    page.mime = mime.clone();
                    page.diagnostics = diagnostics.clone();
                }
            }
            self.update_record_bytes(&mut record)?;
            let envelope = self.read_manifest(&record.site)?.unwrap_or_default();
            updated.push((record, envelope));
        }
        self.ensure_capacity(bytes.len() as u64, None, now)?;
        self.write_block_file(&block_hex, bytes)?;
        let txn = self.db.begin_write().map_err(db_err)?;
        {
            Self::write_block_record_txn(
                &txn,
                &block_hex,
                &BlockRecord {
                    size: bytes.len() as u64,
                    unreferenced_since_ms: 0,
                },
            )?;
        }
        for (record, envelope) in &updated {
            Self::write_site_txn(&txn, record, envelope)?;
        }
        txn.commit().map_err(db_err)?;
        for (record, _) in &updated {
            self.emit("page_site", record);
        }
        let report = self.cache_report()?;
        self.emit("page_cache", report);
        Ok(BlockIngest {
            block: block_hex,
            site: primary,
            stored: true,
            private: false,
            mime,
        })
    }

    /// Ingest one complete bundle from `POST /api/pages/publish`.
    pub fn publish_bundle(
        &self,
        envelope_bytes: &[u8],
        blocks: Vec<(BlockId, Vec<u8>)>,
        public: bool,
        pinned: bool,
        now: u64,
    ) -> Result<PublishOutcome, PageError> {
        self.publish_bundle_with_source(envelope_bytes, blocks, public, pinned, "publish", now)
    }

    /// Like [`Self::publish_bundle`], but records a provenance label in the site metadata.
    ///
    /// `source` is `"publish"` for authored bundles and `"mirror"` for the opt-in OpenWeb mirror
    /// (ADR-0019). It is local metadata only; the signed manifest (including any `mirror` map)
    /// remains the authoritative provenance. It appears in the `page_site` event and the stored
    /// site record, never in page text or the wire protocol.
    #[allow(clippy::too_many_arguments)]
    pub fn publish_bundle_with_source(
        &self,
        envelope_bytes: &[u8],
        blocks: Vec<(BlockId, Vec<u8>)>,
        public: bool,
        pinned: bool,
        source: &str,
        now: u64,
    ) -> Result<PublishOutcome, PageError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| PageError::Internal("page store lock poisoned".into()))?;
        if envelope_bytes.len() > limits::MAX_MANIFEST_ENVELOPE_BYTES {
            return Err(PageError::TooLarge(format!(
                "manifest envelope is {} bytes; the hard limit is {}",
                envelope_bytes.len(),
                limits::MAX_MANIFEST_ENVELOPE_BYTES
            )));
        }
        let site_probe = Self::manifest_site(envelope_bytes)?;
        let existing = self.site_any(&site_probe.to_hex())?;
        let cached = existing.as_ref().map(|record| CachedManifestVersion {
            version: record.version,
            body_hash: BlockId::from_hex(&record.body_hash).unwrap_or(BlockId::from_bytes([0; 32])),
        });
        let verified = Self::verify_envelope(envelope_bytes, None, cached.as_ref())?;
        let site = verified.body.site.to_hex();
        let state = verified.version_state(cached.as_ref());

        let mut provided: HashMap<String, Vec<u8>> = HashMap::new();
        for (block, bytes) in blocks {
            validate_block_id_hex(&block.to_hex())?;
            verify_block(&bytes, &block).map_err(|error| {
                PageError::BadRequest(format!("block verification failed: {error}"))
            })?;
            provided.insert(block.to_hex(), bytes);
        }
        let referenced: Vec<BlockId> = verified
            .body
            .pages
            .iter()
            .map(|entry| entry.block)
            .chain(verified.body.assets.iter().map(|entry| entry.block))
            .collect();
        // A signed `size` is part of the manifest contract: reject a block whose bytes do not
        // match the declared length even when its hash matches.
        for entry in verified
            .body
            .pages
            .iter()
            .map(|entry| (entry.block, entry.size as usize))
            .chain(
                verified
                    .body
                    .assets
                    .iter()
                    .map(|entry| (entry.block, entry.size as usize)),
            )
        {
            if let Some(bytes) = provided.get(&entry.0.to_hex()) {
                if bytes.len() != entry.1 {
                    return Err(PageError::BadRequest(format!(
                        "block {} is {} bytes but the manifest declares {}",
                        entry.0.to_hex(),
                        bytes.len(),
                        entry.1
                    )));
                }
            }
        }
        let referenced_hex: HashSet<String> =
            referenced.iter().map(|block| block.to_hex()).collect();
        let mut ignored_blocks: Vec<String> = provided
            .keys()
            .filter(|block| !referenced_hex.contains(*block))
            .cloned()
            .collect();
        ignored_blocks.sort();
        for expected in &referenced {
            if !provided.contains_key(&expected.to_hex()) {
                return Err(PageError::BadRequest(format!(
                    "bundle is missing referenced block {}",
                    expected.to_hex()
                )));
            }
        }
        // Ignore blocks the manifest does not reference (pages.md §3).
        provided.retain(|block, _| referenced_hex.contains(block));

        let effective_public = public || existing.as_ref().is_some_and(|record| !record.private);
        let private = !effective_public;
        let mut record = Self::build_record(
            &verified,
            envelope_bytes.len(),
            private,
            pinned,
            source,
            now,
            existing.as_ref(),
        );
        if let Some(previous) = &existing {
            if !pinned {
                record.pinned = previous.pinned;
            }
        }
        for page in &mut record.pages {
            if let Some(bytes) = provided.get(&page.block) {
                let (mime, diagnostics) = Self::analyse_page(bytes, None);
                page.mime = mime;
                page.diagnostics = diagnostics;
            }
        }
        let declared_bytes: u64 = {
            let mut seen = HashSet::new();
            referenced
                .iter()
                .filter(|block| seen.insert(block.to_hex()))
                .map(|block| {
                    let hex = block.to_hex();
                    record
                        .pages
                        .iter()
                        .find(|page| page.block == hex)
                        .map(|page| page.size as u64)
                        .or_else(|| {
                            record
                                .assets
                                .iter()
                                .find(|asset| asset.block == hex)
                                .map(|asset| asset.size as u64)
                        })
                        .unwrap_or(0)
                })
                .sum()
        };
        if declared_bytes > self.config.per_site_bytes {
            return Err(PageError::TooLarge(format!(
                "site declares {declared_bytes} bytes; the per-site quota is {}",
                self.config.per_site_bytes
            )));
        }
        let mut new_bytes = 0u64;
        for (block, bytes) in &provided {
            if self.disk_block_size(block)?.is_none() {
                new_bytes = new_bytes.saturating_add(bytes.len() as u64);
            }
        }
        let evicted = self.ensure_capacity(new_bytes, Some(&site), now)?;

        if private && !self.config.cache_private {
            self.update_record_from_blocks(&mut record, &provided);
            let blocks: HashMap<String, Vec<u8>> = provided;
            self.insert_session_site(record.clone(), envelope_bytes.to_vec(), blocks)?;
            self.emit("page_site", &record);
            let report = self.cache_report()?;
            self.emit("page_cache", report);
            return Ok(PublishOutcome {
                ok: true,
                site,
                version: record.version,
                index: record.index.clone(),
                private: true,
                persisted: false,
                unchanged: false,
                pages: record.pages.len(),
                blocks: record.pages.len() + record.assets.len(),
                bytes: record.bytes,
                evicted,
                ignored_blocks,
            });
        }

        for (block, bytes) in &provided {
            self.write_block_file(block, bytes)?;
        }
        self.update_record_from_blocks(&mut record, &provided);
        let txn = self.db.begin_write().map_err(db_err)?;
        {
            let mut blocks = txn.open_table(BLOCKS).map_err(db_err)?;
            for (block, bytes) in &provided {
                let body = serde_json::to_vec(&BlockRecord {
                    size: bytes.len() as u64,
                    unreferenced_since_ms: 0,
                })
                .map_err(|error| PageError::Internal(format!("page block record: {error}")))?;
                blocks
                    .insert(block.as_str(), body.as_slice())
                    .map_err(db_err)?;
            }
        }
        Self::write_site_txn(&txn, &record, envelope_bytes)?;
        txn.commit().map_err(db_err)?;
        self.session_lock()?.sites.remove(&site);
        let _ = self.gc_blocks(now, false)?;
        self.emit("page_site", &record);
        let report = self.cache_report()?;
        self.emit("page_cache", report);
        let mut blocks_present = 0usize;
        for page in &record.pages {
            if self.disk_block_size(&page.block)?.is_some() {
                blocks_present += 1;
            }
        }
        for asset in &record.assets {
            if self.disk_block_size(&asset.block)?.is_some() {
                blocks_present += 1;
            }
        }
        Ok(PublishOutcome {
            ok: true,
            site,
            version: record.version,
            index: record.index.clone(),
            private: record.private,
            persisted: true,
            unchanged: state == ManifestVersionState::SameVersion,
            pages: record.pages.len(),
            blocks: blocks_present,
            bytes: record.bytes,
            evicted,
            ignored_blocks,
        })
    }

    /// Apply one canonical page delta to the cached base version (pages-deltas.md §6).
    ///
    /// `bytes` is the exact `application/openmesh-page-delta+cbor` payload. The delta has no
    /// signature of its own: the embedded target manifest is verified against the site key and
    /// the cached base record, then [`PageDelta::apply`] checks the base binding, version state,
    /// carried set, block hashes and cache completeness before anything is written.
    ///
    /// On success the carried blocks are written content-addressed, the site record and exact
    /// target envelope are swapped in one redb transaction, and old blocks become unreferenced with
    /// the normal [`UNREFERENCED_GRACE_MS`] grace period and cross-site reference counting.
    /// Private sites stay private: with `pages.cache_private=false` the update lives in the
    /// session-only area and never touches disk. A failed apply leaves the cache byte-identical.
    ///
    /// `public` describes the transport/caller of the delta. An existing site keeps its privacy
    /// class, exactly like [`Self::ingest_manifest`]; a delta can never move a private site to the
    /// durable cache by arriving on a public channel.
    pub fn ingest_delta(
        &self,
        bytes: &[u8],
        _public: bool,
        now: u64,
    ) -> Result<DeltaIngest, PageError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| PageError::Internal("page store lock poisoned".into()))?;
        if bytes.len() > delta_limits::MAX_DELTA_BYTES {
            return Err(PageError::TooLarge(format!(
                "page delta is {} bytes; the hard limit is {}",
                bytes.len(),
                delta_limits::MAX_DELTA_BYTES
            )));
        }
        let delta = PageDelta::decode(bytes).map_err(delta_page_error)?;
        let delta_bytes = delta.size().map_err(delta_page_error)?;
        let site = Self::manifest_site(&delta.manifest)?;
        let site_hex = site.to_hex();
        let Some(existing) = self.site_any(&site_hex)? else {
            return Err(PageError::Conflict(
                "page delta cannot be applied without a cached base site; fetch the full version"
                    .into(),
            ));
        };

        // The base is the exact stored envelope, verified again before use. The verified body -
        // not the mutable site record - is the authority for version and body hash.
        let (base_envelope, session_blocks) = {
            let session = self.session_lock()?;
            let session_site = session.sites.get(&site_hex);
            let envelope = match self.read_manifest(&site_hex)? {
                Some(envelope) => envelope,
                None => session_site
                    .map(|site| site.envelope.clone())
                    .unwrap_or_default(),
            };
            let blocks = session_site.map(|site| site.blocks.clone());
            (envelope, blocks)
        };
        if base_envelope.is_empty() {
            return Err(PageError::Conflict(
                "cached base manifest bytes are unavailable; fetch the full version".into(),
            ));
        }
        let base = verify_manifest(&base_envelope, &site).map_err(|error| {
            PageError::Internal(format!("cached base manifest failed verification: {error}"))
        })?;
        let record_hash = BlockId::from_hex(&existing.body_hash)
            .map_err(|error| PageError::Internal(format!("cached site body hash: {error}")))?;
        if base.body.version != existing.version || base.body_hash != record_hash {
            return Err(PageError::Internal(
                "cached site record does not match its stored manifest".into(),
            ));
        }

        // Blocks the cache still holds; `apply` requires every reused target block to be present.
        let mut cached = Vec::new();
        let mut seen = HashSet::new();
        for block in base
            .body
            .pages
            .iter()
            .map(|entry| entry.block)
            .chain(base.body.assets.iter().map(|asset| asset.block))
        {
            if !seen.insert(block) {
                continue;
            }
            let block_hex = block.to_hex();
            let present = if existing.private {
                session_blocks
                    .as_ref()
                    .is_some_and(|blocks| blocks.contains_key(&block_hex))
                    || self.disk_block_size(&block_hex)?.is_some()
            } else {
                self.disk_block_size(&block_hex)?.is_some()
            };
            if present {
                cached.push(block);
            }
        }

        let applied = delta
            .apply(&site, &base, &cached)
            .map_err(delta_page_error)?;

        // A delta update never changes the site's privacy class or author/pin metadata.
        let private = existing.private;
        let pinned = existing.pinned;
        let source = existing.source.clone();
        let mut record = Self::build_record(
            &applied.manifest,
            delta.manifest.len(),
            private,
            pinned,
            &source,
            now,
            Some(&existing),
        );

        let carried: HashMap<String, Vec<u8>> = delta
            .blocks
            .iter()
            .map(|block| (block.block.to_hex(), block.bytes.clone()))
            .collect();
        for page in &mut record.pages {
            if let Some(bytes) = carried.get(&page.block) {
                let (mime, diagnostics) = Self::analyse_page(bytes, None);
                page.mime = mime;
                page.diagnostics = diagnostics;
            } else if let Some(old) = existing.pages.iter().find(|old| old.block == page.block) {
                // Unchanged path or a block reused under another path: keep its reader metadata.
                page.mime = old.mime.clone();
                page.diagnostics = old.diagnostics.clone();
            }
        }

        let declared_bytes: u64 = {
            let mut seen = HashSet::new();
            record
                .pages
                .iter()
                .map(|page| (page.block.as_str(), page.size as u64))
                .chain(
                    record
                        .assets
                        .iter()
                        .map(|asset| (asset.block.as_str(), asset.size as u64)),
                )
                .filter(|(block, _)| seen.insert(*block))
                .map(|(_, size)| size)
                .sum()
        };
        if declared_bytes > self.config.per_site_bytes {
            return Err(PageError::TooLarge(format!(
                "site declares {declared_bytes} bytes; the per-site quota is {}",
                self.config.per_site_bytes
            )));
        }

        let applied_summary = DeltaApplied {
            updated: applied
                .version
                .updated
                .iter()
                .map(|entry| entry.path.as_str().to_string())
                .collect(),
            added: applied
                .version
                .added
                .iter()
                .map(|entry| entry.path.as_str().to_string())
                .collect(),
            removed: applied
                .version
                .removed
                .iter()
                .map(|path| path.as_str().to_string())
                .collect(),
            reused: applied
                .version
                .reused_blocks
                .iter()
                .map(BlockId::to_hex)
                .collect(),
            stale: applied
                .version
                .stale_blocks
                .iter()
                .map(BlockId::to_hex)
                .collect(),
        };

        if private && !self.config.cache_private {
            let mut blocks = session_blocks.unwrap_or_default();
            blocks.extend(carried);
            self.update_record_from_blocks(&mut record, &blocks);
            self.insert_session_site(record.clone(), delta.manifest.clone(), blocks)?;
            self.emit("page_site", &record);
            let report = self.cache_report()?;
            self.emit("page_cache", report);
            return Ok(DeltaIngest {
                ok: true,
                site: site_hex,
                version: record.version,
                index: record.index.clone(),
                applied: applied_summary,
                bytes: delta_bytes as u64,
            });
        }

        // Persisting: write exactly the target blocks first, then swap the record and envelope in
        // one transaction. Migrate any session-only blocks for this site when it moves to disk.
        let persisted_base = self.read_site(&site_hex)?.is_some();
        let mut write_blocks = carried;
        if !persisted_base {
            if let Some(session_blocks) = &session_blocks {
                for block in record.referenced_blocks() {
                    if let Some(block_bytes) = session_blocks.get(block) {
                        write_blocks
                            .entry(block.to_string())
                            .or_insert_with(|| block_bytes.clone());
                    }
                }
            }
        }
        let mut new_bytes = 0u64;
        for (block, block_bytes) in &write_blocks {
            if self.disk_block_size(block)?.is_none() {
                new_bytes = new_bytes.saturating_add(block_bytes.len() as u64);
            }
        }
        self.ensure_capacity(new_bytes, Some(&site_hex), now)?;
        for (block, block_bytes) in &write_blocks {
            self.write_block_file(block, block_bytes)?;
        }
        // Count the just-written carried blocks from the in-memory map: their BLOCKS rows are
        // inserted in the same transaction below, so a disk lookup would miss them here.
        self.update_record_from_blocks(&mut record, &write_blocks);
        let txn = self.db.begin_write().map_err(db_err)?;
        {
            let mut blocks = txn.open_table(BLOCKS).map_err(db_err)?;
            for (block, block_bytes) in &write_blocks {
                let body = serde_json::to_vec(&BlockRecord {
                    size: block_bytes.len() as u64,
                    unreferenced_since_ms: 0,
                })
                .map_err(|error| PageError::Internal(format!("page block record: {error}")))?;
                blocks
                    .insert(block.as_str(), body.as_slice())
                    .map_err(db_err)?;
            }
        }
        Self::write_site_txn(&txn, &record, &delta.manifest)?;
        txn.commit().map_err(db_err)?;
        self.session_lock()?.sites.remove(&site_hex);
        let _ = self.gc_blocks(now, false)?;
        self.emit("page_site", &record);
        let report = self.cache_report()?;
        self.emit("page_cache", report);
        Ok(DeltaIngest {
            ok: true,
            site: site_hex,
            version: record.version,
            index: record.index.clone(),
            applied: applied_summary,
            bytes: delta_bytes as u64,
        })
    }

    fn update_record_from_blocks(
        &self,
        record: &mut SiteRecord,
        blocks: &HashMap<String, Vec<u8>>,
    ) {
        let mut seen = HashSet::new();
        let mut total = 0u64;
        for block in record.referenced_blocks() {
            if !seen.insert(block.to_string()) {
                continue;
            }
            if let Some(bytes) = blocks.get(block) {
                total = total.saturating_add(bytes.len() as u64);
            } else if let Ok(Some(size)) = self.disk_block_size(block) {
                total = total.saturating_add(size);
            }
        }
        record.bytes = total;
    }

    // -----------------------------------------------------------------------------------------
    // Read paths
    // -----------------------------------------------------------------------------------------

    /// Read one page. `path = None` resolves the manifest's index page.
    pub fn page_read(
        &self,
        site: &SiteKey,
        path: Option<&PagePath>,
    ) -> Result<PageRead, PageError> {
        let site_hex = site.to_hex();
        let Some(record) = self.site_any(&site_hex)? else {
            return Ok(PageRead::UnknownSite);
        };
        let resolved = path
            .cloned()
            .or_else(|| PagePath::parse(&record.index).ok());
        let Some(resolved) = resolved else {
            return Ok(PageRead::UnknownPage);
        };
        let Some(entry) = record.page(&resolved) else {
            return Ok(PageRead::UnknownPage);
        };
        let entry = entry.clone();
        let bytes = self.block_bytes_any(&record, &entry.block)?;
        let Some(bytes) = bytes else {
            return Ok(PageRead::BlockMissing(PageSummary {
                path: entry.path,
                title: entry.title,
                block: entry.block,
                size: entry.size,
                mime: entry.mime,
                available: false,
                diagnostics: entry.diagnostics,
            }));
        };
        // Re-verify on read so a corrupted file is never served as verified content.
        let expected = BlockId::from_hex(&entry.block)
            .map_err(|error| PageError::Internal(format!("cached block id: {error}")))?;
        if block_id(&bytes) != expected {
            return Err(PageError::Internal(format!(
                "cached block {} failed its hash check",
                entry.block
            )));
        }
        let (mime, diagnostics) = match (&entry.mime, entry.diagnostics.parse_error.is_some()) {
            (Some(mime), false) => (Some(mime.clone()), entry.diagnostics.clone()),
            _ => {
                let (mime, diagnostics) = Self::analyse_page(&bytes, entry.mime.as_deref());
                (mime, diagnostics)
            }
        };
        self.touch_site(&site_hex, None)?;
        Ok(PageRead::Found(PageContent {
            site: site_hex,
            version: record.version,
            path: entry.path,
            title: entry.title,
            block: entry.block,
            mime: mime.unwrap_or_else(|| openmesh_core::pages::MIME_PAGE_CBOR.to_string()),
            bytes,
            private: record.private,
            diagnostics,
        }))
    }

    /// Read one manifest-referenced block for a site.
    ///
    /// The route is generic (page documents and image assets), but only blocks the site's signed
    /// manifest references are served: this is not a content-addressed free-for-all over the
    /// bridge's whole block store. Private session sites resolve through the session map first and
    /// are never served after a restart when `pages.cache_private` is off. Bytes are re-hashed on
    /// read so a corrupted file is never returned as verified content.
    pub fn block_read(&self, site: &SiteKey, block: &BlockId) -> Result<BlockRead, PageError> {
        let site_hex = site.to_hex();
        let Some(record) = self.site_any(&site_hex)? else {
            return Ok(BlockRead::UnknownSite);
        };
        let block_hex = block.to_hex();
        let asset = record
            .assets
            .iter()
            .find(|asset| asset.block == block_hex)
            .cloned();
        let page = record
            .pages
            .iter()
            .find(|page| page.block == block_hex)
            .cloned();
        if asset.is_none() && page.is_none() {
            return Ok(BlockRead::UnknownBlock);
        }
        let Some(bytes) = self.block_bytes_any(&record, &block_hex)? else {
            return Ok(BlockRead::UnknownBlock);
        };
        if block_id(&bytes) != *block {
            return Err(PageError::Internal(format!(
                "cached block {block_hex} failed its hash check"
            )));
        }
        let (mime, asset_block) = match (&asset, &page) {
            (Some(asset), _) => (asset.mime.clone(), true),
            (None, Some(page)) => (
                page.mime
                    .clone()
                    .unwrap_or_else(|| openmesh_core::pages::MIME_PAGE_CBOR.to_string()),
                false,
            ),
            (None, None) => unreachable!("checked above"),
        };
        self.touch_site(&site_hex, None)?;
        Ok(BlockRead::Found(BlockContent {
            site: site_hex,
            version: record.version,
            block: block_hex,
            mime,
            size: bytes.len() as u64,
            bytes,
            private: record.private,
            asset: asset_block,
        }))
    }

    fn touch_site(&self, site: &str, now: Option<u64>) -> Result<(), PageError> {
        let now = now.unwrap_or_else(openmesh_core::util::now_ms);
        if let Some(mut record) = self.read_site(site)? {
            record.last_used_ms = now;
            if let Ok(txn) = self.db.begin_write() {
                let envelope = self.read_manifest(site).ok().flatten();
                if let Some(envelope) = envelope {
                    let _ = Self::write_site_txn(&txn, &record, &envelope);
                }
                let _ = txn.commit();
            }
            return Ok(());
        }
        let mut session = self.session_lock()?;
        if let Some(session_site) = session.sites.get_mut(site) {
            session_site.record.last_used_ms = now;
        }
        Ok(())
    }

    /// Detailed site view for `GET /api/pages/sites/:key`.
    pub fn site_detail(&self, site: &SiteKey) -> Result<Option<SiteDetail>, PageError> {
        let site_hex = site.to_hex();
        let Some(record) = self.site_any(&site_hex)? else {
            return Ok(None);
        };
        let persisted = self.read_site(&site_hex)?.is_some();
        let manifest_bytes = self
            .read_manifest(&site_hex)?
            .map(|bytes| bytes.len())
            .unwrap_or(record.envelope_size as usize);
        let mut pages = Vec::new();
        for page in &record.pages {
            let available = self.block_bytes_any(&record, &page.block)?.is_some();
            pages.push(PageSummary {
                path: page.path.clone(),
                title: page.title.clone(),
                block: page.block.clone(),
                size: page.size,
                mime: page.mime.clone(),
                available,
                diagnostics: page.diagnostics.clone(),
            });
        }
        self.touch_site(&site_hex, None)?;
        Ok(Some(SiteDetail {
            site: site_hex,
            version: record.version,
            index: record.index,
            updated_ms: record.updated_ms,
            channel: record.channel,
            manifest_bytes,
            bytes: record.bytes,
            private: record.private,
            pinned: record.pinned,
            last_used_ms: record.last_used_ms,
            persisted,
            pages,
            assets: record.assets,
            source: if record.source == "mirror" {
                Some("mirror".to_string())
            } else {
                None
            },
            mirror: record.mirror.clone(),
        }))
    }

    fn block_available_for(&self, record: &SiteRecord, block: &str) -> bool {
        if self.disk_block_size(block).ok().flatten().is_some() {
            return true;
        }
        self.session_lock()
            .ok()
            .and_then(|session| {
                session
                    .sites
                    .get(&record.site)
                    .map(|site| site.blocks.contains_key(block))
            })
            .unwrap_or(false)
    }

    /// List cached sites (persisted and session) newest LRU first.
    pub fn list_sites(&self) -> Result<Vec<SiteSummary>, PageError> {
        let mut out = Vec::new();
        for (record, persisted) in self.all_site_records()? {
            let mut seen = HashSet::new();
            let blocks = record
                .referenced_blocks()
                .iter()
                .filter(|block| seen.insert((*block).to_string()))
                .filter(|block| self.block_available_for(&record, block))
                .count();
            out.push(SiteSummary {
                site: record.site.clone(),
                version: record.version,
                index: record.index.clone(),
                updated_ms: record.updated_ms,
                pages: record.pages.len(),
                blocks,
                bytes: record.bytes,
                private: record.private,
                pinned: record.pinned,
                last_used_ms: record.last_used_ms,
                persisted,
                source: if record.source == "mirror" {
                    Some("mirror".to_string())
                } else {
                    None
                },
            });
        }
        out.sort_by(|a, b| {
            b.last_used_ms
                .cmp(&a.last_used_ms)
                .then_with(|| a.site.cmp(&b.site))
        });
        Ok(out)
    }

    /// `GET /api/pages/cache` report.
    pub fn cache_report(&self) -> Result<CacheReport, PageError> {
        let blocks = self.read_blocks()?;
        let bytes = blocks.iter().map(|(_, block)| block.size).sum();
        let manifest_bytes = {
            let txn = self.db.begin_read().map_err(db_err)?;
            let table = txn.open_table(MANIFESTS).map_err(db_err)?;
            let mut total = 0u64;
            for item in table.iter().map_err(db_err)? {
                let (_, value) = item.map_err(db_err)?;
                total = total.saturating_add(value.value().len() as u64);
            }
            total
        };
        let sites = self.read_sites()?.len();
        let stats = self.read_stats()?;
        let (session_sites, session_blocks, session_bytes) = {
            let session = self.session_lock()?;
            let blocks: usize = session.sites.values().map(|site| site.blocks.len()).sum();
            (session.sites.len(), blocks, session.bytes)
        };
        Ok(CacheReport {
            bytes,
            manifest_bytes,
            sites,
            blocks: blocks.len(),
            max_bytes: self.config.max_bytes,
            per_site_bytes: self.config.per_site_bytes,
            max_sites: self.config.max_sites,
            cache_private: self.config.cache_private,
            evictions: stats.evictions,
            evicted_bytes: stats.evicted_bytes,
            recent_evictions: stats.recent_evictions,
            session_private: SessionReport {
                sites: session_sites,
                blocks: session_blocks,
                bytes: session_bytes,
            },
        })
    }

    /// Manifest bytes for a public/serveable site (flow C root response).
    pub fn serveable_manifest(&self, site: &SiteKey) -> Option<Vec<u8>> {
        let site_hex = site.to_hex();
        let record = self.read_site(&site_hex).ok().flatten()?;
        if record.private {
            return None;
        }
        self.read_manifest(&site_hex).ok().flatten()
    }

    /// Bytes and MIME for a block referenced by at least one public site (flow C block response).
    pub fn serveable_block(&self, block: &BlockId) -> Option<(String, Vec<u8>)> {
        let block_hex = block.to_hex();
        let sites = self.read_sites().ok()?;
        for site in sites.into_iter().filter(|site| !site.private) {
            if let Some(page) = site.pages.iter().find(|page| page.block == block_hex) {
                let bytes = self.read_block_file(&block_hex).ok().flatten()?;
                if block_id(&bytes) != *block {
                    return None;
                }
                return Some((
                    page.mime
                        .clone()
                        .unwrap_or_else(|| openmesh_core::pages::MIME_PAGE_CBOR.to_string()),
                    bytes,
                ));
            }
            if let Some(asset) = site.assets.iter().find(|asset| asset.block == block_hex) {
                let bytes = self.read_block_file(&block_hex).ok().flatten()?;
                if block_id(&bytes) != *block {
                    return None;
                }
                return Some((asset.mime.clone(), bytes));
            }
        }
        None
    }

    /// Delete one site record, its manifest and (immediately) its now-unreferenced blocks.
    ///
    /// Used by the confirmed mirror takedown (`DELETE /api/pages/mirror/entries/{id}?purge=true`).
    /// Blocks shared with another site stay content-addressed and readable; only blocks with no
    /// live manifest reference are removed. Returns `None` for an unknown site. The normal
    /// [`UNREFERENCED_GRACE_MS`] grace does not apply: an explicit purge is immediate.
    pub fn delete_site(&self, site: &SiteKey, now: u64) -> Result<Option<CacheReport>, PageError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| PageError::Internal("page store lock poisoned".into()))?;
        let site_hex = site.to_hex();
        let mut existed = false;
        if self.read_site(&site_hex)?.is_some() {
            let txn = self.db.begin_write().map_err(db_err)?;
            Self::remove_site_txn(&txn, &site_hex)?;
            txn.commit().map_err(db_err)?;
            existed = true;
        }
        {
            let mut session = self.session_lock()?;
            if let Some(removed) = session.sites.remove(&site_hex) {
                session.bytes = session
                    .bytes
                    .saturating_sub(self.session_bytes_for(&removed.blocks));
                existed = true;
            }
        }
        if !existed {
            return Ok(None);
        }
        let _ = self.gc_blocks(now, true)?;
        let report = self.cache_report()?;
        self.emit("page_cache", report.clone());
        Ok(Some(report))
    }

    /// Clear every cached page and the private session cache (confirmed `DELETE /api/pages/cache`).
    pub fn clear(&self, now: u64) -> Result<CacheReport, PageError> {
        let _guard = self
            .write_lock
            .lock()
            .map_err(|_| PageError::Internal("page store lock poisoned".into()))?;
        let txn = self.db.begin_write().map_err(db_err)?;
        {
            let mut table = txn.open_table(SITES).map_err(db_err)?;
            while table.pop_first().map_err(db_err)?.is_some() {}
        }
        {
            let mut table = txn.open_table(MANIFESTS).map_err(db_err)?;
            while table.pop_first().map_err(db_err)?.is_some() {}
        }
        {
            let mut table = txn.open_table(BLOCKS).map_err(db_err)?;
            while table.pop_first().map_err(db_err)?.is_some() {}
        }
        {
            let mut meta = txn.open_table(META).map_err(db_err)?;
            meta.remove(STATS_KEY).map_err(db_err)?;
        }
        txn.commit().map_err(db_err)?;
        if let Ok(entries) = std::fs::read_dir(&self.blocks_dir) {
            for entry in entries.flatten() {
                if entry
                    .file_type()
                    .map(|kind| kind.is_file())
                    .unwrap_or(false)
                {
                    let _ = std::fs::remove_file(entry.path());
                }
            }
        }
        {
            let mut session = self.session_lock()?;
            session.sites.clear();
            session.bytes = 0;
        }
        let _ = now;
        let report = self.cache_report()?;
        self.emit("page_cache", report.clone());
        Ok(report)
    }
}

/// Map a core delta/apply error onto the page API's status classes.
///
/// Base/version/hash mismatches, replay, rollback, equivocation and an incomplete cache are
/// conflicts (409); malformed, tampered or unsupported deltas are bad requests (400); the core's
/// size bounds are 413. The cached version is never modified on any of these paths.
fn delta_page_error(error: openmesh_core::Error) -> PageError {
    use openmesh_core::Error;
    match error {
        Error::PayloadTooLarge { size, max } => PageError::TooLarge(format!(
            "page delta exceeds the {} byte limit (got {size})",
            max
        )),
        Error::Malformed(message) if delta_conflict(message) => {
            PageError::Conflict(message.to_string())
        }
        Error::Malformed(message) => PageError::BadRequest(message.to_string()),
        Error::UnsupportedVersion(version) => {
            PageError::BadRequest(format!("unsupported page delta version {version}"))
        }
        Error::Unimplemented(message) => PageError::BadRequest(message.to_string()),
        other => PageError::BadRequest(other.to_string()),
    }
}

fn delta_conflict(message: &str) -> bool {
    [
        "base version",
        "base manifest hash",
        "rollback",
        "equivocates",
        "replay refused",
        "not newer",
        "without a cached base",
        "missing a block the target manifest references",
    ]
    .iter()
    .any(|needle| message.contains(needle))
}

fn validate_block_id_hex(block: &str) -> Result<(), PageError> {
    if block.len() != 64 || !block.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(PageError::BadRequest(
            "block id must be 64 hex characters".into(),
        ));
    }
    Ok(())
}

/// Page MIME helper re-exported for the runtime.
pub fn is_page_resource(mime: &str) -> bool {
    is_page_mime(mime)
}

/// Whether the MIME carries a signed manifest envelope.
pub fn is_manifest_mime(mime: &str) -> bool {
    mime == openmesh_core::pages::MIME_PAGE_MANIFEST_CBOR
}

/// Whether the MIME carries one page/asset block.
pub fn is_block_mime(mime: &str) -> bool {
    matches!(
        mime,
        openmesh_core::pages::MIME_PAGE_CBOR | openmesh_core::pages::MIME_PAGE_JSON
    )
}

/// Whether the MIME carries a block-level page delta (pages-deltas.md §8.1).
///
/// This MUST be checked before [`is_block_mime`]/[`is_manifest_mime`]: a delta is a container, not
/// a content-addressed page block, and its own hash is never a page block id.
pub fn is_delta_mime(mime: &str) -> bool {
    mime == MIME_PAGE_DELTA_CBOR
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn request_text_roundtrips_and_fits_one_frame() {
        let site = SiteKey::from_bytes([7u8; 32]);
        let text = root_request_text(&site);
        assert!(text.len() <= 80);
        assert_eq!(parse_page_request(&text), Some(PageRequest::Root(site)));
        let block = BlockId::from_bytes([9u8; 32]);
        let text = block_request_text(&block);
        assert!(text.len() <= 80);
        assert_eq!(parse_page_request(&text), Some(PageRequest::Block(block)));
        assert_eq!(parse_page_request("OM/page/1 root not-hex"), None);
        assert_eq!(parse_page_request("unrelated control text"), None);
    }

    #[test]
    fn request_limiter_enforces_one_per_second_and_sixty_per_minute() {
        let mut limiter = PageRequestLimiter::new();
        let peer = NodeId::new([1; 8]);
        assert!(limiter.allow(peer, 0));
        assert!(!limiter.allow(peer, 500), "one request per second");
        assert!(limiter.allow(peer, 1_000));
        for step in 1..59u64 {
            assert!(limiter.allow(peer, 1_000 + step * 1_000));
        }
        assert!(!limiter.allow(peer, 60_000), "60/minute cap");
        limiter.prune(121_000);
        assert!(limiter.allow(peer, 122_000));
    }
}
