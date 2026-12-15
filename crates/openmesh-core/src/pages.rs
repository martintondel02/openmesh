//! OMPage v1: signed, content-addressed declarative pages carried as attachment resources.
//!
//! The normative contracts are `docs/design/pages.md` (v0.8), the optional mirror provenance in
//! `docs/design/pages-mirroring.md` §5 (ADR-0019), and ADR-0013. This module is IO-free
//! and deliberately independent of the radio layer and of the OMP/1 wire format: a page document
//! or a site manifest is an opaque payload on the existing attachment resource path, distinguished
//! only by its MIME type ([`MIME_PAGE_CBOR`] and friends). Nothing in this module inspects a frame,
//! a resource kind or a resource manifest, and nothing here depends on the radio profile.
//!
//! # Format
//!
//! * Authoring form: JSON (`application/openmesh-page+json`), see [`Page::from_json`].
//! * Wire form: canonical CBOR (`application/openmesh-page+cbor`): definite lengths, schema field
//!   order, integers only, no tags, no floats. [`Page::to_cbor`] is the packer encoder and is
//!   deterministic: the same document always produces the same bytes and block id.
//! * Content addressing: `block = SHA-256(exact transported bytes)`, see [`block_id`]. The same
//!   page encoded as JSON and as CBOR has two different block ids by design (pages.md §4.4).
//! * A site is a full 32-byte Ed25519 public key ([`SiteKey`], 64 lowercase hex characters in
//!   `om://` addresses) plus a signed manifest ([`ManifestBody`]) binding page paths to block ids
//!   and a monotonic version. The signature domain is [`MANIFEST_SIGNING_DOMAIN`].
//! * ADR-0019 adds one optional, additive manifest-body key, `mirror`, after `assets`: the signed
//!   [`MirrorMetadata`] map naming the operator, sanitizer profile and per-page source URL of a
//!   URL-mirrored site. Authored and v0.8 manifests leave it absent and stay byte-identical; the
//!   key is covered by the existing [`MANIFEST_SIGNING_DOMAIN`] signature and introduces no new
//!   domain, wire object or block type. Contract: `docs/design/pages-mirroring.md` §5.
//!
//! # Validation split
//!
//! [`Page::validate`] is the strict packer check: every limit, text safety, link targets and
//! supported blocks. [`Page::from_cbor`] / [`Page::from_json`] are the reader path: they reject
//! unknown format versions and unsafe or oversized text, skip unknown block types (counted by
//! [`Page::unsupported_blocks`]) and leave blocked external link targets visible to the renderer
//! through [`Page::blocked_links`], as required by pages.md §4.5 and §4.6.
//!
//! Golden fixtures live under `content/pages/` (replayed by
//! `crates/openmesh-core/tests/pages_fixtures.rs`); they are page fixtures, not OMP/1 protocol
//! vectors.

use std::collections::HashSet;
use std::fmt;
use std::str::FromStr;

use ed25519_dalek::{Signature, Verifier, VerifyingKey};
use serde::de::{self, Visitor};
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::crypto::Identity;
use crate::error::{Error, Result};
use crate::services::{cbor_bytes, cbor_from_bytes};

/// OMPage document format major version implemented by this module (pages.md §4.1).
pub const PAGE_FORMAT_VERSION: u32 = 1;

/// Site manifest format major version implemented by this module (pages.md §5.2).
pub const MANIFEST_FORMAT_VERSION: u32 = 1;

/// Signing domain for a site manifest (pages.md §5.3, ADR-0013).
///
/// The signed payload is `MANIFEST_SIGNING_DOMAIN || SHA-256(body_bytes)`, 25 + 32 = 57 bytes.
pub const MANIFEST_SIGNING_DOMAIN: &[u8] = b"openmesh/v1/page-manifest";

/// MIME type of a signed manifest envelope (pages.md §6.1).
pub const MIME_PAGE_MANIFEST_CBOR: &str = "application/openmesh-page-manifest+cbor";

/// MIME type of a page document in canonical CBOR, the default bundle encoding.
pub const MIME_PAGE_CBOR: &str = "application/openmesh-page+cbor";

/// MIME type of a page document in the JSON authoring/interchange form.
pub const MIME_PAGE_JSON: &str = "application/openmesh-page+json";

/// MIME type of the local `.ompb` authoring container; never a wire object in v0.8.
pub const MIME_PAGE_BUNDLE_CBOR: &str = "application/openmesh-page-bundle+cbor";

/// Normative OMPage v1 limits (pages.md §4.2, §5.2).
///
/// These are schema limits and are independent of the radio profile. Transport caps
/// (`util::max_attachment_bytes`) are applied by the packer, never here.
pub mod limits {
    /// Maximum blocks in one page document.
    pub const MAX_BLOCKS_PER_PAGE: usize = 64;
    /// Maximum characters in a `heading` text.
    pub const MAX_HEADING_CHARS: usize = 120;
    /// Maximum characters in a `paragraph` text.
    pub const MAX_PARAGRAPH_CHARS: usize = 1_000;
    /// Maximum items in a `list`.
    pub const MAX_LIST_ITEMS: usize = 20;
    /// Maximum characters in one `list` item.
    pub const MAX_LIST_ITEM_CHARS: usize = 200;
    /// Maximum characters in a `quote` text.
    pub const MAX_QUOTE_CHARS: usize = 1_000;
    /// Maximum characters in a `quote` attribution.
    pub const MAX_ATTRIBUTION_CHARS: usize = 80;
    /// Maximum characters in a `code` text.
    pub const MAX_CODE_CHARS: usize = 2_000;
    /// Maximum characters in a `code` language tag.
    pub const MAX_CODE_LANG_CHARS: usize = 16;
    /// Minimum columns in a `table`.
    pub const MIN_TABLE_COLUMNS: usize = 2;
    /// Maximum columns in a `table`.
    pub const MAX_TABLE_COLUMNS: usize = 4;
    /// Minimum rows in a `table`.
    pub const MIN_TABLE_ROWS: usize = 1;
    /// Maximum rows in a `table`.
    pub const MAX_TABLE_ROWS: usize = 16;
    /// Maximum characters in one `table` cell.
    pub const MAX_TABLE_CELL_CHARS: usize = 120;
    /// Maximum characters in an `image` alt text.
    pub const MAX_IMAGE_ALT_CHARS: usize = 160;
    /// Maximum characters in a `link` text.
    pub const MAX_LINK_TEXT_CHARS: usize = 80;
    /// Maximum characters in a `callout` title.
    pub const MAX_CALLOUT_TITLE_CHARS: usize = 80;
    /// Maximum characters in a `callout` text.
    pub const MAX_CALLOUT_TEXT_CHARS: usize = 500;
    /// Maximum pages in one site manifest (v1).
    pub const MAX_PAGES_PER_SITE: usize = 8;
    /// Maximum assets in one site manifest (v1).
    pub const MAX_ASSETS_PER_SITE: usize = 16;
    /// Maximum declared byte size of one image asset.
    ///
    /// Derived, not invented: pages.md §6.2 makes every block subject to the target profile's
    /// effective `max_attachment_bytes`, whose largest value is 24 KiB (`SHORT_TURBO` /
    /// `SHORT_FAST`). A manifest is profile-independent, so this is the absolute per-asset ceiling;
    /// [`validate_pack`] additionally enforces the publisher's requested profile cap, which is
    /// lower on `MEDIUM_FAST` (12 KiB), `LONG_FAST` (6 KiB) and `LONG_SLOW` (1 080 B).
    pub const MAX_IMAGE_ASSET_BYTES: usize = 24 * 1024;
    /// Maximum total declared image bytes in one manifest.
    ///
    /// Derived from the existing count limit: [`MAX_ASSETS_PER_SITE`] assets ×
    /// [`MAX_IMAGE_ASSET_BYTES`] each. It is expressed as a product so it cannot drift from either
    /// component. The bridge's per-site quota (1 MiB by default, pages.md §8.3) bounds the stored
    /// site separately.
    pub const MAX_ASSET_TOTAL_BYTES: usize = MAX_ASSETS_PER_SITE * MAX_IMAGE_ASSET_BYTES;
    /// Maximum characters in a mirror `operator` label (pages-mirroring.md §5.1).
    pub const MAX_MIRROR_OPERATOR_CHARS: usize = 64;
    /// Maximum characters in a mirror `sanitizer` profile id (pages-mirroring.md §5.1).
    pub const MAX_MIRROR_SANITIZER_CHARS: usize = 32;
    /// Maximum byte length of one mirror `source_url` (pages-mirroring.md §5.1).
    pub const MAX_MIRROR_SOURCE_URL_BYTES: usize = 256;
    /// Maximum canonical-CBOR bytes of the whole `mirror` map (pages-mirroring.md §5.1).
    pub const MAX_MIRROR_MAP_BYTES: usize = 1_024;
    /// Target size of a page document; a packer warning threshold, not a hard cap.
    pub const PAGE_TARGET_BYTES: usize = 2_048;
    /// Target size of a manifest envelope; a packer warning threshold, not a hard cap.
    pub const MANIFEST_TARGET_BYTES: usize = 1_024;
    /// Hard maximum size of a manifest envelope (pages.md §4.2).
    pub const MAX_MANIFEST_ENVELOPE_BYTES: usize = 2_048;
    /// Maximum byte length of a page path.
    pub const MAX_PAGE_PATH_BYTES: usize = 64;
    /// Maximum characters in one page-path segment.
    pub const MAX_PAGE_PATH_SEGMENT_CHARS: usize = 32;
    /// Maximum characters in a canonical `om://` address (64 + 6 + 1 + 64).
    pub const MAX_ADDRESS_CHARS: usize = 135;
}

/// Returns true when `mime` is one of the OMPage MIME types.
///
/// This is the bridge routing rule from pages.md §6.1: resources whose MIME starts with
/// `application/openmesh-page` belong to the page store, never to a chat attachment bubble.
pub fn is_page_mime(mime: &str) -> bool {
    mime.starts_with("application/openmesh-page")
}

/// Image MIME types allowed for a v0.9 OMPage `image` asset.
///
/// These are the formats the repository already handles: the bridge stores and serves
/// `image/png`, `image/jpeg` and `image/webp` attachments, and the web client decodes AVIF
/// (media-tiers.md §1.1). SVG is deliberately absent: it can script and is refused as inline
/// content. The list is exact (after stripping MIME parameters/case), never "anything image/*":
/// a manifest is signed data and a renderer must not be handed an arbitrary media type.
pub const IMAGE_ASSET_MIMES: [&str; 4] = ["image/png", "image/jpeg", "image/webp", "image/avif"];

/// True when `mime` is an image type allowed for an OMPage asset (pages.md §4.2/§5.2).
pub fn is_image_asset_mime(mime: &str) -> bool {
    let essence = mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase();
    IMAGE_ASSET_MIMES.contains(&essence.as_str())
}

// ---------------------------------------------------------------------------------------------
// Small wire types: site key, block id, page path, address, channel hint.
// ---------------------------------------------------------------------------------------------

/// A site key: the full 32-byte Ed25519 public key that signs a site's manifest.
///
/// Addresses carry it as 64 lowercase hex characters (pages.md §5.1). Only the full key is
/// accepted: a shortened fingerprint, `0x` prefix, base64 or checksummed form is rejected.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct SiteKey([u8; 32]);

impl SiteKey {
    /// Wrap 32 raw public-key bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Borrow the raw 32 public-key bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// The site key of an [`Identity`] (its Ed25519 signing key).
    pub fn from_identity(identity: &Identity) -> Self {
        Self(identity.public().sign_pk)
    }

    /// Parse 64 hex characters, trimming surrounding whitespace and lowercasing input
    /// (pages.md §5.1 normalization rules).
    pub fn from_hex(input: &str) -> Result<Self> {
        let trimmed = input.trim();
        if trimmed.len() != 64 {
            return Err(Error::Malformed(
                "site key must be 64 hex characters (the full 32-byte Ed25519 public key)",
            ));
        }
        let bytes = hex::decode(trimmed).map_err(|_| Error::Malformed("site key is not hex"))?;
        let key: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| Error::Malformed("site key must be 32 bytes"))?;
        Ok(Self(key))
    }

    /// Lowercase hex rendering (identity of an address).
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }

    /// Display-only short form: first 8 hex characters plus `…` (pages.md §5.1).
    pub fn short_hex(&self) -> String {
        format!("{}…", &self.to_hex()[..8])
    }

    /// Verify an Ed25519 signature made by this site key.
    pub fn verify(&self, message: &[u8], signature: &[u8; 64]) -> Result<()> {
        let key = VerifyingKey::from_bytes(&self.0).map_err(|_| Error::Signature)?;
        key.verify(message, &Signature::from_bytes(signature))
            .map_err(|_| Error::Signature)
    }
}

impl fmt::Display for SiteKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for SiteKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "SiteKey({})", self.to_hex())
    }
}

impl FromStr for SiteKey {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        Self::from_hex(value)
    }
}

impl Serialize for SiteKey {
    fn serialize<S: Serializer>(&self, serializer: S) -> core::result::Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            serializer.serialize_str(&self.to_hex())
        } else {
            serializer.serialize_bytes(&self.0)
        }
    }
}

impl<'de> Deserialize<'de> for SiteKey {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> core::result::Result<Self, D::Error> {
        if deserializer.is_human_readable() {
            struct HexVisitor;
            impl Visitor<'_> for HexVisitor {
                type Value = SiteKey;

                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("64 lowercase hex characters")
                }

                fn visit_str<E: de::Error>(
                    self,
                    value: &str,
                ) -> core::result::Result<Self::Value, E> {
                    SiteKey::from_hex(value).map_err(E::custom)
                }
            }
            deserializer.deserialize_str(HexVisitor)
        } else {
            struct BytesVisitor;
            impl Visitor<'_> for BytesVisitor {
                type Value = SiteKey;

                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("a 32-byte Ed25519 public key")
                }

                fn visit_bytes<E: de::Error>(
                    self,
                    value: &[u8],
                ) -> core::result::Result<Self::Value, E> {
                    let key: [u8; 32] = value.try_into().map_err(E::custom)?;
                    Ok(SiteKey(key))
                }

                fn visit_byte_buf<E: de::Error>(
                    self,
                    value: Vec<u8>,
                ) -> core::result::Result<Self::Value, E> {
                    self.visit_bytes(&value)
                }
            }
            deserializer.deserialize_bytes(BytesVisitor)
        }
    }
}

/// A content-addressed block id: `SHA-256(block bytes)`.
///
/// The JSON rendering is 64 lowercase hex characters; the wire rendering is a 32-byte CBOR byte
/// string (pages.md §4.4).
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct BlockId([u8; 32]);

impl BlockId {
    /// Wrap 32 raw digest bytes.
    pub fn from_bytes(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    /// Borrow the raw digest bytes.
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Parse 64 hex characters (input case is tolerated; rendering is lowercase).
    pub fn from_hex(input: &str) -> Result<Self> {
        if input.len() != 64 {
            return Err(Error::Malformed("block id must be 64 hex characters"));
        }
        let bytes = hex::decode(input).map_err(|_| Error::Malformed("block id is not hex"))?;
        let digest: [u8; 32] = bytes
            .as_slice()
            .try_into()
            .map_err(|_| Error::Malformed("block id must be 32 bytes"))?;
        Ok(Self(digest))
    }

    /// Lowercase hex rendering.
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }
}

impl fmt::Display for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for BlockId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "BlockId({})", self.to_hex())
    }
}

impl FromStr for BlockId {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        Self::from_hex(value)
    }
}

impl Serialize for BlockId {
    fn serialize<S: Serializer>(&self, serializer: S) -> core::result::Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            serializer.serialize_str(&self.to_hex())
        } else {
            serializer.serialize_bytes(&self.0)
        }
    }
}

impl<'de> Deserialize<'de> for BlockId {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> core::result::Result<Self, D::Error> {
        // Accept both canonical-CBOR byte strings and the JSON hex form regardless of the
        // deserializer's `is_human_readable` hint. Internally tagged enums (such as [`Block`])
        // buffer their fields through `serde`'s content deserializer, which reports itself as
        // human-readable even when decoding CBOR; keying only on that hint would reject a valid
        // image block's 32-byte digest.
        struct BlockIdVisitor;
        impl Visitor<'_> for BlockIdVisitor {
            type Value = BlockId;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("64 lowercase hex characters or a 32-byte SHA-256 digest")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> core::result::Result<Self::Value, E> {
                BlockId::from_hex(value).map_err(E::custom)
            }

            fn visit_bytes<E: de::Error>(
                self,
                value: &[u8],
            ) -> core::result::Result<Self::Value, E> {
                let digest: [u8; 32] = value.try_into().map_err(E::custom)?;
                Ok(BlockId(digest))
            }

            fn visit_byte_buf<E: de::Error>(
                self,
                value: Vec<u8>,
            ) -> core::result::Result<Self::Value, E> {
                self.visit_bytes(&value)
            }
        }
        deserializer.deserialize_any(BlockIdVisitor)
    }
}

/// An 8-byte home-channel hint carried in a manifest.
///
/// JSON renders it as 16 hex characters; the wire form is a CBOR byte string (pages.md §5.2).
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct ChannelHint([u8; 8]);

impl ChannelHint {
    /// Wrap 8 raw channel-id bytes.
    pub fn from_bytes(bytes: [u8; 8]) -> Self {
        Self(bytes)
    }

    /// Borrow the raw 8 bytes.
    pub fn as_bytes(&self) -> &[u8; 8] {
        &self.0
    }

    /// Lowercase hex rendering.
    pub fn to_hex(&self) -> String {
        hex::encode(self.0)
    }
}

impl fmt::Display for ChannelHint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

impl fmt::Debug for ChannelHint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "ChannelHint({})", self.to_hex())
    }
}

impl Serialize for ChannelHint {
    fn serialize<S: Serializer>(&self, serializer: S) -> core::result::Result<S::Ok, S::Error> {
        if serializer.is_human_readable() {
            serializer.serialize_str(&self.to_hex())
        } else {
            serializer.serialize_bytes(&self.0)
        }
    }
}

impl<'de> Deserialize<'de> for ChannelHint {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> core::result::Result<Self, D::Error> {
        if deserializer.is_human_readable() {
            struct HexVisitor;
            impl Visitor<'_> for HexVisitor {
                type Value = ChannelHint;

                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("16 hex characters")
                }

                fn visit_str<E: de::Error>(
                    self,
                    value: &str,
                ) -> core::result::Result<Self::Value, E> {
                    if value.len() != 16 {
                        return Err(E::custom("channel hint must be 16 hex characters"));
                    }
                    let bytes = hex::decode(value).map_err(E::custom)?;
                    let hint: [u8; 8] = bytes
                        .as_slice()
                        .try_into()
                        .map_err(|_| E::custom("channel hint must be 8 bytes"))?;
                    Ok(ChannelHint(hint))
                }
            }
            deserializer.deserialize_str(HexVisitor)
        } else {
            struct BytesVisitor;
            impl Visitor<'_> for BytesVisitor {
                type Value = ChannelHint;

                fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                    f.write_str("an 8-byte channel id")
                }

                fn visit_bytes<E: de::Error>(
                    self,
                    value: &[u8],
                ) -> core::result::Result<Self::Value, E> {
                    let hint: [u8; 8] = value.try_into().map_err(E::custom)?;
                    Ok(ChannelHint(hint))
                }

                fn visit_byte_buf<E: de::Error>(
                    self,
                    value: Vec<u8>,
                ) -> core::result::Result<Self::Value, E> {
                    self.visit_bytes(&value)
                }
            }
            deserializer.deserialize_bytes(BytesVisitor)
        }
    }
}

/// A validated same-site page path (`index`, `notes/2026`, …).
///
/// Grammar (pages.md §7.1): 1–64 bytes, `/`-separated segments of 1–32 characters from
/// `[a-z0-9._-]`; a segment must not start with `.`; no empty segments, no trailing slash, no
/// `..`, no percent-encoding, no query or fragment.
#[derive(Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PagePath(String);

impl PagePath {
    /// Validate and wrap a page path.
    pub fn parse(input: &str) -> Result<Self> {
        validate_page_path(input)?;
        Ok(Self(input.to_owned()))
    }

    /// Borrow the path as a string slice.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for PagePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl fmt::Debug for PagePath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PagePath({:?})", self.0)
    }
}

impl FromStr for PagePath {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}

impl Serialize for PagePath {
    fn serialize<S: Serializer>(&self, serializer: S) -> core::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for PagePath {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> core::result::Result<Self, D::Error> {
        struct PathVisitor;
        impl Visitor<'_> for PathVisitor {
            type Value = PagePath;

            fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str("a page path")
            }

            fn visit_str<E: de::Error>(self, value: &str) -> core::result::Result<Self::Value, E> {
                PagePath::parse(value).map_err(E::custom)
            }
        }
        deserializer.deserialize_str(PathVisitor)
    }
}

/// Validate a page path against the pages.md §7.1 grammar.
pub fn validate_page_path(path: &str) -> Result<()> {
    if path.is_empty() {
        return Err(Error::Malformed("page path is empty"));
    }
    if path.len() > limits::MAX_PAGE_PATH_BYTES {
        return Err(Error::Malformed("page path is longer than 64 bytes"));
    }
    for segment in path.split('/') {
        if segment.is_empty() {
            return Err(Error::Malformed(
                "page path has an empty segment or a trailing slash",
            ));
        }
        if segment.len() > limits::MAX_PAGE_PATH_SEGMENT_CHARS {
            return Err(Error::Malformed(
                "page path segment is longer than 32 characters",
            ));
        }
        if segment.starts_with('.') {
            return Err(Error::Malformed(
                "page path segment must not start with a dot",
            ));
        }
        if !segment
            .bytes()
            .all(|byte| matches!(byte, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
        {
            return Err(Error::Malformed(
                "page path segment has a character outside [a-z0-9._-]",
            ));
        }
    }
    Ok(())
}

/// A parsed `om://<site-key>/<page-path>` mesh address (pages.md §7.1).
///
/// `path` is `None` for the forms `om://<site-key>` and `om://<site-key>/`, which normalize to
/// the manifest's index page; use [`PageAddress::resolve`] with the manifest index path.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PageAddress {
    /// Site key the page belongs to.
    pub site: SiteKey,
    /// Explicit page path, or `None` for the index form.
    pub path: Option<PagePath>,
}

impl PageAddress {
    /// Parse and normalize an `om://` address.
    ///
    /// The input is whitespace-trimmed, the site key is lowercased and the result is canonical:
    /// only `om:` is accepted, page paths follow the §7.1 grammar, and `http(s)`/`data:`/`blob:`/
    /// `javascript:` URLs are rejected.
    pub fn parse(input: &str) -> Result<Self> {
        let trimmed = input.trim();
        if trimmed.len() > limits::MAX_ADDRESS_CHARS {
            return Err(Error::Malformed("address is longer than 135 characters"));
        }
        let rest = trimmed
            .strip_prefix("om://")
            .ok_or(Error::Malformed("address must start with om://"))?;
        let (key_part, path_part) = match rest.split_once('/') {
            Some((key, path)) => (key, Some(path)),
            None => (rest, None),
        };
        let site = SiteKey::from_hex(key_part)?;
        let path = match path_part {
            None | Some("") => None,
            Some(path) => Some(PagePath::parse(path)?),
        };
        Ok(Self { site, path })
    }

    /// Resolve the address to a concrete page path, using the manifest's index path for the
    /// bare-key forms.
    pub fn resolve(&self, index: &PagePath) -> PagePath {
        self.path.clone().unwrap_or_else(|| index.clone())
    }

    /// Canonical rendering. A parsed bare-key form renders without the trailing slash.
    pub fn to_canonical(&self) -> String {
        match &self.path {
            Some(path) => format!("om://{}/{}", self.site, path),
            None => format!("om://{}", self.site),
        }
    }
}

impl fmt::Display for PageAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_canonical())
    }
}

impl FromStr for PageAddress {
    type Err = Error;

    fn from_str(value: &str) -> Result<Self> {
        Self::parse(value)
    }
}

/// A validated link target (pages.md §4.6): a same-site path or another `om://` site page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LinkTarget {
    /// Another page in the same site.
    Page(PagePath),
    /// A page in another OMPage site, still rendered in-app.
    Site(PageAddress),
}

/// Parse a `link.to` target, rejecting every scheme except `om:` (pages.md §4.6).
pub fn parse_link_target(target: &str) -> Result<LinkTarget> {
    if target.starts_with("om://") {
        Ok(LinkTarget::Site(PageAddress::parse(target)?))
    } else {
        Ok(LinkTarget::Page(PagePath::parse(target)?))
    }
}

// ---------------------------------------------------------------------------------------------
// Text safety.
// ---------------------------------------------------------------------------------------------

/// Reject the control and bidi characters forbidden by pages.md §4.3.
///
/// C0 controls are rejected except `\t` and `\n`; C1 controls are rejected; the Unicode
/// `Bidi_Control` set (ALM, LRM, RLM, the 202A–202E embeddings/overrides and the 2066–2069
/// isolates) is rejected because it enables visual spoofing. `U+007F` (DEL) is a Unicode `Cc`
/// control even though it is neither C0 nor C1, and is rejected too: it can never be legitimate
/// page text. The contract does not forbid zero-width joiners/spaces (`U+200B`–`U+200D`), so they
/// are accepted.
fn check_text_safety(text: &str) -> Result<()> {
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
                "page text contains a control or bidi character",
            ));
        }
    }
    Ok(())
}

/// Check safety plus a character limit (characters means Unicode scalar values).
fn check_text(text: &str, max_chars: usize) -> Result<()> {
    if text.chars().count() > max_chars {
        return Err(Error::Malformed("page text exceeds its character limit"));
    }
    check_text_safety(text)
}

// ---------------------------------------------------------------------------------------------
// Blocks.
// ---------------------------------------------------------------------------------------------

/// How a `list` block numbers or bullets its items.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListVariant {
    /// Bulleted list.
    Bullet,
    /// Numbered list.
    Number,
}

/// The tone of a `callout` block.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CalloutVariant {
    /// Neutral information.
    Info,
    /// Helpful tip.
    Tip,
    /// Warning.
    Warning,
}

/// One OMPage v1 block (pages.md §4.2).
///
/// The serialized form is a map whose first key is `type`, followed by the block's fields in
/// schema order. Unknown block types deserialize to [`Block::Unsupported`] and are skipped by
/// readers, never interpreted (pages.md §4.5). The manual `Serialize` implementation emits a
/// definite-length CBOR map, which the derived internally-tagged enum would not.
#[derive(Clone, Debug, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum Block {
    /// Section heading, levels 1–4.
    Heading {
        /// Heading level, 1–4.
        level: u8,
        /// Heading text, at most 120 characters.
        text: String,
    },
    /// Body paragraph.
    Paragraph {
        /// Paragraph text, at most 1 000 characters.
        text: String,
    },
    /// Bulleted or numbered list.
    List {
        /// List style.
        variant: ListVariant,
        /// At most 20 items of at most 200 characters each.
        items: Vec<String>,
    },
    /// Quotation with an optional attribution.
    Quote {
        /// Quotation text, at most 1 000 characters.
        text: String,
        /// Optional attribution, at most 80 characters.
        #[serde(default)]
        attribution: Option<String>,
    },
    /// Monospace code block, rendered as plain text and never executed.
    Code {
        /// Code text, at most 2 000 characters.
        text: String,
        /// Optional language tag, at most 16 characters.
        #[serde(default)]
        lang: Option<String>,
    },
    /// Table with 2–4 columns and 1–16 rows.
    Table {
        /// Column headings, 2–4 entries of at most 120 characters.
        columns: Vec<String>,
        /// Rows, 1–16 entries with exactly one cell per column.
        rows: Vec<Vec<String>>,
    },
    /// Image reference.
    ///
    /// v0.9 packers accept an image block when its `block` is listed in the manifest `assets`
    /// with a supported image MIME and a size within the profile cap (pages.md §4.2).
    Image {
        /// Block id of the image asset. The manifest lists the block.
        block: BlockId,
        /// Alternative text, at most 160 characters.
        alt: String,
        /// Optional caption. The contract sets no separate character limit; the document size
        /// limit bounds it.
        #[serde(default)]
        caption: Option<String>,
    },
    /// Link to a same-site page or another OMPage site.
    Link {
        /// Link text, at most 80 characters.
        text: String,
        /// Target: a same-site path or an `om://` address.
        to: String,
    },
    /// Horizontal divider.
    Divider,
    /// Highlighted callout.
    Callout {
        /// Callout tone.
        variant: CalloutVariant,
        /// Optional title, at most 80 characters.
        #[serde(default)]
        title: Option<String>,
        /// Callout text, at most 500 characters.
        text: String,
    },
    /// A block type this implementation does not know. Readers skip it and count it; packers
    /// never emit it.
    #[serde(other)]
    Unsupported,
}

impl Serialize for Block {
    fn serialize<S: Serializer>(&self, serializer: S) -> core::result::Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;

        let (tag, field_count) = match self {
            Block::Heading { .. } => ("heading", 3),
            Block::Paragraph { .. } => ("paragraph", 2),
            Block::List { .. } => ("list", 3),
            Block::Quote { attribution, .. } => {
                ("quote", if attribution.is_some() { 3 } else { 2 })
            }
            Block::Code { lang, .. } => ("code", if lang.is_some() { 3 } else { 2 }),
            Block::Table { .. } => ("table", 3),
            Block::Image { caption, .. } => ("image", if caption.is_some() { 4 } else { 3 }),
            Block::Link { .. } => ("link", 3),
            Block::Divider => ("divider", 1),
            Block::Callout { title, .. } => ("callout", if title.is_some() { 4 } else { 3 }),
            Block::Unsupported => ("unsupported", 1),
        };

        let mut map = serializer.serialize_map(Some(field_count))?;
        map.serialize_entry("type", tag)?;
        match self {
            Block::Heading { level, text } => {
                map.serialize_entry("level", level)?;
                map.serialize_entry("text", text)?;
            }
            Block::Paragraph { text } => {
                map.serialize_entry("text", text)?;
            }
            Block::List { variant, items } => {
                map.serialize_entry("variant", variant)?;
                map.serialize_entry("items", items)?;
            }
            Block::Quote { text, attribution } => {
                map.serialize_entry("text", text)?;
                if let Some(attribution) = attribution {
                    map.serialize_entry("attribution", attribution)?;
                }
            }
            Block::Code { text, lang } => {
                map.serialize_entry("text", text)?;
                if let Some(lang) = lang {
                    map.serialize_entry("lang", lang)?;
                }
            }
            Block::Table { columns, rows } => {
                map.serialize_entry("columns", columns)?;
                map.serialize_entry("rows", rows)?;
            }
            Block::Image {
                block,
                alt,
                caption,
            } => {
                map.serialize_entry("block", block)?;
                map.serialize_entry("alt", alt)?;
                if let Some(caption) = caption {
                    map.serialize_entry("caption", caption)?;
                }
            }
            Block::Link { text, to } => {
                map.serialize_entry("text", text)?;
                map.serialize_entry("to", to)?;
            }
            Block::Divider => {}
            Block::Callout {
                variant,
                title,
                text,
            } => {
                map.serialize_entry("variant", variant)?;
                if let Some(title) = title {
                    map.serialize_entry("title", title)?;
                }
                map.serialize_entry("text", text)?;
            }
            Block::Unsupported => {}
        }
        map.end()
    }
}

/// Validate one block. `strict` is true for the packer: blocked link targets and unsupported
/// blocks are errors. In the reader path (`strict == false`) those are reported separately.
fn validate_block(block: &Block, strict: bool) -> Result<()> {
    match block {
        Block::Heading { level, text } => {
            if !(1..=4).contains(level) {
                return Err(Error::Malformed("heading level must be 1-4"));
            }
            check_text(text, limits::MAX_HEADING_CHARS)?;
        }
        Block::Paragraph { text } => {
            check_text(text, limits::MAX_PARAGRAPH_CHARS)?;
        }
        Block::List { variant: _, items } => {
            if items.len() > limits::MAX_LIST_ITEMS {
                return Err(Error::Malformed("list has more than 20 items"));
            }
            for item in items {
                check_text(item, limits::MAX_LIST_ITEM_CHARS)?;
            }
        }
        Block::Quote { text, attribution } => {
            check_text(text, limits::MAX_QUOTE_CHARS)?;
            if let Some(attribution) = attribution {
                check_text(attribution, limits::MAX_ATTRIBUTION_CHARS)?;
            }
        }
        Block::Code { text, lang } => {
            check_text(text, limits::MAX_CODE_CHARS)?;
            if let Some(lang) = lang {
                check_text(lang, limits::MAX_CODE_LANG_CHARS)?;
            }
        }
        Block::Table { columns, rows } => {
            if !(limits::MIN_TABLE_COLUMNS..=limits::MAX_TABLE_COLUMNS).contains(&columns.len()) {
                return Err(Error::Malformed("table must have 2-4 columns"));
            }
            if !(limits::MIN_TABLE_ROWS..=limits::MAX_TABLE_ROWS).contains(&rows.len()) {
                return Err(Error::Malformed("table must have 1-16 rows"));
            }
            for column in columns {
                check_text(column, limits::MAX_TABLE_CELL_CHARS)?;
            }
            for row in rows {
                if row.len() != columns.len() {
                    return Err(Error::Malformed(
                        "table row length must match the column count",
                    ));
                }
                for cell in row {
                    check_text(cell, limits::MAX_TABLE_CELL_CHARS)?;
                }
            }
        }
        Block::Image {
            block: _,
            alt,
            caption,
        } => {
            check_text(alt, limits::MAX_IMAGE_ALT_CHARS)?;
            // The contract gives no caption limit; only the shared text-safety rules apply.
            if let Some(caption) = caption {
                check_text_safety(caption)?;
            }
        }
        Block::Link { text, to } => {
            check_text(text, limits::MAX_LINK_TEXT_CHARS)?;
            check_text_safety(to)?;
            if strict {
                parse_link_target(to)?;
            }
        }
        Block::Divider => {}
        Block::Callout {
            variant: _,
            title,
            text,
        } => {
            if let Some(title) = title {
                check_text(title, limits::MAX_CALLOUT_TITLE_CHARS)?;
            }
            check_text(text, limits::MAX_CALLOUT_TEXT_CHARS)?;
        }
        Block::Unsupported => {
            if strict {
                return Err(Error::Malformed(
                    "unsupported block type cannot be packed into a page document",
                ));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Page documents.
// ---------------------------------------------------------------------------------------------

/// The transport encoding of a page document. They are distinct blocks: the same page as JSON
/// and as CBOR has different content addresses (pages.md §4.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PageEncoding {
    /// Canonical CBOR, the default bundle encoding.
    Cbor,
    /// JSON authoring/interchange form.
    Json,
}

impl PageEncoding {
    /// The MIME type that must accompany bytes in this encoding.
    pub fn mime(self) -> &'static str {
        match self {
            Self::Cbor => MIME_PAGE_CBOR,
            Self::Json => MIME_PAGE_JSON,
        }
    }

    /// Map a page MIME type back to its encoding.
    pub fn from_mime(mime: &str) -> Result<Self> {
        match mime {
            MIME_PAGE_CBOR => Ok(Self::Cbor),
            MIME_PAGE_JSON => Ok(Self::Json),
            _ => Err(Error::Malformed("not an OMPage document MIME type")),
        }
    }
}

/// A page document: format version plus a flat block list (pages.md §4.1).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Page {
    /// Format major version; must be [`PAGE_FORMAT_VERSION`].
    pub v: u32,
    /// Blocks in render order, at most [`limits::MAX_BLOCKS_PER_PAGE`].
    pub blocks: Vec<Block>,
}

/// Only the format version, used to reject an unknown version before decoding the rest of a
/// document (a future version may change every block shape).
#[derive(Deserialize)]
struct VersionProbe {
    v: u32,
}

impl Page {
    /// Create a v1 page from its blocks.
    pub fn new(blocks: Vec<Block>) -> Self {
        Self {
            v: PAGE_FORMAT_VERSION,
            blocks,
        }
    }

    /// Strict packer validation: limits, text safety, link targets and supported blocks.
    ///
    /// Readers use [`Page::from_cbor`]/[`Page::from_json`] instead, which tolerate unknown block
    /// types and blocked links as pages.md §4.5/§4.6 require.
    pub fn validate(&self) -> Result<()> {
        self.validate_common(true)
    }

    /// Decode a canonical-CBOR page document, rejecting an unknown format version.
    ///
    /// Unknown block types are decoded as [`Block::Unsupported`] and counted; blocked external
    /// link targets are kept and reported by [`Page::blocked_links`]. Limits and text safety are
    /// still enforced as memory/render guards.
    pub fn from_cbor(bytes: &[u8]) -> Result<Self> {
        Self::decode(bytes, PageEncoding::Cbor)
    }

    /// Decode a JSON page document, with the same reader rules as [`Page::from_cbor`].
    pub fn from_json(bytes: &[u8]) -> Result<Self> {
        Self::decode(bytes, PageEncoding::Json)
    }

    /// Decode a page document in the requested encoding.
    pub fn decode(bytes: &[u8], encoding: PageEncoding) -> Result<Self> {
        let probe: VersionProbe = match encoding {
            PageEncoding::Cbor => cbor_from_bytes(bytes)?,
            PageEncoding::Json => {
                serde_json::from_slice(bytes).map_err(|error| Error::Codec(error.to_string()))?
            }
        };
        if probe.v != PAGE_FORMAT_VERSION {
            return Err(Error::UnsupportedVersion(
                u8::try_from(probe.v).unwrap_or(u8::MAX),
            ));
        }
        let page: Self = match encoding {
            PageEncoding::Cbor => cbor_from_bytes(bytes)?,
            PageEncoding::Json => {
                serde_json::from_slice(bytes).map_err(|error| Error::Codec(error.to_string()))?
            }
        };
        page.validate_common(false)?;
        Ok(page)
    }

    /// Encode as canonical CBOR after strict validation. Deterministic.
    pub fn to_cbor(&self) -> Result<Vec<u8>> {
        self.validate()?;
        Ok(cbor_bytes(self))
    }

    /// Encode as JSON after strict validation. Deterministic for the same document.
    pub fn to_json(&self) -> Result<Vec<u8>> {
        self.validate()?;
        serde_json::to_vec(self).map_err(|error| Error::Codec(error.to_string()))
    }

    /// Encode in the requested transport encoding after strict validation.
    pub fn encode(&self, encoding: PageEncoding) -> Result<Vec<u8>> {
        match encoding {
            PageEncoding::Cbor => self.to_cbor(),
            PageEncoding::Json => self.to_json(),
        }
    }

    /// Block id of the page in the requested encoding.
    pub fn block_id(&self, encoding: PageEncoding) -> Result<BlockId> {
        Ok(block_id(&self.encode(encoding)?))
    }

    /// Encoded byte length in the requested encoding.
    pub fn encoded_len(&self, encoding: PageEncoding) -> Result<usize> {
        Ok(self.encode(encoding)?.len())
    }

    /// True when the encoded document is within the §4.2 target (a soft target, not a cap).
    pub fn is_within_target(&self, encoding: PageEncoding) -> Result<bool> {
        Ok(self.encoded_len(encoding)? <= limits::PAGE_TARGET_BYTES)
    }

    /// Number of blocks this implementation did not understand (skipped and counted).
    pub fn unsupported_blocks(&self) -> usize {
        self.blocks
            .iter()
            .filter(|block| matches!(block, Block::Unsupported))
            .count()
    }

    /// Indices of `link` blocks whose target is not an allowed same-site path or `om://` address.
    pub fn blocked_links(&self) -> Vec<usize> {
        self.blocks
            .iter()
            .enumerate()
            .filter_map(|(index, block)| match block {
                Block::Link { to, .. } if parse_link_target(to).is_err() => Some(index),
                _ => None,
            })
            .collect()
    }

    fn validate_common(&self, strict: bool) -> Result<()> {
        if self.v != PAGE_FORMAT_VERSION {
            return Err(Error::UnsupportedVersion(
                u8::try_from(self.v).unwrap_or(u8::MAX),
            ));
        }
        if self.blocks.len() > limits::MAX_BLOCKS_PER_PAGE {
            return Err(Error::Malformed("page has more than 64 blocks"));
        }
        for block in &self.blocks {
            validate_block(block, strict)?;
        }
        Ok(())
    }
}

/// Compute the content address of a block: `SHA-256(exact bytes)`.
pub fn block_id(bytes: &[u8]) -> BlockId {
    let digest: [u8; 32] = Sha256::digest(bytes).into();
    BlockId(digest)
}

/// Verify a received block against the manifest's expected block id.
pub fn verify_block(bytes: &[u8], expected: &BlockId) -> Result<()> {
    if block_id(bytes) != *expected {
        return Err(Error::Malformed(
            "block hash does not match the manifest entry",
        ));
    }
    Ok(())
}

/// Packer policy for v0.9 image tiers (pages.md §4.2/§6.2): image blocks are allowed when their
/// block id is listed in the signed manifest `assets`, the asset MIME is one of
/// [`IMAGE_ASSET_MIMES`], and every page/asset block fits `max_block_bytes` (the target profile's
/// effective `util::max_attachment_bytes`).
///
/// v0.8 manifests with an empty asset list remain valid: this function adds no requirement that a
/// site has images. `max_block_bytes` should be the requested profile cap; pass
/// [`limits::MAX_IMAGE_ASSET_BYTES`] when validating an authoring directory without `--profile`.
pub fn validate_pack(page: &Page, manifest: &ManifestBody, max_block_bytes: usize) -> Result<()> {
    page.validate()?;
    validate_page_against_manifest(page, manifest)?;
    validate_image_asset_limits(manifest, max_block_bytes)
}

/// Enforce the manifest asset size/count rules for one pack target.
///
/// The exact rule: at most [`limits::MAX_ASSETS_PER_SITE`] assets, each declared `size` at most the
/// publisher's profile cap `max_block_bytes` and at most [`limits::MAX_IMAGE_ASSET_BYTES`], with a
/// total declared asset size of at most [`limits::MAX_ASSET_TOTAL_BYTES`]. `ManifestBody::validate`
/// applies the profile-independent part; this function adds the profile cap.
pub fn validate_image_asset_limits(manifest: &ManifestBody, max_block_bytes: usize) -> Result<()> {
    if manifest.assets.len() > limits::MAX_ASSETS_PER_SITE {
        return Err(Error::Malformed("manifest has more than 16 assets"));
    }
    let per_asset_max = max_block_bytes.min(limits::MAX_IMAGE_ASSET_BYTES);
    let mut total = 0usize;
    for asset in &manifest.assets {
        let size = asset.size as usize;
        if size > per_asset_max {
            return Err(Error::PayloadTooLarge {
                size,
                max: per_asset_max,
            });
        }
        total = total.saturating_add(size);
        if total > limits::MAX_ASSET_TOTAL_BYTES {
            return Err(Error::PayloadTooLarge {
                size: total,
                max: limits::MAX_ASSET_TOTAL_BYTES,
            });
        }
    }
    Ok(())
}

/// Check that every image block referenced by `page` is listed in the manifest's assets with an
/// image MIME type.
pub fn validate_page_against_manifest(page: &Page, manifest: &ManifestBody) -> Result<()> {
    for block in &page.blocks {
        if let Block::Image { block, .. } = block {
            let Some(asset) = manifest.asset(block) else {
                return Err(Error::Malformed(
                    "image block is not listed in the manifest assets",
                ));
            };
            if !is_image_asset_mime(&asset.mime) {
                return Err(Error::Malformed(
                    "manifest asset for an image block is not a supported image MIME type",
                ));
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Site manifest.
// ---------------------------------------------------------------------------------------------

/// One page entry in a site manifest (pages.md §5.2).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageEntry {
    /// Same-site page path.
    pub path: PagePath,
    /// Display title for site listings.
    pub title: String,
    /// Block id of the page document bytes.
    pub block: BlockId,
    /// Byte length of the page document.
    pub size: u32,
}

/// One asset entry in a site manifest (pages.md §5.2). v0.9 image assets list one supported image
/// block each; v0.8 manifests carry an empty list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AssetEntry {
    /// Block id of the asset bytes.
    pub block: BlockId,
    /// MIME type of the asset; must be one of [`IMAGE_ASSET_MIMES`].
    pub mime: String,
    /// Byte length of the asset.
    pub size: u32,
}

/// One page's provenance in a mirror manifest (ADR-0019, pages-mirroring.md §5.1).
///
/// `path` identifies the corresponding [`PageEntry`]; `source_url` is the canonical HTTPS URL the
/// mirror copied. The URL is public signed provenance, not a clickable link in the rendered page.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorPage {
    /// The manifest page path this provenance belongs to.
    pub path: PagePath,
    /// Canonical HTTPS source URL, validated by [`validate_mirror_source_url`].
    pub source_url: String,
}

/// The optional signed provenance map of a mirrored site (ADR-0019, pages-mirroring.md §5.1).
///
/// It is encoded as the additive manifest-body key `mirror`, after `assets`, and is covered by the
/// body hash and therefore by the existing manifest signature. A manifest without the key is
/// byte-identical to v0.8. `operator` is the display label of the mirroring bridge, `sanitizer` is
/// the sanitizer profile id, and `pages` carries exactly one [`MirrorPage`] per manifest page
/// entry, sorted by path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorMetadata {
    /// Operator display label, 1–64 characters.
    pub operator: String,
    /// Sanitizer profile id, 1–32 characters (v0.9: `omp-mirror-html/1`).
    pub sanitizer: String,
    /// Per-page provenance: exactly one entry per manifest page, sorted by path.
    pub pages: Vec<MirrorPage>,
}

impl MirrorMetadata {
    /// Validate this provenance map against the manifest's page entries.
    ///
    /// Enforces pages-mirroring.md §5.1: bounded, text-safe `operator` and `sanitizer` labels;
    /// exactly one [`MirrorPage`] per manifest page path; no duplicates; sorted UTF-8 path order;
    /// a syntactically valid HTTPS `source_url`; and an encoded `mirror` map of at most
    /// [`limits::MAX_MIRROR_MAP_BYTES`]. [`ManifestBody::validate`] calls this on both the signing
    /// and verification paths.
    pub fn validate(&self, pages: &[PageEntry]) -> Result<()> {
        if self.operator.is_empty() {
            return Err(Error::Malformed("mirror operator label is empty"));
        }
        if self.sanitizer.is_empty() {
            return Err(Error::Malformed("mirror sanitizer profile is empty"));
        }
        check_text(&self.operator, limits::MAX_MIRROR_OPERATOR_CHARS)?;
        check_text(&self.sanitizer, limits::MAX_MIRROR_SANITIZER_CHARS)?;

        let mut previous: Option<&str> = None;
        for mirror_page in &self.pages {
            // The signed map is not re-sorted by a verifier: the packer must emit paths in
            // ascending UTF-8 byte order (PagePath is ASCII, so string order is byte order).
            if let Some(previous) = previous {
                if mirror_page.path.as_str() <= previous {
                    return Err(Error::Malformed(
                        "mirror pages are not sorted by path or contain a duplicate",
                    ));
                }
            }
            previous = Some(mirror_page.path.as_str());
            if !pages.iter().any(|page| page.path == mirror_page.path) {
                return Err(Error::Malformed(
                    "mirror page path is not in the manifest page list",
                ));
            }
            validate_mirror_source_url(&mirror_page.source_url)?;
        }
        if self.pages.len() != pages.len() {
            return Err(Error::Malformed(
                "mirror pages do not cover the manifest page list exactly",
            ));
        }
        let encoded = cbor_bytes(self);
        if encoded.len() > limits::MAX_MIRROR_MAP_BYTES {
            return Err(Error::PayloadTooLarge {
                size: encoded.len(),
                max: limits::MAX_MIRROR_MAP_BYTES,
            });
        }
        Ok(())
    }

    /// The validated source URL for `path`, if this map covers that page.
    pub fn source_url(&self, path: &PagePath) -> Option<&str> {
        self.pages
            .iter()
            .find(|entry| &entry.path == path)
            .map(|entry| entry.source_url.as_str())
    }
}

/// Validate one mirror source URL for signed provenance (ADR-0019, pages-mirroring.md §5.1).
///
/// Accepts exactly `https://<host>[:443][/path]`: a lowercase ASCII host, an optional explicit
/// port 443, no userinfo/credentials, no query and no fragment, at most
/// [`limits::MAX_MIRROR_SOURCE_URL_BYTES`] bytes and no control, bidi, whitespace or non-ASCII
/// characters. The URL is provenance only; allowlist matching, DNS resolution and private-address
/// rejection are fetch-time policy (pages-mirroring.md §3.2), not part of this IO-free check.
pub fn validate_mirror_source_url(url: &str) -> Result<()> {
    if url.len() > limits::MAX_MIRROR_SOURCE_URL_BYTES {
        return Err(Error::Malformed(
            "mirror source URL is longer than 256 bytes",
        ));
    }
    check_text_safety(url)?;
    if !url.is_ascii() {
        return Err(Error::Malformed("mirror source URL must be ASCII"));
    }
    if url.bytes().any(|byte| byte.is_ascii_whitespace()) {
        return Err(Error::Malformed("mirror source URL contains whitespace"));
    }
    let Some(rest) = url.strip_prefix("https://") else {
        return Err(Error::Malformed("mirror source URL must use https"));
    };
    if rest.contains('?') {
        return Err(Error::Malformed(
            "mirror source URL must not contain a query",
        ));
    }
    if rest.contains('#') {
        return Err(Error::Malformed(
            "mirror source URL must not contain a fragment",
        ));
    }
    let authority = rest
        .split_once('/')
        .map_or(rest, |(authority, _)| authority);
    if authority.is_empty() {
        return Err(Error::Malformed("mirror source URL has no host"));
    }
    if authority.contains('@') {
        return Err(Error::Malformed(
            "mirror source URL must not contain userinfo",
        ));
    }
    let host = match authority.strip_prefix('[') {
        Some(bracketed) => {
            let Some((host, after)) = bracketed.split_once(']') else {
                return Err(Error::Malformed(
                    "mirror source URL has an unterminated IPv6 host",
                ));
            };
            if !after.is_empty() && after != ":443" {
                return Err(Error::Malformed("mirror source URL must use port 443"));
            }
            if host.is_empty()
                || !host
                    .bytes()
                    .all(|byte| byte.is_ascii_hexdigit() || matches!(byte, b':' | b'.'))
            {
                return Err(Error::Malformed(
                    "mirror source URL has an invalid IPv6 host",
                ));
            }
            host
        }
        None => match authority.rsplit_once(':') {
            Some((host, port)) => {
                if port != "443" {
                    return Err(Error::Malformed("mirror source URL must use port 443"));
                }
                host
            }
            None => authority,
        },
    };
    validate_mirror_host(host)
}

/// Validate the canonical lowercase DNS host of a mirror source URL.
fn validate_mirror_host(host: &str) -> Result<()> {
    if host.is_empty() {
        return Err(Error::Malformed("mirror source URL has no host"));
    }
    if host.len() > 253 {
        return Err(Error::Malformed("mirror source URL host is too long"));
    }
    if host.bytes().any(|byte| byte.is_ascii_uppercase()) {
        return Err(Error::Malformed("mirror source URL host must be lowercase"));
    }
    for label in host.split('.') {
        if label.is_empty() {
            return Err(Error::Malformed(
                "mirror source URL host has an empty label",
            ));
        }
        if label.len() > 63 {
            return Err(Error::Malformed(
                "mirror source URL host label is longer than 63 characters",
            ));
        }
        if label.starts_with('-') || label.ends_with('-') {
            return Err(Error::Malformed(
                "mirror source URL host label must not start or end with a hyphen",
            ));
        }
        if !label
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
        {
            return Err(Error::Malformed(
                "mirror source URL host has an invalid character",
            ));
        }
    }
    Ok(())
}

/// A site manifest body, signed through [`ManifestBody::sign`] (pages.md §5.2/§5.3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestBody {
    /// Manifest format version; must be [`MANIFEST_FORMAT_VERSION`].
    pub v: u32,
    /// Full 32-byte Ed25519 public key of the site; it signs this body.
    pub site: SiteKey,
    /// Monotonic per-site version, used for rollback and equivocation checks.
    pub version: u64,
    /// Author-asserted update time in Unix milliseconds; display metadata only.
    pub updated_ms: u64,
    /// Root page path; it must appear in `pages`.
    pub index: PagePath,
    /// Optional home-channel hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub channel: Option<ChannelHint>,
    /// Page entries, at most [`limits::MAX_PAGES_PER_SITE`].
    pub pages: Vec<PageEntry>,
    /// Asset entries, at most [`limits::MAX_ASSETS_PER_SITE`]; empty in v0.8.
    pub assets: Vec<AssetEntry>,
    /// Optional signed mirror provenance (ADR-0019, pages-mirroring.md §5.1).
    ///
    /// Encoded last, after `assets`, and omitted entirely when `None`, so authored and v0.8
    /// manifests remain byte-identical. Present only on a mirror site.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mirror: Option<MirrorMetadata>,
}

impl ManifestBody {
    /// Create a manifest body with no channel hint, no assets and no mirror provenance.
    pub fn new(
        site: SiteKey,
        version: u64,
        updated_ms: u64,
        index: PagePath,
        pages: Vec<PageEntry>,
    ) -> Self {
        Self {
            v: MANIFEST_FORMAT_VERSION,
            site,
            version,
            updated_ms,
            index,
            channel: None,
            pages,
            assets: Vec::new(),
            mirror: None,
        }
    }

    /// Validate the manifest structure and the v1 limits from pages.md §5.2.
    pub fn validate(&self) -> Result<()> {
        if self.v != MANIFEST_FORMAT_VERSION {
            return Err(Error::UnsupportedVersion(
                u8::try_from(self.v).unwrap_or(u8::MAX),
            ));
        }
        if self.pages.len() > limits::MAX_PAGES_PER_SITE {
            return Err(Error::Malformed("manifest has more than 8 pages"));
        }
        if self.assets.len() > limits::MAX_ASSETS_PER_SITE {
            return Err(Error::Malformed("manifest has more than 16 assets"));
        }
        let mut paths = HashSet::with_capacity(self.pages.len());
        for page in &self.pages {
            if !paths.insert(page.path.as_str()) {
                return Err(Error::Malformed("manifest has a duplicated page path"));
            }
        }
        if !paths.contains(self.index.as_str()) {
            return Err(Error::Malformed(
                "manifest index page is missing from the page list",
            ));
        }
        let mut asset_blocks = HashSet::with_capacity(self.assets.len());
        let mut asset_bytes = 0usize;
        for asset in &self.assets {
            if !asset_blocks.insert(asset.block) {
                return Err(Error::Malformed("manifest has a duplicated asset block"));
            }
            if !is_image_asset_mime(&asset.mime) {
                return Err(Error::Malformed(
                    "manifest asset MIME is not a supported image type",
                ));
            }
            if asset.size == 0 {
                return Err(Error::Malformed("manifest asset has a zero byte size"));
            }
            if asset.size as usize > limits::MAX_IMAGE_ASSET_BYTES {
                return Err(Error::Malformed(
                    "manifest asset exceeds the 24 KiB per-asset image limit",
                ));
            }
            asset_bytes = asset_bytes.saturating_add(asset.size as usize);
            if asset_bytes > limits::MAX_ASSET_TOTAL_BYTES {
                return Err(Error::Malformed(
                    "manifest assets exceed the total asset size limit",
                ));
            }
        }
        if let Some(mirror) = &self.mirror {
            mirror.validate(&self.pages)?;
        }
        Ok(())
    }

    /// Canonical-CBOR bytes of the body. Sign these exact bytes; the verifier hashes what it
    /// received rather than re-encoding (pages.md §5.3).
    pub fn canonical_bytes(&self) -> Vec<u8> {
        cbor_bytes(self)
    }

    /// Sign this body with the site identity and return the manifest envelope.
    ///
    /// The identity's Ed25519 public key must equal `self.site`.
    pub fn sign(&self, identity: &Identity) -> Result<ManifestEnvelope> {
        self.validate()?;
        if self.site != SiteKey::from_identity(identity) {
            return Err(Error::Malformed(
                "manifest site key does not match the signing identity",
            ));
        }
        let body = self.canonical_bytes();
        let envelope = ManifestEnvelope {
            sig: identity.sign(&manifest_signature_payload(&body)),
            body,
        };
        if envelope.size() > limits::MAX_MANIFEST_ENVELOPE_BYTES {
            return Err(Error::PayloadTooLarge {
                size: envelope.size(),
                max: limits::MAX_MANIFEST_ENVELOPE_BYTES,
            });
        }
        Ok(envelope)
    }

    /// Look up a page entry by path.
    pub fn page(&self, path: &PagePath) -> Option<&PageEntry> {
        self.pages.iter().find(|entry| &entry.path == path)
    }

    /// Look up an asset entry by block id.
    pub fn asset(&self, block: &BlockId) -> Option<&AssetEntry> {
        self.assets.iter().find(|entry| &entry.block == block)
    }

    /// Whether an image block is referenced by the manifest's asset list.
    pub fn allows_image_block(&self, block: &BlockId) -> bool {
        self.asset(block).is_some()
    }
}

/// The signed manifest envelope: the exact body bytes plus the Ed25519 signature.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ManifestEnvelope {
    /// Exact canonical-CBOR body bytes; hashed and signed without re-encoding.
    pub body: Vec<u8>,
    /// Ed25519 signature over [`manifest_signature_payload`] of `body`.
    pub sig: [u8; 64],
}

/// The CBOR shape of [`ManifestEnvelope`]: `{ body: bstr, sig: bstr .size 64 }`.
#[derive(Serialize, Deserialize)]
struct EnvelopeWire {
    #[serde(with = "serde_bytes_vec")]
    body: Vec<u8>,
    #[serde(with = "serde_array64")]
    sig: [u8; 64],
}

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

mod serde_array64 {
    use serde::{Deserializer, Serializer};

    pub fn serialize<S: Serializer>(value: &[u8; 64], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_bytes(value)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<[u8; 64], D::Error> {
        struct BytesVisitor;
        impl<'de> serde::de::Visitor<'de> for BytesVisitor {
            type Value = [u8; 64];

            fn expecting(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.write_str("a 64-byte Ed25519 signature")
            }

            fn visit_bytes<E: serde::de::Error>(self, value: &[u8]) -> Result<[u8; 64], E> {
                value
                    .try_into()
                    .map_err(|_| E::custom("signature must be 64 bytes"))
            }

            fn visit_byte_buf<E: serde::de::Error>(self, value: Vec<u8>) -> Result<[u8; 64], E> {
                self.visit_bytes(&value)
            }
        }
        deserializer.deserialize_bytes(BytesVisitor)
    }
}

impl ManifestEnvelope {
    /// Encode the envelope as canonical CBOR.
    pub fn to_bytes(&self) -> Vec<u8> {
        cbor_bytes(&EnvelopeWire {
            body: self.body.clone(),
            sig: self.sig,
        })
    }

    /// Decode an envelope from CBOR. Unknown keys are tolerated; `body`/`sig` are required.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let wire: EnvelopeWire = cbor_from_bytes(bytes)?;
        Ok(Self {
            body: wire.body,
            sig: wire.sig,
        })
    }

    /// Content address of the envelope bytes (`SHA-256(body bytes)` is [`Self::body_hash`]).
    pub fn envelope_id(&self) -> BlockId {
        block_id(&self.to_bytes())
    }

    /// Content address of the exact body bytes.
    pub fn body_hash(&self) -> BlockId {
        block_id(&self.body)
    }

    /// Encoded envelope size in bytes.
    pub fn size(&self) -> usize {
        self.to_bytes().len()
    }
}

/// A manifest whose signature, site key, format version and structure have been verified.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VerifiedManifest {
    /// Parsed and validated body.
    pub body: ManifestBody,
    /// The exact body bytes that were hashed and signed.
    pub body_bytes: Vec<u8>,
    /// `SHA-256(body_bytes)`.
    pub body_hash: BlockId,
    /// The verified Ed25519 signature.
    pub signature: [u8; 64],
}

/// A cached site version, used to reject rollbacks and same-version equivocation
/// (pages.md §5.4).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CachedManifestVersion {
    /// Highest verified manifest version for the site key.
    pub version: u64,
    /// Hash of the exact body bytes of that manifest.
    pub body_hash: BlockId,
}

/// What a candidate manifest means relative to the cached copy of the same site.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManifestVersionState {
    /// No cached copy: trust on first use, record the verified highest version.
    FirstContact,
    /// Candidate is newer: verify, replace atomically, keep old blocks until unreferenced.
    Newer,
    /// Same version and same body hash: the identical copy, nothing to change.
    SameVersion,
    /// Candidate version is older than the cache: reject as a rollback.
    Rollback,
    /// Same version but different body hash: reject, never overwrite the cached copy.
    Equivocation,
}

impl ManifestVersionState {
    /// Whether the caller may store/render the candidate (rollback and equivocation may not).
    pub fn is_acceptable(self) -> bool {
        matches!(self, Self::FirstContact | Self::Newer | Self::SameVersion)
    }
}

impl VerifiedManifest {
    /// The signed mirror provenance map, or `None` for an authored (v0.8-style) manifest.
    ///
    /// This is the bridge's provenance source: it comes from the verified body, so it is covered
    /// by the signature and must never be replaced by unsigned side data. The signature domain is
    /// still `openmesh/v1/page-manifest || SHA-256(body_bytes)`; this key adds no second domain.
    pub fn mirror(&self) -> Option<&MirrorMetadata> {
        self.body.mirror.as_ref()
    }

    /// Classify this candidate against a cached site version.
    pub fn version_state(&self, cached: Option<&CachedManifestVersion>) -> ManifestVersionState {
        match cached {
            None => ManifestVersionState::FirstContact,
            Some(cached) if self.body.version < cached.version => ManifestVersionState::Rollback,
            Some(cached) if self.body.version > cached.version => ManifestVersionState::Newer,
            Some(cached) if self.body_hash == cached.body_hash => ManifestVersionState::SameVersion,
            Some(_) => ManifestVersionState::Equivocation,
        }
    }

    /// The record a cache should store for this manifest version.
    pub fn cache_record(&self) -> CachedManifestVersion {
        CachedManifestVersion {
            version: self.body.version,
            body_hash: self.body_hash,
        }
    }
}

/// The exact bytes covered by a manifest signature:
/// `"openmesh/v1/page-manifest" || SHA-256(body_bytes)` (25 + 32 = 57 bytes).
pub fn manifest_signature_payload(body_bytes: &[u8]) -> Vec<u8> {
    let mut payload = Vec::with_capacity(MANIFEST_SIGNING_DOMAIN.len() + 32);
    payload.extend_from_slice(MANIFEST_SIGNING_DOMAIN);
    payload.extend_from_slice(&Sha256::digest(body_bytes));
    payload
}

/// Verify a received manifest envelope against the site key from the address.
///
/// Rejects: a malformed/oversized envelope, an unknown manifest version, an address/content
/// site-key mismatch, a structurally invalid body, invalid mirror provenance (ADR-0019), and a
/// bad signature (pages.md §5.4). The signature is checked over `SHA-256` of the exact received
/// body bytes, never a re-encoding. On success, [`VerifiedManifest::mirror`] exposes the signed
/// mirror map (or `None` for an authored manifest) to the bridge.
///
/// Rollback and same-version equivocation need the cached copy; compare the result against
/// [`CachedManifestVersion`] with [`VerifiedManifest::version_state`].
pub fn verify_manifest(envelope_bytes: &[u8], address: &SiteKey) -> Result<VerifiedManifest> {
    if envelope_bytes.len() > limits::MAX_MANIFEST_ENVELOPE_BYTES {
        return Err(Error::PayloadTooLarge {
            size: envelope_bytes.len(),
            max: limits::MAX_MANIFEST_ENVELOPE_BYTES,
        });
    }
    let envelope = ManifestEnvelope::from_bytes(envelope_bytes)?;
    let body: ManifestBody = {
        let probe: VersionProbe = cbor_from_bytes(&envelope.body)?;
        if probe.v != MANIFEST_FORMAT_VERSION {
            return Err(Error::UnsupportedVersion(
                u8::try_from(probe.v).unwrap_or(u8::MAX),
            ));
        }
        cbor_from_bytes(&envelope.body)?
    };
    body.validate()?;
    if body.site != *address {
        return Err(Error::Malformed(
            "manifest site key does not match the address",
        ));
    }
    address.verify(&manifest_signature_payload(&envelope.body), &envelope.sig)?;
    Ok(VerifiedManifest {
        body,
        body_hash: envelope.body_hash(),
        body_bytes: envelope.body,
        signature: envelope.sig,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_identity() -> Identity {
        // Deterministic TEST key (seed 0x54 repeated). Never a real identity.
        Identity::from_seed(&[0x54; 32])
    }

    fn index_path() -> PagePath {
        PagePath::parse("index").unwrap()
    }

    fn sample_page() -> Page {
        Page::new(vec![
            Block::Heading {
                level: 1,
                text: "Trail notes".into(),
            },
            Block::Paragraph {
                text: "Water is available at the hut until 20:00.".into(),
            },
            Block::List {
                variant: ListVariant::Bullet,
                items: vec!["hut".into(), "spring".into(), "ridge".into()],
            },
            Block::Link {
                text: "About this site".into(),
                to: "about".into(),
            },
            Block::Divider,
        ])
    }

    fn sample_manifest(identity: &Identity) -> ManifestBody {
        let page_bytes = sample_page().to_cbor().unwrap();
        ManifestBody::new(
            SiteKey::from_identity(identity),
            7,
            1_767_225_600_000,
            index_path(),
            vec![PageEntry {
                path: index_path(),
                title: "Trail notes".into(),
                block: block_id(&page_bytes),
                size: page_bytes.len() as u32,
            }],
        )
    }

    fn page_with(block: Block) -> Page {
        Page::new(vec![block])
    }

    // --- canonical encoding ------------------------------------------------------------------

    #[test]
    fn canonical_cbor_bytes_are_pinned() {
        let page = Page::new(vec![Block::Divider]);
        let encoded = page.to_cbor().unwrap();
        let expected =
            hex::decode("a261760166626c6f636b7381a164747970656764697669646572").expect("valid hex");
        assert_eq!(encoded, expected);
        // Definite-length items only: the top-level map is a2 (map, 2 items), not bf.
        assert_eq!(encoded[0], 0xa2);
    }

    #[test]
    fn encoding_is_deterministic_and_round_trips() {
        let page = sample_page();
        let cbor = page.to_cbor().unwrap();
        assert_eq!(cbor, page.to_cbor().unwrap());
        let decoded = Page::from_cbor(&cbor).unwrap();
        assert_eq!(decoded, page);
        assert_eq!(decoded.to_cbor().unwrap(), cbor);

        let json = page.to_json().unwrap();
        assert_eq!(json, page.to_json().unwrap());
        let decoded_json = Page::from_json(&json).unwrap();
        assert_eq!(decoded_json, page);
        assert_eq!(decoded_json.to_json().unwrap(), json);

        // JSON and CBOR are different transported bytes, hence different block ids.
        assert_ne!(block_id(&json), block_id(&cbor));
        assert_eq!(page.block_id(PageEncoding::Cbor).unwrap(), block_id(&cbor));
        assert_eq!(page.block_id(PageEncoding::Json).unwrap(), block_id(&json));
    }

    #[test]
    fn json_field_order_and_cbor_keys_match_the_schema() {
        let page = Page::new(vec![Block::Heading {
            level: 2,
            text: "Hi".into(),
        }]);
        let json = String::from_utf8(page.to_json().unwrap()).unwrap();
        assert_eq!(
            json,
            r#"{"v":1,"blocks":[{"type":"heading","level":2,"text":"Hi"}]}"#
        );
        let cbor = page.to_cbor().unwrap();
        // map(2) { "v": 1, "blocks": [ map(3) { "type": "heading", "level": 2, "text": "Hi" } ] }
        assert_eq!(cbor[0], 0xa2);
    }

    #[test]
    fn encoded_len_and_target_helpers_work() {
        let page = sample_page();
        assert_eq!(
            page.encoded_len(PageEncoding::Cbor).unwrap(),
            page.to_cbor().unwrap().len()
        );
        assert!(page.is_within_target(PageEncoding::Cbor).unwrap());
    }

    #[test]
    fn unknown_version_is_rejected_before_block_decoding() {
        let json = br#"{"v":2,"blocks":[{"type":"future-widget"}]}"#;
        assert!(matches!(
            Page::from_json(json),
            Err(Error::UnsupportedVersion(2))
        ));
        let value: serde_json::Value = serde_json::from_slice(json).unwrap();
        let cbor = cbor_bytes(&value);
        assert!(matches!(
            Page::from_cbor(&cbor),
            Err(Error::UnsupportedVersion(2))
        ));
    }

    #[test]
    fn unknown_block_types_are_skipped_and_counted() {
        let json = br#"{"v":1,"blocks":[
            {"type":"paragraph","text":"supported"},
            {"type":"future-widget","payload":{"nested":[1,2,3]}},
            {"type":"future-widget-2"}
        ]}"#;
        let page = Page::from_json(json).unwrap();
        assert_eq!(page.unsupported_blocks(), 2);
        assert_eq!(page.blocks.len(), 3);
        // Unknown types can never be re-encoded into a canonical document by a packer.
        assert!(page.validate().is_err());
        assert!(page.to_cbor().is_err());

        // The same document as raw CBOR (unknown fields are not interpreted).
        let value: serde_json::Value = serde_json::from_slice(json).unwrap();
        let page = Page::from_cbor(&cbor_bytes(&value)).unwrap();
        assert_eq!(page.unsupported_blocks(), 2);
    }

    #[test]
    fn unknown_keys_inside_a_known_version_are_tolerated() {
        let json = br#"{"v":1,"blocks":[
            {"type":"paragraph","text":"ok","future_field":true}
        ],"future_top_level":{"x":1}}"#;
        let page = Page::from_json(json).unwrap();
        assert!(page.validate().is_ok());
        assert_eq!(page.blocks.len(), 1);
    }

    // --- text safety and limits --------------------------------------------------------------

    #[test]
    fn forbidden_text_characters_are_rejected() {
        for forbidden in [
            '\u{0000}', '\u{0001}', '\u{0008}', '\u{000B}', '\u{000C}', '\u{001F}', '\u{007F}',
            '\u{0085}', '\u{009F}', '\u{061C}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202E}',
            '\u{2066}', '\u{2069}',
        ] {
            let text = format!("before{forbidden}after");
            let page = page_with(Block::Paragraph { text: text.clone() });
            assert!(
                page.validate().is_err(),
                "U+{:04X} must be rejected",
                forbidden as u32
            );
            let cbor = cbor_bytes(&serde_json::json!({
                "v": 1,
                "blocks": [{"type": "paragraph", "text": text}],
            }));
            assert!(
                Page::from_cbor(&cbor).is_err(),
                "CBOR decoder must reject U+{:04X}",
                forbidden as u32
            );
            assert!(
                Page::from_json(
                    serde_json::to_vec(&serde_json::json!({
                        "v": 1,
                        "blocks": [{"type": "paragraph", "text": text}],
                    }))
                    .unwrap()
                    .as_slice()
                )
                .is_err(),
                "JSON decoder must reject U+{:04X}",
                forbidden as u32
            );
        }
        // Newlines and tabs are the allowed C0 controls; ordinary Unicode is fine.
        let ok = page_with(Block::Paragraph {
            text: "line one\nline two\tindented — café 🛰".into(),
        });
        assert!(ok.validate().is_ok());
        assert!(Page::from_json(&ok.to_json().unwrap()).is_ok());
    }

    #[test]
    fn per_block_limits_are_enforced() {
        let long = |n: usize| "x".repeat(n);
        let over_limit = [
            Block::Heading {
                level: 0,
                text: "bad level".into(),
            },
            Block::Heading {
                level: 5,
                text: "bad level".into(),
            },
            Block::Heading {
                level: 1,
                text: long(limits::MAX_HEADING_CHARS + 1),
            },
            Block::Paragraph {
                text: long(limits::MAX_PARAGRAPH_CHARS + 1),
            },
            Block::List {
                variant: ListVariant::Number,
                items: vec!["item".into(); limits::MAX_LIST_ITEMS + 1],
            },
            Block::List {
                variant: ListVariant::Bullet,
                items: vec![long(limits::MAX_LIST_ITEM_CHARS + 1)],
            },
            Block::Quote {
                text: long(limits::MAX_QUOTE_CHARS + 1),
                attribution: None,
            },
            Block::Quote {
                text: "ok".into(),
                attribution: Some(long(limits::MAX_ATTRIBUTION_CHARS + 1)),
            },
            Block::Code {
                text: long(limits::MAX_CODE_CHARS + 1),
                lang: None,
            },
            Block::Code {
                text: "ok".into(),
                lang: Some(long(limits::MAX_CODE_LANG_CHARS + 1)),
            },
            Block::Table {
                columns: vec!["only one".into()],
                rows: vec![vec!["cell".into()]],
            },
            Block::Table {
                columns: vec![long(limits::MAX_TABLE_CELL_CHARS + 1), "b".into()],
                rows: vec![vec!["x".into(), "y".into()]],
            },
            Block::Table {
                columns: vec!["a".into(), "b".into()],
                rows: vec![vec!["x".into()]; limits::MAX_TABLE_ROWS + 1],
            },
            Block::Table {
                columns: vec!["a".into(), "b".into()],
                rows: vec![vec!["only one cell".into()]],
            },
            Block::Image {
                block: block_id(b"asset"),
                alt: long(limits::MAX_IMAGE_ALT_CHARS + 1),
                caption: None,
            },
            Block::Link {
                text: long(limits::MAX_LINK_TEXT_CHARS + 1),
                to: "index".into(),
            },
            Block::Callout {
                variant: CalloutVariant::Info,
                title: Some(long(limits::MAX_CALLOUT_TITLE_CHARS + 1)),
                text: "ok".into(),
            },
            Block::Callout {
                variant: CalloutVariant::Tip,
                title: None,
                text: long(limits::MAX_CALLOUT_TEXT_CHARS + 1),
            },
        ];
        for block in over_limit {
            let page = page_with(block.clone());
            assert!(page.validate().is_err(), "{block:?} must be rejected");
        }

        // A page at the block limit is accepted; one over is rejected.
        let mut blocks = vec![Block::Divider; limits::MAX_BLOCKS_PER_PAGE];
        assert!(Page::new(blocks.clone()).validate().is_ok());
        blocks.push(Block::Divider);
        assert!(Page::new(blocks).validate().is_err());
    }

    #[test]
    fn table_rows_must_match_columns() {
        let page = page_with(Block::Table {
            columns: vec!["a".into(), "b".into()],
            rows: vec![vec!["x".into(), "y".into()]],
        });
        assert!(page.validate().is_ok());
    }

    #[test]
    fn image_block_caption_only_needs_text_safety() {
        // The contract sets no caption character limit.
        let page = page_with(Block::Image {
            block: block_id(b"asset"),
            alt: "alt".into(),
            caption: Some("c".repeat(500)),
        });
        assert!(page.validate().is_ok());
        let page = page_with(Block::Image {
            block: block_id(b"asset"),
            alt: "alt".into(),
            caption: Some("bad\u{202E}caption".into()),
        });
        assert!(page.validate().is_err());
    }

    // --- links and addresses ----------------------------------------------------------------

    #[test]
    fn link_targets_allow_only_same_site_paths_and_om_addresses() {
        let site = SiteKey::from_identity(&test_identity()).to_hex();
        for allowed in [
            "index".to_owned(),
            "notes/2026".to_owned(),
            format!("om://{site}"),
            format!("om://{site}/about"),
            format!("om://{site}/"),
        ] {
            let page = page_with(Block::Link {
                text: "go".into(),
                to: allowed.clone(),
            });
            assert!(page.validate().is_ok(), "{allowed} must be allowed");
        }
        for blocked in [
            "https://example.com",
            "http://example.com",
            "javascript:alert(1)",
            "data:text/html,<script>",
            "blob:https://example.com/x",
            "//example.com",
            "index?x=1",
            "index#frag",
            "..",
            ".hidden",
        ] {
            let page = page_with(Block::Link {
                text: "go".into(),
                to: blocked.into(),
            });
            assert!(page.validate().is_err(), "{blocked} must be a pack error");
        }
    }

    #[test]
    fn readers_report_blocked_links_without_failing() {
        let json = br#"{"v":1,"blocks":[
            {"type":"link","text":"web","to":"https://example.com"},
            {"type":"paragraph","text":"plain text https://example.com is not a link"}
        ]}"#;
        let page = Page::from_json(json).unwrap();
        assert_eq!(page.blocked_links(), vec![0]);
        assert!(page.validate().is_err());
    }

    #[test]
    fn site_keys_are_full_32_byte_ed25519_keys_in_lowercase_hex() {
        let identity = test_identity();
        let key = SiteKey::from_identity(&identity);
        let hex_key = key.to_hex();
        assert_eq!(hex_key.len(), 64);
        assert!(hex_key.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(hex_key, hex_key.to_lowercase());
        assert_eq!(SiteKey::from_hex(&hex_key).unwrap(), key);
        // Normalization: whitespace-trimmed and case-insensitive input.
        assert_eq!(
            SiteKey::from_hex(&format!("  {}  ", hex_key.to_uppercase())).unwrap(),
            key
        );
        assert_eq!(key.short_hex(), format!("{}…", &hex_key[..8]));
        for rejected in [
            "",
            "0x0000000000000000000000000000000000000000000000000000000000000000",
            "abcd",
            "zz00000000000000000000000000000000000000000000000000000000000000",
        ] {
            assert!(SiteKey::from_hex(rejected).is_err(), "{rejected:?}");
        }
    }

    #[test]
    fn page_path_grammar_is_enforced() {
        for valid in ["index", "about", "notes/2026", "a-b_c.d/e"] {
            assert!(PagePath::parse(valid).is_ok(), "{valid}");
        }
        for invalid in [
            "",
            "/index",
            "index/",
            "a//b",
            "../etc",
            ".hidden",
            "a/../b",
            "UPPER",
            "with space",
            "percent%20",
            "query?x",
            "fragment#x",
            &"a".repeat(65)[..],
            &format!("{}/x", "a".repeat(33)),
        ] {
            assert!(PagePath::parse(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn addresses_parse_and_normalize() {
        let key = SiteKey::from_identity(&test_identity());
        let hex_key = key.to_hex();
        let address =
            PageAddress::parse(&format!("om://{}/about", hex_key.to_uppercase())).unwrap();
        assert_eq!(
            address,
            PageAddress {
                site: key,
                path: Some(PagePath::parse("about").unwrap())
            }
        );
        assert_eq!(address.to_canonical(), format!("om://{hex_key}/about"));
        assert_eq!(address.resolve(&index_path()).as_str(), "about");

        for bare in [format!("om://{hex_key}"), format!("om://{hex_key}/")] {
            let address = PageAddress::parse(&bare).unwrap();
            assert_eq!(address.path, None);
            assert_eq!(address.resolve(&index_path()).as_str(), "index");
            assert_eq!(address.to_canonical(), format!("om://{hex_key}"));
        }

        assert!(PageAddress::parse(&format!("https://{hex_key}/about")).is_err());
        assert!(PageAddress::parse(&format!("om://{hex_key}//about")).is_err());
        assert!(PageAddress::parse(&format!("om://{hex_key}/about/")).is_err());
        assert!(PageAddress::parse(&format!("om://{}/about", &hex_key[..32])).is_err());
        assert!(PageAddress::parse(&format!("om://0x{hex_key}/about")).is_err());
        assert!(PageAddress::parse(&format!("om://{hex_key}/{}", "a".repeat(65))).is_err());
    }

    #[test]
    fn parse_link_target_returns_typed_targets() {
        let key = SiteKey::from_identity(&test_identity());
        assert_eq!(
            parse_link_target("about").unwrap(),
            LinkTarget::Page(PagePath::parse("about").unwrap())
        );
        match parse_link_target(&format!("om://{}/about", key.to_hex())).unwrap() {
            LinkTarget::Site(address) => {
                assert_eq!(address.site, key);
                assert_eq!(address.path.unwrap().as_str(), "about");
            }
            other => panic!("expected a site target, got {other:?}"),
        }
        assert!(parse_link_target("https://example.com").is_err());
    }

    #[test]
    fn mime_types_are_routed_to_the_page_store() {
        assert!(is_page_mime(MIME_PAGE_MANIFEST_CBOR));
        assert!(is_page_mime(MIME_PAGE_CBOR));
        assert!(is_page_mime(MIME_PAGE_JSON));
        assert!(is_page_mime(MIME_PAGE_BUNDLE_CBOR));
        assert!(!is_page_mime("image/jpeg"));
        assert!(!is_page_mime("text/plain"));
        assert_eq!(PageEncoding::Cbor.mime(), MIME_PAGE_CBOR);
        assert_eq!(PageEncoding::Json.mime(), MIME_PAGE_JSON);
        assert_eq!(
            PageEncoding::from_mime(MIME_PAGE_CBOR).unwrap(),
            PageEncoding::Cbor
        );
        assert!(PageEncoding::from_mime(MIME_PAGE_MANIFEST_CBOR).is_err());
    }

    // --- block ids --------------------------------------------------------------------------

    #[test]
    fn block_ids_and_verification_are_pinned_to_exact_bytes() {
        let bytes = sample_page().to_cbor().unwrap();
        let id = block_id(&bytes);
        assert_eq!(id, block_id(&bytes));
        assert_eq!(id.to_hex().len(), 64);
        assert_eq!(BlockId::from_hex(&id.to_hex()).unwrap(), id);
        verify_block(&bytes, &id).unwrap();

        let mut tampered = bytes.clone();
        tampered[0] ^= 0xFF;
        assert!(verify_block(&tampered, &id).is_err());
    }

    // --- manifest ---------------------------------------------------------------------------

    #[test]
    fn manifest_signing_domain_is_exact() {
        let body_bytes = sample_manifest(&test_identity()).canonical_bytes();
        let payload = manifest_signature_payload(&body_bytes);
        assert_eq!(payload.len(), 25 + 32);
        assert_eq!(&payload[..25], MANIFEST_SIGNING_DOMAIN);
        assert_eq!(payload[..25], *b"openmesh/v1/page-manifest");
        assert_eq!(&payload[25..], &Sha256::digest(&body_bytes)[..]);

        // Cross-check the domain against a raw Ed25519 verification.
        let identity = test_identity();
        let envelope = sample_manifest(&identity).sign(&identity).unwrap();
        let key = VerifyingKey::from_bytes(&SiteKey::from_identity(&identity).0).unwrap();
        key.verify(&payload, &Signature::from_bytes(&envelope.sig))
            .expect("signature over the pinned domain payload");
    }

    #[test]
    fn manifest_sign_verify_round_trip() {
        let identity = test_identity();
        let body = sample_manifest(&identity);
        let envelope = body.sign(&identity).unwrap();
        assert_eq!(envelope.body, body.canonical_bytes());
        assert_eq!(envelope.envelope_id(), block_id(&envelope.to_bytes()));
        assert!(envelope.size() <= limits::MAX_MANIFEST_ENVELOPE_BYTES);

        let site = SiteKey::from_identity(&identity);
        let verified = verify_manifest(&envelope.to_bytes(), &site).unwrap();
        assert_eq!(verified.body, body);
        assert_eq!(verified.body_hash, envelope.body_hash());
        assert_eq!(verified.signature, envelope.sig);
        assert_eq!(
            verified.version_state(None),
            ManifestVersionState::FirstContact
        );
        assert_eq!(
            verified.version_state(Some(&verified.cache_record())),
            ManifestVersionState::SameVersion
        );
    }

    #[test]
    fn manifest_channel_hint_is_an_optional_8_byte_cbor_string() {
        let identity = test_identity();
        let mut body = sample_manifest(&identity);
        body.channel = Some(ChannelHint::from_bytes([0xAB; 8]));
        let envelope = body.sign(&identity).unwrap();
        // bstr(8) is 0x48 followed by 8 bytes; the hint is never a CBOR text string.
        let hint = [0xABu8; 8];
        let needle = [vec![0x48], hint.to_vec()].concat();
        assert!(
            envelope
                .body
                .windows(needle.len())
                .any(|window| window == needle)
        );
        let verified =
            verify_manifest(&envelope.to_bytes(), &SiteKey::from_identity(&identity)).unwrap();
        assert_eq!(
            verified.body.channel,
            Some(ChannelHint::from_bytes([0xAB; 8]))
        );

        // JSON rendering is a hex string.
        let json = serde_json::to_value(&body).unwrap();
        assert_eq!(json["channel"], serde_json::json!("abababababababab"));
    }

    #[test]
    fn manifest_tampering_is_rejected() {
        let identity = test_identity();
        let site = SiteKey::from_identity(&identity);
        let body = sample_manifest(&identity);
        let envelope = body.sign(&identity).unwrap();

        // Tampered signature.
        let mut bad_sig = envelope.clone();
        bad_sig.sig[0] ^= 0x01;
        assert!(matches!(
            verify_manifest(&bad_sig.to_bytes(), &site),
            Err(Error::Signature)
        ));

        // Tampered body (a valid re-encoding with a changed version, no valid signature).
        let mut other_version = body.clone();
        other_version.version += 1;
        let tampered = ManifestEnvelope {
            body: other_version.canonical_bytes(),
            sig: envelope.sig,
        };
        assert!(matches!(
            verify_manifest(&tampered.to_bytes(), &site),
            Err(Error::Signature)
        ));

        // Wrong address key: the manifest is signed by the first key, so the second address must
        // reject it.
        let other_identity = Identity::from_seed(&[0x11; 32]);
        let other_site = SiteKey::from_identity(&other_identity);
        assert!(verify_manifest(&envelope.to_bytes(), &other_site).is_err());

        // A body that claims a different site key is rejected even if it is self-consistently
        // signed by that other key.
        let mut other_body = body.clone();
        other_body.site = other_site;
        let other_envelope = other_body.sign(&other_identity).unwrap();
        assert!(verify_manifest(&other_envelope.to_bytes(), &site).is_err());
    }

    #[test]
    fn manifest_unknown_keys_are_tolerated_by_verifiers() {
        // A future manifest version may add keys and still verify: the signature covers the
        // exact received body bytes and the verifier does not re-encode (pages.md §5.3).
        let identity = test_identity();
        let site = SiteKey::from_identity(&identity);
        let body = sample_manifest(&identity);
        let body_bytes = body.canonical_bytes();
        let mut value: ciborium::Value = cbor_from_bytes(&body_bytes).unwrap();
        match &mut value {
            ciborium::Value::Map(entries) => entries.push((
                ciborium::Value::Text("future_key".into()),
                ciborium::Value::Integer(42.into()),
            )),
            other => panic!("manifest body is not a CBOR map: {other:?}"),
        }
        let extended = cbor_bytes(&value);
        assert_ne!(extended, body_bytes);
        let envelope = ManifestEnvelope {
            sig: identity.sign(&manifest_signature_payload(&extended)),
            body: extended,
        };
        let verified = verify_manifest(&envelope.to_bytes(), &site).unwrap();
        assert_eq!(verified.body, body);
        assert_ne!(verified.body_hash, block_id(&body_bytes));
    }

    #[test]
    fn manifest_unknown_version_is_rejected() {
        let identity = test_identity();
        let mut body = sample_manifest(&identity);
        body.v = 2;
        let envelope = ManifestEnvelope {
            body: body.canonical_bytes(),
            sig: [0u8; 64],
        };
        assert!(matches!(
            verify_manifest(&envelope.to_bytes(), &SiteKey::from_identity(&identity)),
            Err(Error::UnsupportedVersion(2))
        ));
    }

    #[test]
    fn manifest_structure_limits_are_enforced() {
        let identity = test_identity();
        let site = SiteKey::from_identity(&identity);
        let page_bytes = sample_page().to_cbor().unwrap();
        let entry = |path: &str| PageEntry {
            path: PagePath::parse(path).unwrap(),
            title: path.into(),
            block: block_id(&page_bytes),
            size: page_bytes.len() as u32,
        };
        let manifest = |pages: Vec<PageEntry>, index: &str| {
            ManifestBody::new(site, 1, 0, PagePath::parse(index).unwrap(), pages)
        };

        assert!(manifest(vec![entry("index")], "index").validate().is_ok());
        // Missing index page.
        assert!(manifest(vec![entry("about")], "index").validate().is_err());
        // Duplicate paths.
        assert!(
            manifest(vec![entry("index"), entry("index")], "index")
                .validate()
                .is_err()
        );
        // Too many pages.
        let pages: Vec<PageEntry> = (0..=limits::MAX_PAGES_PER_SITE)
            .map(|n| entry(&format!("p{n}")))
            .collect();
        assert!(manifest(pages, "p0").validate().is_err());

        // Too many assets.
        let mut body = manifest(vec![entry("index")], "index");
        body.assets = (0..=limits::MAX_ASSETS_PER_SITE)
            .map(|_| AssetEntry {
                block: block_id(b"asset"),
                mime: "image/png".into(),
                size: 5,
            })
            .collect();
        assert!(body.validate().is_err());
    }

    #[test]
    fn manifest_hard_size_cap_is_enforced_on_sign() {
        let identity = test_identity();
        let page_bytes = sample_page().to_cbor().unwrap();
        let pages: Vec<PageEntry> = (0..limits::MAX_PAGES_PER_SITE)
            .map(|n| PageEntry {
                path: PagePath::parse(&format!("page{n}")).unwrap(),
                title: "t".repeat(400),
                block: block_id(&page_bytes),
                size: page_bytes.len() as u32,
            })
            .collect();
        let body = ManifestBody::new(
            SiteKey::from_identity(&identity),
            1,
            0,
            PagePath::parse("page0").unwrap(),
            pages,
        );
        assert!(body.validate().is_ok());
        assert!(matches!(
            body.sign(&identity),
            Err(Error::PayloadTooLarge { .. })
        ));

        // The verifier rejects an oversized envelope before parsing it.
        let mut oversized = vec![0u8; limits::MAX_MANIFEST_ENVELOPE_BYTES + 1];
        oversized[0] = 0xa2;
        assert!(matches!(
            verify_manifest(&oversized, &SiteKey::from_identity(&identity)),
            Err(Error::PayloadTooLarge { .. })
        ));
    }

    #[test]
    fn sign_rejects_a_mismatched_site_key() {
        let identity = test_identity();
        let mut body = sample_manifest(&identity);
        body.site = SiteKey::from_identity(&Identity::from_seed(&[0x33; 32]));
        assert!(body.sign(&identity).is_err());
    }

    #[test]
    fn version_rules_reject_rollbacks_and_equivocation() {
        let identity = test_identity();
        let site = SiteKey::from_identity(&identity);
        let signed = |version: u64, updated_ms: u64| {
            let mut body = sample_manifest(&identity);
            body.version = version;
            body.updated_ms = updated_ms;
            let envelope = body.sign(&identity).unwrap();
            verify_manifest(&envelope.to_bytes(), &site).unwrap()
        };
        let v7 = signed(7, 1_000);
        let v8 = signed(8, 2_000);
        let v6 = signed(6, 3_000);
        let v7_other = signed(7, 9_999);

        assert_eq!(
            v8.version_state(Some(&v7.cache_record())),
            ManifestVersionState::Newer
        );
        assert!(v8.version_state(Some(&v7.cache_record())).is_acceptable());
        assert_eq!(
            v6.version_state(Some(&v7.cache_record())),
            ManifestVersionState::Rollback
        );
        assert!(!v6.version_state(Some(&v7.cache_record())).is_acceptable());
        assert_eq!(
            v7_other.version_state(Some(&v7.cache_record())),
            ManifestVersionState::Equivocation
        );
        assert!(
            !v7_other
                .version_state(Some(&v7.cache_record()))
                .is_acceptable()
        );
        assert_eq!(
            v7.version_state(Some(&v7.cache_record())),
            ManifestVersionState::SameVersion
        );
    }

    #[test]
    fn image_assets_are_allowed_when_signed_and_bounded() {
        let identity = test_identity();
        let image_bytes = b"deterministic test image bytes";
        let image_block = block_id(image_bytes);
        let image_page = page_with(Block::Image {
            block: image_block,
            alt: "ridge".into(),
            caption: Some("Ridge map".into()),
        });
        let mut body = sample_manifest(&identity);
        body.assets = vec![AssetEntry {
            block: image_block,
            mime: "image/png".into(),
            size: image_bytes.len() as u32,
        }];

        body.validate().expect("a listed image asset is valid");
        validate_page_against_manifest(&image_page, &body).expect("image block is listed");
        validate_pack(&image_page, &body, limits::MAX_IMAGE_ASSET_BYTES).expect("v0.9 image pack");
        validate_pack(&image_page, &body, image_bytes.len()).expect("fits the profile cap");

        // A v0.8 manifest with no assets still packs exactly as before.
        validate_pack(
            &sample_page(),
            &sample_manifest(&identity),
            limits::MAX_IMAGE_ASSET_BYTES,
        )
        .expect("v0.8 manifests without assets still verify and pack");
    }

    #[test]
    fn image_assets_reject_unlisted_bad_mime_and_oversize_entries() {
        let identity = test_identity();
        let image_bytes = b"deterministic test image bytes";
        let image_block = block_id(image_bytes);
        let image_page = page_with(Block::Image {
            block: image_block,
            alt: "ridge".into(),
            caption: None,
        });
        let asset = AssetEntry {
            block: image_block,
            mime: "image/png".into(),
            size: image_bytes.len() as u32,
        };

        // The page references a block the signed manifest does not list.
        let mut unlisted = sample_manifest(&identity);
        assert!(validate_page_against_manifest(&image_page, &unlisted).is_err());
        unlisted.assets = vec![AssetEntry {
            block: block_id(b"another image"),
            ..asset.clone()
        }];
        assert!(validate_page_against_manifest(&image_page, &unlisted).is_err());

        // Only the supported image MIME types are accepted (SVG is not one of them).
        for mime in [
            "image/svg+xml",
            "text/html",
            "application/octet-stream",
            "image/gif",
        ] {
            let mut body = sample_manifest(&identity);
            body.assets = vec![AssetEntry {
                mime: mime.into(),
                ..asset.clone()
            }];
            assert!(body.validate().is_err(), "{mime} must be rejected");
            if let Some(asset) = body.asset(&image_block) {
                assert!(!is_image_asset_mime(&asset.mime), "{mime}");
            }
        }

        // The absolute per-asset limit is the largest profile cap from pages.md §6.2.
        let mut oversized = sample_manifest(&identity);
        oversized.assets = vec![AssetEntry {
            size: (limits::MAX_IMAGE_ASSET_BYTES + 1) as u32,
            ..asset.clone()
        }];
        assert!(oversized.validate().is_err());

        // The packer additionally enforces the requested profile cap (LONG_SLOW is 1 080 B).
        let mut fits_absolute = sample_manifest(&identity);
        fits_absolute.assets = vec![AssetEntry {
            size: 2_000,
            ..asset.clone()
        }];
        fits_absolute
            .validate()
            .expect("2 KiB is below the 24 KiB absolute image ceiling");
        let error = validate_pack(&image_page, &fits_absolute, 1_080)
            .expect_err("the profile cap is enforced at pack time");
        assert!(matches!(error, Error::PayloadTooLarge { max: 1_080, .. }));

        // Count and structural rules.
        let mut too_many = sample_manifest(&identity);
        too_many.assets = (0..=limits::MAX_ASSETS_PER_SITE)
            .map(|index| AssetEntry {
                block: BlockId::from_bytes([index as u8; 32]),
                mime: "image/png".into(),
                size: 1,
            })
            .collect();
        assert!(too_many.validate().is_err());

        let mut duplicate = sample_manifest(&identity);
        duplicate.assets = vec![asset.clone(), asset.clone()];
        assert!(duplicate.validate().is_err());

        let mut zero = sample_manifest(&identity);
        zero.assets = vec![AssetEntry {
            size: 0,
            ..asset.clone()
        }];
        assert!(zero.validate().is_err());
    }

    #[test]
    fn block_hash_verification_rejects_wrong_image_bytes() {
        let image_bytes = b"deterministic test image bytes";
        let image_block = block_id(image_bytes);
        verify_block(image_bytes, &image_block).expect("matching bytes verify");
        let error = verify_block(b"tampered image bytes", &image_block)
            .expect_err("wrong bytes must not verify");
        assert!(error.to_string().contains("hash"));
    }

    // --- mirror provenance (ADR-0019, pages-mirroring.md §5) --------------------------------

    const MIRROR_SANITIZER: &str = "omp-mirror-html/1";
    const MIRROR_SOURCE_URL: &str = "https://example.org/trails/notes";

    /// Deterministic TEST key for mirror fixtures (seed 0x4D repeated, "M" for mirror).
    fn mirror_identity() -> Identity {
        Identity::from_seed(&[0x4D; 32])
    }

    fn mirror_manifest(identity: &Identity) -> ManifestBody {
        let mut body = sample_manifest(identity);
        body.mirror = Some(MirrorMetadata {
            operator: "oslo-backbone".into(),
            sanitizer: MIRROR_SANITIZER.into(),
            pages: vec![MirrorPage {
                path: index_path(),
                source_url: MIRROR_SOURCE_URL.into(),
            }],
        });
        body
    }

    fn with_mirror(base: &ManifestBody, mutate: impl FnOnce(&mut MirrorMetadata)) -> ManifestBody {
        let mut body = base.clone();
        mutate(body.mirror.as_mut().expect("test body has mirror metadata"));
        body
    }

    fn cbor_keys(value: &ciborium::Value) -> Vec<&str> {
        match value {
            ciborium::Value::Map(entries) => entries
                .iter()
                .map(|(key, _)| match key {
                    ciborium::Value::Text(text) => text.as_str(),
                    other => panic!("non-text CBOR map key: {other:?}"),
                })
                .collect(),
            other => panic!("expected a CBOR map, got {other:?}"),
        }
    }

    fn cbor_value<'a>(value: &'a ciborium::Value, key: &str) -> &'a ciborium::Value {
        match value {
            ciborium::Value::Map(entries) => entries
                .iter()
                .find_map(|(candidate, value)| match candidate {
                    ciborium::Value::Text(text) if text == key => Some(value),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("missing CBOR map key {key}")),
            other => panic!("expected a CBOR map, got {other:?}"),
        }
    }

    fn mirror_fixture_dir() -> std::path::PathBuf {
        std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../content/pages/fixtures/mirror-site")
    }

    #[test]
    fn mirror_key_absent_keeps_v08_manifest_bytes_identical() {
        let fixture_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../content/pages/fixtures/text-site");
        let body_bytes = std::fs::read(fixture_dir.join("manifest-body.cbor"))
            .expect("read text-site manifest-body.cbor");
        let envelope_bytes = std::fs::read(fixture_dir.join("manifest-envelope.cbor"))
            .expect("read text-site manifest-envelope.cbor");
        let identity = Identity::from_seed(&[0x54; 32]);
        let site = SiteKey::from_identity(&identity);

        let verified = verify_manifest(&envelope_bytes, &site).expect("v0.8 fixture verifies");
        assert!(verified.mirror().is_none());
        assert!(verified.body.mirror.is_none());

        // Decoding and re-encoding the body reproduces the exact v0.8 signed bytes: the optional
        // field contributes no key when absent.
        assert_eq!(verified.body.canonical_bytes(), body_bytes);
        let resigned = verified
            .body
            .sign(&identity)
            .expect("re-sign the untouched v0.8 body");
        assert_eq!(resigned.body, body_bytes);
        assert_eq!(resigned.to_bytes(), envelope_bytes);
    }

    #[test]
    fn mirror_metadata_round_trips_and_canonical_field_order_is_pinned() {
        let identity = mirror_identity();
        let site = SiteKey::from_identity(&identity);
        let body = mirror_manifest(&identity);
        let envelope = body
            .sign(&identity)
            .expect("TEST-ONLY key signs a mirror manifest");
        let verified =
            verify_manifest(&envelope.to_bytes(), &site).expect("mirror manifest verifies");

        assert_eq!(verified.body, body);
        assert_eq!(verified.mirror(), body.mirror.as_ref());
        let mirror = verified.mirror().expect("mirror metadata is exposed");
        assert_eq!(mirror.operator, "oslo-backbone");
        assert_eq!(mirror.sanitizer, MIRROR_SANITIZER);
        assert_eq!(mirror.source_url(&index_path()), Some(MIRROR_SOURCE_URL));
        assert_eq!(verified.body.canonical_bytes(), envelope.body);
        let first_encoding = body.canonical_bytes();
        let second_encoding = body.canonical_bytes();
        assert_eq!(first_encoding, second_encoding);

        // Canonical CBOR uses schema field order: `mirror` is encoded last, after `assets`, and
        // the nested maps keep the CDDL order from pages-mirroring.md §5.1.
        let value: ciborium::Value = cbor_from_bytes(&envelope.body).expect("body is CBOR");
        assert_eq!(
            cbor_keys(&value),
            vec![
                "v",
                "site",
                "version",
                "updated_ms",
                "index",
                "pages",
                "assets",
                "mirror"
            ]
        );
        let mirror_value = cbor_value(&value, "mirror");
        assert_eq!(
            cbor_keys(mirror_value),
            vec!["operator", "sanitizer", "pages"]
        );
        let pages = match cbor_value(mirror_value, "pages") {
            ciborium::Value::Array(pages) => pages,
            other => panic!("mirror.pages is not an array: {other:?}"),
        };
        assert_eq!(pages.len(), 1);
        assert_eq!(cbor_keys(&pages[0]), vec!["path", "source_url"]);

        // Pin the exact canonical body bytes through their content address.
        assert_eq!(
            block_id(&envelope.body).to_hex(),
            "9eec5c2c148c4ec435ad255be6a94affdf5784c8b0de988486cb5e61a9ce8c16"
        );
    }

    #[test]
    fn mirror_metadata_validation_is_strict() {
        let identity = mirror_identity();
        let base = mirror_manifest(&identity);
        base.validate().expect("baseline mirror manifest is valid");

        let oversized_url = format!("https://example.org/{}", "a".repeat(240));
        let cases = [
            (
                "empty operator",
                with_mirror(&base, |mirror| mirror.operator.clear()),
            ),
            (
                "oversized operator",
                with_mirror(&base, |mirror| {
                    mirror.operator = "o".repeat(limits::MAX_MIRROR_OPERATOR_CHARS + 1);
                }),
            ),
            (
                "control operator",
                with_mirror(&base, |mirror| mirror.operator = "bad\u{1}".into()),
            ),
            (
                "bidi operator",
                with_mirror(&base, |mirror| mirror.operator = "bad\u{202E}".into()),
            ),
            (
                "empty sanitizer",
                with_mirror(&base, |mirror| mirror.sanitizer.clear()),
            ),
            (
                "oversized sanitizer",
                with_mirror(&base, |mirror| {
                    mirror.sanitizer = "s".repeat(limits::MAX_MIRROR_SANITIZER_CHARS + 1);
                }),
            ),
            (
                "control sanitizer",
                with_mirror(&base, |mirror| mirror.sanitizer = "bad\u{7F}".into()),
            ),
            (
                "bidi sanitizer",
                with_mirror(&base, |mirror| mirror.sanitizer = "bad\u{2066}".into()),
            ),
            (
                "http source URL",
                with_mirror(&base, |mirror| {
                    mirror.pages[0].source_url = "http://example.org/trails/notes".into();
                }),
            ),
            (
                "uppercase scheme",
                with_mirror(&base, |mirror| {
                    mirror.pages[0].source_url = "HTTPS://example.org/trails/notes".into();
                }),
            ),
            (
                "query source URL",
                with_mirror(&base, |mirror| {
                    mirror.pages[0].source_url = "https://example.org/trails/notes?q=1".into();
                }),
            ),
            (
                "fragment source URL",
                with_mirror(&base, |mirror| {
                    mirror.pages[0].source_url = "https://example.org/trails/notes#top".into();
                }),
            ),
            (
                "userinfo source URL",
                with_mirror(&base, |mirror| {
                    mirror.pages[0].source_url = "https://user:pass@example.org/notes".into();
                }),
            ),
            (
                "non-443 port",
                with_mirror(&base, |mirror| {
                    mirror.pages[0].source_url = "https://example.org:8443/notes".into();
                }),
            ),
            (
                "uppercase host",
                with_mirror(&base, |mirror| {
                    mirror.pages[0].source_url = "https://Example.org/notes".into();
                }),
            ),
            (
                "whitespace source URL",
                with_mirror(&base, |mirror| {
                    mirror.pages[0].source_url = "https://example.org/trail notes".into();
                }),
            ),
            (
                "newline source URL",
                with_mirror(&base, |mirror| {
                    mirror.pages[0].source_url = "https://example.org/notes\n".into();
                }),
            ),
            (
                "bidi source URL",
                with_mirror(&base, |mirror| {
                    mirror.pages[0].source_url = "https://example.org/notes\u{202E}".into();
                }),
            ),
            (
                "empty host",
                with_mirror(&base, |mirror| {
                    mirror.pages[0].source_url = "https:///notes".into();
                }),
            ),
            (
                "oversized source URL",
                with_mirror(&base, |mirror| {
                    mirror.pages[0].source_url = oversized_url;
                }),
            ),
            (
                "missing mirror page",
                with_mirror(&base, |mirror| mirror.pages.clear()),
            ),
            (
                "extra mirror page",
                with_mirror(&base, |mirror| {
                    mirror.pages.push(MirrorPage {
                        path: PagePath::parse("about").unwrap(),
                        source_url: "https://example.org/about".into(),
                    });
                }),
            ),
        ];
        for (name, body) in cases {
            assert!(body.validate().is_err(), "{name} must be rejected");
            assert!(body.sign(&identity).is_err(), "{name} must not sign");
        }

        // Duplicate mirror path.
        let duplicate = MirrorPage {
            path: index_path(),
            source_url: MIRROR_SOURCE_URL.into(),
        };
        let duplicated = with_mirror(&base, |mirror| mirror.pages.push(duplicate));
        assert!(duplicated.validate().is_err());

        // One-to-one path coverage and sorted order across two pages.
        let mut two_pages = base.clone();
        two_pages.pages.push(PageEntry {
            path: PagePath::parse("about").unwrap(),
            title: "About".into(),
            block: base.pages[0].block,
            size: base.pages[0].size,
        });
        let sorted = with_mirror(&two_pages, |mirror| {
            mirror.pages.insert(
                0,
                MirrorPage {
                    path: PagePath::parse("about").unwrap(),
                    source_url: "https://example.org/about".into(),
                },
            );
        });
        sorted
            .validate()
            .expect("one mirror page per path in sorted order is valid");
        let unsorted = with_mirror(&two_pages, |mirror| {
            mirror.pages.push(MirrorPage {
                path: PagePath::parse("about").unwrap(),
                source_url: "https://example.org/about".into(),
            });
        });
        assert!(unsorted.validate().is_err(), "unsorted paths are rejected");

        // The encoded mirror map has its own 1 024-byte budget.
        let url = format!("https://example.org/{}", "a".repeat(230));
        let mut many = base.clone();
        many.pages = (0..4)
            .map(|index| PageEntry {
                path: PagePath::parse(&format!("p{index}")).unwrap(),
                title: "p".into(),
                block: base.pages[0].block,
                size: base.pages[0].size,
            })
            .collect();
        many.index = PagePath::parse("p0").unwrap();
        many.mirror = Some(MirrorMetadata {
            operator: "oslo-backbone".into(),
            sanitizer: MIRROR_SANITIZER.into(),
            pages: (0..4)
                .map(|index| MirrorPage {
                    path: PagePath::parse(&format!("p{index}")).unwrap(),
                    source_url: url.clone(),
                })
                .collect(),
        });
        assert!(matches!(
            many.validate(),
            Err(Error::PayloadTooLarge {
                max: limits::MAX_MIRROR_MAP_BYTES,
                ..
            })
        ));
    }

    #[test]
    fn invalid_mirror_metadata_is_rejected_on_sign_and_verify() {
        let identity = mirror_identity();
        let site = SiteKey::from_identity(&identity);
        let mut body = mirror_manifest(&identity);
        body.mirror.as_mut().unwrap().sanitizer = "omp-mirror-html/1\u{202E}".into();
        assert!(matches!(body.sign(&identity), Err(Error::Malformed(_))));

        // A caller can bypass ManifestBody::sign; the verifier applies the same rules to the
        // decoded body before trusting the signature.
        let body_bytes = body.canonical_bytes();
        let envelope = ManifestEnvelope {
            sig: identity.sign(&manifest_signature_payload(&body_bytes)),
            body: body_bytes,
        };
        assert!(matches!(
            verify_manifest(&envelope.to_bytes(), &site),
            Err(Error::Malformed(_))
        ));
    }

    #[test]
    fn mirror_manifest_signature_verifies_and_tampered_metadata_fails() {
        let identity = mirror_identity();
        let site = SiteKey::from_identity(&identity);
        let body = mirror_manifest(&identity);
        let envelope = body.sign(&identity).expect("TEST-ONLY key signs");
        let verified = verify_manifest(&envelope.to_bytes(), &site).expect("signature verifies");
        assert!(verified.mirror().is_some());

        // Changing signed provenance while keeping the signature must fail.
        let mut changed_operator = body.clone();
        changed_operator.mirror.as_mut().unwrap().operator = "attacker".into();
        let tampered = ManifestEnvelope {
            body: changed_operator.canonical_bytes(),
            sig: envelope.sig,
        };
        assert!(matches!(
            verify_manifest(&tampered.to_bytes(), &site),
            Err(Error::Signature)
        ));

        let mut changed_url = body.clone();
        changed_url.mirror.as_mut().unwrap().pages[0].source_url =
            "https://example.net/trails/notes".into();
        let tampered = ManifestEnvelope {
            body: changed_url.canonical_bytes(),
            sig: envelope.sig,
        };
        assert!(matches!(
            verify_manifest(&tampered.to_bytes(), &site),
            Err(Error::Signature)
        ));
    }

    #[test]
    fn v08_shaped_reader_verifies_and_ignores_the_signed_mirror_key() {
        #[derive(Deserialize)]
        struct V08ManifestBody {
            v: u32,
            site: SiteKey,
            version: u64,
            updated_ms: u64,
            index: PagePath,
            #[serde(default)]
            channel: Option<ChannelHint>,
            pages: Vec<PageEntry>,
            assets: Vec<AssetEntry>,
        }

        let identity = mirror_identity();
        let site = SiteKey::from_identity(&identity);
        let body = mirror_manifest(&identity);
        let envelope = body.sign(&identity).unwrap();

        // A v0.8-shaped decoder ignores the unknown `mirror` key, and a v0.8 verifier hashes the
        // exact received body bytes, so the signature still checks out.
        let v08: V08ManifestBody =
            cbor_from_bytes(&envelope.body).expect("v0.8 decoder ignores the mirror key");
        assert_eq!(v08.v, MANIFEST_FORMAT_VERSION);
        assert_eq!(v08.site, site);
        assert_eq!(v08.version, body.version);
        assert_eq!(v08.updated_ms, body.updated_ms);
        assert_eq!(v08.index, body.index);
        assert!(v08.channel.is_none());
        assert_eq!(v08.pages, body.pages);
        assert_eq!(v08.assets, body.assets);
        site.verify(&manifest_signature_payload(&envelope.body), &envelope.sig)
            .expect("v0.8 verifier accepts the existing domain over received bytes");

        // A v0.9 verifier additionally exposes the signed provenance.
        assert!(
            verify_manifest(&envelope.to_bytes(), &site)
                .unwrap()
                .mirror()
                .is_some()
        );
    }

    #[test]
    fn mirror_site_fixture_replays() {
        let dir = mirror_fixture_dir();
        let body_bytes =
            std::fs::read(dir.join("manifest-body.cbor")).expect("read mirror manifest body");
        let envelope_bytes =
            std::fs::read(dir.join("manifest-envelope.cbor")).expect("read mirror envelope");
        let page_bytes = std::fs::read(dir.join("blocks/index.cbor")).expect("read mirror page");
        let expected: serde_json::Value = serde_json::from_slice(
            &std::fs::read(dir.join("expected.json")).expect("read mirror expected.json"),
        )
        .expect("parse mirror expected.json");

        let identity = mirror_identity();
        let site = SiteKey::from_identity(&identity);
        let verified =
            verify_manifest(&envelope_bytes, &site).expect("mirror fixture signature verifies");
        assert_eq!(verified.body.canonical_bytes(), body_bytes);
        let mirror = verified.mirror().expect("fixture has signed provenance");
        assert_eq!(mirror.operator, "oslo-backbone");
        assert_eq!(mirror.sanitizer, MIRROR_SANITIZER);
        assert_eq!(
            mirror.source_url(&verified.body.index),
            Some(MIRROR_SOURCE_URL)
        );
        assert_eq!(verified.body.pages.len(), 1);
        assert_eq!(verified.body.pages[0].block, block_id(&page_bytes));
        assert_eq!(verified.body.pages[0].size as usize, page_bytes.len());
        let page = Page::from_cbor(&page_bytes).expect("mirror page decodes");
        assert!(matches!(
            page.blocks.first(),
            Some(Block::Callout {
                variant: CalloutVariant::Info,
                title: Some(title),
                ..
            }) if title == "Mirrored copy"
        ));

        assert_eq!(expected["site"], site.to_hex());
        assert_eq!(expected["version"], verified.body.version);
        assert_eq!(expected["index"], verified.body.index.as_str());
        assert_eq!(
            expected["manifest_body_sha256"],
            block_id(&body_bytes).to_hex()
        );
        assert_eq!(
            expected["manifest_envelope_sha256"],
            block_id(&envelope_bytes).to_hex()
        );
        assert_eq!(
            expected["manifest_envelope_size"],
            envelope_bytes.len() as u64
        );
        assert_eq!(
            expected["mirror"],
            serde_json::to_value(mirror).expect("mirror metadata serializes")
        );
        assert_eq!(expected["mirror_map_size"], cbor_bytes(mirror).len() as u64);
    }

    /// Regenerate the checked-in mirror fixture. Ignored by default; opt in with
    /// `OPENMESH_PAGES_REGENERATE=1`.
    #[test]
    #[ignore = "writes content/pages/fixtures/mirror-site; run explicitly with OPENMESH_PAGES_REGENERATE=1"]
    fn regenerate_mirror_site_fixture() {
        if std::env::var("OPENMESH_PAGES_REGENERATE").as_deref() != Ok("1") {
            eprintln!(
                "refusing to write fixtures: set OPENMESH_PAGES_REGENERATE=1 and run with --ignored"
            );
            return;
        }
        let dir = mirror_fixture_dir();
        std::fs::create_dir_all(dir.join("pages")).expect("create mirror pages dir");
        std::fs::create_dir_all(dir.join("blocks")).expect("create mirror blocks dir");

        let authoring = serde_json::json!({
            "v": 1,
            "blocks": [
                {
                    "type": "callout",
                    "variant": "info",
                    "title": "Mirrored copy",
                    "text": "This is a copy of example.org mirrored by oslo-backbone. It may be out of date and is not the original site."
                },
                {"type": "heading", "level": 1, "text": "Trail notes"},
                {
                    "type": "paragraph",
                    "text": "Water is available at the hut until 20:00."
                }
            ]
        });
        let authoring_bytes = format!(
            "{}\n",
            serde_json::to_string_pretty(&authoring).expect("authoring JSON")
        );
        std::fs::write(dir.join("pages/index.json"), &authoring_bytes)
            .expect("write mirror page JSON");
        let page = Page::from_json(authoring_bytes.as_bytes()).expect("parse mirror page");
        let page_bytes = page.to_cbor().expect("encode mirror page");
        std::fs::write(dir.join("blocks/index.cbor"), &page_bytes).expect("write mirror page CBOR");

        let identity = mirror_identity();
        let site = SiteKey::from_identity(&identity);
        let mut body = ManifestBody::new(
            site,
            1,
            1_767_225_600_000,
            index_path(),
            vec![PageEntry {
                path: index_path(),
                title: "Trail notes".into(),
                block: block_id(&page_bytes),
                size: page_bytes.len() as u32,
            }],
        );
        body.mirror = Some(MirrorMetadata {
            operator: "oslo-backbone".into(),
            sanitizer: MIRROR_SANITIZER.into(),
            pages: vec![MirrorPage {
                path: index_path(),
                source_url: MIRROR_SOURCE_URL.into(),
            }],
        });
        body.validate().expect("regenerated mirror body is valid");
        let body_bytes = body.canonical_bytes();
        std::fs::write(dir.join("manifest-body.cbor"), &body_bytes)
            .expect("write mirror manifest body");
        let envelope = body.sign(&identity).expect("sign mirror fixture");
        let envelope_bytes = envelope.to_bytes();
        std::fs::write(dir.join("manifest-envelope.cbor"), &envelope_bytes)
            .expect("write mirror manifest envelope");

        let descriptor = serde_json::json!({
            "$comment": "TEST FIXTURE - deterministic seed 0x4d repeated 32 times; never a real mirror key. Regenerate with the ignored regenerate_mirror_site_fixture test; see README.md.",
            "test_key": {
                "warning": "TEST ONLY: deterministic seed 0x4d repeated 32 times. Never use this key for a real site.",
                "seed_hex": "4d".repeat(32),
                "site": site.to_hex(),
            },
            "version": 1,
            "updated_ms": 1_767_225_600_000u64,
            "index": "index",
            "pages": [{"path": "index", "title": "Trail notes", "file": "pages/index.json"}],
            "mirror": serde_json::to_value(body.mirror.as_ref().expect("mirror metadata"))
                .expect("mirror metadata serializes"),
        });
        std::fs::write(
            dir.join("site.json"),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&descriptor).expect("site descriptor JSON")
            ),
        )
        .expect("write mirror site.json");

        let expected = serde_json::json!({
            "$comment": "Generated by the regenerate_mirror_site_fixture test; do not edit by hand. See README.md.",
            "test_key": descriptor["test_key"],
            "version": 1,
            "updated_ms": 1_767_225_600_000u64,
            "index": "index",
            "site": site.to_hex(),
            "page_mime": MIME_PAGE_CBOR,
            "manifest_mime": MIME_PAGE_MANIFEST_CBOR,
            "manifest_body_sha256": block_id(&body_bytes).to_hex(),
            "manifest_envelope_sha256": block_id(&envelope_bytes).to_hex(),
            "manifest_envelope_size": envelope_bytes.len(),
            "mirror_map_size": cbor_bytes(body.mirror.as_ref().expect("mirror metadata")).len(),
            "pages": serde_json::to_value(&body.pages).expect("page entries serialize"),
            "assets": serde_json::to_value(&body.assets).expect("asset entries serialize"),
            "mirror": serde_json::to_value(body.mirror.as_ref().expect("mirror metadata"))
                .expect("mirror metadata serializes"),
        });
        std::fs::write(
            dir.join("expected.json"),
            format!(
                "{}\n",
                serde_json::to_string_pretty(&expected).expect("expected JSON")
            ),
        )
        .expect("write mirror expected.json");
    }
}
