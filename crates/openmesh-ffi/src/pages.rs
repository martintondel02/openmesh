//! OMPage verification for mobile clients (pages.md §4–§5, ADR-0013).
//!
//! This module is a thin, deterministic and IO-free adapter over
//! [`openmesh_core::pages`]. It exists so Android can prove that a page came from a
//! signed site manifest instead of re-implementing Ed25519 or CBOR in Kotlin. There is no
//! network access, no file IO, no seed handling and no signing surface here: callers pass
//! already-received bytes and a site public key, and receive typed results.
//!
//! The functions are bounded by the page/manifest schema limits. The verifier never
//! re-encodes a received body when checking its signature; a body supplied with a separate
//! signature is wrapped into the canonical envelope and verified over the exact body bytes.

use std::collections::{HashMap, HashSet};

use openmesh_core::pages::{
    Block, BlockId, MANIFEST_FORMAT_VERSION, ManifestBody, ManifestEnvelope, Page, PageEntry,
    PagePath, SiteKey, block_id, limits,
};
use openmesh_core::services::cbor_from_bytes;
use openmesh_core::{Error, VerifiedManifest};

/// Hard decoder cap for one transported page block (64 KiB), matching pages.md §4.2 and the
/// Android renderer's guard.
pub const MAX_PAGE_BYTES: usize = 64 * 1024;

/// Maximum pages a caller may verify in one call; the v1 manifest limit is 8.
pub const MAX_PAGES_PER_VERIFY: usize = limits::MAX_PAGES_PER_SITE;

/// Ed25519 signature length accepted with a raw canonical manifest body.
pub const MANIFEST_SIGNATURE_LEN: usize = 64;

/// Control-message prefix of a flow-C page request (`pages.md` §6.3).
pub const PAGE_REQUEST_PREFIX: &str = "OM/page/1";

/// Maximum length in characters of a flow-C page request (fits one direct data frame).
pub const MAX_PAGE_REQUEST_CHARS: usize = 80;

fn to_u32(value: usize) -> u32 {
    u32::try_from(value).unwrap_or(u32::MAX)
}

fn to_u8_version(value: u64) -> u8 {
    u8::try_from(value).unwrap_or(u8::MAX)
}

/// One page block supplied for a site-wide verification.
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiPageBlockBytes {
    /// Manifest page path this block claims to satisfy.
    pub path: String,
    /// Exact received page bytes (canonical OMPage CBOR).
    pub bytes: Vec<u8>,
}

/// A manifest supplied either as its signed envelope or as raw canonical body bytes plus a
/// detached Ed25519 signature.
#[derive(Clone, Debug, uniffi::Enum)]
pub enum FfiManifestInput {
    /// Exact received envelope bytes: canonical CBOR `{ body, sig }`.
    Envelope {
        /// Envelope bytes as received.
        bytes: Vec<u8>,
    },
    /// Raw canonical manifest-body bytes and the detached 64-byte Ed25519 signature.
    BodyAndSignature {
        /// Exact canonical-CBOR body bytes that were signed.
        body: Vec<u8>,
        /// Detached Ed25519 signature over the body signing payload.
        signature: Vec<u8>,
    },
}

/// Decoded and reader-validated summary of one OMPage document.
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiPageInfo {
    /// OMPage format major version (1 for this client).
    pub v: u32,
    /// SHA-256 of the exact received page bytes (the content address).
    pub block_id_hex: String,
    /// Byte length of the received page.
    pub size: u32,
    /// Number of blocks in render order, including unknown/malformed ones.
    pub block_count: u32,
    /// Blocks whose type this implementation does not know (skipped and counted).
    pub unsupported_blocks: u32,
    /// Render-order indices of link blocks whose target is not an allowed mesh target.
    pub blocked_links: Vec<u32>,
    /// Block ids referenced by image blocks, lowercase hex (asset tiers are not fetched here).
    pub image_block_ids_hex: Vec<String>,
}

/// One page entry from a verified site manifest.
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiManifestPage {
    /// Same-site page path.
    pub path: String,
    /// Display title for listings.
    pub title: String,
    /// SHA-256 of the page block bytes, lowercase hex.
    pub block_id_hex: String,
    /// Expected byte length of the page block.
    pub size: u32,
}

/// One asset entry from a verified site manifest (empty in v0.8).
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiManifestAsset {
    /// SHA-256 of the asset block bytes, lowercase hex.
    pub block_id_hex: String,
    /// MIME type of the asset.
    pub mime: String,
    /// Expected byte length of the asset block.
    pub size: u32,
}

/// A manifest whose signature, site key, format version and structure were verified.
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiManifestInfo {
    /// Manifest format major version (1 for this client).
    pub v: u32,
    /// Full site public key, lowercase hex.
    pub site_key_hex: String,
    /// Monotonic per-site version.
    pub version: u64,
    /// Author-asserted update time in Unix milliseconds (display metadata only).
    pub updated_ms: u64,
    /// Root page path.
    pub index: String,
    /// Page entries in manifest order.
    pub pages: Vec<FfiManifestPage>,
    /// Asset entries (empty in v0.8).
    pub assets: Vec<FfiManifestAsset>,
    /// SHA-256 of the exact signed body bytes, lowercase hex.
    pub body_sha256_hex: String,
    /// SHA-256 of the exact envelope bytes, lowercase hex.
    pub envelope_sha256_hex: String,
    /// Envelope byte length.
    pub envelope_size: u32,
}

/// One page block whose size, hash and document shape all match the verified manifest.
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiVerifiedPage {
    /// Manifest page path.
    pub path: String,
    /// Manifest display title.
    pub title: String,
    /// Expected/matched page block id, lowercase hex.
    pub block_id_hex: String,
    /// Expected/matched page byte length.
    pub size: u32,
    /// Decoded page summary.
    pub page: FfiPageInfo,
}

/// Result of verifying one page against a site manifest.
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiPageVerification {
    /// Verified manifest metadata.
    pub manifest: FfiManifestInfo,
    /// Verified page entry and decoded page summary.
    pub page: FfiVerifiedPage,
}

/// Result of verifying every supplied page block against a site manifest.
#[derive(Clone, Debug, uniffi::Record)]
pub struct FfiSiteVerification {
    /// Verified manifest metadata.
    pub manifest: FfiManifestInfo,
    /// Verified pages in manifest order (only the supplied blocks).
    pub pages: Vec<FfiVerifiedPage>,
    /// Manifest paths for which no block was supplied, in manifest order.
    pub missing_paths: Vec<String>,
    /// True when every page referenced by the manifest was supplied and verified.
    pub complete: bool,
}

/// One parsed flow-C (`OM/page/1`) page request from a peer's control message.
#[derive(Clone, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum FfiPageRequest {
    /// `OM/page/1 root <64-hex site key>`: request the signed manifest envelope.
    Root {
        /// Normalized lowercase 64-character site public key.
        site_key_hex: String,
    },
    /// `OM/page/1 block <64-hex block id>`: request one page or asset block.
    Block {
        /// Normalized lowercase 64-character block id.
        block_id_hex: String,
    },
}

/// Typed OMPage verification failure with stable variant names.
///
/// Each variant is a stable error code for the client; the free-text detail is for logging and
/// must never contain page bytes or key material.
#[derive(Clone, Debug, thiserror::Error, uniffi::Error)]
pub enum PageVerifyError {
    /// A caller-supplied argument is empty, duplicated or out of range.
    #[error("invalid argument: {detail}")]
    InvalidInput {
        /// Plain-language reason.
        detail: String,
    },
    /// The site key is not exactly 64 hexadecimal characters.
    #[error("invalid site key: {detail}")]
    InvalidSiteKey {
        /// Plain-language reason.
        detail: String,
    },
    /// A page block exceeds the 64 KiB decoder cap.
    #[error("page too large: {size} bytes (limit {max})")]
    PageTooLarge {
        /// Received byte length.
        size: u32,
        /// Maximum accepted byte length.
        max: u32,
    },
    /// A manifest envelope or body exceeds the 2 KiB manifest cap.
    #[error("manifest too large: {size} bytes (limit {max})")]
    ManifestTooLarge {
        /// Received byte length.
        size: u32,
        /// Maximum accepted byte length.
        max: u32,
    },
    /// The page is not valid canonical CBOR or not a v1 document.
    #[error("malformed page: {detail}")]
    MalformedPage {
        /// Plain-language reason.
        detail: String,
    },
    /// The page declares a format version this client does not implement.
    #[error("unsupported page version {version}")]
    UnsupportedPageVersion {
        /// Version found in the page.
        version: u8,
    },
    /// The page contains forbidden control or bidi text characters.
    #[error("unsafe page text: {detail}")]
    UnsafeText {
        /// Plain-language reason.
        detail: String,
    },
    /// The manifest is not valid canonical CBOR or not a v1 manifest.
    #[error("malformed manifest: {detail}")]
    MalformedManifest {
        /// Plain-language reason.
        detail: String,
    },
    /// The manifest declares a format version this client does not implement.
    #[error("unsupported manifest version {version}")]
    UnsupportedManifestVersion {
        /// Version found in the manifest.
        version: u8,
    },
    /// The Ed25519 signature over the manifest body did not verify.
    #[error("manifest signature verification failed")]
    SignatureInvalid,
    /// The signed manifest belongs to a different site key than the requested one.
    #[error("manifest site key mismatch: manifest {manifest_site}, requested {requested_site}")]
    SiteMismatch {
        /// The site key inside the signed body.
        manifest_site: String,
        /// The site key the caller asked to verify against.
        requested_site: String,
    },
    /// A supplied page path is not listed in the manifest.
    #[error("page {path} is not referenced by the manifest")]
    UnknownPage {
        /// Offending page path.
        path: String,
    },
    /// The same page path was supplied more than once.
    #[error("duplicate page block for {path}")]
    DuplicatePage {
        /// Duplicated page path.
        path: String,
    },
    /// The received page bytes do not hash to the manifest's block id.
    #[error("page block hash mismatch for {path}: expected {expected}, got {actual}")]
    BlockHashMismatch {
        /// Manifest page path.
        path: String,
        /// Expected block id, lowercase hex.
        expected: String,
        /// Actual SHA-256 of the supplied bytes, lowercase hex.
        actual: String,
    },
    /// The received page bytes have a different length than the manifest entry.
    #[error("page block size mismatch for {path}: expected {expected}, got {actual}")]
    BlockSizeMismatch {
        /// Manifest page path.
        path: String,
        /// Expected byte length.
        expected: u32,
        /// Received byte length.
        actual: u32,
    },
}

fn map_page_error(error: Error) -> PageVerifyError {
    match error {
        Error::UnsupportedVersion(version) => PageVerifyError::UnsupportedPageVersion { version },
        Error::PayloadTooLarge { size, max } => PageVerifyError::PageTooLarge {
            size: to_u32(size),
            max: to_u32(max),
        },
        Error::Malformed(detail) if detail.contains("control or bidi") => {
            PageVerifyError::UnsafeText {
                detail: detail.to_string(),
            }
        }
        Error::Malformed(detail) => PageVerifyError::MalformedPage {
            detail: detail.to_string(),
        },
        Error::Codec(detail) => PageVerifyError::MalformedPage { detail },
        other => PageVerifyError::MalformedPage {
            detail: other.to_string(),
        },
    }
}

fn map_manifest_error(error: Error, envelope_size: usize) -> PageVerifyError {
    match error {
        Error::UnsupportedVersion(version) => {
            PageVerifyError::UnsupportedManifestVersion { version }
        }
        Error::Signature => PageVerifyError::SignatureInvalid,
        Error::PayloadTooLarge { max, .. } => PageVerifyError::ManifestTooLarge {
            size: to_u32(envelope_size),
            max: to_u32(max),
        },
        Error::Malformed(detail) => PageVerifyError::MalformedManifest {
            detail: detail.to_string(),
        },
        Error::Codec(detail) => PageVerifyError::MalformedManifest { detail },
        other => PageVerifyError::MalformedManifest {
            detail: other.to_string(),
        },
    }
}

fn parse_site_key(site_key_hex: &str) -> Result<SiteKey, PageVerifyError> {
    if site_key_hex.trim().is_empty() {
        return Err(PageVerifyError::InvalidSiteKey {
            detail: "site key must be the full 64-character Ed25519 public key".into(),
        });
    }
    SiteKey::from_hex(site_key_hex).map_err(|_| PageVerifyError::InvalidSiteKey {
        detail: "site key must be exactly 64 hexadecimal characters (the full 32-byte key)".into(),
    })
}

fn check_page_size(size: usize) -> Result<(), PageVerifyError> {
    if size > MAX_PAGE_BYTES {
        return Err(PageVerifyError::PageTooLarge {
            size: to_u32(size),
            max: to_u32(MAX_PAGE_BYTES),
        });
    }
    Ok(())
}

fn manifest_bytes(input: &FfiManifestInput) -> Result<Vec<u8>, PageVerifyError> {
    match input {
        FfiManifestInput::Envelope { bytes } => {
            if bytes.len() > limits::MAX_MANIFEST_ENVELOPE_BYTES {
                return Err(PageVerifyError::ManifestTooLarge {
                    size: to_u32(bytes.len()),
                    max: to_u32(limits::MAX_MANIFEST_ENVELOPE_BYTES),
                });
            }
            Ok(bytes.clone())
        }
        FfiManifestInput::BodyAndSignature { body, signature } => {
            if body.len() > limits::MAX_MANIFEST_ENVELOPE_BYTES {
                return Err(PageVerifyError::ManifestTooLarge {
                    size: to_u32(body.len()),
                    max: to_u32(limits::MAX_MANIFEST_ENVELOPE_BYTES),
                });
            }
            let sig: [u8; MANIFEST_SIGNATURE_LEN] =
                signature
                    .as_slice()
                    .try_into()
                    .map_err(|_| PageVerifyError::InvalidInput {
                        detail: format!(
                            "manifest signature must be {MANIFEST_SIGNATURE_LEN} bytes, got {}",
                            signature.len()
                        ),
                    })?;
            let envelope = ManifestEnvelope {
                body: body.clone(),
                sig,
            };
            let bytes = envelope.to_bytes();
            if bytes.len() > limits::MAX_MANIFEST_ENVELOPE_BYTES {
                return Err(PageVerifyError::ManifestTooLarge {
                    size: to_u32(bytes.len()),
                    max: to_u32(limits::MAX_MANIFEST_ENVELOPE_BYTES),
                });
            }
            Ok(bytes)
        }
    }
}

fn verify_manifest_bytes(
    envelope_bytes: &[u8],
    site: &SiteKey,
) -> Result<VerifiedManifest, PageVerifyError> {
    if envelope_bytes.len() > limits::MAX_MANIFEST_ENVELOPE_BYTES {
        return Err(PageVerifyError::ManifestTooLarge {
            size: to_u32(envelope_bytes.len()),
            max: to_u32(limits::MAX_MANIFEST_ENVELOPE_BYTES),
        });
    }
    let envelope = ManifestEnvelope::from_bytes(envelope_bytes)
        .map_err(|e| map_manifest_error(e, envelope_bytes.len()))?;

    #[derive(serde::Deserialize)]
    struct VersionProbe {
        v: u64,
    }
    let probe: VersionProbe =
        cbor_from_bytes(&envelope.body).map_err(|e| map_manifest_error(e, envelope_bytes.len()))?;
    if probe.v != u64::from(MANIFEST_FORMAT_VERSION) {
        return Err(PageVerifyError::UnsupportedManifestVersion {
            version: to_u8_version(probe.v),
        });
    }

    let body: ManifestBody =
        cbor_from_bytes(&envelope.body).map_err(|e| map_manifest_error(e, envelope_bytes.len()))?;
    if body.site != *site {
        return Err(PageVerifyError::SiteMismatch {
            manifest_site: body.site.to_hex(),
            requested_site: site.to_hex(),
        });
    }

    openmesh_core::verify_manifest(envelope_bytes, site)
        .map_err(|e| map_manifest_error(e, envelope_bytes.len()))
}

fn page_info(page: &Page, bytes: &[u8]) -> FfiPageInfo {
    FfiPageInfo {
        v: page.v,
        block_id_hex: block_id(bytes).to_hex(),
        size: to_u32(bytes.len()),
        block_count: to_u32(page.blocks.len()),
        unsupported_blocks: to_u32(page.unsupported_blocks()),
        blocked_links: page.blocked_links().into_iter().map(to_u32).collect(),
        image_block_ids_hex: page
            .blocks
            .iter()
            .filter_map(|block| match block {
                Block::Image { block, .. } => Some(block.to_hex()),
                _ => None,
            })
            .collect(),
    }
}

fn manifest_info(verified: &VerifiedManifest, envelope_bytes: &[u8]) -> FfiManifestInfo {
    FfiManifestInfo {
        v: verified.body.v,
        site_key_hex: verified.body.site.to_hex(),
        version: verified.body.version,
        updated_ms: verified.body.updated_ms,
        index: verified.body.index.as_str().to_string(),
        pages: verified
            .body
            .pages
            .iter()
            .map(|entry| FfiManifestPage {
                path: entry.path.as_str().to_string(),
                title: entry.title.clone(),
                block_id_hex: entry.block.to_hex(),
                size: entry.size,
            })
            .collect(),
        assets: verified
            .body
            .assets
            .iter()
            .map(|entry| FfiManifestAsset {
                block_id_hex: entry.block.to_hex(),
                mime: entry.mime.clone(),
                size: entry.size,
            })
            .collect(),
        body_sha256_hex: verified.body_hash.to_hex(),
        envelope_sha256_hex: block_id(envelope_bytes).to_hex(),
        envelope_size: to_u32(envelope_bytes.len()),
    }
}

fn verified_page(entry: &PageEntry, page: &Page, bytes: &[u8]) -> FfiVerifiedPage {
    FfiVerifiedPage {
        path: entry.path.as_str().to_string(),
        title: entry.title.clone(),
        block_id_hex: entry.block.to_hex(),
        size: entry.size,
        page: page_info(page, bytes),
    }
}

fn check_page_block(entry: &PageEntry, path: &str, bytes: &[u8]) -> Result<Page, PageVerifyError> {
    check_page_size(bytes.len())?;
    let actual_size = to_u32(bytes.len());
    if actual_size != entry.size {
        return Err(PageVerifyError::BlockSizeMismatch {
            path: path.to_string(),
            expected: entry.size,
            actual: actual_size,
        });
    }
    let actual_hash = block_id(bytes).to_hex();
    let expected_hash = entry.block.to_hex();
    if actual_hash != expected_hash {
        return Err(PageVerifyError::BlockHashMismatch {
            path: path.to_string(),
            expected: expected_hash,
            actual: actual_hash,
        });
    }
    Page::from_cbor(bytes).map_err(map_page_error)
}

fn parse_page_path(path: &str) -> Result<PagePath, PageVerifyError> {
    PagePath::parse(path).map_err(|_| PageVerifyError::InvalidInput {
        detail: format!("page path {path:?} is not a valid same-site page path"),
    })
}

fn parse_block_id(block_id_hex: &str) -> Result<BlockId, PageVerifyError> {
    BlockId::from_hex(block_id_hex.trim()).map_err(|_| PageVerifyError::InvalidInput {
        detail: "block id must be exactly 64 hexadecimal characters".into(),
    })
}

fn root_request_text(site: &SiteKey) -> String {
    let text = format!("{PAGE_REQUEST_PREFIX} root {}", site.to_hex());
    debug_assert!(text.len() <= MAX_PAGE_REQUEST_CHARS);
    text
}

fn block_request_text(block: &BlockId) -> String {
    let text = format!("{PAGE_REQUEST_PREFIX} block {}", block.to_hex());
    debug_assert!(text.len() <= MAX_PAGE_REQUEST_CHARS);
    text
}

fn parse_page_request(text: &str) -> Option<FfiPageRequest> {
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
            Some(FfiPageRequest::Root {
                site_key_hex: site.to_hex(),
            })
        }
        "block" => {
            let block = BlockId::from_hex(parts.next()?).ok()?;
            if parts.next().is_some() {
                return None;
            }
            Some(FfiPageRequest::Block {
                block_id_hex: block.to_hex(),
            })
        }
        _ => None,
    }
}

/// Build the exact flow-C root request text for a site key.
///
/// Returns `OM/page/1 root <lowercase site key>`, the same grammar the bridge accepts and emits.
/// The site key must be the full 64-character Ed25519 public key; input case is normalized.
#[uniffi::export]
pub fn openmesh_page_request_root(site_key_hex: String) -> Result<String, PageVerifyError> {
    let site = parse_site_key(&site_key_hex)?;
    Ok(root_request_text(&site))
}

/// Build the exact flow-C block request text for a block id.
///
/// Returns `OM/page/1 block <lowercase block id>`. The block id must be the 64-character SHA-256
/// content address (use [`openmesh_page_block_id_hex`] to compute it from block bytes).
#[uniffi::export]
pub fn openmesh_page_request_block(block_id_hex: String) -> Result<String, PageVerifyError> {
    let block = parse_block_id(&block_id_hex)?;
    Ok(block_request_text(&block))
}

/// Parse a control-message text body as a flow-C page request.
///
/// Returns `None` for unrelated control text and for malformed requests, matching the bridge's
/// silent-ignore rule. A parsed request carries normalized lowercase hex; clients must ignore
/// control chatter in the chat UI and may optionally serve cached public pages.
#[uniffi::export]
pub fn openmesh_page_request_parse(text: String) -> Option<FfiPageRequest> {
    parse_page_request(&text)
}

/// Compute the OMPage block id of exact received bytes: lowercase hex SHA-256.
///
/// This is the content address used by manifests and flow-C block requests. It hashes the bytes
/// as given and performs no validation; verify a block's size and content address against a
/// signed manifest with [`openmesh_page_verify`] or [`openmesh_page_verify_blocks`].
#[uniffi::export]
pub fn openmesh_page_block_id_hex(bytes: Vec<u8>) -> String {
    block_id(&bytes).to_hex()
}

/// Decode and reader-validate one canonical-CBOR OMPage document.
///
/// This is the non-manifest path used for diagnostics and for showing the unsupported/unsafe
/// states before a site manifest is available. It never trusts page bytes: unknown block types
/// are counted, blocked links are reported, unsafe text and v2+ documents are refused.
#[uniffi::export]
pub fn openmesh_page_decode(page_cbor: Vec<u8>) -> Result<FfiPageInfo, PageVerifyError> {
    check_page_size(page_cbor.len())?;
    let page = Page::from_cbor(&page_cbor).map_err(map_page_error)?;
    Ok(page_info(&page, &page_cbor))
}

/// Verify a site manifest signature, structure, version and site-key consistency.
///
/// Accepts either the exact received envelope bytes or raw canonical body bytes plus a detached
/// signature. The returned info never claims that any page block was fetched or checked.
#[uniffi::export]
pub fn openmesh_page_manifest_verify(
    manifest: FfiManifestInput,
    site_key_hex: String,
) -> Result<FfiManifestInfo, PageVerifyError> {
    let site = parse_site_key(&site_key_hex)?;
    let envelope = manifest_bytes(&manifest)?;
    let verified = verify_manifest_bytes(&envelope, &site)?;
    Ok(manifest_info(&verified, &envelope))
}

/// Verify one page block against a signed site manifest.
///
/// Checks, in order: manifest signature/site/version, manifest page path lookup, exact byte
/// length, exact SHA-256 block id, and OMPage decoding/validation. Only a full match returns
/// [`FfiPageVerification`]; the Android client maps that to its `CHECKED` provenance state.
#[uniffi::export]
pub fn openmesh_page_verify(
    manifest: FfiManifestInput,
    site_key_hex: String,
    path: String,
    page_cbor: Vec<u8>,
) -> Result<FfiPageVerification, PageVerifyError> {
    let site = parse_site_key(&site_key_hex)?;
    let page_path = parse_page_path(&path)?;
    check_page_size(page_cbor.len())?;
    let envelope = manifest_bytes(&manifest)?;
    let verified = verify_manifest_bytes(&envelope, &site)?;
    let info = manifest_info(&verified, &envelope);
    let entry = verified
        .body
        .page(&page_path)
        .ok_or_else(|| PageVerifyError::UnknownPage {
            path: page_path.as_str().to_string(),
        })?;
    let page = check_page_block(entry, page_path.as_str(), &page_cbor)?;
    Ok(FfiPageVerification {
        manifest: info,
        page: verified_page(entry, &page, &page_cbor),
    })
}

/// Verify a supplied set of page blocks against a signed site manifest.
///
/// This is the site-bundle path: every supplied path must be referenced by the manifest, every
/// block must match its recorded size and SHA-256, and every page must decode as OMPage v1.
/// Missing manifest pages are reported in [`FfiSiteVerification::missing_paths`] rather than
/// treated as a failure, so a caller that only fetched the index page can still verify it.
#[uniffi::export]
pub fn openmesh_page_verify_blocks(
    manifest: FfiManifestInput,
    site_key_hex: String,
    page_blocks: Vec<FfiPageBlockBytes>,
) -> Result<FfiSiteVerification, PageVerifyError> {
    let site = parse_site_key(&site_key_hex)?;
    if page_blocks.len() > MAX_PAGES_PER_VERIFY {
        return Err(PageVerifyError::InvalidInput {
            detail: format!(
                "at most {MAX_PAGES_PER_VERIFY} page blocks can be verified in one call"
            ),
        });
    }

    let mut supplied: HashMap<String, &[u8]> = HashMap::with_capacity(page_blocks.len());
    for block in &page_blocks {
        check_page_size(block.bytes.len())?;
        if supplied.insert(block.path.clone(), &block.bytes).is_some() {
            return Err(PageVerifyError::DuplicatePage {
                path: block.path.clone(),
            });
        }
    }

    let envelope = manifest_bytes(&manifest)?;
    let verified = verify_manifest_bytes(&envelope, &site)?;

    let manifest_paths: HashSet<&str> = verified
        .body
        .pages
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    for path in supplied.keys() {
        if !manifest_paths.contains(path.as_str()) {
            return Err(PageVerifyError::UnknownPage { path: path.clone() });
        }
    }

    let mut pages = Vec::with_capacity(supplied.len());
    let mut missing_paths = Vec::new();
    for entry in &verified.body.pages {
        let path = entry.path.as_str();
        match supplied.get(path) {
            Some(bytes) => {
                let page = check_page_block(entry, path, bytes)?;
                pages.push(verified_page(entry, &page, bytes));
            }
            None => missing_paths.push(path.to_string()),
        }
    }

    let complete = missing_paths.is_empty();
    Ok(FfiSiteVerification {
        manifest: manifest_info(&verified, &envelope),
        pages,
        missing_paths,
        complete,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const SITE_KEY: &str = "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220";
    const MANIFEST_BODY: &[u8] =
        include_bytes!("../../../content/pages/fixtures/text-site/manifest-body.cbor");
    const MANIFEST_ENVELOPE: &[u8] =
        include_bytes!("../../../content/pages/fixtures/text-site/manifest-envelope.cbor");
    const INDEX_PAGE: &[u8] =
        include_bytes!("../../../content/pages/fixtures/text-site/blocks/index.cbor");
    const ABOUT_PAGE: &[u8] =
        include_bytes!("../../../content/pages/fixtures/text-site/blocks/about.cbor");
    const NOTES_PAGE: &[u8] =
        include_bytes!("../../../content/pages/fixtures/text-site/blocks/notes.cbor");
    const VISIT_PAGE: &[u8] =
        include_bytes!("../../../content/pages/fixtures/text-site/blocks/visit.cbor");
    const CONTACT_PAGE: &[u8] =
        include_bytes!("../../../content/pages/fixtures/text-site/blocks/contact.cbor");

    const INDEX_BLOCK: &str = "1a5533e856e9867fe97e78aff15cb46bcd671e93754ac098f8123286bcab8224";
    const BODY_HASH: &str = "d5a94ec4f9ef3a18b9e6f5b41cf545ef11f480aa70d55b96aea02457656a978b";
    const ENVELOPE_HASH: &str = "8dc4bc380028c4312ef59fe6d45a7941affaf252bf8862ab7991785aed6f6a28";

    fn envelope_input() -> FfiManifestInput {
        FfiManifestInput::Envelope {
            bytes: MANIFEST_ENVELOPE.to_vec(),
        }
    }

    fn all_page_blocks() -> Vec<FfiPageBlockBytes> {
        vec![
            FfiPageBlockBytes {
                path: "index".into(),
                bytes: INDEX_PAGE.to_vec(),
            },
            FfiPageBlockBytes {
                path: "about".into(),
                bytes: ABOUT_PAGE.to_vec(),
            },
            FfiPageBlockBytes {
                path: "notes".into(),
                bytes: NOTES_PAGE.to_vec(),
            },
            FfiPageBlockBytes {
                path: "visit".into(),
                bytes: VISIT_PAGE.to_vec(),
            },
            FfiPageBlockBytes {
                path: "contact".into(),
                bytes: CONTACT_PAGE.to_vec(),
            },
        ]
    }

    fn detached_signature() -> Vec<u8> {
        ManifestEnvelope::from_bytes(MANIFEST_ENVELOPE)
            .expect("fixture envelope")
            .sig
            .to_vec()
    }

    #[test]
    fn decodes_fixture_page_info_and_block_id() {
        let info = openmesh_page_decode(INDEX_PAGE.to_vec()).expect("decode index");
        assert_eq!(info.v, 1);
        assert_eq!(info.block_id_hex, INDEX_BLOCK);
        assert_eq!(info.size, 314);
        assert_eq!(info.block_count, 5);
        assert_eq!(info.unsupported_blocks, 0);
        assert!(info.blocked_links.is_empty());
        assert!(info.image_block_ids_hex.is_empty());
    }

    #[test]
    fn verifies_fixture_envelope_and_reports_manifest_info() {
        let info = openmesh_page_manifest_verify(envelope_input(), SITE_KEY.to_string())
            .expect("verify envelope");
        assert_eq!(info.v, 1);
        assert_eq!(info.site_key_hex, SITE_KEY);
        assert_eq!(info.version, 7);
        assert_eq!(info.updated_ms, 1_767_225_600_000);
        assert_eq!(info.index, "index");
        assert_eq!(info.pages.len(), 5);
        assert!(info.assets.is_empty());
        assert_eq!(info.pages[0].path, "index");
        assert_eq!(info.pages[0].block_id_hex, INDEX_BLOCK);
        assert_eq!(info.pages[0].size, 314);
        assert_eq!(info.body_sha256_hex, BODY_HASH);
        assert_eq!(info.envelope_sha256_hex, ENVELOPE_HASH);
        assert_eq!(info.envelope_size, 567);
    }

    #[test]
    fn verifies_raw_body_and_detached_signature() {
        let info = openmesh_page_manifest_verify(
            FfiManifestInput::BodyAndSignature {
                body: MANIFEST_BODY.to_vec(),
                signature: detached_signature(),
            },
            SITE_KEY.to_uppercase(),
        )
        .expect("verify body + signature");
        assert_eq!(info.version, 7);
        assert_eq!(info.body_sha256_hex, BODY_HASH);
        assert_eq!(info.envelope_sha256_hex, ENVELOPE_HASH);
    }

    #[test]
    fn verifies_one_page_against_manifest() {
        let result = openmesh_page_verify(
            envelope_input(),
            SITE_KEY.to_string(),
            "index".into(),
            INDEX_PAGE.to_vec(),
        )
        .expect("verify index page");
        assert_eq!(result.page.path, "index");
        assert_eq!(result.page.title, "Trail notes");
        assert_eq!(result.page.block_id_hex, INDEX_BLOCK);
        assert_eq!(result.page.size, 314);
        assert_eq!(result.page.page.block_count, 5);
        assert_eq!(result.manifest.version, 7);
    }

    #[test]
    fn verifies_all_supplied_blocks_and_reports_missing_pages() {
        let all =
            openmesh_page_verify_blocks(envelope_input(), SITE_KEY.to_string(), all_page_blocks())
                .expect("verify site blocks");
        assert!(all.complete);
        assert_eq!(all.pages.len(), 5);
        assert!(all.missing_paths.is_empty());
        assert_eq!(
            all.pages
                .iter()
                .map(|page| page.path.as_str())
                .collect::<Vec<_>>(),
            vec!["index", "about", "notes", "visit", "contact"]
        );

        let partial = openmesh_page_verify_blocks(
            envelope_input(),
            SITE_KEY.to_string(),
            vec![FfiPageBlockBytes {
                path: "index".into(),
                bytes: INDEX_PAGE.to_vec(),
            }],
        )
        .expect("verify partial site");
        assert!(!partial.complete);
        assert_eq!(partial.pages.len(), 1);
        assert_eq!(
            partial.missing_paths,
            vec!["about", "notes", "visit", "contact"]
        );
    }

    #[test]
    fn rejects_tampered_signature_and_tampered_body() {
        let mut envelope = MANIFEST_ENVELOPE.to_vec();
        *envelope.last_mut().expect("last byte") ^= 0x01;
        let tampered = openmesh_page_manifest_verify(
            FfiManifestInput::Envelope { bytes: envelope },
            SITE_KEY.to_string(),
        )
        .expect_err("tampered signature");
        assert!(matches!(tampered, PageVerifyError::SignatureInvalid));

        let mut parsed = ManifestEnvelope::from_bytes(MANIFEST_ENVELOPE).expect("envelope");
        let mut body: ManifestBody = cbor_from_bytes(&parsed.body).expect("body");
        body.pages[0].title = "Tampered title".into();
        parsed.body = body.canonical_bytes();
        let tampered = openmesh_page_manifest_verify(
            FfiManifestInput::Envelope {
                bytes: parsed.to_bytes(),
            },
            SITE_KEY.to_string(),
        )
        .expect_err("tampered body");
        assert!(matches!(tampered, PageVerifyError::SignatureInvalid));
    }

    #[test]
    fn rejects_wrong_site_key_and_invalid_site_key() {
        let wrong = "11".repeat(32);
        let mismatch =
            openmesh_page_manifest_verify(envelope_input(), wrong).expect_err("wrong site key");
        match mismatch {
            PageVerifyError::SiteMismatch {
                manifest_site,
                requested_site,
            } => {
                assert_eq!(manifest_site, SITE_KEY);
                assert_eq!(requested_site, "11".repeat(32));
            }
            other => panic!("expected SiteMismatch, got {other:?}"),
        }

        let invalid = openmesh_page_manifest_verify(envelope_input(), "not-hex".into())
            .expect_err("invalid site key");
        assert!(matches!(invalid, PageVerifyError::InvalidSiteKey { .. }));
    }

    #[test]
    fn rejects_page_and_manifest_version_two() {
        let page_v2 = openmesh_core::services::cbor_bytes(&serde_json::json!({
            "v": 2,
            "blocks": [],
        }));
        let page = openmesh_page_decode(page_v2).expect_err("v2 page");
        assert!(matches!(
            page,
            PageVerifyError::UnsupportedPageVersion { version: 2 }
        ));

        let mut body: ManifestBody = cbor_from_bytes(MANIFEST_BODY).expect("body");
        body.v = 2;
        let manifest = openmesh_page_manifest_verify(
            FfiManifestInput::BodyAndSignature {
                body: body.canonical_bytes(),
                signature: detached_signature(),
            },
            SITE_KEY.to_string(),
        )
        .expect_err("v2 manifest");
        assert!(matches!(
            manifest,
            PageVerifyError::UnsupportedManifestVersion { version: 2 }
        ));
    }

    #[test]
    fn rejects_unsafe_text_and_oversized_inputs() {
        let unsafe_page = openmesh_core::services::cbor_bytes(&serde_json::json!({
            "v": 1,
            "blocks": [{"type": "paragraph", "text": "a\u{0000}b"}],
        }));
        let unsafe_error = openmesh_page_decode(unsafe_page).expect_err("unsafe page text");
        assert!(matches!(unsafe_error, PageVerifyError::UnsafeText { .. }));

        let oversized_page =
            openmesh_page_decode(vec![0u8; MAX_PAGE_BYTES + 1]).expect_err("oversized page");
        assert!(matches!(
            oversized_page,
            PageVerifyError::PageTooLarge { .. }
        ));

        let oversized_manifest = openmesh_page_manifest_verify(
            FfiManifestInput::Envelope {
                bytes: vec![0u8; limits::MAX_MANIFEST_ENVELOPE_BYTES + 1],
            },
            SITE_KEY.to_string(),
        )
        .expect_err("oversized manifest");
        assert!(matches!(
            oversized_manifest,
            PageVerifyError::ManifestTooLarge { .. }
        ));

        let bad_signature = openmesh_page_manifest_verify(
            FfiManifestInput::BodyAndSignature {
                body: MANIFEST_BODY.to_vec(),
                signature: vec![0u8; 63],
            },
            SITE_KEY.to_string(),
        )
        .expect_err("short signature");
        assert!(matches!(
            bad_signature,
            PageVerifyError::InvalidInput { .. }
        ));
    }

    #[test]
    fn rejects_tampered_page_size_and_hash() {
        let mut same_size = INDEX_PAGE.to_vec();
        *same_size.last_mut().expect("last byte") ^= 0x01;
        let hash = openmesh_page_verify(
            envelope_input(),
            SITE_KEY.to_string(),
            "index".into(),
            same_size,
        )
        .expect_err("tampered page");
        match hash {
            PageVerifyError::BlockHashMismatch {
                path,
                expected,
                actual,
            } => {
                assert_eq!(path, "index");
                assert_eq!(expected, INDEX_BLOCK);
                assert_ne!(actual, expected);
            }
            other => panic!("expected hash mismatch, got {other:?}"),
        }

        let short = INDEX_PAGE[..INDEX_PAGE.len() - 1].to_vec();
        let size = openmesh_page_verify(
            envelope_input(),
            SITE_KEY.to_string(),
            "index".into(),
            short,
        )
        .expect_err("short page");
        assert!(matches!(
            size,
            PageVerifyError::BlockSizeMismatch {
                expected: 314,
                actual: 313,
                ..
            }
        ));
    }

    #[test]
    fn rejects_unknown_and_duplicate_page_blocks() {
        let unknown = openmesh_page_verify_blocks(
            envelope_input(),
            SITE_KEY.to_string(),
            vec![FfiPageBlockBytes {
                path: "missing".into(),
                bytes: INDEX_PAGE.to_vec(),
            }],
        )
        .expect_err("unknown page");
        assert!(matches!(unknown, PageVerifyError::UnknownPage { .. }));

        let duplicate = openmesh_page_verify_blocks(
            envelope_input(),
            SITE_KEY.to_string(),
            vec![
                FfiPageBlockBytes {
                    path: "index".into(),
                    bytes: INDEX_PAGE.to_vec(),
                },
                FfiPageBlockBytes {
                    path: "index".into(),
                    bytes: INDEX_PAGE.to_vec(),
                },
            ],
        )
        .expect_err("duplicate page");
        assert!(matches!(duplicate, PageVerifyError::DuplicatePage { .. }));

        let unknown_path = openmesh_page_verify(
            envelope_input(),
            SITE_KEY.to_string(),
            "missing".into(),
            INDEX_PAGE.to_vec(),
        )
        .expect_err("unknown path");
        assert!(matches!(unknown_path, PageVerifyError::UnknownPage { .. }));
    }

    #[test]
    fn detached_fixture_signature_is_64_bytes() {
        // Signing is deliberately absent from this FFI (no seed parameters): tests can only
        // verify the checked-in fixture key, never re-sign with a test seed.
        assert_eq!(detached_signature().len(), MANIFEST_SIGNATURE_LEN);
        let info = openmesh_page_manifest_verify(envelope_input(), SITE_KEY.to_string())
            .expect("valid fixture");
        assert_eq!(info.site_key_hex, SITE_KEY);
    }

    #[test]
    fn page_request_helpers_build_and_parse_exact_bridge_grammar() {
        let root = openmesh_page_request_root(SITE_KEY.to_uppercase()).expect("root request");
        assert_eq!(root, format!("OM/page/1 root {SITE_KEY}"));
        assert!(root.len() <= MAX_PAGE_REQUEST_CHARS);
        assert_eq!(
            openmesh_page_request_parse(root),
            Some(FfiPageRequest::Root {
                site_key_hex: SITE_KEY.to_string(),
            })
        );

        let block = openmesh_page_request_block(INDEX_BLOCK.to_uppercase()).expect("block request");
        assert_eq!(block, format!("OM/page/1 block {INDEX_BLOCK}"));
        assert!(block.len() <= MAX_PAGE_REQUEST_CHARS);
        assert_eq!(
            openmesh_page_request_parse(block),
            Some(FfiPageRequest::Block {
                block_id_hex: INDEX_BLOCK.to_string(),
            })
        );

        assert_eq!(
            openmesh_page_request_parse("unrelated control text".into()),
            None
        );
        assert_eq!(
            openmesh_page_request_parse("OM/page/1 root not-hex".into()),
            None
        );
        assert_eq!(
            openmesh_page_request_parse(format!("OM/page/1 root {SITE_KEY} extra")),
            None
        );
        assert!(matches!(
            openmesh_page_request_root("not-hex".into()),
            Err(PageVerifyError::InvalidSiteKey { .. })
        ));
        assert!(matches!(
            openmesh_page_request_block("not-hex".into()),
            Err(PageVerifyError::InvalidInput { .. })
        ));
    }

    #[test]
    fn block_id_helper_matches_fixture_manifest_entries() {
        assert_eq!(openmesh_page_block_id_hex(INDEX_PAGE.to_vec()), INDEX_BLOCK);
        assert_eq!(
            openmesh_page_block_id_hex(MANIFEST_ENVELOPE.to_vec()),
            ENVELOPE_HASH
        );
        let info = openmesh_page_manifest_verify(envelope_input(), SITE_KEY.to_string())
            .expect("verify envelope");
        for entry in &info.pages {
            let bytes = match entry.path.as_str() {
                "index" => INDEX_PAGE,
                "about" => ABOUT_PAGE,
                "notes" => NOTES_PAGE,
                "visit" => VISIT_PAGE,
                "contact" => CONTACT_PAGE,
                other => panic!("unexpected fixture page {other}"),
            };
            assert_eq!(
                openmesh_page_block_id_hex(bytes.to_vec()),
                entry.block_id_hex
            );
        }
    }

    #[test]
    fn block_id_helper_does_not_validate() {
        // Hash of arbitrary bytes is still SHA-256; verification, not hashing, is the gate.
        assert_eq!(openmesh_page_block_id_hex(Vec::new()).len(), 64);
        assert_eq!(
            openmesh_page_block_id_hex(b"abc".to_vec()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
