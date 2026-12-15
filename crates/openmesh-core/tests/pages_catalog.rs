//! Golden fixture replay and behaviour tests for OMPage site catalog hints
//! (`content/pages/fixtures/catalog/`).
//!
//! These are **page fixtures**, not OMP/1 protocol vectors: they pin the canonical catalog bytes,
//! its content id, the TEST-ONLY site keys, and the merge/dedupe semantics. `protocol/vectors/` is
//! untouched by this feature.
//!
//! The fixture set is checked in and never generated as part of the normal test run. Regenerating
//! it is a reviewed operation:
//!
//! ```text
//! OPENMESH_PAGES_REGENERATE=1 cargo test -p openmesh-core --test pages_catalog \
//!     regenerate_catalog_fixture -- --ignored
//! ```
//!
//! Review the diff (canonical bytes, hashes, sizes, merge cases) before committing. Changing
//! expected bytes is a schema change under pages-catalog.md §4 and §11.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use openmesh_core::crypto::Identity;
use openmesh_core::pages::{ChannelHint, SiteKey, block_id, verify_manifest};
use openmesh_core::pages_catalog::{
    AnnounceLimiter, CATALOG_FORMAT_VERSION, CatalogDocument, CatalogEntry, MIME_PAGE_CATALOG_CBOR,
    MergeReport, catalog_limits,
};
use openmesh_core::util::{LONG_SLOW, MEDIUM_FAST, lora_airtime_ms};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// Repository-relative location of the checked-in catalog fixture.
const CATALOG_REL: &str = "content/pages/fixtures/catalog";
/// Repository-relative location of the verified site that the first catalog entry points at.
const TEXT_SITE_REL: &str = "content/pages/fixtures/text-site";
/// Opt-in switch for the fixture regeneration helper; the normal test run never writes files.
const REGENERATE_ENV: &str = "OPENMESH_PAGES_REGENERATE";
/// Fixed clock used for the fixture's merge cases (2026-01-04T02:13:20Z).
const MERGE_NOW_MS: u64 = 1_767_500_000_000;
/// Fixed clock used for the stale-version merge case, before the fixture's expiry timestamp.
const STALE_NOW_MS: u64 = 1_767_400_000_000;

#[derive(Debug, Deserialize)]
struct CatalogDescriptor {
    test_key: TestKey,
    derived_keys: Vec<DerivedKey>,
    entries: Vec<EntryDescriptor>,
}

#[derive(Debug, Deserialize)]
struct TestKey {
    warning: String,
    seed_hex: String,
}

#[derive(Debug, Deserialize)]
struct DerivedKey {
    label: String,
    domain: String,
}

#[derive(Debug, Deserialize)]
struct EntryDescriptor {
    site: String,
    version: u64,
    title: String,
    pages: u32,
    bytes: u32,
    updated_ms: u64,
    #[serde(default)]
    expires_ms: Option<u64>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    description: Option<String>,
}

/// One derived TEST-ONLY key: its label, derivation domain, seed and site key.
struct DerivedSite {
    label: String,
    domain: String,
    seed: [u8; 32],
    site: SiteKey,
}

struct Fixture {
    primary: SiteKey,
    derived: Vec<DerivedSite>,
    document: CatalogDocument,
}

fn repo_root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn catalog_dir() -> PathBuf {
    repo_root().join(CATALOG_REL)
}

fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> T {
    let text =
        fs::read_to_string(path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()));
    serde_json::from_str(&text)
        .unwrap_or_else(|error| panic!("parse {} as fixture metadata: {error}", path.display()))
}

fn seed_from_hex(seed_hex: &str) -> [u8; 32] {
    hex::decode(seed_hex)
        .expect("fixture seed is hex")
        .try_into()
        .expect("fixture seed is 32 bytes")
}

/// TEST-ONLY key derivation: `SHA-256(domain || primary seed)`.
///
/// This is **not** a protocol domain and never appears on the wire. It exists only so the catalog
/// fixture can exercise three distinct site keys without storing three magic seeds. The domains
/// are deliberately prefixed `openmesh/test-only/` so they cannot be confused with the protocol's
/// `openmesh/v1/...` domains.
fn derive_seed(primary_seed: &[u8; 32], domain: &str) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(domain.as_bytes());
    hasher.update(primary_seed);
    hasher.finalize().into()
}

fn build_fixture(descriptor: &CatalogDescriptor) -> Fixture {
    assert!(
        descriptor.test_key.warning.contains("TEST"),
        "fixture key must be clearly marked as test-only"
    );
    let primary_seed = seed_from_hex(&descriptor.test_key.seed_hex);
    let primary = SiteKey::from_identity(&Identity::from_seed(&primary_seed));

    let mut derived = Vec::new();
    let mut by_label = BTreeMap::new();
    by_label.insert("primary".to_string(), primary);
    for key in &descriptor.derived_keys {
        assert!(
            key.domain.starts_with("openmesh/test-only/"),
            "fixture derivation domains must be test-only"
        );
        let seed = derive_seed(&primary_seed, &key.domain);
        let site = SiteKey::from_identity(&Identity::from_seed(&seed));
        assert_ne!(
            site, primary,
            "derived key must differ from the primary key"
        );
        by_label.insert(key.label.clone(), site);
        derived.push(DerivedSite {
            label: key.label.clone(),
            domain: key.domain.clone(),
            seed,
            site,
        });
    }

    let entries = descriptor
        .entries
        .iter()
        .map(|entry| {
            let site = *by_label
                .get(&entry.site)
                .unwrap_or_else(|| panic!("unknown fixture site label {}", entry.site));
            let channel = entry.channel.as_deref().map(|hex| {
                let bytes: [u8; 8] = hex::decode(hex)
                    .expect("channel hint is hex")
                    .try_into()
                    .expect("channel hint is 8 bytes");
                ChannelHint::from_bytes(bytes)
            });
            CatalogEntry {
                site,
                version: entry.version,
                title: entry.title.clone(),
                pages: entry.pages,
                bytes: entry.bytes,
                updated_ms: entry.updated_ms,
                expires_ms: entry.expires_ms,
                channel,
                description: entry.description.clone(),
            }
        })
        .collect();
    let document = CatalogDocument::new(entries).expect("fixture catalog is valid");
    Fixture {
        primary,
        derived,
        document,
    }
}

/// Incoming catalog for the merge fixture: one duplicate, one newer version, one expired entry.
fn updated_incoming(base: &CatalogDocument, secondary: SiteKey) -> CatalogDocument {
    let mut entries = base.entries.clone();
    let entry = entries
        .iter_mut()
        .find(|entry| entry.site == secondary)
        .expect("fixture has the derived secondary site");
    entry.version += 1;
    entry.title = "Ridge weather (TEST, updated)".to_string();
    CatalogDocument::new(entries).expect("incoming catalog is valid")
}

/// Incoming catalog for the merge fixture: one duplicate and one older version (stale).
fn stale_incoming(base: &CatalogDocument, secondary: SiteKey) -> CatalogDocument {
    let mut entries = base.entries.clone();
    let entry = entries
        .iter_mut()
        .find(|entry| entry.site == secondary)
        .expect("fixture has the derived secondary site");
    entry.version = entry.version.saturating_sub(2);
    entry.title = "Ridge weather (TEST, stale)".to_string();
    CatalogDocument::new(entries).expect("stale catalog is valid")
}

fn report_json(report: &MergeReport) -> Value {
    json!({
        "added": report.added,
        "updated": report.updated,
        "unchanged": report.unchanged,
        "stale": report.stale,
        "conflicts": report.conflicts,
        "expired": report.expired,
    })
}

fn derived_json(fixture: &Fixture) -> Value {
    Value::Array(
        fixture
            .derived
            .iter()
            .map(|key| {
                json!({
                    "label": key.label,
                    "domain": key.domain,
                    "seed_hex": hex::encode(key.seed),
                    "site": key.site.to_hex(),
                    "warning": "TEST ONLY: derived from the deterministic 0x54 seed; never use for a real site.",
                })
            })
            .collect(),
    )
}

fn expected_json(descriptor: &CatalogDescriptor, fixture: &Fixture, bytes: &[u8]) -> Value {
    let secondary = fixture
        .derived
        .first()
        .expect("fixture derives at least two keys")
        .site;
    let (updated_document, updated_report) = fixture
        .document
        .merge(
            &updated_incoming(&fixture.document, secondary),
            MERGE_NOW_MS,
        )
        .expect("updated merge succeeds");
    let (stale_document, stale_report) = fixture
        .document
        .merge(&stale_incoming(&fixture.document, secondary), STALE_NOW_MS)
        .expect("stale merge succeeds");

    let frame_airtime_ms = u64::from(lora_airtime_ms(&MEDIUM_FAST, 240));
    let long_slow_frame_ms = u64::from(lora_airtime_ms(&LONG_SLOW, 240));
    let frames = bytes.len().div_ceil(180) + 4;
    let max_frames = catalog_limits::MAX_CATALOG_BYTES.div_ceil(180) + 4;
    let updated_bytes = updated_document.canonical_bytes().expect("updated catalog");
    let stale_bytes = stale_document.canonical_bytes().expect("stale catalog");

    json!({
        "$comment": "Generated by crates/openmesh-core/tests/pages_catalog.rs; do not edit by hand. See content/pages/fixtures/catalog/README.md.",
        "catalog_format_version": CATALOG_FORMAT_VERSION,
        "catalog_mime": MIME_PAGE_CATALOG_CBOR,
        "test_key": {
            "warning": descriptor.test_key.warning,
            "seed_hex": descriptor.test_key.seed_hex,
            "site": fixture.primary.to_hex(),
        },
        "derived_keys": derived_json(fixture),
        "catalog": {
            "sha256": block_id(bytes).to_hex(),
            "size": bytes.len(),
            "entries": serde_json::to_value(&fixture.document.entries).expect("entries serialize"),
            "decode": {
                "canonical_round_trip": true,
                "entry_order": "ascending raw 32-byte site key",
                "unknown_keys": "tolerated and dropped on re-encoding",
                "duplicate_site_keys": "rejected",
            },
        },
        "limits": {
            "max_bytes": catalog_limits::MAX_CATALOG_BYTES,
            "max_entries": catalog_limits::MAX_CATALOG_ENTRIES,
            "max_title_chars": catalog_limits::MAX_TITLE_CHARS,
            "max_description_chars": catalog_limits::MAX_DESCRIPTION_CHARS,
            "max_entry_pages": catalog_limits::MAX_ENTRY_PAGES,
            "max_entry_page_bytes": catalog_limits::MAX_ENTRY_PAGE_BYTES,
            "announce_interval_ms": catalog_limits::ANNOUNCE_INTERVAL_MS,
            "announce_burst": catalog_limits::ANNOUNCE_BURST,
            "max_tracked_announce_sites": catalog_limits::MAX_TRACKED_ANNOUNCE_SITES,
            "default_max_age_ms": catalog_limits::DEFAULT_MAX_AGE_MS,
        },
        "bounds": {
            "note": "Computed estimates, not field measurements: frames and airtime use the pages.md §6.4 conservative heuristic (ceil(bytes/180)+4 frames; 240 B frame at MEDIUM_FAST). See pages-catalog.md §7.",
            "chunks": bytes.len().div_ceil(180),
            "frames": frames,
            "frame_airtime_ms_medium_fast": frame_airtime_ms,
            "airtime_ms_medium_fast": frames as u64 * frame_airtime_ms,
            "frame_airtime_ms_long_slow": long_slow_frame_ms,
            "airtime_ms_long_slow": frames as u64 * long_slow_frame_ms,
            "max_catalog_bytes": catalog_limits::MAX_CATALOG_BYTES,
            "max_chunks": catalog_limits::MAX_CATALOG_BYTES.div_ceil(180),
            "max_frames": max_frames,
            "max_airtime_ms_medium_fast": max_frames as u64 * frame_airtime_ms,
            "max_airtime_ms_long_slow": max_frames as u64 * long_slow_frame_ms,
        },
        "merge_cases": {
            "updated": {
                "now_ms": MERGE_NOW_MS,
                "incoming": "site-two version bumped with a new title; site-one identical; site-three already expired",
                "report": report_json(&updated_report),
                "result_sha256": block_id(&updated_bytes).to_hex(),
                "result_size": updated_bytes.len(),
                "result_entries": serde_json::to_value(&updated_document.entries).expect("entries serialize"),
            },
            "stale": {
                "now_ms": STALE_NOW_MS,
                "incoming": "site-two older version with a different title; site-one identical",
                "report": report_json(&stale_report),
                "result_sha256": block_id(&stale_bytes).to_hex(),
                "result_size": stale_bytes.len(),
                "result_entries": serde_json::to_value(&stale_document.entries).expect("entries serialize"),
            },
        },
    })
}

#[test]
fn catalog_fixture_replays_without_drift() {
    let dir = catalog_dir();
    let descriptor: CatalogDescriptor = read_json(&dir.join("catalog.json"));
    let fixture = build_fixture(&descriptor);

    // Rebuilding is deterministic.
    let again = build_fixture(&descriptor);
    assert_eq!(fixture.document, again.document);
    assert_eq!(
        fixture
            .derived
            .iter()
            .map(|key| key.site)
            .collect::<Vec<_>>(),
        again.derived.iter().map(|key| key.site).collect::<Vec<_>>()
    );

    let bytes = fixture.document.canonical_bytes().expect("catalog encodes");
    let committed =
        fs::read(dir.join("catalog.cbor")).expect("read catalog.cbor (regenerate the fixture)");
    assert_eq!(
        committed, bytes,
        "catalog.cbor drifted from catalog.json; regenerate the fixture"
    );
    assert_eq!(CatalogDocument::decode(&bytes).unwrap(), fixture.document);
    assert_eq!(fixture.document.id().unwrap(), block_id(&bytes));
    assert_eq!(fixture.document.size().unwrap(), bytes.len());

    // The first entry must agree with the checked-in, signed text-site fixture. This is what makes
    // the catalog a hint about a real (TEST) site rather than a disconnected list.
    let envelope = fs::read(
        repo_root()
            .join(TEXT_SITE_REL)
            .join("manifest-envelope.cbor"),
    )
    .expect("read the text-site manifest envelope");
    let verified = verify_manifest(&envelope, &fixture.primary)
        .expect("the text-site manifest verifies against the catalog's primary site key");
    let primary = fixture
        .document
        .entry(&fixture.primary)
        .expect("fixture catalog lists the primary site");
    assert_eq!(primary.version, verified.body.version);
    assert_eq!(primary.updated_ms, verified.body.updated_ms);
    assert_eq!(primary.pages, verified.body.pages.len() as u32);
    assert_eq!(
        primary.bytes,
        verified
            .body
            .pages
            .iter()
            .map(|page| page.size)
            .sum::<u32>()
    );
    assert_eq!(
        primary.channel, None,
        "text-site has no home channel; the fixture must not invent one"
    );

    // expected.json records the exact bytes, ids, sizes and merge semantics.
    let expected: Value = read_json(&dir.join("expected.json"));
    assert_eq!(expected["catalog_format_version"], CATALOG_FORMAT_VERSION);
    assert_eq!(expected["catalog_mime"], MIME_PAGE_CATALOG_CBOR);
    assert_eq!(expected["test_key"]["site"], fixture.primary.to_hex());
    assert_eq!(expected["derived_keys"], derived_json(&fixture));
    assert_eq!(expected["catalog"]["sha256"], block_id(&bytes).to_hex());
    assert_eq!(expected["catalog"]["size"], bytes.len());
    assert_eq!(
        expected["catalog"]["entries"],
        serde_json::to_value(&fixture.document.entries).unwrap()
    );
    assert_eq!(
        expected["limits"]["max_bytes"],
        catalog_limits::MAX_CATALOG_BYTES
    );
    assert_eq!(
        expected["limits"]["announce_interval_ms"],
        catalog_limits::ANNOUNCE_INTERVAL_MS
    );

    let bounds = &expected["bounds"];
    let frame_airtime_ms = u64::from(lora_airtime_ms(&MEDIUM_FAST, 240));
    let frames = bytes.len().div_ceil(180) + 4;
    assert_eq!(bounds["frames"], frames);
    assert_eq!(bounds["frame_airtime_ms_medium_fast"], frame_airtime_ms);
    assert_eq!(
        bounds["airtime_ms_medium_fast"],
        frames as u64 * frame_airtime_ms
    );
    let long_slow_frame_ms = u64::from(lora_airtime_ms(&LONG_SLOW, 240));
    assert_eq!(
        bounds["airtime_ms_long_slow"],
        frames as u64 * long_slow_frame_ms
    );
    let max_frames = catalog_limits::MAX_CATALOG_BYTES.div_ceil(180) + 4;
    assert_eq!(bounds["max_frames"], max_frames);
    assert_eq!(
        bounds["max_airtime_ms_medium_fast"],
        max_frames as u64 * frame_airtime_ms
    );
    assert_eq!(
        bounds["max_airtime_ms_long_slow"],
        max_frames as u64 * long_slow_frame_ms
    );
    assert_eq!(expected["catalog"]["decode"]["canonical_round_trip"], true);

    // Decode the fixture and replay both merge cases against the committed expectations.
    let decoded = CatalogDocument::decode(&committed).expect("catalog decodes");
    let secondary = fixture.derived[0].site;
    let (updated_document, updated_report) = decoded
        .merge(&updated_incoming(&decoded, secondary), MERGE_NOW_MS)
        .expect("updated merge succeeds");
    let (stale_document, stale_report) = decoded
        .merge(&stale_incoming(&decoded, secondary), STALE_NOW_MS)
        .expect("stale merge succeeds");
    let updated_bytes = updated_document.canonical_bytes().unwrap();
    let stale_bytes = stale_document.canonical_bytes().unwrap();
    assert_eq!(
        expected["merge_cases"]["updated"]["report"],
        report_json(&updated_report)
    );
    assert_eq!(
        expected["merge_cases"]["updated"]["result_sha256"],
        block_id(&updated_bytes).to_hex()
    );
    assert_eq!(
        expected["merge_cases"]["updated"]["result_entries"],
        serde_json::to_value(&updated_document.entries).unwrap()
    );
    assert_eq!(
        expected["merge_cases"]["stale"]["report"],
        report_json(&stale_report)
    );
    assert_eq!(
        expected["merge_cases"]["stale"]["result_sha256"],
        block_id(&stale_bytes).to_hex()
    );
    assert_eq!(
        expected["merge_cases"]["stale"]["result_entries"],
        serde_json::to_value(&stale_document.entries).unwrap()
    );
}

#[test]
fn catalog_fixture_keys_are_test_only_and_distinct() {
    let descriptor: CatalogDescriptor = read_json(&catalog_dir().join("catalog.json"));
    assert!(descriptor.test_key.warning.contains("TEST"));
    let fixture = build_fixture(&descriptor);
    assert_eq!(fixture.derived.len(), 2, "fixture derives exactly two keys");
    let mut sites = vec![fixture.primary];
    for key in &fixture.derived {
        assert!(key.domain.starts_with("openmesh/test-only/"));
        assert!(!sites.contains(&key.site), "derived keys must be distinct");
        assert_eq!(
            key.seed,
            derive_seed(&seed_from_hex(&descriptor.test_key.seed_hex), &key.domain)
        );
        sites.push(key.site);
    }
}

#[test]
fn catalog_mime_is_bounded_and_claimed_by_page_routing() {
    // The firmware's resource-manifest MIME buffer is 48 bytes (om_messages.h:186-188); the v0.8
    // bridge routes any `application/openmesh-page` MIME to the page surface. Pin both facts so a
    // rename cannot silently break the carrier.
    assert_eq!(MIME_PAGE_CATALOG_CBOR.len(), 38);
    assert_eq!(
        MIME_PAGE_CATALOG_CBOR,
        "application/openmesh-page-catalog+cbor"
    );
    assert!(openmesh_core::pages::is_page_mime(MIME_PAGE_CATALOG_CBOR));
}

#[test]
fn catalog_canonical_round_trip_and_unknown_keys() {
    let make = |byte: u8, version: u64| CatalogEntry {
        site: SiteKey::from_bytes([byte; 32]),
        version,
        title: format!("Site {byte}"),
        pages: 1,
        bytes: 100,
        updated_ms: 1_000,
        expires_ms: None,
        channel: None,
        description: None,
    };
    let document = CatalogDocument::new(vec![make(3, 1), make(1, 2), make(2, 3)]).unwrap();
    let bytes = document.canonical_bytes().unwrap();
    assert_eq!(document.canonical_bytes().unwrap(), bytes, "deterministic");
    let decoded = CatalogDocument::decode(&bytes).unwrap();
    assert_eq!(decoded, document);
    assert_eq!(decoded.canonical_bytes().unwrap(), bytes);
    assert!(
        document.same_document(&decoded).unwrap(),
        "document dedupe by canonical bytes"
    );
    let other = CatalogDocument::new(vec![make(4, 1)]).unwrap();
    assert!(!document.same_document(&other).unwrap());

    // Unknown keys are tolerated and dropped on re-encoding, as in the rest of OMPage v1.
    let mut value: ciborium::Value = ciborium::de::from_reader(bytes.as_slice()).unwrap();
    if let ciborium::Value::Map(map) = &mut value {
        map.push((
            ciborium::Value::Text("x-future".to_string()),
            ciborium::Value::Bool(true),
        ));
        if let Some((_, ciborium::Value::Array(entries))) = map
            .iter_mut()
            .find(|(key, _)| matches!(key, ciborium::Value::Text(text) if text == "entries"))
        {
            if let Some(ciborium::Value::Map(entry)) = entries.first_mut() {
                entry.push((
                    ciborium::Value::Text("x-future-entry".to_string()),
                    ciborium::Value::Integer(7.into()),
                ));
            }
        }
    }
    let mut extended = Vec::new();
    ciborium::into_writer(&value, &mut extended).unwrap();
    let normalized = CatalogDocument::decode(&extended).unwrap();
    assert_eq!(normalized, document);
    assert_eq!(normalized.canonical_bytes().unwrap(), bytes);

    // An unsorted entry array is normalized into ascending raw site-key order.
    let mut unsorted: ciborium::Value = ciborium::de::from_reader(bytes.as_slice()).unwrap();
    if let ciborium::Value::Map(map) = &mut unsorted {
        if let Some((_, ciborium::Value::Array(entries))) = map
            .iter_mut()
            .find(|(key, _)| matches!(key, ciborium::Value::Text(text) if text == "entries"))
        {
            entries.reverse();
        }
    }
    let mut unsorted_bytes = Vec::new();
    ciborium::into_writer(&unsorted, &mut unsorted_bytes).unwrap();
    let normalized = CatalogDocument::decode(&unsorted_bytes).unwrap();
    assert_eq!(normalized, document, "decode normalizes unsorted entries");
    assert_eq!(normalized.canonical_bytes().unwrap(), bytes);

    // A duplicated site key is rejected at decode, not silently merged.
    let mut duplicated = unsorted;
    if let ciborium::Value::Map(map) = &mut duplicated {
        if let Some((_, ciborium::Value::Array(entries))) = map
            .iter_mut()
            .find(|(key, _)| matches!(key, ciborium::Value::Text(text) if text == "entries"))
        {
            let first = entries[0].clone();
            entries.push(first);
        }
    }
    let mut duplicated_bytes = Vec::new();
    ciborium::into_writer(&duplicated, &mut duplicated_bytes).unwrap();
    assert!(CatalogDocument::decode(&duplicated_bytes).is_err());

    // A duplicated map key is rejected by the struct decoder rather than resolved by order.
    let mut duplicate_key: ciborium::Value = ciborium::de::from_reader(bytes.as_slice()).unwrap();
    if let ciborium::Value::Map(map) = &mut duplicate_key {
        map.push((
            ciborium::Value::Text("v".to_string()),
            ciborium::Value::Integer(1.into()),
        ));
    }
    let mut duplicate_key_bytes = Vec::new();
    ciborium::into_writer(&duplicate_key, &mut duplicate_key_bytes).unwrap();
    assert!(CatalogDocument::decode(&duplicate_key_bytes).is_err());
}

#[test]
fn catalog_decode_rejects_oversize_version_trailing_and_invalid_utf8() {
    let entry = CatalogEntry {
        site: SiteKey::from_bytes([9; 32]),
        version: 1,
        title: "Original title".to_string(),
        pages: 1,
        bytes: 10,
        updated_ms: 1_000,
        expires_ms: None,
        channel: None,
        description: None,
    };
    let bytes = CatalogDocument::new(vec![entry])
        .unwrap()
        .canonical_bytes()
        .unwrap();

    assert!(matches!(
        CatalogDocument::decode(&vec![0u8; catalog_limits::MAX_CATALOG_BYTES + 1]),
        Err(openmesh_core::Error::PayloadTooLarge { .. })
    ));

    // Top-level map starts with `v: 1`; flip the integer to 2.
    let pos = bytes
        .windows(3)
        .position(|window| window == b"\x61v\x01")
        .expect("catalog starts with v: 1");
    let mut future = bytes.clone();
    future[pos + 2] = 2;
    assert!(matches!(
        CatalogDocument::decode(&future),
        Err(openmesh_core::Error::UnsupportedVersion(2))
    ));

    let mut trailing = bytes.clone();
    trailing.push(0);
    assert!(matches!(
        CatalogDocument::decode(&trailing),
        Err(openmesh_core::Error::Malformed(_))
    ));

    let title = b"Original title";
    let pos = bytes
        .windows(title.len())
        .position(|window| window == title)
        .expect("catalog contains the title text");
    let mut invalid_utf8 = bytes.clone();
    invalid_utf8[pos] = 0xFF;
    assert!(matches!(
        CatalogDocument::decode(&invalid_utf8),
        Err(openmesh_core::Error::Codec(_))
    ));
}

#[test]
fn catalog_rejects_limits_text_safety_and_duplicates() {
    let base = |title: &str, description: Option<&str>| CatalogEntry {
        site: SiteKey::from_bytes([4; 32]),
        version: 1,
        title: title.to_string(),
        pages: 1,
        bytes: 100,
        updated_ms: 1_000,
        expires_ms: None,
        channel: None,
        description: description.map(str::to_string),
    };

    assert!(CatalogDocument::new(Vec::new()).is_err());
    assert!(
        CatalogDocument::new(vec![base("", None)]).is_err(),
        "empty title"
    );
    assert!(
        CatalogDocument::new(vec![base(&"x".repeat(65), None)]).is_err(),
        "title limit"
    );
    assert!(
        CatalogDocument::new(vec![base("\u{202E}evil", None)]).is_err(),
        "bidi override"
    );
    assert!(
        CatalogDocument::new(vec![base("ok", Some("\u{0007}"))]).is_err(),
        "control character"
    );
    assert!(
        CatalogDocument::new(vec![base("ok", Some(&"x".repeat(161)))]).is_err(),
        "description limit"
    );

    let mut pages = base("ok", None);
    pages.pages = 0;
    assert!(CatalogDocument::new(vec![pages.clone()]).is_err());
    pages.pages = 9;
    assert!(CatalogDocument::new(vec![pages]).is_err());

    let mut bytes = base("ok", None);
    bytes.bytes = 0;
    assert!(CatalogDocument::new(vec![bytes.clone()]).is_err());
    bytes.bytes = catalog_limits::MAX_ENTRY_PAGE_BYTES + 1;
    assert!(CatalogDocument::new(vec![bytes]).is_err());

    let mut expiry = base("ok", None);
    expiry.expires_ms = Some(expiry.updated_ms);
    assert!(
        CatalogDocument::new(vec![expiry.clone()]).is_err(),
        "expiry must follow update"
    );
    expiry.expires_ms = Some(expiry.updated_ms - 1);
    assert!(CatalogDocument::new(vec![expiry]).is_err());

    let duplicate = base("first", None);
    let mut second = base("second", None);
    second.version = 2;
    assert_eq!(duplicate.site, second.site);
    assert!(
        CatalogDocument::new(vec![duplicate.clone(), second]).is_err(),
        "duplicate site keys are rejected"
    );

    let mut many = Vec::new();
    for byte in 0..=catalog_limits::MAX_CATALOG_ENTRIES as u8 {
        let mut entry = base("ok", None);
        entry.site = SiteKey::from_bytes([byte; 32]);
        many.push(entry);
    }
    assert!(CatalogDocument::new(many).is_err(), "entry count limit");

    // Valid entry count, but the encoded document exceeds the byte cap: `new` refuses it.
    let oversized: Vec<CatalogEntry> = (0..catalog_limits::MAX_CATALOG_ENTRIES)
        .map(|byte| {
            let mut entry = base(
                &"t".repeat(catalog_limits::MAX_TITLE_CHARS),
                Some(&"d".repeat(catalog_limits::MAX_DESCRIPTION_CHARS)),
            );
            entry.site = SiteKey::from_bytes([byte as u8; 32]);
            entry
        })
        .collect();
    assert!(matches!(
        CatalogDocument::new(oversized),
        Err(openmesh_core::Error::PayloadTooLarge { .. })
    ));
}

#[test]
fn merge_rejects_stale_duplicates_and_conflicts_but_accepts_newer() {
    let entry = |version: u64, title: &str| CatalogEntry {
        site: SiteKey::from_bytes([1; 32]),
        version,
        title: title.to_string(),
        pages: 1,
        bytes: 100,
        updated_ms: 1_000,
        expires_ms: None,
        channel: None,
        description: None,
    };
    let base = CatalogDocument::new(vec![entry(5, "base")]).unwrap();

    let (result, report) = base
        .merge(
            &CatalogDocument::new(vec![entry(5, "base")]).unwrap(),
            2_000,
        )
        .unwrap();
    assert_eq!((report.unchanged, report.updated), (1, 0));
    assert_eq!(result, base);

    let (result, report) = base
        .merge(
            &CatalogDocument::new(vec![entry(6, "newer")]).unwrap(),
            2_000,
        )
        .unwrap();
    assert_eq!((report.updated, report.unchanged), (1, 0));
    assert_eq!(result.entries[0].title, "newer");

    let (result, report) = base
        .merge(
            &CatalogDocument::new(vec![entry(4, "stale")]).unwrap(),
            2_000,
        )
        .unwrap();
    assert_eq!((report.stale, report.updated), (1, 0));
    assert_eq!(result, base, "stale version never downgrades");

    let (result, report) = base
        .merge(
            &CatalogDocument::new(vec![entry(5, "different")]).unwrap(),
            2_000,
        )
        .unwrap();
    assert_eq!((report.conflicts, report.updated), (1, 0));
    assert_eq!(
        result, base,
        "same-version conflict keeps the tracked entry"
    );

    // A document with duplicate site keys is rejected before any merge work happens.
    assert!(CatalogDocument::new(vec![entry(5, "a"), entry(6, "b")]).is_err());
}

#[test]
fn merge_overflow_is_atomic_and_expired_entries_are_skipped() {
    let entry = |byte: u8, expires_ms: Option<u64>| CatalogEntry {
        site: SiteKey::from_bytes([byte; 32]),
        version: 1,
        title: format!("Site {byte}"),
        pages: 1,
        bytes: 100,
        updated_ms: 1_000,
        expires_ms,
        channel: None,
        description: None,
    };
    let full: Vec<CatalogEntry> = (0..catalog_limits::MAX_CATALOG_ENTRIES)
        .map(|byte| entry(byte as u8, None))
        .collect();
    let base = CatalogDocument::new(full).unwrap();
    let incoming = CatalogDocument::new(vec![entry(200, None)]).unwrap();
    assert!(
        base.merge(&incoming, 5_000).is_err(),
        "a merge that would exceed the entry cap fails atomically"
    );

    let expiring = CatalogDocument::new(vec![entry(9, Some(2_000))]).unwrap();
    let (result, report) = CatalogDocument::new(vec![entry(8, None)])
        .unwrap()
        .merge(&expiring, 3_000)
        .unwrap();
    assert_eq!(report.expired, 1);
    assert_eq!(result.entries.len(), 1);
    assert_eq!(result.entries[0].site, SiteKey::from_bytes([8; 32]));
}

#[test]
fn announce_limiter_edges() {
    assert!(AnnounceLimiter::new(0, 1, 1).is_err());
    assert!(AnnounceLimiter::new(1_000, 0, 1).is_err());
    assert!(AnnounceLimiter::new(1_000, 1, 0).is_err());

    let mut limiter = AnnounceLimiter::new(1_000, 2, 4).unwrap();
    let site = SiteKey::from_bytes([7; 32]);
    assert_eq!(limiter.tokens(&site, 0), 2);
    assert!(limiter.allow(&site, 0));
    assert_eq!(limiter.tokens(&site, 0), 1);
    assert!(limiter.allow(&site, 0));
    assert!(!limiter.allow(&site, 0), "burst exhausted");
    assert_eq!(limiter.tokens(&site, 0), 0);
    assert!(
        !limiter.allow(&site, 999),
        "no partial refill before the interval"
    );
    assert_eq!(limiter.tokens(&site, 999), 0);
    assert!(limiter.allow(&site, 1_000), "one token after one interval");
    assert!(!limiter.allow(&site, 1_000));
    assert_eq!(
        limiter.tokens(&site, 10_000),
        2,
        "refill is capped at the burst"
    );
    assert!(limiter.allow(&site, 10_000));
    assert_eq!(
        limiter.tokens(&site, 5_000),
        1,
        "backwards time never mints tokens"
    );

    // Bounded table: a new site evicts the least recently seen one, deterministically.
    let mut bounded = AnnounceLimiter::new(1_000, 1, 1).unwrap();
    assert!(bounded.allow(&SiteKey::from_bytes([1; 32]), 0));
    assert!(bounded.allow(&SiteKey::from_bytes([2; 32]), 1));
    assert_eq!(bounded.tracked_sites(), 1);
    assert_eq!(
        bounded.tokens(&SiteKey::from_bytes([2; 32]), 1),
        0,
        "the most recent site stays tracked"
    );
    assert_eq!(
        bounded.tokens(&SiteKey::from_bytes([1; 32]), 1),
        1,
        "the evicted site starts with a full burst"
    );
}

#[test]
fn catalog_freshness_and_staleness_helpers() {
    let entry = CatalogEntry {
        site: SiteKey::from_bytes([5; 32]),
        version: 3,
        title: "Fresh".to_string(),
        pages: 2,
        bytes: 200,
        updated_ms: 1_000,
        expires_ms: Some(10_000),
        channel: None,
        description: None,
    };
    assert!(!entry.is_expired(9_999));
    assert!(entry.is_expired(10_000));
    assert!(entry.is_fresh(9_999, catalog_limits::DEFAULT_MAX_AGE_MS));
    assert!(!entry.is_fresh(10_000, catalog_limits::DEFAULT_MAX_AGE_MS));
    assert!(entry.is_stale_against(4));
    assert!(!entry.is_stale_against(3));
    assert!(!entry.is_stale_against(2));

    let document = CatalogDocument::new(vec![entry]).unwrap();
    assert!(document.is_fresh(2_000, 7 * 24 * 60 * 60 * 1_000));
    assert_eq!(document.fresh_entries(2_000, 1_000).len(), 1);
    assert!(document.fresh_entries(2_000, 999).is_empty());

    // An entry whose author clock is ahead of ours is age zero, not negative.
    let future = CatalogEntry {
        updated_ms: 5_000,
        expires_ms: Some(6_000),
        ..document.entries[0].clone()
    };
    assert!(future.is_fresh(1_000, 0));
}

/// Regeneration helper; never run by the normal test suite.
#[test]
#[ignore = "writes content/pages/fixtures/catalog; run explicitly with OPENMESH_PAGES_REGENERATE=1"]
fn regenerate_catalog_fixture() {
    if std::env::var(REGENERATE_ENV).as_deref() != Ok("1") {
        eprintln!(
            "refusing to write fixtures: set {REGENERATE_ENV}=1 and run with --ignored after reviewing \
             the catalog.json changes"
        );
        return;
    }
    let dir = catalog_dir();
    let descriptor: CatalogDescriptor = read_json(&dir.join("catalog.json"));
    let fixture = build_fixture(&descriptor);
    let bytes = fixture.document.canonical_bytes().expect("catalog encodes");
    fs::write(dir.join("catalog.cbor"), &bytes).expect("write catalog.cbor");
    let expected = expected_json(&descriptor, &fixture, &bytes);
    assert_eq!(
        expected["catalog"]["sha256"],
        block_id(&bytes).to_hex(),
        "expected.json must record the committed bytes"
    );
    let text = serde_json::to_string_pretty(&expected).expect("expected metadata serializes");
    fs::write(dir.join("expected.json"), format!("{text}\n")).expect("write expected.json");
    eprintln!(
        "regenerated catalog fixture: {} B, {} entries, {} frames (computed)",
        bytes.len(),
        fixture.document.entries.len(),
        bytes.len().div_ceil(180) + 4
    );
}
