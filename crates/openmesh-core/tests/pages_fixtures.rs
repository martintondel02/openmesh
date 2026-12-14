//! Golden fixture replay for OMPage v1 (`content/pages/`).
//!
//! These are **page fixtures**, not OMP/1 protocol vectors: they pin canonical page bytes, block
//! ids, the manifest body and signature, and the fixture metadata that later web/Android renderer
//! parity tests replay. `protocol/vectors/` is untouched by this feature.
//!
//! The fixture set is checked in and never generated as part of the normal test run. Regenerating
//! it is a reviewed operation:
//!
//! ```text
//! OPENMESH_PAGES_REGENERATE=1 cargo test -p openmesh-core --test pages_fixtures \
//!     regenerate_text_site_fixture -- --ignored
//! ```
//!
//! Review the diff (canonical bytes, hashes, envelope) before committing. Changing expected bytes
//! is a schema change under pages.md §10.2 and ADR-0013 §2.10.

use std::fs;
use std::path::{Path, PathBuf};

use openmesh_core::crypto::Identity;
use openmesh_core::pages::{
    MIME_PAGE_CBOR, MIME_PAGE_MANIFEST_CBOR, ManifestBody, ManifestVersionState, Page, PageEntry,
    PagePath, SiteKey, block_id, limits, verify_manifest,
};
use serde::Deserialize;
use serde_json::{Value, json};

/// Repository-relative location of the checked-in text-site fixture.
const SITE_REL: &str = "content/pages/fixtures/text-site";
/// Opt-in switch for the fixture regeneration helper; the normal test run never writes files.
const REGENERATE_ENV: &str = "OPENMESH_PAGES_REGENERATE";

#[derive(Debug, Deserialize)]
struct SiteDescriptor {
    test_key: TestKey,
    version: u64,
    updated_ms: u64,
    index: String,
    pages: Vec<PageDescriptor>,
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

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> T {
    let text =
        fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("parse {} as fixture metadata: {error}", path.display()))
}

fn fixture_identity(descriptor: &SiteDescriptor) -> Identity {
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

/// Rebuild the site from the authoring JSON: canonical page blocks plus the manifest body.
fn build_site(
    dir: &Path,
    descriptor: &SiteDescriptor,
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

#[test]
fn text_site_fixture_replays() {
    let dir = site_dir();
    let descriptor: SiteDescriptor = read_json(&dir.join("site.json"));
    let identity = fixture_identity(&descriptor);
    let site = SiteKey::from_identity(&identity);

    let (body, pages) = build_site(&dir, &descriptor, &identity);
    // Rebuilding must be deterministic: same authoring JSON -> same canonical bytes.
    let (body_again, pages_again) = build_site(&dir, &descriptor, &identity);
    assert_eq!(body, body_again);
    assert_eq!(pages, pages_again);

    // Every checked-in block is exactly the canonical encoding of its authoring JSON.
    for (path, bytes) in &pages {
        let committed = fs::read(dir.join("blocks").join(format!("{path}.cbor")))
            .unwrap_or_else(|error| panic!("read blocks/{path}.cbor: {error}"));
        assert_eq!(
            &committed, bytes,
            "blocks/{path}.cbor drifted from the authoring JSON; regenerate the fixture"
        );
    }

    // The committed manifest body is the canonical body, and its signature verifies against the
    // site key derived from the documented test seed.
    let body_bytes = fs::read(dir.join("manifest-body.cbor")).expect("read manifest-body.cbor");
    assert_eq!(
        body_bytes,
        body.canonical_bytes(),
        "manifest-body.cbor drifted; regenerate the fixture"
    );
    let envelope_bytes =
        fs::read(dir.join("manifest-envelope.cbor")).expect("read manifest-envelope.cbor");
    let verified = verify_manifest(&envelope_bytes, &site)
        .expect("fixture manifest signature must verify against the fixture site key");
    assert_eq!(verified.body, body);
    assert_eq!(verified.body_hash, block_id(&body_bytes));
    assert_eq!(
        verified.version_state(None),
        ManifestVersionState::FirstContact
    );
    assert_eq!(
        verified.version_state(Some(&verified.cache_record())),
        ManifestVersionState::SameVersion
    );

    // Manifest entries agree with the blocks byte-for-byte; a receiver can verify each block
    // before decoding it.
    assert!(body.pages.len() <= limits::MAX_PAGES_PER_SITE);
    assert_eq!(body.pages.len(), 5, "text-site is the 5-page fixture");
    for entry in &body.pages {
        let (_, bytes) = pages
            .iter()
            .find(|(path, _)| path == entry.path.as_str())
            .unwrap_or_else(|| panic!("manifest references unknown page {}", entry.path));
        assert_eq!(entry.block, block_id(bytes));
        assert_eq!(entry.size as usize, bytes.len());
        openmesh_core::pages::verify_block(bytes, &entry.block).expect("manifest block id matches");
        let document = Page::from_cbor(bytes).expect("fixture page decodes");
        assert!(
            document
                .is_within_target(openmesh_core::pages::PageEncoding::Cbor)
                .unwrap()
        );
    }

    // First-paint budget from pages.md §6.4 / ADR-0013 §9 item 1: manifest + index <= 3.5 KiB.
    let index_entry = body.page(&body.index).expect("manifest has an index page");
    let index_bytes = &pages
        .iter()
        .find(|(path, _)| path == index_entry.path.as_str())
        .expect("index page block")
        .1;
    assert!(index_bytes.len() <= limits::PAGE_TARGET_BYTES);
    assert!(envelope_bytes.len() <= limits::MANIFEST_TARGET_BYTES);
    assert!(
        envelope_bytes.len() + index_bytes.len() <= 3_584,
        "first paint (manifest + index) must stay within the 3.5 KiB budget"
    );

    // v0.8 fixtures: no channel hint, empty asset list (image tiers are v0.9).
    assert!(body.channel.is_none());
    assert!(body.assets.is_empty());

    // Expected metadata is pinned and matches the bytes above.
    let expected: Value = read_json(&dir.join("expected.json"));
    assert_eq!(expected["page_mime"], MIME_PAGE_CBOR);
    assert_eq!(expected["manifest_mime"], MIME_PAGE_MANIFEST_CBOR);
    assert_eq!(expected["site"], site.to_hex());
    assert_eq!(expected["test_key"]["site"], site.to_hex());
    assert_eq!(expected["version"], descriptor.version);
    assert_eq!(expected["updated_ms"], descriptor.updated_ms);
    assert_eq!(expected["index"], body.index.as_str());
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
        expected["pages"],
        serde_json::to_value(&body.pages).unwrap()
    );
    assert_eq!(
        expected["assets"],
        serde_json::to_value(&body.assets).unwrap()
    );
}

#[test]
fn fixture_schema_lists_every_v1_block_type() {
    let schema: Value = read_json(&repo_root().join("content/pages/ompage-v1.schema.json"));
    let blocks = schema["$defs"]["block"]["oneOf"]
        .as_array()
        .expect("schema block definitions");
    let types: Vec<&str> = blocks
        .iter()
        .map(|definition| {
            definition["properties"]["type"]["const"]
                .as_str()
                .expect("every block definition has a constant type")
        })
        .collect();
    for expected in [
        "heading",
        "paragraph",
        "list",
        "quote",
        "code",
        "table",
        "image",
        "link",
        "divider",
        "callout",
    ] {
        assert!(types.contains(&expected), "schema is missing {expected}");
    }
    assert_eq!(schema["properties"]["blocks"]["maxItems"], 64);
}

#[test]
fn pages_module_does_not_reference_wire_or_engine_types() {
    // The page model rides the existing attachment path. It must not depend on the OMP/1 frame
    // layer, the engine, or resource kinds: that is what makes "no wire change" true.
    let source = include_str!("../src/pages.rs");
    for forbidden in [
        "Frame",
        "wire::",
        "engine::",
        "ResourceKind",
        "ResourceManifest",
    ] {
        assert!(
            !source.contains(forbidden),
            "pages.rs must not reference {forbidden}; pages are Attachment + MIME only"
        );
    }
}

/// Regenerate the checked-in golden fixture. Ignored by default; opt in with
/// `OPENMESH_PAGES_REGENERATE=1`.
#[test]
#[ignore = "writes content/pages/fixtures; run explicitly with OPENMESH_PAGES_REGENERATE=1"]
fn regenerate_text_site_fixture() {
    if std::env::var(REGENERATE_ENV).as_deref() != Ok("1") {
        eprintln!(
            "refusing to write fixtures: set {REGENERATE_ENV}=1 and run with --ignored after reviewing \
             the schema/authoring JSON changes"
        );
        return;
    }
    let dir = site_dir();
    let descriptor: SiteDescriptor = read_json(&dir.join("site.json"));
    let identity = fixture_identity(&descriptor);
    let site = SiteKey::from_identity(&identity);
    let (body, pages) = build_site(&dir, &descriptor, &identity);

    fs::create_dir_all(dir.join("blocks")).expect("create blocks directory");
    for (path, bytes) in &pages {
        fs::write(dir.join("blocks").join(format!("{path}.cbor")), bytes)
            .unwrap_or_else(|error| panic!("write blocks/{path}.cbor: {error}"));
    }

    let body_bytes = body.canonical_bytes();
    fs::write(dir.join("manifest-body.cbor"), &body_bytes).expect("write manifest-body.cbor");
    let envelope = body.sign(&identity).expect("sign fixture manifest");
    let envelope_bytes = envelope.to_bytes();
    fs::write(dir.join("manifest-envelope.cbor"), &envelope_bytes)
        .expect("write manifest-envelope.cbor");

    let expected = json!({
        "$comment": "Generated by crates/openmesh-core/tests/pages_fixtures.rs; do not edit by hand. See content/pages/README.md.",
        "test_key": {
            "warning": descriptor.test_key.warning,
            "seed_hex": descriptor.test_key.seed_hex,
            "site": site.to_hex(),
        },
        "version": descriptor.version,
        "updated_ms": descriptor.updated_ms,
        "index": body.index.as_str(),
        "site": site.to_hex(),
        "page_mime": MIME_PAGE_CBOR,
        "manifest_mime": MIME_PAGE_MANIFEST_CBOR,
        "manifest_body_sha256": block_id(&body_bytes).to_hex(),
        "manifest_envelope_sha256": block_id(&envelope_bytes).to_hex(),
        "manifest_envelope_size": envelope_bytes.len(),
        "pages": serde_json::to_value(&body.pages).expect("page entries serialize"),
        "assets": serde_json::to_value(&body.assets).expect("asset entries serialize"),
    });
    let text = serde_json::to_string_pretty(&expected).expect("expected metadata serializes");
    fs::write(dir.join("expected.json"), format!("{text}\n")).expect("write expected.json");
    eprintln!(
        "regenerated {} blocks, manifest body/envelope and expected.json for site {}",
        pages.len(),
        site
    );
}
