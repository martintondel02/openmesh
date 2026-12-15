//! OMPage site catalog hints (v0.9): a small, unsigned list of public sites carried as an ordinary
//! attachment resource.
//!
//! The normative contract is [`docs/design/pages-catalog.md`](../../docs/design/pages-catalog.md)
//! (v0.9) and ADR-0013 §7. This module is IO-free, deterministic and independent of the radio
//! layer, exactly like [`crate::pages`] and [`crate::pages_delta`]. A catalog is a hint list, not a
//! site manifest: it adds no OMP/1 frame, no new `ResourceKind`, no resource-manifest field, no
//! signature domain and no crypto primitive. It rides the existing resource path as
//! `ResourceKind::Attachment` with [`MIME_PAGE_CATALOG_CBOR`].
//!
//! # Model
//!
//! ```text
//! catalog document (canonical CBOR, content-addressed by SHA-256)
//!   { v: 1, entries: [ { site, version, title, pages, bytes, updated_ms,
//!                        expires_ms?, channel?, description? }, ... ] }
//! ```
//!
//! A catalog answers one question: *which public sites exist?* It never answers *what does a site
//! say?* — that requires fetching the signed site manifest ([`crate::pages::verify_manifest`]),
//! whose Ed25519 signature remains the only provenance. An entry therefore carries only the site
//! key plus display/scale metadata a client may show before it fetches anything. A catalog is
//! **unsigned** on purpose: signing a hint list would add a second trust anchor, a second domain
//! string and a second key-lifecycle question for no security gain. A receiver MUST treat every
//! catalog field as untrusted input and MUST NOT render a catalog title/description with a
//! "verified" label.
//!
//! # Canonical encoding and limits
//!
//! The wire form is canonical CBOR: definite lengths, schema field order, integers only, no floats
//! or tags, entries unique by site key and sorted by ascending raw 32-byte site key. The encoder
//! sorts and rejects duplicates; the decoder normalizes an unsorted input into the same order and
//! tolerates unknown keys, as everywhere in OMPage v1 (pages.md §4.4). The hard limits live in
//! [`catalog_limits`] and are checked before *and* after decoding: at most
//! [`catalog_limits::MAX_CATALOG_BYTES`] encoded bytes, at most
//! [`catalog_limits::MAX_CATALOG_ENTRIES`] entries, bounded text lengths, strict UTF-8 and the same
//! control/bidi safety rule as page text.
//!
//! # Announce rate limiting
//!
//! [`AnnounceLimiter`] is a pure, time-injected token bucket keyed by [`SiteKey`]: a site may be
//! announced in a burst of [`catalog_limits::ANNOUNCE_BURST`] documents, then at most once per
//! [`catalog_limits::ANNOUNCE_INTERVAL_MS`] (chosen defaults: 2 and 5 minutes). It has no clock:
//! callers pass `now_ms`, which keeps tests deterministic. The limiter is a courtesy/abuse
//! dampener, not an authorization check; a bridge additionally limits by source node when the
//! catalog announce surface lands (deferred, pages-catalog.md §10).
//!
//! Golden fixtures live under `content/pages/fixtures/catalog/` and are replayed by
//! `crates/openmesh-core/tests/pages_catalog.rs`; they are page fixtures, not OMP/1 protocol
//! vectors.

use std::collections::{BTreeMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::pages::{BlockId, ChannelHint, SiteKey, block_id};
use crate::services::cbor_bytes;

/// Catalog format major version implemented by this module (pages-catalog.md §4).
pub const CATALOG_FORMAT_VERSION: u32 = 1;

/// MIME type of a canonical-CBOR site catalog (pages-catalog.md §4.1).
///
/// It starts with `application/openmesh-page`, so a bridge's existing page-MIME routing
/// ([`crate::pages::is_page_mime`]) already claims it; the bridge MUST route it to the catalog
/// surface *before* treating it as a page block or manifest. The string is 38 bytes, below the
/// firmware's 48-byte MIME buffer, and no firmware change is needed.
pub const MIME_PAGE_CATALOG_CBOR: &str = "application/openmesh-page-catalog+cbor";

/// Chosen bounds for a catalog document, its entries and its announces.
///
/// These are product/abuse bounds, not measurements. They are deliberately stricter than the
/// transport limits: a catalog is a small hint list, so
/// [`MAX_CATALOG_BYTES`](catalog_limits::MAX_CATALOG_BYTES) is two orders of magnitude below
/// [`crate::engine::MAX_RESOURCE_BYTES`], and a packer MUST still apply the target profile's
/// `util::max_attachment_bytes(profile, region)` cap (pages.md §6.2).
pub mod catalog_limits {
    use crate::pages::limits;

    /// Hard maximum size of one encoded catalog document.
    ///
    /// Chosen as [`limits::MAX_MANIFEST_ENVELOPE_BYTES`] (2 048 B) so that a catalog costs about
    /// the same airtime as one full site manifest. See pages-catalog.md §5 for the computed frame
    /// and airtime estimate. On `LONG_SLOW` the effective attachment cap (1 080 B) still applies;
    /// a publisher must trim entries rather than silently truncate them.
    pub const MAX_CATALOG_BYTES: usize = limits::MAX_MANIFEST_ENVELOPE_BYTES;

    /// Maximum entries in one catalog document.
    ///
    /// Chosen equal to [`limits::MAX_PAGES_PER_SITE`] (8) so one catalog can mention as many sites
    /// as one site has pages, and so a hostile document cannot force a large UI list or a large
    /// merge. It is not the bridge's catalog capacity; the deferred bridge surface keeps a larger
    /// index and exposes only explicit, paged lists.
    pub const MAX_CATALOG_ENTRIES: usize = limits::MAX_PAGES_PER_SITE;

    /// Maximum characters in a site title (Unicode scalar values).
    pub const MAX_TITLE_CHARS: usize = 64;

    /// Maximum characters in an optional site description.
    pub const MAX_DESCRIPTION_CHARS: usize = 160;

    /// Maximum page count claimed for one site.
    ///
    /// Matches the site-manifest limit [`limits::MAX_PAGES_PER_SITE`]; a catalog hint that claims
    /// more pages than a manifest can contain is malformed.
    pub const MAX_ENTRY_PAGES: u32 = limits::MAX_PAGES_PER_SITE as u32;

    /// Maximum page bytes claimed for one site.
    ///
    /// Chosen abuse/display bound (64 KiB), not a measurement: the v0.9 site bundle target is
    /// 8–16 KiB (ROADMAP §4.3), and future image tiers may grow a site, but a catalog entry must
    /// not claim an unbounded transfer. The real per-block cap comes from the profile policy.
    pub const MAX_ENTRY_PAGE_BYTES: u32 = 64 * 1024;

    /// Chosen refill interval of the per-site announce token bucket (5 minutes).
    pub const ANNOUNCE_INTERVAL_MS: u64 = 5 * 60 * 1_000;

    /// Chosen burst capacity of the per-site announce token bucket (two documents).
    ///
    /// Two lets a publisher send a corrected catalog immediately after a mistaken one, while
    /// still bounding sustained traffic to one announcement per interval.
    pub const ANNOUNCE_BURST: u32 = 2;

    /// Maximum site keys tracked by one [`super::AnnounceLimiter`] (memory/abuse bound).
    ///
    /// When the table is full a new site evicts the least recently seen one, deterministically.
    /// This is a local cache bound, not a network-wide identity count.
    pub const MAX_TRACKED_ANNOUNCE_SITES: usize = 256;

    /// Chosen default freshness window for [`super::CatalogEntry::is_fresh`] (7 days).
    ///
    /// Freshness is a display/filter hint over the author-asserted `updated_ms`; it is never a
    /// security property. Callers may pass a shorter window.
    pub const DEFAULT_MAX_AGE_MS: u64 = 7 * 24 * 60 * 60 * 1_000;
}

/// One site hint in a catalog document.
///
/// Every field except `site` is author-asserted metadata. It is not signed by the site key and
/// MUST NOT be treated as verified site content; opening the site verifies its manifest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CatalogEntry {
    /// Full 32-byte Ed25519 site key (the `om://` address identity).
    pub site: SiteKey,
    /// Latest site-manifest version the publisher knows, or `0` when unknown.
    ///
    /// A catalog entry MUST NOT downgrade a version already learned from a verified manifest; the
    /// merge helper enforces that against the catalog's own tracked version (the manifest cache is
    /// the authority and is checked separately by the caller).
    pub version: u64,
    /// Human-readable site title, 1–64 characters, control/bidi-safe.
    ///
    /// This is a hint, not the signed manifest `index` page title; they may differ.
    pub title: String,
    /// Number of pages the publisher believes the site has (1–8).
    pub pages: u32,
    /// Total page-document bytes the publisher believes the site has (1–65 536).
    ///
    /// A client may use this to show a transfer-size hint before fetching anything, but MUST
    /// replace it with the verified manifest's numbers once the manifest arrives.
    pub bytes: u32,
    /// Author-asserted site update time in Unix milliseconds.
    ///
    /// Display/sorting only; there is no timestamp authority on the mesh.
    pub updated_ms: u64,
    /// Optional author-asserted expiry in Unix milliseconds.
    ///
    /// When present it MUST be greater than [`Self::updated_ms`]. A receiver drops (or visually
    /// marks) entries whose expiry has passed; expiry never invalidates a signed site manifest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_ms: Option<u64>,
    /// Optional home-channel hint copied from the site manifest (`ChannelHint`), 8 bytes.
    ///
    /// Only public channels belong in a catalog. Never put a private channel id here: the catalog
    /// is broadcast on the public channel and the hint would leak channel membership.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<ChannelHint>,
    /// Optional short description, 1–160 characters, control/bidi-safe.
    ///
    /// Unauthenticated publisher text. Renderers MUST escape it and MUST NOT show it with a
    /// "verified" label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

impl CatalogEntry {
    /// Validate one entry's limits, text safety and optional-field relations.
    pub fn validate(&self) -> Result<()> {
        check_text(
            &self.title,
            catalog_limits::MAX_TITLE_CHARS,
            "catalog entry title must be 1-64 safe characters",
        )?;
        if let Some(description) = &self.description {
            check_text(
                description,
                catalog_limits::MAX_DESCRIPTION_CHARS,
                "catalog entry description must be 1-160 safe characters",
            )?;
        }
        if !(1..=catalog_limits::MAX_ENTRY_PAGES).contains(&self.pages) {
            return Err(Error::Malformed(
                "catalog entry page count must be between 1 and 8",
            ));
        }
        if !(1..=catalog_limits::MAX_ENTRY_PAGE_BYTES).contains(&self.bytes) {
            return Err(Error::Malformed(
                "catalog entry page bytes must be between 1 and 65536",
            ));
        }
        if let Some(expires_ms) = self.expires_ms {
            if expires_ms <= self.updated_ms {
                return Err(Error::Malformed(
                    "catalog entry expiry must be greater than its update time",
                ));
            }
        }
        Ok(())
    }

    /// Whether the author-asserted expiry has passed at `now_ms`.
    pub fn is_expired(&self, now_ms: u64) -> bool {
        self.expires_ms.is_some_and(|expires| now_ms >= expires)
    }

    /// Whether the entry is neither expired nor older than `max_age_ms`.
    ///
    /// A clock that is behind the author's clock (`updated_ms > now_ms`) is treated as age zero;
    /// author timestamps are untrusted hints and this check is never a security gate.
    pub fn is_fresh(&self, now_ms: u64, max_age_ms: u64) -> bool {
        !self.is_expired(now_ms) && now_ms.saturating_sub(self.updated_ms) <= max_age_ms
    }

    /// Whether this hint is older than a known site-manifest version.
    ///
    /// A stale hint MUST NOT replace newer metadata or be presented as the current version. Equal
    /// versions are not stale; the merge helper treats them as a duplicate/conflict instead.
    pub fn is_stale_against(&self, known_version: u64) -> bool {
        self.version < known_version
    }
}

/// A canonical-CBOR catalog document: format version plus unique site hints.
///
/// Entries are unique by site key and sorted by ascending raw site key in the canonical form.
/// Construct with [`CatalogDocument::new`] or [`CatalogDocument::decode`], not with a struct
/// literal, so the limits and duplicate rule are always applied.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CatalogDocument {
    /// Catalog format major version; must be [`CATALOG_FORMAT_VERSION`].
    pub v: u32,
    /// Site hints, at most [`catalog_limits::MAX_CATALOG_ENTRIES`], unique by site key.
    pub entries: Vec<CatalogEntry>,
}

#[derive(Serialize)]
struct CatalogWireRef<'a> {
    v: u32,
    entries: &'a [CatalogEntry],
}

#[derive(Deserialize)]
struct CatalogWire {
    v: u32,
    entries: Vec<CatalogEntry>,
}

impl CatalogDocument {
    /// Build a v1 catalog from entries, sorting by site key, rejecting duplicates and enforcing
    /// every structural and byte limit.
    pub fn new(entries: Vec<CatalogEntry>) -> Result<Self> {
        let mut document = Self {
            v: CATALOG_FORMAT_VERSION,
            entries,
        };
        document.entries.sort_by_key(|entry| entry.site);
        document.validate()?;
        document.canonical_bytes()?;
        Ok(document)
    }

    /// Validate format version, entry count, unique site keys and every entry's limits.
    pub fn validate(&self) -> Result<()> {
        if self.v != CATALOG_FORMAT_VERSION {
            return Err(Error::UnsupportedVersion(
                u8::try_from(self.v).unwrap_or(u8::MAX),
            ));
        }
        if self.entries.is_empty() {
            return Err(Error::Malformed("catalog document has no entries"));
        }
        if self.entries.len() > catalog_limits::MAX_CATALOG_ENTRIES {
            return Err(Error::Malformed("catalog document has more than 8 entries"));
        }
        let mut sites = HashSet::with_capacity(self.entries.len());
        for entry in &self.entries {
            if !sites.insert(entry.site) {
                return Err(Error::Malformed(
                    "catalog document has a duplicated site key",
                ));
            }
            entry.validate()?;
        }
        Ok(())
    }

    /// Encode as canonical CBOR after validation. Entries are sorted by ascending site key, so the
    /// same logical document always produces the same bytes and content id.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate()?;
        let mut entries = self.entries.clone();
        entries.sort_by_key(|entry| entry.site);
        let bytes = cbor_bytes(&CatalogWireRef {
            v: self.v,
            entries: &entries,
        });
        if bytes.len() > catalog_limits::MAX_CATALOG_BYTES {
            return Err(Error::PayloadTooLarge {
                size: bytes.len(),
                max: catalog_limits::MAX_CATALOG_BYTES,
            });
        }
        Ok(bytes)
    }

    /// Decode a catalog from canonical CBOR with strict size, UTF-8, safety and limit checks.
    ///
    /// Rejects an unknown format version, trailing bytes, an oversized document, duplicate site
    /// keys and out-of-range fields. Unknown map keys are tolerated and dropped on re-encoding;
    /// unsorted entries are normalized into ascending site-key order, so re-encoding canonical
    /// input is byte-identical.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > catalog_limits::MAX_CATALOG_BYTES {
            return Err(Error::PayloadTooLarge {
                size: bytes.len(),
                max: catalog_limits::MAX_CATALOG_BYTES,
            });
        }
        let mut cursor = std::io::Cursor::new(bytes);
        let wire: CatalogWire = ciborium::de::from_reader(&mut cursor)
            .map_err(|error| Error::Codec(error.to_string()))?;
        if cursor.position() != bytes.len() as u64 {
            return Err(Error::Malformed(
                "catalog document has trailing bytes after the CBOR value",
            ));
        }
        if wire.v != CATALOG_FORMAT_VERSION {
            return Err(Error::UnsupportedVersion(
                u8::try_from(wire.v).unwrap_or(u8::MAX),
            ));
        }
        let mut entries = wire.entries;
        entries.sort_by_key(|entry| entry.site);
        let document = Self { v: wire.v, entries };
        document.validate()?;
        Ok(document)
    }

    /// Content address of the canonical bytes (`SHA-256`), used for transport dedupe/diagnostics.
    ///
    /// This is **not** a signature and proves nothing about the entries; the site manifest remains
    /// the only provenance.
    pub fn id(&self) -> Result<BlockId> {
        Ok(block_id(&self.canonical_bytes()?))
    }

    /// Encoded size of the canonical form.
    pub fn size(&self) -> Result<usize> {
        Ok(self.canonical_bytes()?.len())
    }

    /// Document-level dedupe: true when both documents have the same canonical bytes/content id.
    ///
    /// This is the check an announce receiver uses to drop an identical replayed document before
    /// merging. It says nothing about trust; two different documents with the same entries but a
    /// different field order normalize to the same bytes and are duplicates by this rule.
    pub fn same_document(&self, other: &CatalogDocument) -> Result<bool> {
        Ok(self.canonical_bytes()? == other.canonical_bytes()?)
    }

    /// Look up one site hint by key.
    pub fn entry(&self, site: &SiteKey) -> Option<&CatalogEntry> {
        self.entries.iter().find(|entry| entry.site == *site)
    }

    /// Whether every entry is fresh at `now_ms` (not expired and within `max_age_ms`).
    pub fn is_fresh(&self, now_ms: u64, max_age_ms: u64) -> bool {
        !self.entries.is_empty()
            && self
                .entries
                .iter()
                .all(|entry| entry.is_fresh(now_ms, max_age_ms))
    }

    /// The entries that are fresh at `now_ms`, in canonical (ascending site key) order.
    pub fn fresh_entries(&self, now_ms: u64, max_age_ms: u64) -> Vec<&CatalogEntry> {
        self.entries
            .iter()
            .filter(|entry| entry.is_fresh(now_ms, max_age_ms))
            .collect()
    }

    /// Merge an incoming document into this one and return the merged document plus a report.
    ///
    /// The merge is pure and deterministic. It never mutates `self` and never downgrades a tracked
    /// site:
    ///
    /// * an expired incoming entry is skipped and counted in [`MergeReport::expired`];
    /// * an incoming version lower than the tracked version is stale, skipped and counted in
    ///   [`MergeReport::stale`];
    /// * an equal version with identical metadata is a duplicate (`unchanged`); an equal version
    ///   with different metadata is a hint conflict (`conflicts`) and the tracked entry wins —
    ///   only a strictly greater version may rewrite a site's catalog metadata;
    /// * a strictly greater version replaces the tracked entry (`updated`);
    /// * a new site is added while the merged document stays within
    ///   [`catalog_limits::MAX_CATALOG_ENTRIES`]; otherwise the whole merge fails atomically.
    ///
    /// Catalog documents have no monotonic sequence number, so the merge deliberately keys
    /// downgrade protection on the per-site `version` rather than on document arrival order. A
    /// replayed old document therefore adds nothing: its entries are stale, duplicates or
    /// conflicts.
    pub fn merge(&self, incoming: &CatalogDocument, now_ms: u64) -> Result<(Self, MergeReport)> {
        self.validate()?;
        incoming.validate()?;
        let mut merged: BTreeMap<SiteKey, CatalogEntry> = self
            .entries
            .iter()
            .cloned()
            .map(|entry| (entry.site, entry))
            .collect();
        let mut report = MergeReport::default();
        for entry in &incoming.entries {
            if entry.is_expired(now_ms) {
                report.expired += 1;
                continue;
            }
            match merged.get(&entry.site) {
                Some(tracked) if entry.version < tracked.version => {
                    report.stale += 1;
                }
                Some(tracked) if entry.version == tracked.version => {
                    if tracked == entry {
                        report.unchanged += 1;
                    } else {
                        report.conflicts += 1;
                    }
                }
                Some(_) => {
                    merged.insert(entry.site, entry.clone());
                    report.updated += 1;
                }
                None if merged.len() < catalog_limits::MAX_CATALOG_ENTRIES => {
                    merged.insert(entry.site, entry.clone());
                    report.added += 1;
                }
                None => {
                    return Err(Error::Malformed("merged catalog would exceed 8 entries"));
                }
            }
        }
        let document = Self::new(merged.into_values().collect())?;
        Ok((document, report))
    }
}

/// What one [`CatalogDocument::merge`] changed, by category.
///
/// The report is diagnostic only; the merged document is the result. Every incoming entry is
/// counted exactly once, so `added + updated + unchanged + stale + conflicts + expired` equals the
/// incoming entry count.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MergeReport {
    /// New site keys added to the merged document.
    pub added: usize,
    /// Tracked entries replaced by a strictly newer version.
    pub updated: usize,
    /// Incoming entries identical to the tracked entry (same version and metadata).
    pub unchanged: usize,
    /// Incoming entries older than the tracked entry; rejected (never a downgrade).
    pub stale: usize,
    /// Same version but different metadata; the tracked entry was kept.
    pub conflicts: usize,
    /// Incoming entries already expired at the merge time; not merged.
    pub expired: usize,
}

/// A pure, time-injected token-bucket limiter for catalog announces, keyed by site key.
///
/// Chosen defaults: a burst of [`catalog_limits::ANNOUNCE_BURST`] announcements, refilling one
/// token per [`catalog_limits::ANNOUNCE_INTERVAL_MS`] (5 minutes), tracking at most
/// [`catalog_limits::MAX_TRACKED_ANNOUNCE_SITES`] sites. Callers pass `now_ms`; the limiter never
/// reads a clock and is fully deterministic. It is a courtesy/abuse dampener, not an
/// authorization or anti-spam guarantee (pages-catalog.md §6 and §10).
pub struct AnnounceLimiter {
    interval_ms: u64,
    burst: u32,
    max_sites: usize,
    buckets: BTreeMap<SiteKey, AnnounceBucket>,
}

#[derive(Clone, Copy, Debug)]
struct AnnounceBucket {
    tokens: u32,
    last_refill_ms: u64,
    last_seen_ms: u64,
}

impl AnnounceLimiter {
    /// Create a limiter with explicit interval, burst and tracked-site cap.
    ///
    /// Rejects zero values: a zero interval would be an unlimited allow, and zero capacity would
    /// silently drop every announce.
    pub fn new(interval_ms: u64, burst: u32, max_sites: usize) -> Result<Self> {
        if interval_ms == 0 || burst == 0 || max_sites == 0 {
            return Err(Error::Config(
                "catalog announce limiter needs a non-zero interval, burst and site cap",
            ));
        }
        Ok(Self {
            interval_ms,
            burst,
            max_sites,
            buckets: BTreeMap::new(),
        })
    }

    /// Create a limiter with the chosen v0.9 defaults.
    pub fn with_defaults() -> Self {
        Self {
            interval_ms: catalog_limits::ANNOUNCE_INTERVAL_MS,
            burst: catalog_limits::ANNOUNCE_BURST,
            max_sites: catalog_limits::MAX_TRACKED_ANNOUNCE_SITES,
            buckets: BTreeMap::new(),
        }
    }

    /// Refill interval in milliseconds.
    pub fn interval_ms(&self) -> u64 {
        self.interval_ms
    }

    /// Burst capacity.
    pub fn burst(&self) -> u32 {
        self.burst
    }

    /// Maximum tracked site keys.
    pub fn max_sites(&self) -> usize {
        self.max_sites
    }

    /// Number of tracked site keys.
    pub fn tracked_sites(&self) -> usize {
        self.buckets.len()
    }

    /// Tokens available to `site` at `now_ms`, without recording an announce.
    pub fn tokens(&self, site: &SiteKey, now_ms: u64) -> u32 {
        match self.buckets.get(site) {
            None => self.burst,
            Some(bucket) => {
                let refills = now_ms.saturating_sub(bucket.last_refill_ms) / self.interval_ms;
                let refills = u32::try_from(refills).unwrap_or(u32::MAX);
                bucket.tokens.saturating_add(refills).min(self.burst)
            }
        }
    }

    /// Record one announce attempt for `site` at `now_ms`; return `true` when it is allowed.
    ///
    /// A denied attempt does not consume a token. Time going backwards is treated as zero elapsed
    /// time (it never mints tokens); recency for the bounded table stays monotonic.
    pub fn allow(&mut self, site: &SiteKey, now_ms: u64) -> bool {
        let Some(bucket) = self.buckets.get_mut(site) else {
            if self.buckets.len() >= self.max_sites {
                self.evict_least_recent();
            }
            self.buckets.insert(
                *site,
                AnnounceBucket {
                    tokens: self.burst - 1,
                    last_refill_ms: now_ms,
                    last_seen_ms: now_ms,
                },
            );
            return true;
        };

        if now_ms >= bucket.last_refill_ms {
            let elapsed = now_ms - bucket.last_refill_ms;
            if elapsed >= self.interval_ms {
                let refills = u32::try_from(elapsed / self.interval_ms).unwrap_or(u32::MAX);
                bucket.tokens = bucket.tokens.saturating_add(refills).min(self.burst);
                bucket.last_refill_ms = now_ms - (elapsed % self.interval_ms);
            }
        }
        bucket.last_seen_ms = bucket.last_seen_ms.max(now_ms);
        if bucket.tokens == 0 {
            return false;
        }
        bucket.tokens -= 1;
        true
    }

    fn evict_least_recent(&mut self) {
        let oldest = self
            .buckets
            .iter()
            .min_by_key(|(site, bucket)| (bucket.last_seen_ms, **site))
            .map(|(site, _)| *site);
        if let Some(site) = oldest {
            self.buckets.remove(&site);
        }
    }
}

impl fmt::Debug for AnnounceLimiter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnnounceLimiter")
            .field("interval_ms", &self.interval_ms)
            .field("burst", &self.burst)
            .field("max_sites", &self.max_sites)
            .field("tracked_sites", &self.buckets.len())
            .finish()
    }
}

/// Check one catalog text field: non-empty, bounded and free of the control/bidi characters
/// forbidden by pages.md §4.3 (the same set page text uses).
fn check_text(text: &str, max_chars: usize, message: &'static str) -> Result<()> {
    if text.is_empty() || text.chars().count() > max_chars {
        return Err(Error::Malformed(message));
    }
    for character in text.chars() {
        let forbidden = matches!(
            character as u32,
            0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F // C0 minus \t (0x09) and \n (0x0A)
                | 0x7F // DEL (Unicode Cc)
                | 0x80..=0x9F // C1
                | 0x061C | 0x200E | 0x200F // ALM, LRM, RLM
                | 0x202A..=0x202E // LRE, RLE, PDF, LRO, RLO
                | 0x2066..=0x2069 // LRI, RLI, FSI, PDI
        );
        if forbidden {
            return Err(Error::Malformed(
                "catalog text contains a control or bidi character",
            ));
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn site(byte: u8) -> SiteKey {
        SiteKey::from_bytes([byte; 32])
    }

    fn entry(byte: u8, version: u64) -> CatalogEntry {
        CatalogEntry {
            site: site(byte),
            version,
            title: format!("Site {byte}"),
            pages: 1,
            bytes: 100,
            updated_ms: 1_000,
            expires_ms: None,
            channel: None,
            description: None,
        }
    }

    #[test]
    fn round_trip_and_sorted_entries() {
        let document = CatalogDocument::new(vec![entry(3, 1), entry(1, 2)]).unwrap();
        let bytes = document.canonical_bytes().unwrap();
        assert_eq!(CatalogDocument::decode(&bytes).unwrap(), document);
        let decoded = CatalogDocument::decode(&bytes).unwrap();
        assert_eq!(
            decoded.entries.iter().map(|e| e.site).collect::<Vec<_>>(),
            vec![site(1), site(3)]
        );
        assert_eq!(document.id().unwrap(), block_id(&bytes));
    }

    #[test]
    fn rejects_empty_and_duplicate_documents() {
        assert!(CatalogDocument::new(Vec::new()).is_err());
        assert!(CatalogDocument::new(vec![entry(1, 1), entry(1, 2)]).is_err());
    }

    #[test]
    fn limiter_burst_refill_and_backwards_time() {
        let mut limiter = AnnounceLimiter::new(1_000, 2, 4).unwrap();
        let site = site(7);
        assert!(limiter.allow(&site, 0));
        assert!(limiter.allow(&site, 0));
        assert!(!limiter.allow(&site, 0));
        assert!(!limiter.allow(&site, 999));
        assert!(limiter.allow(&site, 1_000));
        assert!(!limiter.allow(&site, 1_000));
        assert!(limiter.allow(&site, 2_000));
        // A clock that jumps backwards must not mint tokens or panic.
        assert!(!limiter.allow(&site, 1_500));
        assert_eq!(limiter.tokens(&site, 1_500), 0);
    }

    #[test]
    fn limiter_caps_tracked_sites() {
        let mut limiter = AnnounceLimiter::new(1_000, 1, 1).unwrap();
        assert!(limiter.allow(&site(1), 0));
        assert!(limiter.allow(&site(2), 1));
        assert_eq!(limiter.tracked_sites(), 1);
        assert_eq!(limiter.tokens(&site(1), 2), 1, "evicted site starts fresh");
    }
}
