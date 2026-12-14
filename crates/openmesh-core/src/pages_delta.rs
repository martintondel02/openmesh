//! OMPage block-level deltas (v0.9): a signed target manifest plus only the blocks that changed.
//!
//! The normative contract is [`docs/design/pages-deltas.md`](../../docs/design/pages-deltas.md)
//! (v0.9) and ADR-0013. This module is IO-free, deterministic and independent of the radio layer,
//! exactly like [`crate::pages`]: a delta is an ordinary attachment payload distinguished by
//! [`MIME_PAGE_DELTA_CBOR`]. It adds no OMP/1 frame, no new resource kind, no resource-manifest field
//! and no new signature domain.
//!
//! # Model
//!
//! A delta updates a **cached site version** to a **newer signed version** without re-sending
//! unchanged page blocks:
//!
//! ```text
//! cached v7:  body(v7) + blocks {A, B, C, D, E}
//! delta 7→8:  from=v7 body hash, target signed envelope(v8), blocks {B'}   (only the changed page)
//! cached v8:  body(v8) + blocks {A, B', C, D, E}
//! ```
//!
//! The signed object is still the v1 site manifest ([`crate::pages::ManifestBody`], domain
//! [`crate::pages::MANIFEST_SIGNING_DOMAIN`]). A delta has **no signature of its own**: its
//! authority is the embedded signed target manifest, and every carried block is verified against
//! that manifest. A receiver therefore reuses the v0.8 verification path unchanged and a delta can
//! never make an unsigned or older version acceptable.
//!
//! [`VersionManifest`] is the derived, block-level view of the update (unchanged, carried and stale
//! blocks); it is not a second wire object. [`PageDelta`] is the transport object.
//!
//! # Encoding
//!
//! Canonical CBOR ([`PageDelta::canonical_bytes`]): definite lengths, schema field order,
//! integers only, no floats and no tags, and carried blocks sorted by ascending block id. The
//! target manifest is embedded as its exact canonical envelope bytes, so the v0.8 rule "verifiers
//! hash the received body, they do not re-encode it" is preserved.
//!
//! Golden fixtures live under `content/pages/fixtures/delta-site/` and are replayed by
//! `crates/openmesh-core/tests/pages_delta_fixtures.rs`; they are page fixtures, not OMP/1
//! protocol vectors.

use std::collections::{BTreeSet, HashSet};

use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::pages::{
    BlockId, ManifestBody, ManifestEnvelope, ManifestVersionState, PageEntry, PagePath, SiteKey,
    VerifiedManifest, block_id, limits, verify_block, verify_manifest,
};
use crate::services::{cbor_bytes, cbor_from_bytes};

/// Delta envelope format major version implemented by this module.
pub const DELTA_FORMAT_VERSION: u32 = 1;

/// MIME type of a canonical-CBOR page delta (pages-deltas.md §8).
///
/// It starts with `application/openmesh-page`, so a bridge's existing page-MIME routing
/// ([`crate::pages::is_page_mime`]) already claims it; the bridge MUST handle it as a delta
/// envelope *before* the page-block branch, because it is not a single content-addressed block.
/// The string is 37 bytes, below the firmware's 48-byte MIME buffer.
pub const MIME_PAGE_DELTA_CBOR: &str = "application/openmesh-page-delta+cbor";

/// Lower bound of the contract's "typical update" payload band (ROADMAP §4.3, 100–800 B).
///
/// This measures the **carried block bytes** of an update, not the whole delta envelope: every
/// delta also carries the mandatory signed target manifest. See pages-deltas.md §9.3 for the
/// computed fixture numbers and §9.4 for the restatement of this band.
pub const TYPICAL_DELTA_PAYLOAD_MIN_BYTES: usize = 100;

/// Upper bound of the contract's "typical update" payload band (ROADMAP §4.3, 100–800 B).
pub const TYPICAL_DELTA_PAYLOAD_MAX_BYTES: usize = 800;

/// Normative bounds for a page delta (pages-deltas.md §9).
pub mod delta_limits {
    use crate::pages::limits;

    /// Hard maximum size of one encoded delta envelope, including the embedded signed manifest.
    ///
    /// Chosen (not measured) as twice [`limits::MAX_MANIFEST_ENVELOPE_BYTES`]: a delta may never
    /// cost more than two full manifests in metadata. It is also below one third of the
    /// `MEDIUM_FAST` attachment cap; a packer MUST still apply the target profile's
    /// `util::max_attachment_bytes` cap (pages.md §6.2).
    pub const MAX_DELTA_BYTES: usize = 2 * limits::MAX_MANIFEST_ENVELOPE_BYTES;

    /// Maximum carried blocks in one delta (v1: at most one per page).
    ///
    /// Matches [`limits::MAX_PAGES_PER_SITE`]; asset/image blocks are not carried by a v0.9
    /// page delta (image tiers are a separate v0.9 flow).
    pub const MAX_DELTA_BLOCKS: usize = limits::MAX_PAGES_PER_SITE;
}

/// One carried block: exact bytes plus the content address and size they must hash to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeltaBlock {
    /// Content address the bytes must hash to (`SHA-256(bytes)`).
    pub block: BlockId,
    /// Byte length of `bytes`; must equal the target manifest entry's size.
    pub size: u32,
    /// Exact transported block bytes.
    pub bytes: Vec<u8>,
}

impl DeltaBlock {
    /// Build a carried block from its exact bytes, computing the block id and size.
    pub fn new(bytes: Vec<u8>) -> Result<Self> {
        let size = u32::try_from(bytes.len())
            .map_err(|_| Error::Malformed("carried block is too large for a page delta"))?;
        Ok(Self {
            block: block_id(&bytes),
            size,
            bytes,
        })
    }
}

/// The derived block-level view of one target version relative to a base version.
///
/// This is **not** a wire object and **not** a second signed manifest: it is computed from the
/// cached base [`ManifestBody`] and the verified target one, and it tells a receiver exactly which
/// blocks are reused from cache, which ones a delta must carry, and which old blocks become stale.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VersionManifest {
    /// Manifest version of the cached base.
    pub base_version: u64,
    /// `SHA-256` of the base body bytes (the verified hash when produced by [`PageDelta::apply`]).
    pub base_body_hash: BlockId,
    /// Manifest version of the target.
    pub version: u64,
    /// `SHA-256` of the target body bytes (the verified hash when produced by [`PageDelta::apply`]).
    pub body_hash: BlockId,
    /// Page entries identical in base and target (path, title, block and size), in target order.
    ///
    /// Their blocks are reused from the cache; a delta MUST NOT re-send them.
    pub unchanged: Vec<PageEntry>,
    /// Existing page paths whose entry changed, in target order.
    ///
    /// Their block is carried by the delta unless the new block was already referenced elsewhere
    /// in the base version (see [`Self::carried_blocks`]).
    pub updated: Vec<PageEntry>,
    /// Page paths present only in the target, in target order.
    pub added: Vec<PageEntry>,
    /// Page paths present only in the base, in base order.
    pub removed: Vec<PagePath>,
    /// Every block referenced by the target manifest (pages and assets), sorted ascending.
    pub blocks: Vec<BlockId>,
    /// Target blocks not referenced by the base manifest, sorted ascending.
    ///
    /// This is exactly the set a delta must carry; a v0.9 page delta may not carry asset-only
    /// blocks.
    pub carried_blocks: Vec<BlockId>,
    /// Target blocks also referenced by the base manifest, sorted ascending (served from cache).
    pub reused_blocks: Vec<BlockId>,
    /// Base blocks no longer referenced by the target, sorted ascending.
    ///
    /// They become evictable once the manifest swap commits; the bridge applies its grace period
    /// and cross-site dedup rules (pages.md §8.2).
    pub stale_blocks: Vec<BlockId>,
}

impl VersionManifest {
    /// Compute the block-level difference between a cached base and a target manifest.
    ///
    /// Both bodies must belong to the same site key; [`PageDelta::apply`] enforces that, and
    /// [`PageDelta::from_manifests`] refuses a cross-site pair.
    pub fn diff(base: &ManifestBody, target: &ManifestBody) -> Self {
        let mut unchanged = Vec::new();
        let mut updated = Vec::new();
        let mut added = Vec::new();
        for entry in &target.pages {
            match base
                .pages
                .iter()
                .find(|base_entry| base_entry.path == entry.path)
            {
                Some(base_entry) if base_entry == entry => unchanged.push(entry.clone()),
                Some(_) => updated.push(entry.clone()),
                None => added.push(entry.clone()),
            }
        }
        let removed: Vec<PagePath> = base
            .pages
            .iter()
            .filter(|base_entry| {
                !target
                    .pages
                    .iter()
                    .any(|entry| entry.path == base_entry.path)
            })
            .map(|entry| entry.path.clone())
            .collect();

        let base_blocks = block_set(base);
        let target_blocks = block_set(target);
        let carried_blocks: Vec<BlockId> =
            target_blocks.difference(&base_blocks).copied().collect();
        let reused_blocks: Vec<BlockId> =
            target_blocks.intersection(&base_blocks).copied().collect();
        let stale_blocks: Vec<BlockId> = base_blocks.difference(&target_blocks).copied().collect();

        Self {
            base_version: base.version,
            base_body_hash: block_id(&base.canonical_bytes()),
            version: target.version,
            body_hash: block_id(&target.canonical_bytes()),
            unchanged,
            updated,
            added,
            removed,
            blocks: target_blocks.into_iter().collect(),
            carried_blocks,
            reused_blocks,
            stale_blocks,
        }
    }

    /// True when the update changes no page entry and no block.
    pub fn is_empty(&self) -> bool {
        self.updated.is_empty()
            && self.added.is_empty()
            && self.removed.is_empty()
            && self.carried_blocks.is_empty()
            && self.stale_blocks.is_empty()
    }
}

/// A block-level page delta from one cached manifest version to a newer signed version.
///
/// Wire shape (canonical CBOR, pages-deltas.md §4):
///
/// ```cddl
/// page-delta = {
///   v: 1,
///   from_version: uint,
///   from_body_hash: bstr .size 32,
///   manifest: bstr,                 ; exact target ManifestEnvelope bytes
///   blocks: [* delta-block],        ; sorted by block id
/// }
/// delta-block = { block: bstr .size 32, size: uint, bytes: bstr }
/// ```
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageDelta {
    /// Delta format version; must be [`DELTA_FORMAT_VERSION`].
    pub v: u32,
    /// Manifest version of the base the author built against.
    pub from_version: u64,
    /// `SHA-256` of the exact base body bytes the author built against.
    pub from_body_hash: BlockId,
    /// Exact canonical [`ManifestEnvelope`] bytes of the signed target version.
    pub manifest: Vec<u8>,
    /// Carried blocks, sorted by ascending block id; exactly the target's new page blocks.
    pub blocks: Vec<DeltaBlock>,
}

impl PageDelta {
    /// Build a delta from a verified base and a verified newer target.
    ///
    /// `blocks` must be exactly the target blocks that the base does not already reference; the
    /// author obtains them from `pages pack --delta-from`/the page store. Each block is verified
    /// against the target manifest here, so a packer cannot emit a delta that a receiver must
    /// reject.
    pub fn from_manifests(
        base: &VerifiedManifest,
        target: &VerifiedManifest,
        blocks: Vec<DeltaBlock>,
    ) -> Result<Self> {
        if target.body.site != base.body.site {
            return Err(Error::Malformed(
                "delta base and target manifests belong to different site keys",
            ));
        }
        if target.body.version <= base.body.version {
            return Err(Error::Malformed(
                "delta target version must be newer than the base version",
            ));
        }
        let diff = VersionManifest::diff(&base.body, &target.body);
        let page_blocks = page_block_set(&target.body);
        if diff
            .carried_blocks
            .iter()
            .any(|block| !page_blocks.contains(block))
        {
            return Err(Error::Unimplemented(
                "page deltas do not carry asset/image blocks",
            ));
        }

        let mut blocks = blocks;
        blocks.sort_by_key(|block| block.block);
        let actual: Vec<BlockId> = blocks.iter().map(|block| block.block).collect();
        if actual != diff.carried_blocks {
            return Err(Error::Malformed(
                "delta carried blocks do not match the blocks the target manifest adds",
            ));
        }
        for block in &blocks {
            check_carried_block(block, &target.body)?;
        }

        let delta = Self {
            v: DELTA_FORMAT_VERSION,
            from_version: base.body.version,
            from_body_hash: base.body_hash,
            manifest: target_envelope_bytes(target),
            blocks,
        };
        delta.validate_encoding()?;
        Ok(delta)
    }

    /// Encode the delta as canonical CBOR.
    ///
    /// Deterministic: the same delta always produces the same bytes and [`Self::id`]. Carried
    /// blocks are sorted by block id before encoding and duplicates are rejected.
    pub fn canonical_bytes(&self) -> Result<Vec<u8>> {
        self.validate_encoding()?;
        let mut blocks: Vec<&DeltaBlock> = self.blocks.iter().collect();
        blocks.sort_by_key(|block| block.block);
        let wire = DeltaWire {
            v: self.v,
            from_version: self.from_version,
            from_body_hash: self.from_body_hash,
            manifest: self.manifest.clone(),
            blocks: blocks
                .into_iter()
                .map(|block| DeltaBlockWire {
                    block: block.block,
                    size: block.size,
                    bytes: block.bytes.clone(),
                })
                .collect(),
        };
        let bytes = cbor_bytes(&wire);
        if bytes.len() > delta_limits::MAX_DELTA_BYTES {
            return Err(Error::PayloadTooLarge {
                size: bytes.len(),
                max: delta_limits::MAX_DELTA_BYTES,
            });
        }
        Ok(bytes)
    }

    /// Decode a delta from CBOR, rejecting an unknown format version, duplicates, mismatched
    /// sizes and an oversized envelope.
    ///
    /// Unknown keys are tolerated, as everywhere in OMPage v1 (pages.md §4.4). Carried blocks are
    /// normalized into ascending block-id order; re-encoding canonical input is byte-identical.
    pub fn decode(bytes: &[u8]) -> Result<Self> {
        if bytes.len() > delta_limits::MAX_DELTA_BYTES {
            return Err(Error::PayloadTooLarge {
                size: bytes.len(),
                max: delta_limits::MAX_DELTA_BYTES,
            });
        }
        let wire: DeltaWire = cbor_from_bytes(bytes)?;
        if wire.v != DELTA_FORMAT_VERSION {
            return Err(Error::UnsupportedVersion(
                u8::try_from(wire.v).unwrap_or(u8::MAX),
            ));
        }
        if wire.manifest.len() > limits::MAX_MANIFEST_ENVELOPE_BYTES {
            return Err(Error::PayloadTooLarge {
                size: wire.manifest.len(),
                max: limits::MAX_MANIFEST_ENVELOPE_BYTES,
            });
        }
        // Structural check only; the signature is verified by `verify`/`apply` against the site.
        ManifestEnvelope::from_bytes(&wire.manifest)?;
        let mut blocks: Vec<DeltaBlock> = wire
            .blocks
            .into_iter()
            .map(|block| DeltaBlock {
                block: block.block,
                size: block.size,
                bytes: block.bytes,
            })
            .collect();
        blocks.sort_by_key(|block| block.block);
        let delta = Self {
            v: wire.v,
            from_version: wire.from_version,
            from_body_hash: wire.from_body_hash,
            manifest: wire.manifest,
            blocks,
        };
        delta.validate_encoding()?;
        Ok(delta)
    }

    /// Content address of the canonical delta bytes (transport dedup/diagnostics, not signed).
    pub fn id(&self) -> Result<BlockId> {
        Ok(block_id(&self.canonical_bytes()?))
    }

    /// Encoded byte length of the delta.
    pub fn size(&self) -> Result<usize> {
        Ok(self.canonical_bytes()?.len())
    }

    /// Verify the embedded target manifest against the site key from the address and check every
    /// carried block against it.
    ///
    /// Does not compare against a cached version; use [`Self::apply`] for that.
    pub fn verify(&self, site: &SiteKey) -> Result<VerifiedManifest> {
        let target = verify_manifest(&self.manifest, site)?;
        self.validate_carried(&target.body)?;
        Ok(target)
    }

    /// Apply this delta to a cached site version and return the verified target manifest plus the
    /// block-level result.
    ///
    /// `base` is the cached, already-verified manifest; `cached_blocks` lists the block ids the
    /// cache still has. The call is atomic: it either returns a complete target block set or an
    /// error, and it never returns a version older than the cache.
    ///
    /// Rejected conditions (pages-deltas.md §6):
    ///
    /// * `from_version`/`from_body_hash` do not match the cached version,
    /// * the target version is a rollback, a replay/no-op or same-version equivocation,
    /// * the target manifest signature, site key or structure is invalid,
    /// * a carried block is missing, duplicated, mis-sized, unreferenced, asset-only or tampered,
    /// * the delta omits a new block or adds a block the target manifest does not need,
    /// * the cache is missing a reused block the target manifest references.
    pub fn apply(
        &self,
        site: &SiteKey,
        base: &VerifiedManifest,
        cached_blocks: &[BlockId],
    ) -> Result<AppliedDelta> {
        let target = verify_manifest(&self.manifest, site)?;

        // 1. The base is the cached manifest of *this* site, and the delta must have been built
        //    against exactly that copy (pages-deltas.md §6.1).
        if base.body.site != *site {
            return Err(Error::Malformed(
                "cached manifest belongs to a different site key",
            ));
        }
        if self.from_version != base.body.version {
            return Err(Error::Malformed(
                "delta base version does not match the cached site version",
            ));
        }
        if self.from_body_hash != base.body_hash {
            return Err(Error::Malformed(
                "delta base manifest hash does not match the cached site manifest",
            ));
        }

        // 2. Normal v0.8 version rules against the cache (pages.md §5.4).
        match target.version_state(Some(&base.cache_record())) {
            ManifestVersionState::Newer => {}
            ManifestVersionState::Rollback => {
                return Err(Error::Malformed(
                    "delta target version is older than the cached site (rollback refused)",
                ));
            }
            ManifestVersionState::Equivocation => {
                return Err(Error::Malformed(
                    "delta target equivocates the cached version; refusing to overwrite",
                ));
            }
            ManifestVersionState::SameVersion => {
                return Err(Error::Malformed(
                    "delta target version is not newer than the cached site (replay refused)",
                ));
            }
            ManifestVersionState::FirstContact => {
                return Err(Error::Malformed(
                    "delta cannot be applied without a cached base manifest",
                ));
            }
        }

        // 3. Block-level classification and exact carried-set check. The authoritative body
        //    hashes come from the verified manifests, not from a re-encoding.
        let mut version = VersionManifest::diff(&base.body, &target.body);
        version.base_body_hash = base.body_hash;
        version.body_hash = target.body_hash;
        let page_blocks = page_block_set(&target.body);
        if version
            .carried_blocks
            .iter()
            .any(|block| !page_blocks.contains(block))
        {
            return Err(Error::Unimplemented(
                "page deltas do not carry asset/image blocks",
            ));
        }
        self.validate_carried(&target.body)?;

        let actual: BTreeSet<BlockId> = self.blocks.iter().map(|block| block.block).collect();
        let expected: BTreeSet<BlockId> = version.carried_blocks.iter().copied().collect();
        if actual != expected {
            if !expected.is_subset(&actual) {
                return Err(Error::Malformed(
                    "delta is missing a block the target manifest needs",
                ));
            }
            return Err(Error::Malformed(
                "delta carries a block the target manifest does not need",
            ));
        }

        // 4. The cached site must already have every block the delta does not carry.
        let cached: HashSet<BlockId> = cached_blocks.iter().copied().collect();
        for block in &version.reused_blocks {
            if !cached.contains(block) {
                return Err(Error::Malformed(
                    "cached site is missing a block the target manifest references",
                ));
            }
        }

        Ok(AppliedDelta {
            manifest: target,
            version,
        })
    }

    /// Structural validation of the encoded form. Does not need a site key.
    fn validate_encoding(&self) -> Result<()> {
        if self.v != DELTA_FORMAT_VERSION {
            return Err(Error::UnsupportedVersion(
                u8::try_from(self.v).unwrap_or(u8::MAX),
            ));
        }
        if self.manifest.is_empty() {
            return Err(Error::Malformed("delta has an empty target manifest"));
        }
        if self.manifest.len() > limits::MAX_MANIFEST_ENVELOPE_BYTES {
            return Err(Error::PayloadTooLarge {
                size: self.manifest.len(),
                max: limits::MAX_MANIFEST_ENVELOPE_BYTES,
            });
        }
        if self.blocks.len() > delta_limits::MAX_DELTA_BLOCKS {
            return Err(Error::Malformed(
                "delta carries more than 8 blocks (one per page)",
            ));
        }
        let mut seen = HashSet::with_capacity(self.blocks.len());
        for block in &self.blocks {
            if !seen.insert(block.block) {
                return Err(Error::Malformed("delta carries a duplicated block id"));
            }
            if block.size as usize != block.bytes.len() {
                return Err(Error::Malformed(
                    "delta block size does not match its byte length",
                ));
            }
            verify_block(&block.bytes, &block.block)?;
        }
        Ok(())
    }

    /// Check each carried block against the target manifest and its content address.
    fn validate_carried(&self, target: &ManifestBody) -> Result<()> {
        self.validate_encoding()?;
        if target.version < self.from_version {
            return Err(Error::Malformed(
                "delta target version is older than its base version",
            ));
        }
        for block in &self.blocks {
            check_carried_block(block, target)?;
        }
        Ok(())
    }
}

/// Result of applying a [`PageDelta`] to a cached site version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppliedDelta {
    /// The verified signed target manifest.
    pub manifest: VerifiedManifest,
    /// The block-level update: unchanged/updated/added/removed pages and block sets.
    pub version: VersionManifest,
}

impl AppliedDelta {
    /// Every block the target manifest references, sorted ascending.
    pub fn blocks(&self) -> &[BlockId] {
        &self.version.blocks
    }

    /// Blocks carried by the delta (the target's new page blocks).
    pub fn carried_blocks(&self) -> &[BlockId] {
        &self.version.carried_blocks
    }

    /// Blocks reused from the cache because the base version already referenced them.
    pub fn reused_blocks(&self) -> &[BlockId] {
        &self.version.reused_blocks
    }

    /// Old blocks that are unreferenced by the target and become evictable after the swap.
    pub fn stale_blocks(&self) -> &[BlockId] {
        &self.version.stale_blocks
    }
}

/// Check one carried block against the target manifest: it must be a page block with the claimed
/// size and its bytes must hash to its block id.
fn check_carried_block(block: &DeltaBlock, target: &ManifestBody) -> Result<()> {
    let entry = target
        .pages
        .iter()
        .find(|entry| entry.block == block.block)
        .ok_or(Error::Malformed(
            "delta carries a block that is not a page block of the target manifest",
        ))?;
    if entry.size != block.size {
        return Err(Error::Malformed(
            "delta block size does not match the target manifest entry",
        ));
    }
    if block.bytes.len() != block.size as usize {
        return Err(Error::Malformed(
            "delta block size does not match its byte length",
        ));
    }
    verify_block(&block.bytes, &block.block)
}

/// Every page and asset block referenced by a manifest.
fn block_set(body: &ManifestBody) -> BTreeSet<BlockId> {
    body.pages
        .iter()
        .map(|entry| entry.block)
        .chain(body.assets.iter().map(|asset| asset.block))
        .collect()
}

/// Page-document blocks referenced by a manifest (asset entries excluded).
fn page_block_set(body: &ManifestBody) -> BTreeSet<BlockId> {
    body.pages.iter().map(|entry| entry.block).collect()
}

/// Exact canonical envelope bytes for a verified manifest.
fn target_envelope_bytes(manifest: &VerifiedManifest) -> Vec<u8> {
    ManifestEnvelope {
        body: manifest.body_bytes.clone(),
        sig: manifest.signature,
    }
    .to_bytes()
}

/// The CBOR shape of [`PageDelta`].
#[derive(Serialize, Deserialize)]
struct DeltaWire {
    v: u32,
    from_version: u64,
    from_body_hash: BlockId,
    #[serde(with = "serde_bytes_vec")]
    manifest: Vec<u8>,
    blocks: Vec<DeltaBlockWire>,
}

/// The CBOR shape of [`DeltaBlock`].
#[derive(Serialize, Deserialize)]
struct DeltaBlockWire {
    block: BlockId,
    size: u32,
    #[serde(with = "serde_bytes_vec")]
    bytes: Vec<u8>,
}

/// CBOR byte-string serde for the embedded envelope and block bytes.
mod serde_bytes_vec {
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        struct BytesVisitor;
        impl<'de> serde::de::Visitor<'de> for BytesVisitor {
            type Value = Vec<u8>;

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a CBOR byte string")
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crypto::Identity;
    use crate::pages::{Page, PageEntry, block_id};

    fn identity() -> Identity {
        Identity::from_seed(&[0x54; 32])
    }

    fn page_bytes(text: &str) -> Vec<u8> {
        Page::new(vec![crate::pages::Block::Paragraph {
            text: text.to_string(),
        }])
        .to_cbor()
        .unwrap()
    }

    fn manifest(
        identity: &Identity,
        version: u64,
        pages: &[(&str, &str, Vec<u8>)],
    ) -> VerifiedManifest {
        manifest_at(identity, version, 1_767_225_600_000, pages)
    }

    fn manifest_at(
        identity: &Identity,
        version: u64,
        updated_ms: u64,
        pages: &[(&str, &str, Vec<u8>)],
    ) -> VerifiedManifest {
        let entries: Vec<PageEntry> = pages
            .iter()
            .map(|(path, title, bytes)| PageEntry {
                path: PagePath::parse(path).unwrap(),
                title: (*title).to_string(),
                block: block_id(bytes),
                size: bytes.len() as u32,
            })
            .collect();
        let body = ManifestBody::new(
            SiteKey::from_identity(identity),
            version,
            updated_ms,
            PagePath::parse("index").unwrap(),
            entries,
        );
        let envelope = body.sign(identity).unwrap().to_bytes();
        verify_manifest(&envelope, &SiteKey::from_identity(identity)).unwrap()
    }

    #[test]
    fn diff_classifies_unchanged_carried_and_stale_blocks() {
        let identity = identity();
        let unchanged = page_bytes("unchanged");
        let old = page_bytes("old text");
        let new = page_bytes("new text");
        let base = manifest(
            &identity,
            1,
            &[
                ("index", "Index", unchanged.clone()),
                ("about", "About", old.clone()),
            ],
        );
        let target = manifest(
            &identity,
            2,
            &[
                ("index", "Index", unchanged.clone()),
                ("about", "About", new.clone()),
            ],
        );
        let diff = VersionManifest::diff(&base.body, &target.body);
        assert_eq!(diff.unchanged.len(), 1);
        assert_eq!(diff.updated.len(), 1);
        assert_eq!(diff.removed.len(), 0);
        assert_eq!(diff.carried_blocks, vec![block_id(&new)]);
        assert_eq!(diff.reused_blocks, vec![block_id(&unchanged)]);
        assert_eq!(diff.stale_blocks, vec![block_id(&old)]);
        assert!(!diff.is_empty());
    }

    #[test]
    fn delta_roundtrip_is_deterministic_and_carries_only_changed_blocks() {
        let identity = identity();
        let a = page_bytes("a");
        let b = page_bytes("b");
        let b2 = page_bytes("b changed");
        let base = manifest(
            &identity,
            7,
            &[("index", "Index", a.clone()), ("about", "About", b)],
        );
        let target = manifest(
            &identity,
            8,
            &[
                ("index", "Index", a.clone()),
                ("about", "About", b2.clone()),
            ],
        );
        let delta =
            PageDelta::from_manifests(&base, &target, vec![DeltaBlock::new(b2.clone()).unwrap()])
                .unwrap();
        let bytes = delta.canonical_bytes().unwrap();
        let decoded = PageDelta::decode(&bytes).unwrap();
        assert_eq!(decoded, delta);
        assert_eq!(decoded.canonical_bytes().unwrap(), bytes);
        assert_eq!(decoded.id().unwrap(), block_id(&bytes));
        assert_eq!(decoded.blocks.len(), 1);
        assert_eq!(decoded.blocks[0].block, block_id(&b2));
        assert_eq!(PageDelta::decode(&bytes).unwrap().from_version, 7);

        let applied = decoded
            .apply(
                &SiteKey::from_identity(&identity),
                &base,
                &[block_id(&a), block_id(&page_bytes("b"))],
            )
            .unwrap();
        assert_eq!(applied.manifest.body.version, 8);
        assert_eq!(applied.blocks().len(), 2);
        assert_eq!(applied.carried_blocks(), &[block_id(&b2)]);
        assert_eq!(applied.reused_blocks(), &[block_id(&a)]);
    }

    #[test]
    fn apply_rejects_wrong_base_replay_rollback_and_tamper() {
        let identity = identity();
        let site = SiteKey::from_identity(&identity);
        let a = page_bytes("a");
        let b = page_bytes("b");
        let b2 = page_bytes("b2");
        let base = manifest(
            &identity,
            7,
            &[("index", "Index", a.clone()), ("about", "About", b)],
        );
        let target = manifest(
            &identity,
            8,
            &[
                ("index", "Index", a.clone()),
                ("about", "About", b2.clone()),
            ],
        );
        let cached = [block_id(&a), block_id(&page_bytes("b"))];
        let delta =
            PageDelta::from_manifests(&base, &target, vec![DeltaBlock::new(b2).unwrap()]).unwrap();

        // Wrong cached base version.
        let later = manifest(&identity, 8, &[("index", "Index", a.clone())]);
        assert!(delta.apply(&site, &later, &[]).is_err());

        // Wrong base body hash at the same version.
        let mut wrong_hash = delta.clone();
        wrong_hash.from_body_hash = block_id(b"not the cached body");
        assert!(wrong_hash.apply(&site, &base, &cached).is_err());

        // Replay against an already-updated cache is refused before anything is written.
        let mut replay = delta.clone();
        replay.from_version = 8;
        replay.from_body_hash = target.body_hash;
        assert!(replay.apply(&site, &target, &cached).is_err());

        // A stale base (v6) cannot receive a v7->v8 delta.
        let older = manifest(&identity, 6, &[("index", "Index", a.clone())]);
        assert!(delta.apply(&site, &older, &cached).is_err());

        // Tampered carried bytes.
        let mut tampered = delta.clone();
        tampered.blocks[0].bytes[0] ^= 0xff;
        assert!(tampered.apply(&site, &base, &cached).is_err());

        // Missing carried block.
        let mut missing = delta.clone();
        missing.blocks.clear();
        assert!(missing.apply(&site, &base, &cached).is_err());

        // Missing cached reused block.
        assert!(delta.apply(&site, &base, &[]).is_err());

        // Explicit rollback: a delta built from v9 that targets v8, applied to a v9 cache.
        let newer = manifest(
            &identity,
            9,
            &[
                ("index", "Index", a.clone()),
                ("about", "About", page_bytes("b2")),
            ],
        );
        let rollback = PageDelta {
            v: DELTA_FORMAT_VERSION,
            from_version: 9,
            from_body_hash: newer.body_hash,
            manifest: target_envelope_bytes(&target),
            blocks: Vec::new(),
        };
        assert!(matches!(
            rollback.apply(&site, &newer, &cached),
            Err(Error::Malformed(message)) if message.contains("rollback")
        ));

        // Explicit same-version equivocation: two different v8 bodies, same version.
        let equivocating = manifest_at(
            &identity,
            8,
            1_767_225_600_001,
            &[
                ("index", "Index", a.clone()),
                ("about", "About", page_bytes("b2")),
            ],
        );
        let equivocation = PageDelta {
            v: DELTA_FORMAT_VERSION,
            from_version: 8,
            from_body_hash: equivocating.body_hash,
            manifest: target_envelope_bytes(&target),
            blocks: Vec::new(),
        };
        assert!(matches!(
            equivocation.apply(&site, &equivocating, &cached),
            Err(Error::Malformed(message)) if message.contains("equivocates")
        ));

        // Wrong site key: the embedded signature no longer verifies.
        let other_identity = Identity::from_seed(&[0x11; 32]);
        let other_site = SiteKey::from_identity(&other_identity);
        assert!(delta.apply(&other_site, &base, &cached).is_err());

        // A cached manifest of another site key can never be the base of this delta.
        let other_base = manifest(
            &other_identity,
            7,
            &[
                ("index", "Index", a.clone()),
                ("about", "About", page_bytes("b")),
            ],
        );
        assert!(
            PageDelta::from_manifests(
                &other_base,
                &target,
                vec![DeltaBlock::new(page_bytes("b2")).unwrap()]
            )
            .is_err()
        );
        assert!(matches!(
            delta.apply(&site, &other_base, &cached),
            Err(Error::Malformed(message)) if message.contains("different site key")
        ));
    }

    #[test]
    fn encoding_rejects_oversized_and_overfull_deltas() {
        assert!(PageDelta::decode(&vec![0u8; delta_limits::MAX_DELTA_BYTES + 1]).is_err());
        assert_eq!(delta_limits::MAX_DELTA_BLOCKS, 8);
        assert_eq!(
            delta_limits::MAX_DELTA_BYTES,
            limits::MAX_MANIFEST_ENVELOPE_BYTES * 2
        );
    }

    #[test]
    fn delta_mime_is_page_mime_and_short_enough_for_firmware() {
        assert!(crate::pages::is_page_mime(MIME_PAGE_DELTA_CBOR));
        assert!(MIME_PAGE_DELTA_CBOR.len() <= 48);
        assert!(!crate::pages::is_page_mime("application/octet-stream"));
    }
}
