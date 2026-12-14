//! Golden fixture replay for OMPage block-level deltas (`content/pages/fixtures/delta-site/`).
//!
//! These are **page fixtures**, not OMP/1 protocol vectors: they pin the canonical delta bytes,
//! the embedded signed v8 manifest, the single carried page block and the applied block set.
//! `protocol/vectors/` is untouched by this feature.
//!
//! The v7 base is the checked-in `text-site` fixture; the v8 target is `delta-site`. The fixture
//! set is checked in and never generated as part of the normal test run. Regenerating it is a
//! reviewed operation:
//!
//! ```text
//! OPENMESH_PAGES_REGENERATE=1 cargo test -p openmesh-core --test pages_delta_fixtures \
//!     regenerate_delta_site_fixture -- --ignored
//! ```
//!
//! Review the diff (delta bytes, embedded manifest, carried block, hashes, sizes) before
//! committing. Changing expected bytes is a schema change under pages-deltas.md §9 and
//! ADR-0013 §2.10.

use std::collections::{BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};

use openmesh_core::crypto::Identity;
use openmesh_core::error::Error;
use openmesh_core::pages::{
    BlockId, MIME_PAGE_MANIFEST_CBOR, ManifestBody, Page, PageEntry, PagePath, SiteKey,
    VerifiedManifest, block_id, verify_block, verify_manifest,
};
use openmesh_core::pages_delta::{
    DELTA_FORMAT_VERSION, DeltaBlock, MIME_PAGE_DELTA_CBOR, PageDelta,
    TYPICAL_DELTA_PAYLOAD_MAX_BYTES, TYPICAL_DELTA_PAYLOAD_MIN_BYTES, VersionManifest,
    delta_limits,
};
use serde::Deserialize;
use serde_json::{Value, json};

/// Repository-relative location of the checked-in v8 target fixture.
const SITE_REL: &str = "content/pages/fixtures/delta-site";
/// Repository-relative location of the checked-in v7 base fixture.
const BASE_REL: &str = "content/pages/fixtures/text-site";
/// Opt-in switch for the fixture regeneration helper; the normal test run never writes files.
const REGENERATE_ENV: &str = "OPENMESH_PAGES_REGENERATE";

#[derive(Debug, Deserialize)]
struct DeltaSiteDescriptor {
    test_key: TestKey,
    base: BaseDescriptor,
    version: u64,
    updated_ms: u64,
    index: String,
    pages: Vec<PageDescriptor>,
}

#[derive(Debug, Deserialize)]
struct BaseDescriptor {
    dir: String,
    version: u64,
}

#[derive(Debug, Deserialize)]
struct TestKey {
    warning: String,
    seed_hex: String,
}

#[derive(Debug, Deserialize)]
struct PageDescriptor {
    path: String,
    title: String,
    file: String,
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn site_dir() -> PathBuf {
    repo_root().join(SITE_REL)
}

fn base_dir(descriptor: &DeltaSiteDescriptor) -> PathBuf {
    site_dir().join(&descriptor.base.dir)
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> T {
    let text =
        fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("parse {} as fixture metadata: {error}", path.display()))
}

fn fixture_identity(descriptor: &DeltaSiteDescriptor) -> Identity {
    assert!(
        descriptor.test_key.warning.contains("TEST"),
        "fixture key must be clearly marked as test-only"
    );
    let seed: [u8; 32] = hex::decode(&descriptor.test_key.seed_hex)
        .expect("fixture seed is hex")
        .try_into()
        .expect("fixture seed is 32 bytes");
    Identity::from_seed(&seed)
}

/// Rebuild the v8 target from the authoring JSON: canonical page blocks plus the manifest body.
fn build_target(
    dir: &Path,
    descriptor: &DeltaSiteDescriptor,
    identity: &Identity,
) -> (ManifestBody, Vec<(String, Vec<u8>)>) {
    let mut entries = Vec::new();
    let mut blocks = Vec::new();
    for page in &descriptor.pages {
        let path = dir.join(&page.file);
        let authoring = fs::read(&path)
            .unwrap_or_else(|error| panic!("read authoring page {}: {error}", path.display()));
        let document = Page::from_json(&authoring)
            .unwrap_or_else(|error| panic!("parse authoring page {}: {error}", path.display()));
        assert_eq!(
            document.unsupported_blocks(),
            0,
            "fixture page {} uses an unsupported block type",
            page.path
        );
        assert!(
            document.blocked_links().is_empty(),
            "fixture page {} has a blocked link target",
            page.path
        );
        let bytes = document
            .to_cbor()
            .unwrap_or_else(|error| panic!("encode page {} as canonical CBOR: {error}", page.path));
        entries.push(PageEntry {
            path: PagePath::parse(&page.path).expect("fixture page path is valid"),
            title: page.title.clone(),
            block: block_id(&bytes),
            size: bytes.len() as u32,
        });
        blocks.push((page.path.clone(), bytes));
    }
    let body = ManifestBody::new(
        SiteKey::from_identity(identity),
        descriptor.version,
        descriptor.updated_ms,
        PagePath::parse(&descriptor.index).expect("fixture index path is valid"),
        entries,
    );
    body.validate().expect("fixture manifest body is valid");
    (body, blocks)
}

/// Load and verify the checked-in v7 base manifest and its blocks.
fn load_base(dir: &Path, site: &SiteKey, version: u64) -> VerifiedManifest {
    let envelope = fs::read(dir.join("manifest-envelope.cbor"))
        .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()));
    let verified =
        verify_manifest(&envelope, site).expect("base manifest verifies against the site");
    assert_eq!(verified.body.version, version, "base fixture version");
    for entry in &verified.body.pages {
        let path = dir
            .join("blocks")
            .join(format!("{}.cbor", entry.path.as_str()));
        let bytes =
            fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
        verify_block(&bytes, &entry.block)
            .unwrap_or_else(|error| panic!("base block {} does not match: {error}", entry.path));
        assert_eq!(entry.size as usize, bytes.len());
    }
    verified
}

/// Build the canonical v7 -> v8 delta from the two verified manifests and the target page bytes.
fn build_delta(
    base: &VerifiedManifest,
    target: &VerifiedManifest,
    target_pages: &[(String, Vec<u8>)],
) -> PageDelta {
    let diff = VersionManifest::diff(&base.body, &target.body);
    let mut carried = Vec::new();
    for block in &diff.carried_blocks {
        let (path, bytes) = target_pages
            .iter()
            .find(|(_, bytes)| block_id(bytes) == *block)
            .unwrap_or_else(|| panic!("target manifest block {block} has no authoring page"));
        assert!(
            target
                .body
                .pages
                .iter()
                .any(|entry| entry.path.as_str() == path.as_str()),
            "carried block must belong to a target page"
        );
        carried.push(DeltaBlock::new(bytes.clone()).expect("carried block fits a delta"));
    }
    assert!(
        carried.len() <= delta_limits::MAX_DELTA_BLOCKS,
        "fixture delta respects the block bound"
    );
    PageDelta::from_manifests(base, target, carried).expect("fixture delta is constructible")
}

fn cached_block_ids(manifest: &VerifiedManifest) -> Vec<BlockId> {
    manifest
        .body
        .pages
        .iter()
        .map(|entry| entry.block)
        .chain(manifest.body.assets.iter().map(|asset| asset.block))
        .collect()
}

fn expected_entries(manifest: &ManifestBody) -> Value {
    serde_json::to_value(&manifest.pages).expect("page entries serialize")
}

#[test]
fn delta_site_fixture_replays() {
    let dir = site_dir();
    let descriptor: DeltaSiteDescriptor = read_json(&dir.join("site.json"));
    let identity = fixture_identity(&descriptor);
    let site = SiteKey::from_identity(&identity);
    assert_eq!(site.to_hex(), descriptor.test_key.site_key());

    // Base v7: verified signed manifest and all referenced blocks present.
    let base = load_base(&base_dir(&descriptor), &site, descriptor.base.version);
    assert_eq!(base.body.pages.len(), 5);
    assert_eq!(base.body.assets.len(), 0);

    // Target v8 rebuilt from authoring JSON; deterministic.
    let (body, target_pages) = build_target(&dir, &descriptor, &identity);
    let (body_again, target_pages_again) = build_target(&dir, &descriptor, &identity);
    assert_eq!(body, body_again);
    assert_eq!(target_pages, target_pages_again);

    let target_body_bytes =
        fs::read(dir.join("manifest-body.cbor")).expect("read manifest-body.cbor");
    assert_eq!(
        target_body_bytes,
        body.canonical_bytes(),
        "manifest-body.cbor drifted; regenerate the fixture"
    );
    let target_envelope_bytes =
        fs::read(dir.join("manifest-envelope.cbor")).expect("read manifest-envelope.cbor");
    let target = verify_manifest(&target_envelope_bytes, &site)
        .expect("target manifest signature verifies against the fixture site key");
    assert_eq!(target.body, body);
    assert_eq!(
        target.body_hash,
        block_id(&body.canonical_bytes()),
        "target body hash is SHA-256 of the canonical body"
    );

    // Only the edited page differs; the other four page blocks are byte-identical to v7 and are
    // referenced, not re-sent.
    let diff = VersionManifest::diff(&base.body, &target.body);
    assert_eq!(diff.updated.len(), 1, "one changed page");
    assert_eq!(diff.updated[0].path.as_str(), "index");
    assert_eq!(diff.added.len(), 0);
    assert_eq!(diff.removed.len(), 0);
    assert_eq!(diff.unchanged.len(), 4);
    for entry in &diff.unchanged {
        let base_bytes = fs::read(
            base_dir(&descriptor)
                .join("blocks")
                .join(format!("{}.cbor", entry.path.as_str())),
        )
        .expect("read base block");
        let target_bytes = target_pages
            .iter()
            .find(|(path, _)| path == entry.path.as_str())
            .map(|(_, bytes)| bytes)
            .expect("target page bytes");
        assert_eq!(&base_bytes, target_bytes);
        assert_eq!(block_id(target_bytes), entry.block);
    }

    // The delta is the checked-in canonical bytes and carries exactly one block.
    let delta = build_delta(&base, &target, &target_pages);
    let delta_bytes = delta.canonical_bytes().expect("delta encodes canonically");
    let committed =
        fs::read(dir.join("delta.cbor")).expect("read delta.cbor (regenerate the fixture)");
    assert_eq!(
        committed, delta_bytes,
        "delta.cbor drifted from the verified manifests; regenerate the fixture"
    );
    assert_eq!(delta.blocks.len(), 1, "only the changed page is carried");
    assert_eq!(delta.blocks[0].block, diff.carried_blocks[0]);
    assert_eq!(delta.from_version, 7);
    assert_eq!(delta.from_body_hash, base.body_hash);
    for entry in &diff.unchanged {
        assert!(
            !delta.blocks.iter().any(|block| block.block == entry.block),
            "unchanged block {} must not be re-sent",
            entry.path
        );
    }
    let changed_path = target
        .body
        .page(&PagePath::parse("index").unwrap())
        .expect("target has index")
        .block;
    assert_eq!(delta.blocks[0].block, changed_path);

    // Canonical round-trip: decode normalizes nothing, re-encode is byte-identical.
    let decoded = PageDelta::decode(&committed).expect("delta decodes");
    assert_eq!(decoded, delta);
    assert_eq!(decoded.canonical_bytes().unwrap(), committed);
    assert_eq!(decoded.id().unwrap(), block_id(&committed));
    assert_eq!(decoded.size().unwrap(), committed.len());
    assert_eq!(
        decoded.manifest, target_envelope_bytes,
        "the delta embeds the exact signed v8 envelope"
    );
    assert_eq!(
        decoded.verify(&site).expect("delta target verifies").body,
        body
    );

    // The carried block bytes are the checked-in changed block, and only that block is on disk.
    let carried = fs::read(dir.join("blocks").join("index.cbor")).expect("read blocks/index.cbor");
    assert_eq!(carried, delta.blocks[0].bytes);
    assert_eq!(delta.blocks[0].block, block_id(&carried));
    let mut committed_blocks: Vec<String> = fs::read_dir(dir.join("blocks"))
        .expect("read blocks directory")
        .map(|entry| {
            entry
                .expect("block dir entry")
                .file_name()
                .into_string()
                .expect("utf-8 file name")
        })
        .collect();
    committed_blocks.sort();
    assert_eq!(
        committed_blocks,
        vec!["index.cbor".to_string()],
        "the fixture stores only carried blocks; unchanged pages stay in text-site"
    );

    // Apply base + delta and compare with the full v8 manifest and block set.
    let base_blocks = cached_block_ids(&base);
    let applied = decoded
        .apply(&site, &base, &base_blocks)
        .expect("delta applies to the cached v7 site");
    assert_eq!(applied.manifest.body, body, "applied manifest is full v8");
    assert_eq!(
        applied.manifest.body_bytes,
        body.canonical_bytes(),
        "applied target body bytes are exact"
    );
    assert_eq!(
        applied.manifest.body_hash,
        block_id(&body.canonical_bytes())
    );
    let mut full_blocks: BTreeSet<BlockId> = body.pages.iter().map(|entry| entry.block).collect();
    full_blocks.extend(body.assets.iter().map(|asset| asset.block));
    assert_eq!(
        applied.blocks(),
        full_blocks.iter().copied().collect::<Vec<_>>().as_slice()
    );
    assert_eq!(applied.carried_blocks(), &diff.carried_blocks[..]);
    assert_eq!(applied.reused_blocks(), &diff.reused_blocks[..]);
    // The replaced v7 index block is no longer referenced: it becomes stale after the swap.
    assert_eq!(applied.stale_blocks(), &diff.stale_blocks[..]);
    assert_eq!(applied.stale_blocks().len(), 1);
    assert_eq!(
        applied.stale_blocks()[0],
        base.body
            .page(&PagePath::parse("index").unwrap())
            .expect("base has index")
            .block
    );
    assert_eq!(applied.version.unchanged.len(), 4);
    assert_eq!(applied.version.updated.len(), 1);
    assert_eq!(applied.version.added.len(), 0);
    assert_eq!(applied.version.removed.len(), 0);

    // Reconstruct the v8 block set from cache + delta and compare with the full target bytes.
    let mut reconstructed: HashMap<BlockId, Vec<u8>> = HashMap::new();
    for (_, bytes) in &target_pages {
        if diff.carried_blocks.contains(&block_id(bytes)) {
            continue;
        }
        reconstructed.insert(block_id(bytes), bytes.clone());
    }
    for block in &delta.blocks {
        reconstructed.insert(block.block, block.bytes.clone());
    }
    for (path, bytes) in &target_pages {
        assert_eq!(
            reconstructed.get(&block_id(bytes)),
            Some(bytes),
            "base + delta must reconstruct the full v8 page {path}"
        );
    }

    // Size bounds and the exact computed numbers.
    let carried_payload: usize = delta.blocks.iter().map(|block| block.bytes.len()).sum();
    let full_transfer = target_envelope_bytes.len()
        + body
            .pages
            .iter()
            .map(|entry| entry.size as usize)
            .sum::<usize>();
    assert!(
        delta_bytes.len() <= delta_limits::MAX_DELTA_BYTES,
        "delta respects the hard bound"
    );
    assert!(
        (TYPICAL_DELTA_PAYLOAD_MIN_BYTES..=TYPICAL_DELTA_PAYLOAD_MAX_BYTES)
            .contains(&carried_payload),
        "the carried payload ({carried_payload} B) is in the contract's 100-800 B band"
    );
    assert!(
        delta_bytes.len() < full_transfer,
        "a delta must cost less than a full v8 transfer"
    );

    // expected.json is the generated, human-readable record of those exact numbers.
    let expected: Value = read_json(&dir.join("expected.json"));
    assert_eq!(expected["delta_format_version"], DELTA_FORMAT_VERSION);
    assert_eq!(expected["delta_mime"], MIME_PAGE_DELTA_CBOR);
    assert_eq!(expected["site"], site.to_hex());
    assert_eq!(expected["test_key"]["site"], site.to_hex());
    assert_eq!(expected["base"]["version"], base.body.version);
    assert_eq!(expected["base"]["body_hash"], base.body_hash.to_hex());
    assert_eq!(
        expected["base"]["envelope_size"],
        fs::metadata(base_dir(&descriptor).join("manifest-envelope.cbor"))
            .expect("base envelope metadata")
            .len()
    );
    assert_eq!(expected["target"]["version"], descriptor.version);
    assert_eq!(expected["target"]["updated_ms"], descriptor.updated_ms);
    assert_eq!(expected["target"]["body_hash"], target.body_hash.to_hex());
    assert_eq!(
        expected["target"]["envelope_size"],
        target_envelope_bytes.len() as u64
    );
    assert_eq!(
        expected["target"]["envelope_sha256"],
        block_id(&target_envelope_bytes).to_hex()
    );
    assert_eq!(expected["target"]["pages"], expected_entries(&body));
    assert_eq!(
        expected["target"]["full_transfer_bytes"],
        full_transfer as u64
    );
    assert_eq!(expected["delta"]["sha256"], block_id(&committed).to_hex());
    assert_eq!(expected["delta"]["size"], committed.len() as u64);
    assert_eq!(
        expected["delta"]["carried_payload_bytes"],
        carried_payload as u64
    );
    assert_eq!(
        expected["delta"]["manifest_bytes"],
        target_envelope_bytes.len() as u64
    );
    assert_eq!(
        expected["delta"]["overhead_bytes"],
        (committed.len() - carried_payload - target_envelope_bytes.len()) as u64
    );
    assert_eq!(
        expected["delta"]["max_bytes"],
        delta_limits::MAX_DELTA_BYTES as u64
    );
    assert_eq!(
        expected["delta"]["max_blocks"],
        delta_limits::MAX_DELTA_BLOCKS as u64
    );
    assert_eq!(
        expected["delta"]["savings_vs_full_transfer_bytes"],
        (full_transfer - committed.len()) as u64
    );
    assert_eq!(
        expected["delta"]["typical_payload_band"]["carried_payload_within_band"],
        true
    );
    assert_eq!(
        expected["delta"]["typical_payload_band"]["whole_envelope_within_band"],
        false
    );
    assert_eq!(
        expected["changes"]["updated"],
        json!(["index"]),
        "expected.json records the changed page path"
    );
    assert_eq!(expected["changes"]["added"], json!([]));
    assert_eq!(expected["changes"]["removed"], json!([]));
    assert_eq!(
        expected["changes"]["carried_blocks"],
        serde_json::to_value(&diff.carried_blocks).unwrap()
    );
    assert_eq!(
        expected["changes"]["reused_blocks"],
        serde_json::to_value(&diff.reused_blocks).unwrap()
    );
    assert_eq!(
        expected["changes"]["stale_blocks"],
        serde_json::to_value(&diff.stale_blocks).unwrap()
    );
    assert_eq!(
        expected["changes"]["unchanged"],
        serde_json::to_value(
            diff.unchanged
                .iter()
                .map(|entry| entry.path.as_str())
                .collect::<Vec<_>>()
        )
        .unwrap()
    );
    assert_eq!(
        expected["applied"]["blocks"],
        serde_json::to_value(applied.blocks()).unwrap()
    );
    assert_eq!(
        expected["applied"]["manifest_body_sha256"],
        applied.manifest.body_hash.to_hex()
    );
    assert_eq!(expected["applied"]["matches_full_v8_transfer"], true);
    assert_eq!(
        expected["negative_cases"]
            .as_array()
            .expect("negative cases are documented")
            .len(),
        8,
        "every rejection class has a documented fixture case"
    );
}

#[test]
fn delta_site_negative_cases_are_rejected() {
    let dir = site_dir();
    let descriptor: DeltaSiteDescriptor = read_json(&dir.join("site.json"));
    let identity = fixture_identity(&descriptor);
    let site = SiteKey::from_identity(&identity);
    let base = load_base(&base_dir(&descriptor), &site, descriptor.base.version);
    let (body, target_pages) = build_target(&dir, &descriptor, &identity);
    let target_envelope = fs::read(dir.join("manifest-envelope.cbor")).expect("target envelope");
    let target = verify_manifest(&target_envelope, &site).expect("target verifies");
    let delta = build_delta(&base, &target, &target_pages);
    let base_blocks = cached_block_ids(&base);

    // 1. Tampered carried block: hash mismatch, refused.
    let mut tampered_block = delta.clone();
    tampered_block.blocks[0].bytes[0] ^= 0xff;
    assert!(matches!(
        tampered_block.apply(&site, &base, &base_blocks),
        Err(Error::Malformed(message)) if message.contains("block hash")
    ));

    // 2. Tampered target manifest body: the page-manifest signature no longer verifies.
    let mut tampered_manifest = delta.clone();
    let mut envelope =
        openmesh_core::pages::ManifestEnvelope::from_bytes(&tampered_manifest.manifest).unwrap();
    let last = envelope.body.len() - 1;
    envelope.body[last] ^= 0x01;
    tampered_manifest.manifest = envelope.to_bytes();
    assert!(tampered_manifest.apply(&site, &base, &base_blocks).is_err());

    // 3. Wrong base version: a v7 -> v8 delta cannot apply to any other cached version.
    let mut wrong_base = delta.clone();
    wrong_base.from_version = 6;
    assert!(matches!(
        wrong_base.apply(&site, &base, &base_blocks),
        Err(Error::Malformed(message)) if message.contains("base version")
    ));

    // 4. Wrong base body hash at the same version.
    let mut wrong_hash = delta.clone();
    wrong_hash.from_body_hash = block_id(b"not the cached base");
    assert!(matches!(
        wrong_hash.apply(&site, &base, &base_blocks),
        Err(Error::Malformed(message)) if message.contains("base manifest hash")
    ));

    // 5. Replay against the already-updated cache: the exact delta is refused because its base
    //    binding names v7, and a re-based delta is refused as a same-version no-op.
    let target_blocks = cached_block_ids(&target);
    assert!(matches!(
        delta.apply(&site, &target, &target_blocks),
        Err(Error::Malformed(message)) if message.contains("base version")
    ));
    let mut replay = delta.clone();
    replay.from_version = target.body.version;
    replay.from_body_hash = target.body_hash;
    assert!(matches!(
        replay.apply(&site, &target, &target_blocks),
        Err(Error::Malformed(message)) if message.contains("not newer")
    ));

    // 6. Rollback: a delta built from v9 that targets v8, against a v9 cache.
    let newer_body = ManifestBody::new(
        site,
        9,
        descriptor.updated_ms + 1,
        body.index.clone(),
        body.pages.clone(),
    );
    let newer_envelope = newer_body.sign(&identity).unwrap().to_bytes();
    let newer = verify_manifest(&newer_envelope, &site).unwrap();
    let rollback = PageDelta {
        v: DELTA_FORMAT_VERSION,
        from_version: 9,
        from_body_hash: newer.body_hash,
        manifest: target_envelope.clone(),
        blocks: Vec::new(),
    };
    assert!(matches!(
        rollback.apply(&site, &newer, cached_block_ids(&newer).as_slice()),
        Err(Error::Malformed(message)) if message.contains("rollback")
    ));

    // 7. Same-version equivocation: a different v8 body must never overwrite the cached copy.
    let equivocating_body = ManifestBody::new(
        site,
        8,
        descriptor.updated_ms + 1,
        body.index.clone(),
        body.pages.clone(),
    );
    let equivocating_envelope = equivocating_body.sign(&identity).unwrap().to_bytes();
    let equivocating = verify_manifest(&equivocating_envelope, &site).unwrap();
    assert_ne!(equivocating.body_hash, target.body_hash);
    let equivocation = PageDelta {
        v: DELTA_FORMAT_VERSION,
        from_version: 8,
        from_body_hash: equivocating.body_hash,
        manifest: target_envelope.clone(),
        blocks: Vec::new(),
    };
    assert!(matches!(
        equivocation.apply(&site, &equivocating, cached_block_ids(&equivocating).as_slice()),
        Err(Error::Malformed(message)) if message.contains("equivocates")
    ));

    // 8. Oversized envelope, too many blocks, extra and missing carried blocks, wrong site,
    //    and a cache that no longer has a reused block.
    let oversized = vec![0u8; delta_limits::MAX_DELTA_BYTES + 1];
    assert!(matches!(
        PageDelta::decode(&oversized),
        Err(Error::PayloadTooLarge { .. })
    ));
    let mut overfull = delta.clone();
    overfull.blocks = (0..=delta_limits::MAX_DELTA_BLOCKS)
        .map(|index| DeltaBlock {
            block: BlockId::from_bytes([index as u8; 32]),
            size: 0,
            bytes: Vec::new(),
        })
        .collect();
    assert!(matches!(
        overfull.canonical_bytes(),
        Err(Error::Malformed(message)) if message.contains("more than 8 blocks")
    ));

    let mut missing = delta.clone();
    missing.blocks.clear();
    assert!(matches!(
        missing.apply(&site, &base, &base_blocks),
        Err(Error::Malformed(message)) if message.contains("missing a block")
    ));

    let mut extra = delta.clone();
    let unchanged_block = body
        .pages
        .iter()
        .find(|entry| entry.path.as_str() != "index")
        .expect("an unchanged page")
        .block;
    let unchanged_block_entry = body
        .pages
        .iter()
        .find(|entry| entry.block == unchanged_block)
        .expect("unchanged entry");
    extra.blocks.push(DeltaBlock {
        block: unchanged_block,
        size: unchanged_block_entry.size,
        bytes: target_pages
            .iter()
            .find(|(_, bytes)| block_id(bytes) == unchanged_block)
            .expect("unchanged bytes")
            .1
            .clone(),
    });
    assert!(matches!(
        extra.apply(&site, &base, &base_blocks),
        Err(Error::Malformed(message)) if message.contains("does not need")
    ));

    let other_site = SiteKey::from_identity(&Identity::from_seed(&[0x11; 32]));
    assert!(delta.apply(&other_site, &base, &base_blocks).is_err());
    assert!(matches! (
        delta.apply(&site, &base, &[]),
        Err(Error::Malformed(message)) if message.contains("cached site is missing")
    ));

    // The documented negative cases match the names exercised above.
    let expected: Value = read_json(&dir.join("expected.json"));
    let cases: Vec<&str> = expected["negative_cases"]
        .as_array()
        .expect("negative cases")
        .iter()
        .map(|case| case["case"].as_str().expect("case name"))
        .collect();
    for required in [
        "tampered-carried-block",
        "tampered-target-manifest",
        "wrong-base-version",
        "wrong-base-body-hash",
        "replay-same-version",
        "rollback-older-target",
        "equivocation-same-version",
        "oversized-and-overfull",
    ] {
        assert!(
            cases.contains(&required),
            "expected.json documents {required}"
        );
    }
    // Fixture metadata sanity that also pins the site/key/base relationship.
    assert_eq!(expected["site"], site.to_hex());
    assert_eq!(expected["base"]["version"], descriptor.base.version);
}

#[test]
fn delta_fixture_does_not_touch_wire_types() {
    // The delta rides the existing Attachment transport; it must not depend on the frame layer,
    // the engine, resource kinds or resource manifests.
    let source = include_str!("../src/pages_delta.rs");
    for forbidden in [
        "Frame",
        "wire::",
        "engine::",
        "ResourceKind",
        "ResourceManifest",
    ] {
        assert!(
            !source.contains(forbidden),
            "pages_delta.rs must not reference {forbidden}; deltas are Attachment + MIME only"
        );
    }
    assert_eq!(
        MIME_PAGE_MANIFEST_CBOR,
        "application/openmesh-page-manifest+cbor"
    );
}

/// Regenerate the checked-in delta fixture. Ignored by default; opt in with
/// `OPENMESH_PAGES_REGENERATE=1`.
#[test]
#[ignore = "writes content/pages/fixtures/delta-site; run explicitly with OPENMESH_PAGES_REGENERATE=1"]
fn regenerate_delta_site_fixture() {
    if std::env::var(REGENERATE_ENV).as_deref() != Ok("1") {
        eprintln!(
            "refusing to write fixtures: set {REGENERATE_ENV}=1 and run with --ignored after reviewing \
             the authoring JSON changes"
        );
        return;
    }
    let dir = site_dir();
    let descriptor: DeltaSiteDescriptor = read_json(&dir.join("site.json"));
    let identity = fixture_identity(&descriptor);
    let site = SiteKey::from_identity(&identity);
    let base = load_base(&base_dir(&descriptor), &site, descriptor.base.version);
    let (body, target_pages) = build_target(&dir, &descriptor, &identity);
    let target_envelope = body.sign(&identity).expect("sign target manifest");
    let target_envelope_bytes = target_envelope.to_bytes();
    let target = verify_manifest(&target_envelope_bytes, &site).expect("target verifies");
    let delta = build_delta(&base, &target, &target_pages);
    let delta_bytes = delta.canonical_bytes().expect("delta encodes");
    let diff = VersionManifest::diff(&base.body, &target.body);

    fs::create_dir_all(dir.join("blocks")).expect("create blocks directory");
    for (path, bytes) in &target_pages {
        if diff.carried_blocks.contains(&block_id(bytes)) {
            fs::write(dir.join("blocks").join(format!("{path}.cbor")), bytes)
                .unwrap_or_else(|error| panic!("write blocks/{path}.cbor: {error}"));
        }
    }

    let body_bytes = body.canonical_bytes();
    fs::write(dir.join("manifest-body.cbor"), &body_bytes).expect("write manifest-body.cbor");
    fs::write(dir.join("manifest-envelope.cbor"), &target_envelope_bytes)
        .expect("write manifest-envelope.cbor");
    fs::write(dir.join("delta.cbor"), &delta_bytes).expect("write delta.cbor");

    let carried_payload: usize = delta.blocks.iter().map(|block| block.bytes.len()).sum();
    let full_transfer = target_envelope_bytes.len()
        + body
            .pages
            .iter()
            .map(|entry| entry.size as usize)
            .sum::<usize>();
    let unchanged_paths: Vec<&str> = diff
        .unchanged
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    let updated_paths: Vec<&str> = diff
        .updated
        .iter()
        .map(|entry| entry.path.as_str())
        .collect();
    let added_paths: Vec<&str> = diff.added.iter().map(|entry| entry.path.as_str()).collect();
    let removed_paths: Vec<&str> = diff.removed.iter().map(PagePath::as_str).collect();

    let expected = json!({
        "$comment": "Generated by crates/openmesh-core/tests/pages_delta_fixtures.rs; do not edit by hand. See content/pages/fixtures/delta-site/README.md.",
        "test_key": {
            "warning": descriptor.test_key.warning,
            "seed_hex": descriptor.test_key.seed_hex,
            "site": site.to_hex(),
        },
        "site": site.to_hex(),
        "delta_format_version": DELTA_FORMAT_VERSION,
        "delta_mime": MIME_PAGE_DELTA_CBOR,
        "base": {
            "source": BASE_REL,
            "version": base.body.version,
            "body_hash": base.body_hash.to_hex(),
            "envelope_sha256": block_id(
                &fs::read(base_dir(&descriptor).join("manifest-envelope.cbor"))
                    .expect("read base envelope"),
            ).to_hex(),
            "envelope_size": fs::metadata(base_dir(&descriptor).join("manifest-envelope.cbor"))
                .expect("base envelope metadata").len(),
            "pages": serde_json::to_value(&base.body.pages).expect("base entries"),
        },
        "target": {
            "version": target.body.version,
            "updated_ms": target.body.updated_ms,
            "body_hash": target.body_hash.to_hex(),
            "envelope_sha256": block_id(&target_envelope_bytes).to_hex(),
            "envelope_size": target_envelope_bytes.len(),
            "pages": expected_entries(&target.body),
            "semantic_source": "pages/*.json (complete v8 authoring form)",
            "full_transfer_bytes": full_transfer,
        },
        "delta": {
            "sha256": block_id(&delta_bytes).to_hex(),
            "size": delta_bytes.len(),
            "manifest_bytes": target_envelope_bytes.len(),
            "carried_payload_bytes": carried_payload,
            "overhead_bytes": delta_bytes.len() - carried_payload - target_envelope_bytes.len(),
            "max_bytes": delta_limits::MAX_DELTA_BYTES,
            "max_blocks": delta_limits::MAX_DELTA_BLOCKS,
            "savings_vs_full_transfer_bytes": full_transfer - delta_bytes.len(),
            "typical_payload_band": {
                "min_bytes": TYPICAL_DELTA_PAYLOAD_MIN_BYTES,
                "max_bytes": TYPICAL_DELTA_PAYLOAD_MAX_BYTES,
                "carried_payload_within_band": (TYPICAL_DELTA_PAYLOAD_MIN_BYTES..=TYPICAL_DELTA_PAYLOAD_MAX_BYTES).contains(&carried_payload),
                "whole_envelope_within_band": (TYPICAL_DELTA_PAYLOAD_MIN_BYTES..=TYPICAL_DELTA_PAYLOAD_MAX_BYTES).contains(&delta_bytes.len()),
                "note": "The 100-800 B ROADMAP target measures the changed-block payload. A delta also carries the mandatory signed target manifest (see target.envelope_size), so the whole envelope is larger; the v0.9 exit criterion is <1 KiB."
            }
        },
        "changes": {
            "unchanged": unchanged_paths,
            "updated": updated_paths,
            "added": added_paths,
            "removed": removed_paths,
            "carried_blocks": serde_json::to_value(&diff.carried_blocks).expect("carried blocks"),
            "reused_blocks": serde_json::to_value(&diff.reused_blocks).expect("reused blocks"),
            "stale_blocks": serde_json::to_value(&diff.stale_blocks).expect("stale blocks"),
        },
        "applied": {
            "blocks": serde_json::to_value(&diff.blocks).expect("target blocks"),
            "manifest_body_sha256": target.body_hash.to_hex(),
            "matches_full_v8_transfer": true,
        },
        "negative_cases": [
            {
                "case": "tampered-carried-block",
                "mutation": "flip one byte of delta.blocks[index].bytes",
                "expected": "Malformed: block hash does not match the manifest entry"
            },
            {
                "case": "tampered-target-manifest",
                "mutation": "flip one byte of the embedded target manifest body",
                "expected": "Malformed/Signature: the page-manifest signature does not verify"
            },
            {
                "case": "wrong-base-version",
                "mutation": "set delta.from_version to 6 while the cache holds v7",
                "expected": "Malformed: delta base version does not match the cached site version"
            },
            {
                "case": "wrong-base-body-hash",
                "mutation": "keep from_version 7 but change from_body_hash",
                "expected": "Malformed: delta base manifest hash does not match the cached site manifest"
            },
            {
                "case": "replay-same-version",
                "mutation": "re-apply a v7->v8 delta against a cache already at v8 (exact and re-based)",
                "expected": "Malformed: base version mismatch (exact replay) or target version is not newer (re-based replay)"
            },
            {
                "case": "rollback-older-target",
                "mutation": "build from v9 and target v8, apply to a v9 cache",
                "expected": "Malformed: delta target version is older (rollback refused)"
            },
            {
                "case": "equivocation-same-version",
                "mutation": "target v8A while the cache holds a different v8B body",
                "expected": "Malformed: delta target equivocates the cached version"
            },
            {
                "case": "oversized-and-overfull",
                "mutation": "decode 4097 B, encode 9 carried blocks, drop/add a carried block, wrong site key, missing cached reused block",
                "expected": "PayloadTooLarge / Malformed; never a partial apply"
            }
        ]
    });
    let text = serde_json::to_string_pretty(&expected).expect("expected metadata serializes");
    fs::write(dir.join("expected.json"), format!("{text}\n")).expect("write expected.json");
    eprintln!(
        "regenerated delta fixture: {} B delta, {} B carried payload, {} B target envelope",
        delta_bytes.len(),
        carried_payload,
        target_envelope_bytes.len()
    );
}

impl TestKey {
    fn site_key(&self) -> String {
        let seed: [u8; 32] = hex::decode(&self.seed_hex)
            .expect("seed hex")
            .try_into()
            .expect("32-byte seed");
        SiteKey::from_identity(&Identity::from_seed(&seed)).to_hex()
    }
}
