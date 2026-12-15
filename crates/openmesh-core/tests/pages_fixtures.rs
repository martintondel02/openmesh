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
    AssetEntry, MIME_PAGE_CBOR, MIME_PAGE_MANIFEST_CBOR, ManifestBody, ManifestVersionState, Page,
    PageEntry, PagePath, SiteKey, block_id, limits, verify_block, verify_manifest,
};
use serde::Deserialize;
use serde_json::{Value, json};

/// Repository-relative location of the checked-in text-site fixture.
const SITE_REL: &str = "content/pages/fixtures/text-site";
/// Repository-relative location of the checked-in v0.9 image-site fixture.
const IMAGE_SITE_REL: &str = "content/pages/fixtures/image-site";
/// Opt-in switch for the fixture regeneration helper; the normal test run never writes files.
const REGENERATE_ENV: &str = "OPENMESH_PAGES_REGENERATE";

#[derive(Debug, Deserialize)]
struct SiteDescriptor {
    test_key: TestKey,
    version: u64,
    updated_ms: u64,
    index: String,
    pages: Vec<PageDescriptor>,
    #[serde(default)]
    assets: Vec<AssetDescriptor>,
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
struct AssetDescriptor {
    block: String,
    mime: String,
    file: String,
}

/// Rebuilt fixture site: the signed manifest body plus the page and asset blocks.
struct BuiltSiteFixture {
    body: ManifestBody,
    pages: Vec<(String, Vec<u8>)>,
    assets: Vec<(AssetDescriptor, Vec<u8>)>,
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

/// Rebuild the site from the authoring JSON: canonical page blocks, image assets plus the
/// manifest body.
fn build_site(dir: &Path, descriptor: &SiteDescriptor, identity: &Identity) -> BuiltSiteFixture {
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
    let mut assets = Vec::new();
    let mut asset_entries = Vec::new();
    for asset in &descriptor.assets {
        let path = dir.join(&asset.file);
        let bytes = fs::read(&path)
            .unwrap_or_else(|error| panic!("read image asset {}: {error}", path.display()));
        let declared = openmesh_core::pages::BlockId::from_hex(&asset.block)
            .expect("fixture asset block is 64 hex characters");
        verify_block(&bytes, &declared)
            .unwrap_or_else(|error| panic!("image asset {}: {error}", path.display()));
        asset_entries.push(AssetEntry {
            block: declared,
            mime: asset.mime.clone(),
            size: bytes.len() as u32,
        });
        assets.push((asset.clone(), bytes));
    }
    let mut body = ManifestBody::new(
        SiteKey::from_identity(identity),
        descriptor.version,
        descriptor.updated_ms,
        PagePath::parse(&descriptor.index).expect("fixture index path is valid"),
        entries,
    );
    body.assets = asset_entries;
    for (path, bytes) in &blocks {
        let document = Page::from_cbor(bytes).expect("fixture page decodes");
        openmesh_core::pages::validate_page_against_manifest(&document, &body)
            .unwrap_or_else(|error| panic!("fixture page {path}: {error}"));
    }
    body.validate().expect("fixture manifest body is valid");
    BuiltSiteFixture {
        body,
        pages: blocks,
        assets,
    }
}

#[test]
fn text_site_fixture_replays() {
    let dir = site_dir();
    let descriptor: SiteDescriptor = read_json(&dir.join("site.json"));
    let identity = fixture_identity(&descriptor);
    let site = SiteKey::from_identity(&identity);

    let built = build_site(&dir, &descriptor, &identity);
    // Rebuilding must be deterministic: same authoring JSON -> same canonical bytes.
    let again = build_site(&dir, &descriptor, &identity);
    assert_eq!(built.body, again.body);
    assert_eq!(built.pages, again.pages);
    assert_eq!(built.assets, again.assets);
    let body = built.body;
    let pages = built.pages;
    let assets = built.assets;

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

    // The text-site stays a v0.8-compatible manifest: no channel hint, empty asset list. Older
    // manifests without `assets` must keep verifying after the v0.9 image policy.
    assert!(body.channel.is_none());
    assert!(body.assets.is_empty());
    assert!(assets.is_empty());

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

fn image_site_dir() -> PathBuf {
    repo_root().join(IMAGE_SITE_REL)
}

/// Deterministic 2×2 RGBA PNG used by the image-site fixture.
///
/// The bytes are constructed here (not copied from a third party) so regeneration always produces
/// the same content address: a red/green top row and a blue/white bottom row. A stored-deflate
/// zlib stream keeps this dependency-free and byte-stable.
fn tiny_png() -> Vec<u8> {
    // Two scanlines, each with filter byte 0 + two RGBA pixels.
    let mut raw = Vec::with_capacity(18);
    raw.extend_from_slice(&[0, 255, 0, 0, 255, 0, 255, 0, 255]);
    raw.extend_from_slice(&[0, 0, 0, 255, 255, 255, 255, 255, 255]);

    let mut zlib = vec![0x78, 0x01, 0x01];
    zlib.extend_from_slice(&(raw.len() as u16).to_le_bytes());
    zlib.extend_from_slice(&(!(raw.len() as u16)).to_le_bytes());
    zlib.extend_from_slice(&raw);
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut png = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a];
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&2u32.to_be_bytes());
    ihdr.extend_from_slice(&2u32.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    png.extend_from_slice(&png_chunk(b"IHDR", &ihdr));
    png.extend_from_slice(&png_chunk(b"IDAT", &zlib));
    png.extend_from_slice(&png_chunk(b"IEND", &[]));
    png
}

fn png_chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut chunk = Vec::with_capacity(12 + data.len());
    chunk.extend_from_slice(&(data.len() as u32).to_be_bytes());
    chunk.extend_from_slice(kind);
    chunk.extend_from_slice(data);
    let mut crc_input = Vec::with_capacity(4 + data.len());
    crc_input.extend_from_slice(kind);
    crc_input.extend_from_slice(data);
    chunk.extend_from_slice(&crc32(&crc_input).to_be_bytes());
    chunk
}

fn crc32(bytes: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for byte in bytes {
        crc ^= u32::from(*byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn adler32(bytes: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for byte in bytes {
        a = (a + u32::from(*byte)) % 65_521;
        b = (b + a) % 65_521;
    }
    (b << 16) | a
}

/// Rebuild the image-site descriptor into a checked-in fixture. The ignored test below calls this
/// only under `OPENMESH_PAGES_REGENERATE=1`.
fn rebuild_image_site_fixture(dir: &Path) {
    let image_bytes = tiny_png();
    let image_block = block_id(&image_bytes);
    let asset_rel = format!("assets/{}.png", image_block.to_hex());
    let asset_path = dir.join(&asset_rel);
    fs::create_dir_all(asset_path.parent().expect("asset parent")).expect("create assets dir");
    fs::write(&asset_path, &image_bytes).expect("write image asset");

    let descriptor_path = dir.join("site.json");
    let mut descriptor: Value = if descriptor_path.is_file() {
        read_json(&descriptor_path)
    } else {
        json!({
            "$comment": "TEST FIXTURE - deterministic key, never a real identity. Regenerate with the ignored regenerate_image_site_fixture test; see README.md.",
            "test_key": {
                "warning": "TEST ONLY: deterministic seed 0x49 repeated 32 times. Never use this key for a real site.",
                "seed_hex": "49".repeat(32)
            },
            "version": 1,
            "updated_ms": 1767830400000u64,
            "index": "index",
            "assets": [],
            "pages": [{ "path": "index", "title": "Ridge map", "file": "pages/index.json" }]
        })
    };
    descriptor["assets"] = json!([{
        "block": image_block.to_hex(),
        "mime": "image/png",
        "file": asset_rel
    }]);
    fs::write(
        &descriptor_path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&descriptor).expect("descriptor json")
        ),
    )
    .expect("write site.json");

    let page_path = dir.join("pages/index.json");
    fs::create_dir_all(page_path.parent().expect("page parent")).expect("create pages dir");
    let mut page: Value = if page_path.is_file() {
        read_json(&page_path)
    } else {
        json!({
            "v": 1,
            "blocks": [
                { "type": "heading", "level": 1, "text": "Ridge map" },
                { "type": "paragraph", "text": "A tiny checked-in PNG carried as one OMPage image asset." },
                { "type": "image", "block": image_block.to_hex(), "alt": "Red, green, blue and white squares", "caption": "2×2 test image" },
                { "type": "link", "text": "Back to trail notes", "to": "index" }
            ]
        })
    };
    if let Some(blocks) = page["blocks"].as_array_mut() {
        for block in blocks {
            if block["type"] == "image" {
                block["block"] = Value::String(image_block.to_hex());
            }
        }
    }
    fs::write(
        &page_path,
        format!(
            "{}\n",
            serde_json::to_string_pretty(&page).expect("page json")
        ),
    )
    .expect("write page json");

    let descriptor: SiteDescriptor = read_json(&descriptor_path);
    let identity = fixture_identity(&descriptor);
    let site = SiteKey::from_identity(&identity);
    let built = build_site(dir, &descriptor, &identity);
    let body = built.body;
    let pages = built.pages;
    let assets = built.assets;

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

    let asset_files: Vec<Value> = assets
        .iter()
        .map(|(asset, bytes)| {
            json!({
                "block": block_id(bytes).to_hex(),
                "file": asset.file,
                "mime": asset.mime,
                "size": bytes.len(),
            })
        })
        .collect();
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
        "asset_files": asset_files,
    });
    let text = serde_json::to_string_pretty(&expected).expect("expected metadata serializes");
    fs::write(dir.join("expected.json"), format!("{text}\n")).expect("write expected.json");
    eprintln!(
        "regenerated image-site: {} page block(s), {} image asset(s), site {}",
        pages.len(),
        assets.len(),
        site
    );
}

#[test]
fn image_site_fixture_replays() {
    let dir = image_site_dir();
    let descriptor: SiteDescriptor = read_json(&dir.join("site.json"));
    let identity = fixture_identity(&descriptor);
    let site = SiteKey::from_identity(&identity);
    assert_eq!(descriptor.assets.len(), 1, "image-site has one image asset");

    let built = build_site(&dir, &descriptor, &identity);
    let again = build_site(&dir, &descriptor, &identity);
    assert_eq!(built.body, again.body);
    assert_eq!(built.pages, again.pages);
    assert_eq!(built.assets, again.assets);
    let body = built.body;
    let pages = built.pages;
    let assets = built.assets;
    assert_eq!(body.assets.len(), 1);
    assert_eq!(body.pages.len(), 1);

    // The checked-in PNG is exactly the deterministic fixture image, and its content address is
    // the manifest asset block.
    let (asset, asset_bytes) = &assets[0];
    assert_eq!(asset_bytes, &tiny_png(), "image-site PNG drifted");
    assert_eq!(body.assets[0].block, block_id(asset_bytes));
    assert_eq!(body.assets[0].block.to_hex(), asset.block);
    assert_eq!(body.assets[0].size as usize, asset_bytes.len());
    assert_eq!(body.assets[0].mime, "image/png");
    assert_eq!(
        fs::read(dir.join(&asset.file)).expect("read image asset"),
        *asset_bytes
    );

    // The page block is the canonical encoding of the authoring JSON and its image block points at
    // the signed asset.
    let (_, page_bytes) = &pages[0];
    let committed = fs::read(dir.join("blocks/index.cbor")).expect("read index block");
    assert_eq!(&committed, page_bytes, "blocks/index.cbor drifted");
    let document = Page::from_cbor(page_bytes).expect("image page decodes");
    let image = document
        .blocks
        .iter()
        .find_map(|block| match block {
            openmesh_core::pages::Block::Image { block, alt, .. } => Some((*block, alt.clone())),
            _ => None,
        })
        .expect("fixture page has an image block");
    assert_eq!(image.0, body.assets[0].block);
    assert_eq!(image.1, "Red, green, blue and white squares");
    openmesh_core::pages::validate_pack(&document, &body, limits::MAX_IMAGE_ASSET_BYTES)
        .expect("image-site packs under the v0.9 policy");

    // Manifest bytes and signature.
    let body_bytes = fs::read(dir.join("manifest-body.cbor")).expect("read manifest body");
    assert_eq!(body_bytes, body.canonical_bytes());
    let envelope_bytes =
        fs::read(dir.join("manifest-envelope.cbor")).expect("read manifest envelope");
    let verified = verify_manifest(&envelope_bytes, &site).expect("fixture manifest verifies");
    assert_eq!(verified.body, body);
    assert_eq!(verified.body_hash, block_id(&body_bytes));

    // Expected metadata covers the new asset fields.
    let expected: Value = read_json(&dir.join("expected.json"));
    assert_eq!(expected["site"], site.to_hex());
    assert_eq!(expected["version"], descriptor.version);
    assert_eq!(expected["index"], body.index.as_str());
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
    assert_eq!(expected["asset_files"][0]["file"], asset.file);
    assert_eq!(expected["asset_files"][0]["mime"], "image/png");
    assert_eq!(
        expected["asset_files"][0]["block"],
        body.assets[0].block.to_hex()
    );
    assert_eq!(expected["asset_files"][0]["size"], asset_bytes.len() as u64);

    // The fixture's test key is clearly marked test-only and is not 0x54 (the text-site key).
    assert!(descriptor.test_key.warning.contains("TEST"));
    assert_eq!(descriptor.test_key.seed_hex, "49".repeat(32));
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
    let built = build_site(&dir, &descriptor, &identity);
    assert!(built.assets.is_empty(), "text-site has no image assets");
    let body = built.body;
    let pages = built.pages;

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

/// Regenerate the checked-in v0.9 image fixture. Ignored by default; opt in with
/// `OPENMESH_PAGES_REGENERATE=1`.
#[test]
#[ignore = "writes content/pages/fixtures; run explicitly with OPENMESH_PAGES_REGENERATE=1"]
fn regenerate_image_site_fixture() {
    if std::env::var(REGENERATE_ENV).as_deref() != Ok("1") {
        eprintln!(
            "refusing to write fixtures: set {REGENERATE_ENV}=1 and run with --ignored after reviewing \
             the schema/authoring JSON changes"
        );
        return;
    }
    rebuild_image_site_fixture(&image_site_dir());
}
