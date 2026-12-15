//! Integration tests for the v0.9 OpenWeb site-catalog bridge surface
//! (`docs/design/pages-catalog.md` §6/§10.1).
//!
//! They cover the durable hint store, the Public Mesh resource ingest path, the `page_catalog` WS
//! event, merge/freshness/stale/conflict/expiry, the per-source/announce rate limits, direct and
//! private-channel rejection, the REST announce/list/clear surface, restart persistence and the
//! `source:"catalog"` marker on `GET /api/pages/sites`. No catalog is ever stored as a page block.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use openmesh_bridge::catalog::{
    CatalogStore, CatalogStoreConfig, DEFAULT_LIST_LIMIT, MAX_ANNOUNCE_BODY_BYTES, SourceLimiter,
    is_catalog_mime,
};
use openmesh_bridge::runtime::RuntimeConfig;
use openmesh_bridge::store::Store;
use openmesh_bridge::transport::sim::{MeshConfig, MeshHub};
use openmesh_bridge::{Bridge, BridgeOptions};
use openmesh_core::pages::{Block, ManifestBody, Page, PageEntry, PagePath, SiteKey, block_id};
use openmesh_core::pages_catalog::{
    CatalogDocument, CatalogEntry, MIME_PAGE_CATALOG_CBOR, catalog_limits,
};
use openmesh_core::util::now_ms;
use openmesh_core::{Identity, NodeId};

const TEST_TOKEN: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
/// Fixture merge time used by `content/pages/fixtures/catalog/expected.json` (`updated` case).
const FIXTURE_NOW: u64 = 1_767_500_000_000;
/// A time at which all three fixture entries are still unexpired.
const FIXTURE_BEFORE_EXPIRY: u64 = 1_767_400_000_000;
const PRIMARY_SITE: &str = "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220";
const SITE_TWO: &str = "afed2b961a7b8b71e121eb2bff3dcdb02e18638324911000104b6106defaaa64";
const SITE_THREE: &str = "1ee642b0eb61ac68ada125b0085dd42431a938e0577b45caf5389def87fe055c";

struct TestEnv {
    dir: TempDir,
}

impl TestEnv {
    fn new() -> Self {
        Self {
            dir: TempDir::new().expect("temp dir"),
        }
    }

    fn data_dir(&self) -> PathBuf {
        self.dir.path().to_path_buf()
    }

    fn preset_region(&self, region: &str) {
        let store = Store::open(&self.data_dir().join("openmesh.redb")).expect("open store");
        let mut config: RuntimeConfig = store
            .get_meta_json("config")
            .expect("read config")
            .unwrap_or_default();
        config.region = region.to_string();
        store
            .set_meta_json("config", &config)
            .expect("persist config");
    }

    async fn start(&self, hub: Option<Arc<MeshHub>>) -> Bridge {
        let data_dir = self.data_dir();
        Bridge::start(BridgeOptions {
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            token: Some(TEST_TOKEN.to_string()),
            token_file: data_dir.join("bridge-token"),
            db_path: data_dir.join("openmesh.redb"),
            data_dir: data_dir.clone(),
            identity_seed_path: data_dir.join("identity.key"),
            sim: hub.is_some(),
            sim_config: MeshConfig {
                loss_pct: 0,
                latency_ms: 5,
                seed: 37,
            },
            mesh_hub: hub,
            api_only: false,
            ..BridgeOptions::default()
        })
        .await
        .expect("bridge starts")
    }
}

struct HttpResponse {
    status: u16,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

async fn raw_http(addr: SocketAddr, method: &str, path: &str, body: &[u8]) -> HttpResponse {
    raw_http_inner(addr, method, path, "application/json", body, true).await
}

async fn raw_http_unauthenticated(
    addr: SocketAddr,
    method: &str,
    path: &str,
    body: &[u8],
) -> HttpResponse {
    raw_http_inner(addr, method, path, "application/json", body, false).await
}

async fn raw_http_with_type(
    addr: SocketAddr,
    method: &str,
    path: &str,
    content_type: &str,
    body: &[u8],
) -> HttpResponse {
    raw_http_inner(addr, method, path, content_type, body, true).await
}

async fn raw_http_inner(
    addr: SocketAddr,
    method: &str,
    path: &str,
    content_type: &str,
    body: &[u8],
    auth: bool,
) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).await.expect("connect to bridge");
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    if auth {
        request.push_str(&format!("Authorization: Bearer {TEST_TOKEN}\r\n"));
    }
    if !body.is_empty() {
        request.push_str(&format!("Content-Type: {content_type}\r\n"));
        request.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    request.push_str("\r\n");
    stream.write_all(request.as_bytes()).await.unwrap();
    if !body.is_empty() {
        stream.write_all(body).await.unwrap();
    }
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("response headers");
    let head = String::from_utf8_lossy(&response[..split]).to_string();
    let body = response[split + 4..].to_vec();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|status| status.parse().ok())
        .unwrap_or(0);
    HttpResponse { status, body }
}

/// Send a request head with an oversized `Content-Length` and read the immediate 413.
///
/// The server rejects the body before buffering it, so no body is sent.
async fn raw_http_oversize_status(addr: SocketAddr, path: &str, content_length: usize) -> u16 {
    let mut stream = TcpStream::connect(addr).await.expect("connect to bridge");
    let request = format!(
        "POST {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         Authorization: Bearer {TEST_TOKEN}\r\nContent-Type: application/json\r\n\
         Content-Length: {content_length}\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    let _ = stream.read_to_end(&mut response).await;
    let head = String::from_utf8_lossy(&response);
    head.lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|status| status.parse().ok())
        .unwrap_or(0)
}

fn fixture_catalog_bytes() -> Vec<u8> {
    std::fs::read(
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../content/pages/fixtures/catalog/catalog.cbor"),
    )
    .expect("catalog fixture")
}

fn fixture_document() -> CatalogDocument {
    CatalogDocument::decode(&fixture_catalog_bytes()).expect("decode fixture catalog")
}

fn catalog_body(bytes: &[u8], confirm: bool) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "confirm": confirm,
        "catalog": openmesh_bridge::json::b64(bytes),
    }))
    .expect("catalog body")
}

fn generated_catalog(entries: Vec<CatalogEntry>) -> (CatalogDocument, Vec<u8>) {
    let document = CatalogDocument::new(entries).expect("catalog");
    let bytes = document.canonical_bytes().expect("catalog bytes");
    (document, bytes)
}

fn hint(site: u8, version: u64, title: &str, updated_ms: u64) -> CatalogEntry {
    CatalogEntry {
        site: SiteKey::from_bytes([site; 32]),
        version,
        title: title.to_string(),
        pages: 1,
        bytes: 128,
        updated_ms,
        expires_ms: None,
        channel: None,
        description: None,
    }
}

fn generated_bundle(seed: u8, text: &str) -> (Vec<u8>, Vec<(String, Vec<u8>)>) {
    let identity = Identity::from_seed(&[seed; 32]);
    let page = Page::new(vec![Block::Paragraph { text: text.into() }]);
    let bytes = page.to_cbor().expect("encode page");
    let index = PagePath::parse("index").expect("index path");
    let manifest = ManifestBody::new(
        SiteKey::from_identity(&identity),
        1,
        1_767_225_600_000,
        index.clone(),
        vec![PageEntry {
            path: index,
            title: "Catalog-marked site".into(),
            block: block_id(&bytes),
            size: bytes.len() as u32,
        }],
    );
    let envelope = manifest.sign(&identity).expect("sign manifest").to_bytes();
    let block = block_id(&bytes).to_hex();
    (envelope, vec![(block, bytes)])
}

fn publish_body(manifest: &[u8], blocks: &[(String, Vec<u8>)]) -> Vec<u8> {
    let blocks: serde_json::Map<String, Value> = blocks
        .iter()
        .map(|(block, bytes)| (block.clone(), json!(openmesh_bridge::json::b64(bytes))))
        .collect();
    serde_json::to_vec(&json!({
        "confirm": true,
        "manifest": openmesh_bridge::json::b64(manifest),
        "blocks": blocks,
        "public": true,
        "pinned": true,
    }))
    .expect("publish body")
}

fn open_store(env: &TestEnv, config: CatalogStoreConfig) -> CatalogStore {
    CatalogStore::open(&env.data_dir(), config, None).expect("open catalog store")
}

fn peer(byte: u8) -> NodeId {
    NodeId::new([byte; 8])
}

async fn poll_catalog(addr: SocketAddr, expected: usize) -> Vec<Value> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(40);
    loop {
        let list = raw_http(addr, "GET", "/api/pages/catalog", b"")
            .await
            .json();
        let entries = list["entries"].as_array().cloned().unwrap_or_default();
        if entries.len() >= expected || tokio::time::Instant::now() >= deadline {
            return entries;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn wait_delivered_direct(addr: SocketAddr, peer_node: &str) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while tokio::time::Instant::now() < deadline {
        let history = raw_http(
            addr,
            "GET",
            &format!("/api/messages?peer={peer_node}&limit=20"),
            b"",
        )
        .await
        .json();
        if history["messages"]
            .as_array()
            .is_some_and(|messages| messages.iter().any(|message| message["delivered"] == true))
        {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

async fn wait_delivered_channel(addr: SocketAddr, channel_id: &str) -> bool {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while tokio::time::Instant::now() < deadline {
        let history = raw_http(
            addr,
            "GET",
            &format!("/api/messages/channel/{channel_id}?limit=20"),
            b"",
        )
        .await
        .json();
        if history["messages"].as_array().is_some_and(|messages| {
            messages.iter().any(|message| {
                message["delivered"] == true
                    || message["attachment"]["progress"].as_f64() == Some(1.0)
            })
        }) {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    false
}

#[test]
fn fixture_catalog_merges_as_hints_and_expires_cleanly() {
    let env = TestEnv::new();
    let store = open_store(&env, CatalogStoreConfig::default());
    let bytes = fixture_catalog_bytes();

    let first = store
        .ingest(peer(1), &bytes, FIXTURE_NOW)
        .expect("ingest fixture");
    assert_eq!(first.id, fixture_document().id().unwrap().to_hex());
    assert_eq!(first.entries, 3);
    assert_eq!(first.added, 2, "site-three is expired at FIXTURE_NOW");
    assert_eq!(first.expired, 1);
    assert_eq!(first.stored, 2);
    assert!(!first.duplicate && !first.rate_limited);

    let list = store.list(false, DEFAULT_LIST_LIMIT, FIXTURE_NOW).unwrap();
    assert_eq!(list.updated_ms, FIXTURE_NOW);
    assert_eq!(list.entries.len(), 2);
    // Newest last_seen first, then site key: both were seen at the same instant.
    assert_eq!(list.entries[0].site_key, PRIMARY_SITE);
    assert_eq!(list.entries[1].site_key, SITE_TWO);
    let primary = &list.entries[0];
    assert_eq!(primary.version, 7);
    assert_eq!(primary.title, "Trail notes (TEST catalog hint)");
    assert_eq!(primary.pages, 5);
    assert_eq!(primary.bytes, 1794);
    assert_eq!(primary.source, "announce");
    assert_eq!(primary.first_seen_ms, FIXTURE_NOW);
    assert_eq!(primary.last_seen_ms, FIXTURE_NOW);
    assert!(primary.fresh);
    assert_eq!(primary.channel, None);
    let two = &list.entries[1];
    assert_eq!(two.version, 3);
    assert_eq!(two.channel.as_deref(), Some("a16d63142854cef4"));
    assert!(two.fresh);
    assert!(!store.has_hint(SITE_THREE).unwrap());
    assert_eq!(store.hinted_sites().unwrap().len(), 2);

    // The same document is dropped as a duplicate without re-merging or emitting anything.
    let replay = store
        .ingest(peer(1), &bytes, FIXTURE_NOW + 1_000)
        .expect("replay");
    assert!(replay.duplicate);
    assert_eq!(replay.added + replay.updated + replay.unchanged, 0);

    // A fresh filter hides hints past the seven-day default; the plain list still shows them.
    let fresh = store.list(true, DEFAULT_LIST_LIMIT, FIXTURE_NOW).unwrap();
    assert_eq!(fresh.entries.len(), 2);
    let later = FIXTURE_NOW + catalog_limits::DEFAULT_MAX_AGE_MS + 1;
    assert!(
        store
            .list(true, DEFAULT_LIST_LIMIT, later)
            .unwrap()
            .entries
            .is_empty()
    );
    assert_eq!(
        store
            .list(false, DEFAULT_LIST_LIMIT, later)
            .unwrap()
            .entries
            .len(),
        2
    );
}

#[test]
fn merge_rejects_stale_and_conflict_and_accepts_a_newer_version() {
    let env = TestEnv::new();
    // A zero source interval and a generous hourly cap keep this test about merge semantics;
    // distinct source nodes still exercise per-source bookkeeping.
    let store = open_store(
        &env,
        CatalogStoreConfig {
            source_interval_ms: 0,
            source_max_per_hour: 32,
            ..CatalogStoreConfig::default()
        },
    );
    let base = fixture_document();
    let first = store
        .ingest(peer(2), &fixture_catalog_bytes(), FIXTURE_BEFORE_EXPIRY)
        .expect("base catalog");
    assert_eq!(first.added, 3, "all three hints are unexpired at this time");

    // Same version, different title for the primary site: the tracked hint wins.
    let mut conflicting = base.entries.clone();
    conflicting
        .iter_mut()
        .find(|entry| entry.site.to_hex() == PRIMARY_SITE)
        .expect("primary")
        .title = "Impostor title".into();
    // Lower version for site-two: stale, rejected.
    let two = conflicting
        .iter_mut()
        .find(|entry| entry.site.to_hex() == SITE_TWO)
        .expect("site-two");
    two.version = 2;
    two.title = "Ridge weather (older)".into();
    let (conflict_doc, conflict_bytes) = generated_catalog(conflicting);
    let conflict = store
        .ingest(peer(3), &conflict_bytes, FIXTURE_BEFORE_EXPIRY)
        .expect("conflict catalog");
    assert_eq!(conflict.unchanged, 1, "site-three is identical");
    assert_eq!(conflict.stale, 1);
    assert_eq!(conflict.conflicts, 1);
    assert_eq!(conflict.added, 0);
    assert_eq!(conflict.updated, 0);
    assert_eq!(conflict.entries, 3);
    assert_eq!(conflict_doc.entries.len(), 3);

    let after_conflict = store
        .list(false, DEFAULT_LIST_LIMIT, FIXTURE_BEFORE_EXPIRY)
        .unwrap();
    let primary = after_conflict
        .entries
        .iter()
        .find(|entry| entry.site_key == PRIMARY_SITE)
        .expect("primary tracked");
    assert_eq!(
        primary.title, "Trail notes (TEST catalog hint)",
        "first-seen metadata wins at an equal version"
    );
    let two = after_conflict
        .entries
        .iter()
        .find(|entry| entry.site_key == SITE_TWO)
        .expect("site-two tracked");
    assert_eq!(two.version, 3);
    assert_eq!(two.title, "Ridge weather (TEST)");

    // A strictly newer version replaces the tracked hint; first_seen is preserved.
    let mut newer = base.entries.clone();
    let two = newer
        .iter_mut()
        .find(|entry| entry.site.to_hex() == SITE_TWO)
        .expect("site-two");
    two.version = 4;
    two.title = "Ridge weather (TEST, v4)".into();
    let (_, newer_bytes) = generated_catalog(newer);
    let updated = store
        .ingest(peer(4), &newer_bytes, FIXTURE_BEFORE_EXPIRY + 1_000)
        .expect("newer catalog");
    assert_eq!(updated.updated, 1);
    assert_eq!(updated.unchanged, 2);
    let after_update = store
        .list(false, DEFAULT_LIST_LIMIT, FIXTURE_BEFORE_EXPIRY + 1_000)
        .unwrap();
    let two = after_update
        .entries
        .iter()
        .find(|entry| entry.site_key == SITE_TWO)
        .expect("site-two tracked");
    assert_eq!(two.version, 4);
    assert_eq!(two.title, "Ridge weather (TEST, v4)");
    assert_eq!(two.first_seen_ms, FIXTURE_BEFORE_EXPIRY);
    assert_eq!(two.last_seen_ms, FIXTURE_BEFORE_EXPIRY + 1_000);
}

#[test]
fn source_rate_limit_and_entry_caps_are_bounded_and_deterministic() {
    let env = TestEnv::new();
    let store = open_store(
        &env,
        CatalogStoreConfig {
            source_interval_ms: 1_000,
            source_max_per_hour: 3,
            ..CatalogStoreConfig::default()
        },
    );
    let (_, first) = generated_catalog(vec![hint(7, 1, "first", 1_000)]);
    let (_, second) = generated_catalog(vec![hint(7, 2, "second", 2_000)]);
    let (_, third) = generated_catalog(vec![hint(7, 3, "third", 3_000)]);
    let (_, fourth) = generated_catalog(vec![hint(7, 4, "fourth", 4_000)]);
    let source = peer(9);

    assert_eq!(
        store.ingest(source, &first, 0).unwrap().added,
        1,
        "first catalog from a source is accepted"
    );
    let limited = store.ingest(source, &second, 500).unwrap();
    assert!(limited.rate_limited);
    assert_eq!(limited.retry_after_ms, 500);
    assert_eq!(
        store
            .list(false, DEFAULT_LIST_LIMIT, 500)
            .unwrap()
            .entries
            .len(),
        1
    );
    assert_eq!(
        store.ingest(source, &second, 1_000).unwrap().updated,
        1,
        "the interval refills"
    );
    assert_eq!(store.ingest(source, &third, 2_000).unwrap().updated, 1);
    let hourly = store.ingest(source, &fourth, 3_000).unwrap();
    assert!(hourly.rate_limited);
    assert!(hourly.retry_after_ms > 0);

    // Entry caps: one hint per source and a two-entry global store.
    let capped_env = TestEnv::new();
    let capped = open_store(
        &capped_env,
        CatalogStoreConfig {
            max_entries: 2,
            max_entries_per_source: 1,
            source_interval_ms: 0,
            source_max_per_hour: 64,
            ..CatalogStoreConfig::default()
        },
    );
    let (_, pair) = generated_catalog(vec![hint(1, 1, "one", 1_000), hint(2, 1, "two", 1_000)]);
    let report = capped.ingest(peer(11), &pair, 1_000).unwrap();
    assert_eq!(
        report.added, 2,
        "both entries are accepted, then the cap evicts"
    );
    assert_eq!(
        report.stored, 1,
        "one source may hold only max_entries_per_source"
    );
    let (_, one) = generated_catalog(vec![hint(3, 1, "three", 1_000)]);
    capped.ingest(peer(12), &one, 1_000).unwrap();
    assert_eq!(
        capped
            .list(false, DEFAULT_LIST_LIMIT, 1_000)
            .unwrap()
            .entries
            .len(),
        2
    );
    let (_, another) = generated_catalog(vec![hint(4, 1, "four", 1_000)]);
    capped.ingest(peer(13), &another, 1_000).unwrap();
    let sites = capped.hinted_sites().unwrap();
    assert_eq!(sites.len(), 2);
    assert_eq!(
        sites,
        ["03".repeat(32), "04".repeat(32)].into_iter().collect(),
        "least-recently-seen then smallest site key is evicted first"
    );

    // The source-window table itself is bounded.
    let mut limiter = SourceLimiter::new();
    for byte in 1..=4u8 {
        limiter
            .allow(peer(byte), u64::from(byte), 0, 4, 2)
            .expect("allowed");
    }
    assert_eq!(limiter.tracked_sources(), 2);
}

#[test]
fn announce_limiter_and_stale_or_conflicting_announces_are_refused() {
    let env = TestEnv::new();
    let store = open_store(&env, CatalogStoreConfig::default());
    let now = FIXTURE_NOW;
    let (document, _) = generated_catalog(vec![hint(21, 1, "site", now)]);

    store
        .prepare_announce(&document, now)
        .expect("fresh announce");
    store.record_announce(&document, now).expect("record");
    store
        .prepare_announce(&document, now + 1)
        .expect("burst correction");
    store.record_announce(&document, now + 1).expect("record");
    let limited = store
        .prepare_announce(&document, now + 2)
        .expect_err("burst exhausted");
    assert_eq!(limited.status(), 429);
    assert!(matches!(
        limited,
        openmesh_bridge::catalog::CatalogError::RateLimited { retry_after_ms }
            if retry_after_ms == catalog_limits::ANNOUNCE_INTERVAL_MS
    ));

    // A stale version is a conflict regardless of the limiter state.
    let (stale, _) = generated_catalog(vec![hint(21, 0, "older", now)]);
    assert_eq!(
        store.prepare_announce(&stale, now).unwrap_err().status(),
        409
    );
    // Same version, different metadata is equivocation and is refused too.
    let (conflict, _) = generated_catalog(vec![hint(21, 1, "different", now)]);
    assert_eq!(
        store.prepare_announce(&conflict, now).unwrap_err().status(),
        409
    );

    // Local announces are tracked as `manual` hints.
    let list = store.list(false, DEFAULT_LIST_LIMIT, now).unwrap();
    assert_eq!(list.entries.len(), 1);
    assert_eq!(list.entries[0].source, "manual");
}

#[tokio::test]
async fn fixture_catalog_over_public_mesh_channel_merges_and_emits_an_event() {
    let hub = MeshHub::isolated(MeshConfig {
        loss_pct: 0,
        latency_ms: 5,
        seed: 41,
    });
    let env_a = TestEnv::new();
    let env_b = TestEnv::new();
    env_a.preset_region("US915");
    env_b.preset_region("US915");
    let a = env_a.start(Some(hub.clone())).await;
    let b = env_b.start(Some(hub.clone())).await;
    assert_eq!(
        raw_http(a.addr, "POST", "/api/announce", b"").await.status,
        200
    );
    assert_eq!(
        raw_http(b.addr, "POST", "/api/announce", b"").await.status,
        200
    );
    async fn knows(addr: SocketAddr, node: &str) -> bool {
        raw_http(addr, "GET", "/api/nodes", b"")
            .await
            .json()
            .as_array()
            .map(|nodes| nodes.iter().any(|entry| entry["node_id"] == node))
            .unwrap_or(false)
    }
    let mut discovered = false;
    for _ in 0..80 {
        if knows(b.addr, &a.node_id).await && knows(a.addr, &b.node_id).await {
            discovered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(discovered, "both bridges must discover each other");

    let fixture = fixture_catalog_bytes();
    let document = CatalogDocument::decode(&fixture).expect("fixture");
    let expected = document
        .entries
        .iter()
        .filter(|entry| !entry.is_expired(now_ms()))
        .count();
    assert!(expected >= 2, "the fixture has two non-expiring entries");

    let uploaded = raw_http_with_type(
        a.addr,
        "POST",
        "/api/attachments",
        MIME_PAGE_CATALOG_CBOR,
        &fixture,
    )
    .await;
    assert_eq!(
        uploaded.status,
        200,
        "upload catalog: {:?}",
        uploaded.json()
    );
    let attachment_id = uploaded.json()["id"].as_str().unwrap().to_string();

    let mut events = b.events.subscribe();
    let sent = raw_http(
        a.addr,
        "POST",
        &format!(
            "/api/channels/{}/messages",
            openmesh_core::public_channel::PUBLIC_CHANNEL_ID_HEX
        ),
        serde_json::to_string(&json!({ "attachment_id": attachment_id }))
            .unwrap()
            .as_bytes(),
    )
    .await;
    assert_eq!(sent.status, 200, "send catalog: {:?}", sent.json());

    let entries = poll_catalog(b.addr, expected).await;
    assert_eq!(
        entries.len(),
        expected,
        "B stores the unexpired fixture hints: {entries:?}"
    );

    // The `page_catalog` event carries the document id and unverified hint fields only.
    let mut event = Value::Null;
    while let Ok(raw) = events.try_recv() {
        let value: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        if value["type"] == "page_catalog" {
            event = value;
        }
    }
    assert_eq!(event["type"], "page_catalog");
    assert_eq!(event["data"]["id"], document.id().unwrap().to_hex());
    assert!(event["data"]["received_ms"].as_u64().unwrap() > 0);
    let event_entries = event["data"]["entries"].as_array().expect("event entries");
    assert_eq!(event_entries.len(), expected);
    for entry in event_entries {
        assert_eq!(entry["source"], "announce");
        assert!(entry["first_seen_ms"].as_u64().unwrap() > 0);
        assert!(entry["last_seen_ms"].as_u64().unwrap() > 0);
        assert!(entry["fresh"].is_boolean());
        assert!(
            entry.get("source_node").is_none() && entry.get("document").is_none(),
            "the WS view never exposes internal source/document bookkeeping"
        );
    }
    let primary = entries
        .iter()
        .find(|entry| entry["site_key"] == PRIMARY_SITE)
        .expect("primary fixture hint");
    assert_eq!(primary["version"], 7);
    assert_eq!(primary["pages"], 5);
    assert_eq!(primary["bytes"], 1794);
    assert_eq!(primary["source"], "announce");

    // A catalog is never a page manifest or a page block.
    let sites = raw_http(b.addr, "GET", "/api/pages/sites", b"")
        .await
        .json();
    assert!(sites["sites"].as_array().unwrap().is_empty());
    let cache = raw_http(b.addr, "GET", "/api/pages/cache", b"")
        .await
        .json();
    assert_eq!(cache["bytes"], 0);
    assert_eq!(cache["sites"], 0);
    let mut page_events = Vec::new();
    while let Ok(raw) = events.try_recv() {
        let value: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        if let Some(typ) = value["type"].as_str() {
            if typ.starts_with("page_") && typ != "page_catalog" {
                page_events.push(typ.to_string());
            }
        }
    }
    assert!(
        page_events.is_empty(),
        "catalog ingest must not emit page events: {page_events:?}"
    );

    // Durable hint store: the list survives a restart of B.
    b.shutdown().await;
    let b = env_b.start(Some(hub.clone())).await;
    let after_restart = raw_http(b.addr, "GET", "/api/pages/catalog", b"")
        .await
        .json();
    assert_eq!(
        after_restart["entries"].as_array().unwrap().len(),
        expected,
        "catalog hints persist across a restart"
    );
    assert_eq!(after_restart["entries"][0]["site_key"], PRIMARY_SITE);
    assert!(after_restart["updated_ms"].as_u64().unwrap() > 0);

    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test]
async fn direct_and_private_channel_catalogs_are_rejected() {
    let hub = MeshHub::isolated(MeshConfig {
        loss_pct: 0,
        latency_ms: 5,
        seed: 43,
    });
    let env_a = TestEnv::new();
    let env_b = TestEnv::new();
    env_a.preset_region("US915");
    env_b.preset_region("US915");
    let a = env_a.start(Some(hub.clone())).await;
    let b = env_b.start(Some(hub.clone())).await;
    assert_eq!(
        raw_http(a.addr, "POST", "/api/announce", b"").await.status,
        200
    );
    assert_eq!(
        raw_http(b.addr, "POST", "/api/announce", b"").await.status,
        200
    );
    async fn knows(addr: SocketAddr, node: &str) -> bool {
        raw_http(addr, "GET", "/api/nodes", b"")
            .await
            .json()
            .as_array()
            .map(|nodes| nodes.iter().any(|entry| entry["node_id"] == node))
            .unwrap_or(false)
    }
    let mut discovered = false;
    for _ in 0..80 {
        if knows(b.addr, &a.node_id).await && knows(a.addr, &b.node_id).await {
            discovered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(discovered, "both bridges must discover each other");

    let fixture = fixture_catalog_bytes();
    let uploaded = raw_http_with_type(
        a.addr,
        "POST",
        "/api/attachments",
        MIME_PAGE_CATALOG_CBOR,
        &fixture,
    )
    .await;
    assert_eq!(uploaded.status, 200);
    let attachment_id = uploaded.json()["id"].as_str().unwrap().to_string();
    let mut b_events = b.events.subscribe();

    // 1. Direct-message catalog: rejected (a catalog is public by construction).
    let direct = raw_http(
        a.addr,
        "POST",
        "/api/messages",
        serde_json::to_string(&json!({
            "to": b.node_id,
            "attachment_id": attachment_id,
        }))
        .unwrap()
        .as_bytes(),
    )
    .await;
    assert_eq!(direct.status, 200, "direct send: {:?}", direct.json());
    assert!(
        wait_delivered_direct(a.addr, &b.node_id).await,
        "the direct catalog resource must complete so rejection is observable"
    );
    let after_direct = raw_http(b.addr, "GET", "/api/pages/catalog", b"")
        .await
        .json();
    assert!(
        after_direct["entries"].as_array().unwrap().is_empty(),
        "a direct catalog must never be stored: {after_direct:?}"
    );

    // 2. Private-channel catalog: rejected for the same reason.
    let created = raw_http(a.addr, "POST", "/api/channels", br#"{"name":"family"}"#).await;
    assert_eq!(created.status, 200, "create channel: {:?}", created.json());
    let channel_id = created.json()["channel_id"].as_str().unwrap().to_string();
    let psk = created.json()["psk_once"].as_str().unwrap().to_string();
    let joined = raw_http(
        b.addr,
        "POST",
        "/api/channels/join",
        serde_json::to_string(&json!({ "name": "family", "psk": psk }))
            .unwrap()
            .as_bytes(),
    )
    .await;
    assert_eq!(joined.status, 200, "join channel: {:?}", joined.json());
    let channel_send = raw_http(
        a.addr,
        "POST",
        &format!("/api/channels/{channel_id}/messages"),
        serde_json::to_string(&json!({ "attachment_id": attachment_id }))
            .unwrap()
            .as_bytes(),
    )
    .await;
    assert_eq!(
        channel_send.status,
        200,
        "private channel send: {:?}",
        channel_send.json()
    );
    assert!(
        wait_delivered_channel(a.addr, &channel_id).await,
        "the private catalog resource must complete so rejection is observable"
    );
    let after_private = raw_http(b.addr, "GET", "/api/pages/catalog", b"")
        .await
        .json();
    assert!(
        after_private["entries"].as_array().unwrap().is_empty(),
        "a private-channel catalog must never be stored: {after_private:?}"
    );

    // No `page_catalog` event was emitted for either rejected transfer.
    while let Ok(raw) = b_events.try_recv() {
        let value: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        assert_ne!(
            value["type"], "page_catalog",
            "rejected catalogs emit no catalog event"
        );
    }

    // 3. The same attachment on the Public Mesh channel is accepted, proving the gate is the
    // channel scope rather than the payload or the resource path.
    let expected = CatalogDocument::decode(&fixture)
        .unwrap()
        .entries
        .iter()
        .filter(|entry| !entry.is_expired(now_ms()))
        .count();
    let public_send = raw_http(
        a.addr,
        "POST",
        &format!(
            "/api/channels/{}/messages",
            openmesh_core::public_channel::PUBLIC_CHANNEL_ID_HEX
        ),
        serde_json::to_string(&json!({ "attachment_id": attachment_id }))
            .unwrap()
            .as_bytes(),
    )
    .await;
    assert_eq!(
        public_send.status,
        200,
        "public send: {:?}",
        public_send.json()
    );
    let entries = poll_catalog(b.addr, expected).await;
    assert_eq!(
        entries.len(),
        expected,
        "the same catalog is accepted on the Public Mesh channel"
    );

    a.shutdown().await;
    b.shutdown().await;
}

#[tokio::test]
async fn rest_announce_list_clear_auth_and_statuses() {
    let env = TestEnv::new();
    let bridge = env.start(None).await;
    let (_, bytes) = generated_catalog(vec![hint(31, 1, "one", 1_000), hint(32, 1, "two", 1_000)]);
    let id = CatalogDocument::decode(&bytes)
        .unwrap()
        .id()
        .unwrap()
        .to_hex();

    // 401 without a token, even for reads.
    let unauthorized = raw_http_unauthenticated(bridge.addr, "GET", "/api/pages/catalog", b"");
    assert_eq!(unauthorized.await.status, 401);

    // 400: missing confirm, bad base64, and bytes that are not a catalog.
    let missing_confirm = raw_http(
        bridge.addr,
        "POST",
        "/api/pages/catalog/announce",
        &catalog_body(&bytes, false),
    )
    .await;
    assert_eq!(missing_confirm.status, 400);
    assert_eq!(missing_confirm.json()["error"], "confirmation_required");

    let bad_base64 = raw_http(
        bridge.addr,
        "POST",
        "/api/pages/catalog/announce",
        br#"{"confirm":true,"catalog":"not base64!"}"#,
    )
    .await;
    assert_eq!(bad_base64.status, 400);

    let malformed = raw_http(
        bridge.addr,
        "POST",
        "/api/pages/catalog/announce",
        &catalog_body(&[0xff; 32], true),
    )
    .await;
    assert_eq!(malformed.status, 400, "malformed: {:?}", malformed.json());

    // 413: decoded document over the 2 KiB catalog bound, and an oversize JSON body.
    let oversize = vec![0u8; catalog_limits::MAX_CATALOG_BYTES + 1];
    let too_large = raw_http(
        bridge.addr,
        "POST",
        "/api/pages/catalog/announce",
        &catalog_body(&oversize, true),
    )
    .await;
    assert_eq!(too_large.status, 413, "oversize: {:?}", too_large.json());
    assert_eq!(too_large.json()["error"], "too_large");

    let huge = raw_http_oversize_status(
        bridge.addr,
        "/api/pages/catalog/announce",
        MAX_ANNOUNCE_BODY_BYTES + 1,
    )
    .await;
    assert_eq!(
        huge, 413,
        "the HTTP layer rejects an oversize announce body"
    );

    // 202: the canonical document is queued on the Public Mesh channel and tracked as manual.
    let announced = raw_http(
        bridge.addr,
        "POST",
        "/api/pages/catalog/announce",
        &catalog_body(&bytes, true),
    )
    .await;
    assert_eq!(announced.status, 202, "announce: {:?}", announced.json());
    let body = announced.json();
    assert_eq!(body["id"], id);
    assert_eq!(body["entries"], 2);
    assert_eq!(body["published"], true);

    let listed = raw_http(bridge.addr, "GET", "/api/pages/catalog", b"").await;
    assert_eq!(listed.status, 200);
    let listed = listed.json();
    assert_eq!(listed["entries"].as_array().unwrap().len(), 2);
    assert_eq!(listed["entries"][0]["source"], "manual");
    assert!(listed["updated_ms"].as_u64().unwrap() > 0);

    let limited = raw_http(bridge.addr, "GET", "/api/pages/catalog?limit=1", b"").await;
    assert_eq!(limited.json()["entries"].as_array().unwrap().len(), 1);
    let bad_limit = raw_http(bridge.addr, "GET", "/api/pages/catalog?limit=0", b"").await;
    assert_eq!(bad_limit.status, 400);
    let fresh_only = raw_http(bridge.addr, "GET", "/api/pages/catalog?fresh=1", b"").await;
    assert_eq!(fresh_only.status, 200);

    // 409: a lower version, and a same-version entry with different metadata.
    let (_, stale) = generated_catalog(vec![
        hint(31, 0, "one (older)", 1_000),
        hint(32, 1, "two", 1_000),
    ]);
    let stale_response = raw_http(
        bridge.addr,
        "POST",
        "/api/pages/catalog/announce",
        &catalog_body(&stale, true),
    )
    .await;
    assert_eq!(
        stale_response.status,
        409,
        "stale: {:?}",
        stale_response.json()
    );
    assert_eq!(stale_response.json()["error"], "conflict");

    let (_, conflict) = generated_catalog(vec![
        hint(31, 1, "one (different)", 1_000),
        hint(32, 1, "two", 1_000),
    ]);
    let conflict_response = raw_http(
        bridge.addr,
        "POST",
        "/api/pages/catalog/announce",
        &catalog_body(&conflict, true),
    )
    .await;
    assert_eq!(
        conflict_response.status,
        409,
        "same-version conflict: {:?}",
        conflict_response.json()
    );

    // DELETE clears hints only; cached sites/pages are untouched.
    let (manifest, blocks) = generated_bundle(0x61, "a page that stays cached");
    let published = raw_http(
        bridge.addr,
        "POST",
        "/api/pages/publish",
        &publish_body(&manifest, &blocks),
    )
    .await;
    assert_eq!(published.status, 200, "publish: {:?}", published.json());
    let site = published.json()["site"].as_str().unwrap().to_string();

    // A catalog hint for the cached site marks it `source:"catalog"` without changing the copy.
    let (_, site_catalog) = generated_catalog(vec![CatalogEntry {
        site: SiteKey::from_hex(&site).unwrap(),
        version: 1,
        title: "Catalog hint".into(),
        pages: 1,
        bytes: 1,
        updated_ms: now_ms(),
        expires_ms: None,
        channel: None,
        description: Some("unverified".into()),
    }]);
    let announced = raw_http(
        bridge.addr,
        "POST",
        "/api/pages/catalog/announce",
        &catalog_body(&site_catalog, true),
    )
    .await;
    assert_eq!(
        announced.status,
        202,
        "site announce: {:?}",
        announced.json()
    );
    let sites = raw_http(bridge.addr, "GET", "/api/pages/sites", b"")
        .await
        .json();
    let marked = sites["sites"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["site"] == site)
        .expect("cached site listed");
    assert_eq!(marked["source"], "catalog");

    let cleared = raw_http(bridge.addr, "DELETE", "/api/pages/catalog", b"").await;
    assert_eq!(cleared.status, 200);
    assert!(cleared.json()["cleared"].as_u64().unwrap() >= 1);
    let empty = raw_http(bridge.addr, "GET", "/api/pages/catalog", b"")
        .await
        .json();
    assert!(empty["entries"].as_array().unwrap().is_empty());
    let sites_after = raw_http(bridge.addr, "GET", "/api/pages/sites", b"")
        .await
        .json();
    let unmarked = sites_after["sites"]
        .as_array()
        .unwrap()
        .iter()
        .find(|entry| entry["site"] == site)
        .expect("cached site still listed");
    assert!(
        unmarked.get("source").is_none(),
        "clearing the catalog removes the marker but not the site"
    );

    bridge.shutdown().await;
}

#[test]
fn catalog_store_survives_a_restart_and_dedupe_persists() {
    let env = TestEnv::new();
    let bytes = fixture_catalog_bytes();
    {
        let store = open_store(&env, CatalogStoreConfig::default());
        store
            .ingest(peer(5), &bytes, FIXTURE_NOW)
            .expect("ingest into the first store");
    }
    let reopened = open_store(&env, CatalogStoreConfig::default());
    let list = reopened
        .list(false, DEFAULT_LIST_LIMIT, FIXTURE_NOW)
        .expect("list after reopen");
    assert_eq!(list.entries.len(), 2, "durable hint table");
    assert_eq!(list.entries[0].site_key, PRIMARY_SITE);
    assert_eq!(list.entries[0].source, "announce");
    let replay = reopened
        .ingest(peer(5), &bytes, FIXTURE_NOW + 1)
        .expect("replay after reopen");
    assert!(
        replay.duplicate,
        "processed document ids persist so a replay stays a no-op"
    );
}

#[test]
fn catalog_mime_and_helpers_stay_distinct_from_page_mimes() {
    assert!(is_catalog_mime(MIME_PAGE_CATALOG_CBOR));
    assert!(openmesh_bridge::pages::is_page_resource(
        MIME_PAGE_CATALOG_CBOR
    ));
    assert!(!openmesh_bridge::pages::is_block_mime(
        MIME_PAGE_CATALOG_CBOR
    ));
    assert!(!openmesh_bridge::pages::is_manifest_mime(
        MIME_PAGE_CATALOG_CBOR
    ));
    assert!(!openmesh_bridge::pages::is_delta_mime(
        MIME_PAGE_CATALOG_CBOR
    ));
    assert!(!is_catalog_mime(openmesh_core::pages::MIME_PAGE_CBOR));
    // The fixture id is the content address of the checked-in canonical bytes.
    assert_eq!(
        CatalogDocument::decode(&fixture_catalog_bytes())
            .unwrap()
            .id()
            .unwrap()
            .to_hex(),
        "4b577ad6fa3aed883e7a75337d7c68f746ce4f0eabdf5456d2ddcb15a916035d"
    );
}
