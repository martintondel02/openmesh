//! Integration tests for the v0.8 OpenWeb page bridge surface (`docs/design/pages.md` §8–§10).
//!
//! These tests exercise the real bridge daemon: REST publish/read/cache, tamper rejection, quota
//! eviction, restart persistence, the private-cache default and the flow-C pull loop over the
//! in-process virtual mesh.

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use openmesh_bridge::pages::{
    PAGE_REQUEST_MIN_INTERVAL_MS, PageRequest, PageRequestLimiter, parse_page_request,
    root_request_text,
};
use openmesh_bridge::runtime::RuntimeConfig;
use openmesh_bridge::store::Store;
use openmesh_bridge::transport::sim::{MeshConfig, MeshHub};
use openmesh_bridge::{Bridge, BridgeOptions};
use openmesh_core::Identity;
use openmesh_core::pages::{Block, ManifestBody, Page, PageEntry, PagePath, SiteKey, block_id};

const TEST_TOKEN: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const FIXTURE_SEED: [u8; 32] = [0x54; 32];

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

    /// Seed page-store settings in the persisted runtime config before `Bridge::start` reads it.
    fn preset_pages(
        &self,
        max_bytes: u64,
        per_site_bytes: u64,
        max_sites: usize,
        cache_private: bool,
    ) {
        let store = Store::open(&self.data_dir().join("openmesh.redb")).expect("open store");
        let mut config: RuntimeConfig = store
            .get_meta_json("config")
            .expect("read config")
            .unwrap_or_default();
        config.pages_max_bytes = max_bytes;
        config.pages_per_site_bytes = per_site_bytes;
        config.pages_max_sites = max_sites;
        config.pages_cache_private = cache_private;
        store
            .set_meta_json("config", &config)
            .expect("persist config");
    }

    async fn start(&self, api_only: bool, hub: Option<Arc<MeshHub>>) -> Bridge {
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
                seed: 11,
            },
            mesh_hub: hub,
            api_only,
            ..BridgeOptions::default()
        })
        .await
        .expect("bridge starts")
    }
}

struct HttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl HttpResponse {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }

    fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

async fn raw_http(addr: SocketAddr, method: &str, path: &str, body: &[u8]) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).await.expect("connect to bridge");
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    request.push_str(&format!("Authorization: Bearer {TEST_TOKEN}\r\n"));
    if !body.is_empty() {
        request.push_str("Content-Type: application/json\r\n");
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
    let headers = lines
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
        .collect();
    HttpResponse {
        status,
        headers,
        body,
    }
}

fn fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../content/pages/fixtures/text-site")
}

fn fixture_manifest() -> Vec<u8> {
    std::fs::read(fixture_dir().join("manifest-envelope.cbor")).expect("fixture manifest")
}

/// All fixture blocks keyed by their content address.
fn fixture_blocks() -> Vec<(String, Vec<u8>)> {
    let mut blocks = Vec::new();
    for entry in std::fs::read_dir(fixture_dir().join("blocks")).expect("fixture blocks") {
        let entry = entry.expect("block entry");
        let bytes = std::fs::read(entry.path()).expect("block bytes");
        blocks.push((block_id(&bytes).to_hex(), bytes));
    }
    blocks.sort_by(|a, b| a.0.cmp(&b.0));
    blocks
}

fn fixture_index_block() -> Vec<u8> {
    std::fs::read(fixture_dir().join("blocks/index.cbor")).expect("index block")
}

fn fixture_site() -> String {
    SiteKey::from_identity(&Identity::from_seed(&FIXTURE_SEED)).to_hex()
}

fn publish_body(
    manifest: &[u8],
    blocks: &[(String, Vec<u8>)],
    public: bool,
    pinned: bool,
) -> Vec<u8> {
    let blocks: serde_json::Map<String, Value> = blocks
        .iter()
        .map(|(block, bytes)| (block.clone(), json!(openmesh_bridge::json::b64(bytes))))
        .collect();
    serde_json::to_vec(&json!({
        "confirm": true,
        "manifest": openmesh_bridge::json::b64(manifest),
        "blocks": blocks,
        "public": public,
        "pinned": pinned,
    }))
    .expect("publish body")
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
            title: "Small site".into(),
            block: block_id(&bytes),
            size: bytes.len() as u32,
        }],
    );
    let envelope = manifest.sign(&identity).expect("sign manifest").to_bytes();
    let block = block_id(&bytes).to_hex();
    (envelope, vec![(block, bytes)])
}

async fn publish(
    addr: SocketAddr,
    manifest: &[u8],
    blocks: &[(String, Vec<u8>)],
    public: bool,
    pinned: bool,
) -> HttpResponse {
    raw_http(
        addr,
        "POST",
        "/api/pages/publish",
        &publish_body(manifest, blocks, public, pinned),
    )
    .await
}

#[tokio::test]
async fn publish_lists_and_serves_fixture_pages() {
    let env = TestEnv::new();
    let bridge = env.start(true, None).await;
    let site = fixture_site();
    let manifest = fixture_manifest();
    let blocks = fixture_blocks();
    let index_bytes = blocks
        .iter()
        .find(|(block, _)| block == &block_id(&fixture_index_block()).to_hex())
        .map(|(_, bytes)| bytes.clone())
        .expect("index block");
    let mut events = bridge.events.subscribe();

    let published = publish(bridge.addr, &manifest, &blocks, true, true).await;
    assert_eq!(published.status, 200, "publish: {:?}", published.json());
    let body = published.json();
    assert_eq!(body["site"], site);
    assert_eq!(body["version"], 7);
    assert_eq!(body["pages"], 5);
    assert_eq!(body["private"], false);
    assert_eq!(body["persisted"], true);
    assert_eq!(body["ok"], true);

    let sites = raw_http(bridge.addr, "GET", "/api/pages/sites", b"").await;
    assert_eq!(sites.status, 200);
    let sites = sites.json();
    assert_eq!(sites["sites"].as_array().unwrap().len(), 1);
    assert_eq!(sites["sites"][0]["site"], site);
    assert_eq!(sites["sites"][0]["pages"], 5);

    let detail = raw_http(bridge.addr, "GET", &format!("/api/pages/sites/{site}"), b"").await;
    assert_eq!(detail.status, 200);
    let detail = detail.json();
    assert_eq!(detail["index"], "index");
    assert_eq!(detail["pages"].as_array().unwrap().len(), 5);
    assert!(
        detail["pages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|page| page["available"] == true)
    );

    let page = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page?path=index"),
        b"",
    )
    .await;
    assert_eq!(page.status, 200);
    assert_eq!(
        page.header("content-type"),
        Some("application/openmesh-page+cbor")
    );
    assert_eq!(page.header("x-openmesh-site"), Some(site.as_str()));
    assert_eq!(page.header("x-openmesh-page"), Some("index"));
    assert_eq!(page.header("x-openmesh-version"), Some("7"));
    assert_eq!(page.body, index_bytes);
    assert_eq!(
        block_id(&page.body).to_hex(),
        page.header("x-openmesh-block").unwrap()
    );

    // No `path` normalizes to the manifest index.
    let index_default = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page"),
        b"",
    )
    .await;
    assert_eq!(index_default.status, 200);
    assert_eq!(index_default.body, index_bytes);

    // Additive WS events carry manifest/cache metadata, never page text.
    let mut event_types = Vec::new();
    while let Ok(event) = events.try_recv() {
        let value: Value = serde_json::from_str(&event).unwrap_or(Value::Null);
        event_types.push(value["type"].as_str().unwrap_or("").to_string());
        if value["type"] == "page_site" {
            let text = value["data"].to_string();
            assert!(
                !text.contains("Water is available"),
                "page text must never be broadcast in events"
            );
        }
    }
    assert!(event_types.iter().any(|typ| typ == "page_site"));
    assert!(event_types.iter().any(|typ| typ == "page_cache"));

    let cache = raw_http(bridge.addr, "GET", "/api/pages/cache", b"").await;
    assert_eq!(cache.status, 200);
    let cache = cache.json();
    let expected_bytes: u64 = blocks.iter().map(|(_, bytes)| bytes.len() as u64).sum();
    assert_eq!(cache["bytes"], expected_bytes);
    assert_eq!(cache["blocks"], 5);
    assert_eq!(cache["sites"], 1);
    assert_eq!(cache["max_bytes"], 64 * 1024 * 1024u64);
    assert_eq!(cache["per_site_bytes"], 1024 * 1024u64);
    assert_eq!(cache["max_sites"], 1024);
    assert_eq!(cache["cache_private"], false);

    // Unknown site/page and invalid paths are distinct errors.
    let unknown_site = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{}/page?path=index", "ab".repeat(32)),
        b"",
    )
    .await;
    assert_eq!(unknown_site.status, 404);
    let unknown_page = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page?path=missing"),
        b"",
    )
    .await;
    assert_eq!(unknown_page.status, 404);
    let invalid_path = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page?path=../etc"),
        b"",
    )
    .await;
    assert_eq!(invalid_path.status, 400);
    let invalid_key = raw_http(
        bridge.addr,
        "GET",
        "/api/pages/sites/not-a-key/page?path=index",
        b"",
    )
    .await;
    assert_eq!(invalid_key.status, 400);

    bridge.shutdown().await;
}

#[tokio::test]
async fn tampered_signature_and_blocks_are_rejected() {
    let env = TestEnv::new();
    let bridge = env.start(true, None).await;
    let site = fixture_site();
    let manifest = fixture_manifest();
    let blocks = fixture_blocks();

    let mut bad_manifest = manifest.clone();
    *bad_manifest.last_mut().unwrap() ^= 0xff;
    let rejected = publish(bridge.addr, &bad_manifest, &blocks, true, true).await;
    assert_eq!(rejected.status, 400, "bad signature: {:?}", rejected.json());

    let mut bad_blocks = blocks.clone();
    bad_blocks[0].1[0] ^= 0xff;
    let rejected = publish(bridge.addr, &manifest, &bad_blocks, true, true).await;
    assert_eq!(rejected.status, 400, "bad block: {:?}", rejected.json());

    let cache = raw_http(bridge.addr, "GET", "/api/pages/cache", b"").await;
    assert_eq!(cache.json()["bytes"], 0);
    assert_eq!(cache.json()["sites"], 0);

    let accepted = publish(bridge.addr, &manifest, &blocks, true, true).await;
    assert_eq!(accepted.status, 200);

    // Same version with a different signed body is equivocation: keep the cached copy.
    let identity = Identity::from_seed(&FIXTURE_SEED);
    let index = PagePath::parse("index").unwrap();
    let page_bytes = blocks
        .iter()
        .find(|(block, _)| block == &block_id(&fixture_index_block()).to_hex())
        .map(|(_, bytes)| bytes.clone())
        .unwrap();
    let equivocation = ManifestBody::new(
        SiteKey::from_identity(&identity),
        7,
        1_767_225_600_001,
        index.clone(),
        vec![PageEntry {
            path: index,
            title: "Different title".into(),
            block: block_id(&page_bytes),
            size: page_bytes.len() as u32,
        }],
    );
    let envelope = equivocation.sign(&identity).unwrap().to_bytes();
    let rejected = publish(bridge.addr, &envelope, &blocks, true, true).await;
    assert_eq!(rejected.status, 409, "equivocation: {:?}", rejected.json());

    // A lower version is a rollback.
    let rollback = ManifestBody::new(
        SiteKey::from_identity(&identity),
        6,
        1_767_225_600_000,
        PagePath::parse("index").unwrap(),
        vec![PageEntry {
            path: PagePath::parse("index").unwrap(),
            title: "Old".into(),
            block: block_id(&page_bytes),
            size: page_bytes.len() as u32,
        }],
    );
    let envelope = rollback.sign(&identity).unwrap().to_bytes();
    let rejected = publish(bridge.addr, &envelope, &blocks, true, true).await;
    assert_eq!(rejected.status, 409, "rollback: {:?}", rejected.json());

    // The original version is still served.
    let page = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page?path=index"),
        b"",
    )
    .await;
    assert_eq!(page.status, 200);
    assert_eq!(page.body, page_bytes);

    bridge.shutdown().await;
}

#[tokio::test]
async fn publish_over_the_per_site_quota_is_413() {
    let env = TestEnv::new();
    env.preset_pages(64 * 1024 * 1024, 128, 1024, false);
    let bridge = env.start(true, None).await;
    let response = publish(
        bridge.addr,
        &fixture_manifest(),
        &fixture_blocks(),
        true,
        true,
    )
    .await;
    assert_eq!(response.status, 413, "oversize: {:?}", response.json());
    assert_eq!(response.json()["error"], "too_large");
    bridge.shutdown().await;
}

#[tokio::test]
async fn tiny_quota_evicts_lru_and_reports_accounting() {
    let env = TestEnv::new();
    env.preset_pages(1_800, 4_096, 16, false);
    let bridge = env.start(true, None).await;
    let blocks = fixture_blocks();
    let fixture = publish(bridge.addr, &fixture_manifest(), &blocks, true, false).await;
    assert_eq!(fixture.status, 200, "fixture: {:?}", fixture.json());
    let fixture_site = fixture.json()["site"].as_str().unwrap().to_string();

    let (small_manifest, small_blocks) = generated_bundle(0x56, "a small second site");
    let small = publish(bridge.addr, &small_manifest, &small_blocks, true, false).await;
    assert_eq!(small.status, 200, "small: {:?}", small.json());
    let small_site = small.json()["site"].as_str().unwrap().to_string();
    assert!(
        small.json()["evicted"].as_u64().unwrap() >= 1,
        "the first site must be evicted: {:?}",
        small.json()
    );

    let gone = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{fixture_site}"),
        b"",
    )
    .await;
    assert_eq!(gone.status, 404, "LRU evicted the first site");
    let kept = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{small_site}"),
        b"",
    )
    .await;
    assert_eq!(kept.status, 200);

    let cache = raw_http(bridge.addr, "GET", "/api/pages/cache", b"")
        .await
        .json();
    assert!(cache["bytes"].as_u64().unwrap() <= 1_800);
    assert!(cache["evictions"].as_u64().unwrap() >= 1);
    assert!(cache["evicted_bytes"].as_u64().unwrap() >= 1);
    assert!(!cache["recent_evictions"].as_array().unwrap().is_empty());

    bridge.shutdown().await;
}

#[tokio::test]
async fn page_store_survives_a_restart() {
    let env = TestEnv::new();
    let site = fixture_site();
    let blocks = fixture_blocks();
    let expected_index = blocks
        .iter()
        .find(|(block, _)| block == &block_id(&fixture_index_block()).to_hex())
        .map(|(_, bytes)| bytes.clone())
        .unwrap();

    {
        let bridge = env.start(true, None).await;
        let response = publish(bridge.addr, &fixture_manifest(), &blocks, true, true).await;
        assert_eq!(response.status, 200);
        bridge.shutdown().await;
    }

    let bridge = env.start(true, None).await;
    let page = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page?path=index"),
        b"",
    )
    .await;
    assert_eq!(page.status, 200, "page after restart");
    assert_eq!(page.body, expected_index);
    let cache = raw_http(bridge.addr, "GET", "/api/pages/cache", b"")
        .await
        .json();
    assert!(cache["bytes"].as_u64().unwrap() > 0);
    assert_eq!(cache["sites"], 1);
    bridge.shutdown().await;
}

#[tokio::test]
async fn private_pages_are_session_only_by_default() {
    let env = TestEnv::new();
    let site = fixture_site();
    {
        let bridge = env.start(true, None).await;
        let response = publish(
            bridge.addr,
            &fixture_manifest(),
            &fixture_blocks(),
            false,
            false,
        )
        .await;
        assert_eq!(
            response.status,
            200,
            "private publish: {:?}",
            response.json()
        );
        let body = response.json();
        assert_eq!(body["private"], true);
        assert_eq!(body["persisted"], false);

        let page = raw_http(
            bridge.addr,
            "GET",
            &format!("/api/pages/sites/{site}/page?path=index"),
            b"",
        )
        .await;
        assert_eq!(
            page.status, 200,
            "session-private page is readable this session"
        );

        let cache = raw_http(bridge.addr, "GET", "/api/pages/cache", b"")
            .await
            .json();
        assert_eq!(cache["cache_private"], false);
        assert_eq!(cache["bytes"], 0, "no private bytes on disk");
        assert_eq!(cache["sites"], 0);
        assert_eq!(cache["session_private"]["sites"], 1);
        assert!(cache["session_private"]["bytes"].as_u64().unwrap() > 0);
        bridge.shutdown().await;
    }

    let bridge = env.start(true, None).await;
    let gone = raw_http(bridge.addr, "GET", &format!("/api/pages/sites/{site}"), b"").await;
    assert_eq!(
        gone.status, 404,
        "session-private sites do not survive restart"
    );
    bridge.shutdown().await;
}

#[tokio::test]
async fn private_pages_persist_only_when_cache_private_is_enabled() {
    let env = TestEnv::new();
    env.preset_pages(64 * 1024 * 1024, 1024 * 1024, 1024, true);
    let site = fixture_site();
    {
        let bridge = env.start(true, None).await;
        let response = publish(
            bridge.addr,
            &fixture_manifest(),
            &fixture_blocks(),
            false,
            false,
        )
        .await;
        assert_eq!(
            response.status,
            200,
            "private publish: {:?}",
            response.json()
        );
        assert_eq!(response.json()["persisted"], true);
        let cache = raw_http(bridge.addr, "GET", "/api/pages/cache", b"")
            .await
            .json();
        assert_eq!(cache["cache_private"], true);
        assert!(cache["bytes"].as_u64().unwrap() > 0);
        bridge.shutdown().await;
    }
    let bridge = env.start(true, None).await;
    let page = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page?path=index"),
        b"",
    )
    .await;
    assert_eq!(page.status, 200, "opt-in private cache survives restart");
    bridge.shutdown().await;
}

#[tokio::test]
async fn clear_cache_requires_confirmation_and_removes_everything() {
    let env = TestEnv::new();
    let bridge = env.start(true, None).await;
    let site = fixture_site();
    assert_eq!(
        publish(
            bridge.addr,
            &fixture_manifest(),
            &fixture_blocks(),
            true,
            true
        )
        .await
        .status,
        200
    );

    let missing_confirmation = raw_http(bridge.addr, "DELETE", "/api/pages/cache", b"").await;
    assert_eq!(missing_confirmation.status, 400);
    assert_eq!(
        missing_confirmation.json()["error"],
        "confirmation_required"
    );

    let cleared = raw_http(
        bridge.addr,
        "DELETE",
        "/api/pages/cache",
        br#"{"confirm":true}"#,
    )
    .await;
    assert_eq!(cleared.status, 200);
    assert_eq!(cleared.json()["cleared"], true);
    assert_eq!(cleared.json()["bytes"], 0);

    let gone = raw_http(bridge.addr, "GET", &format!("/api/pages/sites/{site}"), b"").await;
    assert_eq!(gone.status, 404);
    let cache = raw_http(bridge.addr, "GET", "/api/pages/cache", b"")
        .await
        .json();
    assert_eq!(cache["bytes"], 0);
    assert_eq!(cache["sites"], 0);
    bridge.shutdown().await;
}

#[tokio::test]
async fn flow_c_pulls_an_uncached_public_site_from_a_peer() {
    let hub = MeshHub::isolated(MeshConfig {
        loss_pct: 0,
        latency_ms: 5,
        seed: 23,
    });
    let env_a = TestEnv::new();
    let env_b = TestEnv::new();
    let a = env_a.start(false, Some(hub.clone())).await;
    let blocks = fixture_blocks();
    let expected_index = blocks
        .iter()
        .find(|(block, _)| block == &block_id(&fixture_index_block()).to_hex())
        .map(|(_, bytes)| bytes.clone())
        .unwrap();
    let site = fixture_site();
    let published = publish(a.addr, &fixture_manifest(), &blocks, true, true).await;
    assert_eq!(
        published.status,
        200,
        "publish on A: {:?}",
        published.json()
    );

    let b = env_b.start(false, Some(hub.clone())).await;
    // B was not connected when A announced; ask A to announce again.
    let announced = raw_http(a.addr, "POST", "/api/announce", b"").await;
    assert_eq!(announced.status, 200);

    let a_node = a.node_id.clone();
    let mut known = false;
    for _ in 0..50 {
        let nodes = raw_http(b.addr, "GET", "/api/nodes", b"").await.json();
        known = nodes
            .as_array()
            .map(|nodes| nodes.iter().any(|node| node["node_id"] == a_node))
            .unwrap_or(false);
        if known {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert!(known, "B must discover A over the virtual mesh");
    let mut b_events = b.events.subscribe();

    let request = raw_http(
        b.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page?path=index&fetch=1&peer={a_node}"),
        b"",
    )
    .await;
    assert_eq!(request.status, 202, "flow-C request: {:?}", request.json());
    assert_eq!(request.json()["requested"], true);
    assert_eq!(request.json()["kind"], "manifest");

    // The bridge requests the manifest, then (after the 1 req/s sender window) the page block.
    let mut page = raw_http(
        b.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page?path=index"),
        b"",
    )
    .await;
    for _ in 0..100 {
        if page.status == 200 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
        page = raw_http(
            b.addr,
            "GET",
            &format!("/api/pages/sites/{site}/page?path=index"),
            b"",
        )
        .await;
    }
    assert_eq!(page.status, 200, "flow-C fetched page: {:?}", page.json());
    assert_eq!(page.body, expected_index);
    assert_eq!(page.header("x-openmesh-site"), Some(site.as_str()));

    let mut progress = Vec::new();
    while let Ok(event) = b_events.try_recv() {
        let value: Value = serde_json::from_str(&event).unwrap_or(Value::Null);
        if value["type"] == "page_fetch_progress" {
            progress.push((
                value["data"]["stage"].as_str().unwrap_or("").to_string(),
                value["data"]["block"].is_string(),
            ));
        }
    }
    assert!(
        progress.iter().any(|(stage, _)| stage == "requested"),
        "flow-C requested progress: {progress:?}"
    );
    assert!(
        progress
            .iter()
            .any(|(stage, block)| stage == "verified" && *block),
        "flow-C verified block progress: {progress:?}"
    );

    let cache = raw_http(b.addr, "GET", "/api/pages/cache", b"")
        .await
        .json();
    assert_eq!(
        cache["bytes"], 0,
        "flow-C direct responses are private/session-only"
    );
    assert_eq!(cache["session_private"]["sites"], 1);

    // Control chatter never becomes a chat bubble on either bridge.
    let b_node = b.node_id.clone();
    let a_messages = raw_http(
        a.addr,
        "GET",
        &format!("/api/messages?peer={b_node}&limit=200"),
        b"",
    )
    .await
    .json();
    assert!(
        !a_messages["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["text"].as_str().unwrap_or("").contains("OM/page/1")),
        "control requests must stay out of the chat stream"
    );

    b.shutdown().await;
    a.shutdown().await;
}

#[test]
fn flow_c_request_grammar_is_bounded_and_rate_limited() {
    let site = SiteKey::from_bytes([7u8; 32]);
    let text = root_request_text(&site);
    assert!(text.len() <= 80);
    assert!(matches!(
        parse_page_request(&text),
        Some(PageRequest::Root(parsed)) if parsed == site
    ));

    let mut limiter = PageRequestLimiter::new();
    let peer = openmesh_core::NodeId::new([9; 8]);
    assert!(limiter.allow(peer, 1_000));
    assert!(!limiter.allow(peer, 1_000 + PAGE_REQUEST_MIN_INTERVAL_MS / 2));
    for step in 1..60u64 {
        assert!(limiter.allow(peer, 1_000 + step * PAGE_REQUEST_MIN_INTERVAL_MS));
    }
    assert!(!limiter.allow(peer, 1_000 + 60 * PAGE_REQUEST_MIN_INTERVAL_MS));
    limiter.prune(1_000 + 130 * PAGE_REQUEST_MIN_INTERVAL_MS);
    assert!(limiter.allow(peer, 1_000 + 131 * PAGE_REQUEST_MIN_INTERVAL_MS));
}
