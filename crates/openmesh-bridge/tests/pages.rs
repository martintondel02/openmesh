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
    PAGE_REQUEST_MIN_INTERVAL_MS, PageRead, PageRequest, PageRequestLimiter, PageStore,
    PageStoreConfig, UNREFERENCED_GRACE_MS, is_block_mime, is_delta_mime, is_manifest_mime,
    is_page_resource, parse_page_request, root_request_text,
};
use openmesh_bridge::runtime::RuntimeConfig;
use openmesh_bridge::store::Store;
use openmesh_bridge::transport::sim::{MeshConfig, MeshHub};
use openmesh_bridge::{Bridge, BridgeOptions};
use openmesh_core::Identity;
use openmesh_core::pages::{
    Block, BlockId, ManifestBody, Page, PageEntry, PagePath, SiteKey, block_id, verify_manifest,
};
use openmesh_core::pages_delta::{DELTA_FORMAT_VERSION, PageDelta, delta_limits};

const TEST_TOKEN: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";
const FIXTURE_SEED: [u8; 32] = [0x54; 32];
const IMAGE_FIXTURE_SEED: [u8; 32] = [0x49; 32];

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

    /// Choose a region without a 10 % duty cycle so paced resource batches do not make the
    /// in-process mesh tests wait tens of seconds for a small delta.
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
    raw_http_with_type(addr, method, path, "application/json", body).await
}

async fn raw_http_with_type(
    addr: SocketAddr,
    method: &str,
    path: &str,
    content_type: &str,
    body: &[u8],
) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).await.expect("connect to bridge");
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    request.push_str(&format!("Authorization: Bearer {TEST_TOKEN}\r\n"));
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

fn image_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../content/pages/fixtures/image-site")
}

fn image_fixture_manifest() -> Vec<u8> {
    std::fs::read(image_fixture_dir().join("manifest-envelope.cbor"))
        .expect("image fixture manifest")
}

fn image_fixture_page_block() -> Vec<u8> {
    std::fs::read(image_fixture_dir().join("blocks/index.cbor")).expect("image page block")
}

/// The one checked-in PNG and its content address.
fn image_fixture_asset() -> (String, Vec<u8>) {
    let expected: Value = serde_json::from_slice(
        &std::fs::read(image_fixture_dir().join("expected.json")).expect("image expected json"),
    )
    .expect("image expected json");
    let file = expected["asset_files"][0]["file"]
        .as_str()
        .expect("asset file");
    let bytes = std::fs::read(image_fixture_dir().join(file)).expect("image asset bytes");
    (block_id(&bytes).to_hex(), bytes)
}

fn image_fixture_blocks() -> Vec<(String, Vec<u8>)> {
    let page = image_fixture_page_block();
    let asset = image_fixture_asset();
    let mut blocks = vec![(block_id(&page).to_hex(), page), asset];
    blocks.sort_by(|a, b| a.0.cmp(&b.0));
    blocks
}

fn image_fixture_site() -> String {
    SiteKey::from_identity(&Identity::from_seed(&IMAGE_FIXTURE_SEED)).to_hex()
}

fn delta_fixture_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../content/pages/fixtures/delta-site")
}

/// The checked-in canonical v7 -> v8 page delta (`delta.cbor`).
fn delta_fixture() -> Vec<u8> {
    std::fs::read(delta_fixture_dir().join("delta.cbor")).expect("delta fixture")
}

/// The one carried page block of the v8 fixture (the edited index page).
fn delta_index_block() -> Vec<u8> {
    std::fs::read(delta_fixture_dir().join("blocks/index.cbor")).expect("delta index block")
}

fn blocks_by_id(blocks: Vec<(String, Vec<u8>)>) -> Vec<(BlockId, Vec<u8>)> {
    blocks
        .into_iter()
        .map(|(block, bytes)| (BlockId::from_hex(&block).expect("block id"), bytes))
        .collect()
}

fn page_bytes(blocks: &[(String, Vec<u8>)], block: &str) -> Vec<u8> {
    blocks
        .iter()
        .find(|(candidate, _)| candidate == block)
        .map(|(_, bytes)| bytes.clone())
        .expect("fixture block")
}

fn delta_body(delta: &[u8], confirm: bool) -> Vec<u8> {
    serde_json::to_vec(&json!({
        "confirm": confirm,
        "delta": openmesh_bridge::json::b64(delta),
    }))
    .expect("delta body")
}

async fn post_delta(addr: SocketAddr, delta: &[u8]) -> HttpResponse {
    raw_http(addr, "POST", "/api/pages/delta", &delta_body(delta, true)).await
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
async fn image_assets_are_served_per_block_with_verified_headers() {
    let env = TestEnv::new();
    let bridge = env.start(true, None).await;
    let site = image_fixture_site();
    let manifest = image_fixture_manifest();
    let blocks = image_fixture_blocks();
    let (asset_block, asset_bytes) = image_fixture_asset();
    let page_block = block_id(&image_fixture_page_block()).to_hex();

    let published = publish(bridge.addr, &manifest, &blocks, true, true).await;
    assert_eq!(
        published.status,
        200,
        "image publish: {:?}",
        published.json()
    );
    let body = published.json();
    assert_eq!(body["site"], site);
    assert_eq!(body["pages"], 1);
    assert_eq!(body["blocks"], 2, "publish body: {body}");
    assert_eq!(body["private"], false);

    // The image block is served as its exact verified bytes with the signed MIME.
    let image = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/block/{asset_block}"),
        b"",
    )
    .await;
    assert_eq!(image.status, 200, "image block: {:?}", image.json());
    assert_eq!(image.body, asset_bytes);
    assert_eq!(image.header("content-type"), Some("image/png"));
    assert_eq!(image.header("x-openmesh-site"), Some(site.as_str()));
    assert_eq!(image.header("x-openmesh-block"), Some(asset_block.as_str()));
    assert_eq!(image.header("x-openmesh-version"), Some("1"));
    assert_eq!(
        image.header("x-openmesh-size"),
        Some(asset_bytes.len().to_string().as_str())
    );
    assert_eq!(image.header("x-openmesh-asset"), Some("true"));
    assert_eq!(image.header("x-openmesh-private"), Some("false"));

    // Page documents use the same route; the MIME comes from the cached page entry.
    let page = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/block/{page_block}"),
        b"",
    )
    .await;
    assert_eq!(page.status, 200);
    assert_eq!(page.body, image_fixture_page_block());
    assert_eq!(
        page.header("content-type"),
        Some("application/openmesh-page+cbor")
    );
    assert_eq!(page.header("x-openmesh-asset"), Some("false"));

    // The block id must be exactly 64 hex characters; unknown ids and traversal are 404.
    let unknown = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/block/{}", "cd".repeat(32)),
        b"",
    )
    .await;
    assert_eq!(unknown.status, 404);
    assert_eq!(unknown.json()["code"], "block_missing");

    let short = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/block/abcd"),
        b"",
    )
    .await;
    assert_eq!(short.status, 400, "short block ids are a bad request");

    let non_hex = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/block/{}", "zz".repeat(32)),
        b"",
    )
    .await;
    assert_eq!(non_hex.status, 400, "non-hex block ids are a bad request");

    let traversal = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/block/../etc"),
        b"",
    )
    .await;
    assert_eq!(
        traversal.status, 404,
        "a path-looking id never reaches the store"
    );

    let unknown_site = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{}/block/{asset_block}", "ab".repeat(32)),
        b"",
    )
    .await;
    assert_eq!(unknown_site.status, 404);
    assert!(
        unknown_site.json()["message"]
            .as_str()
            .unwrap_or_default()
            .contains("unknown site")
    );

    bridge.shutdown().await;
}

#[tokio::test]
async fn private_image_block_is_session_only_and_404_after_restart() {
    let env = TestEnv::new();
    let site = image_fixture_site();
    let asset_block = image_fixture_asset().0;

    {
        let bridge = env.start(true, None).await;
        let published = publish(
            bridge.addr,
            &image_fixture_manifest(),
            &image_fixture_blocks(),
            false,
            false,
        )
        .await;
        assert_eq!(
            published.status,
            200,
            "private image publish: {:?}",
            published.json()
        );
        let body = published.json();
        assert_eq!(body["private"], true);
        assert_eq!(body["persisted"], false);

        let image = raw_http(
            bridge.addr,
            "GET",
            &format!("/api/pages/sites/{site}/block/{asset_block}"),
            b"",
        )
        .await;
        assert_eq!(
            image.status, 200,
            "session-private block is readable in-session"
        );
        assert_eq!(image.header("x-openmesh-private"), Some("true"));
        assert_eq!(image.body, image_fixture_asset().1);

        bridge.shutdown().await;
    }

    let bridge = env.start(true, None).await;
    let gone = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/block/{asset_block}"),
        b"",
    )
    .await;
    assert_eq!(
        gone.status, 404,
        "session-only private blocks do not survive restart"
    );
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

#[test]
fn delta_mime_is_routed_as_a_page_resource_not_a_block() {
    let mime = openmesh_core::pages_delta::MIME_PAGE_DELTA_CBOR;
    assert!(is_delta_mime(mime));
    assert!(
        is_page_resource(mime),
        "the existing page-MIME gate claims it"
    );
    assert!(
        !is_block_mime(mime),
        "a delta is a container, not one block"
    );
    assert!(!is_manifest_mime(mime));
    assert!(!is_delta_mime(openmesh_core::pages::MIME_PAGE_CBOR));
}

#[tokio::test]
async fn delta_updates_cached_v7_site_to_v8() {
    let env = TestEnv::new();
    let bridge = env.start(true, None).await;
    let site = fixture_site();
    let v7_blocks = fixture_blocks();
    let v7_index = fixture_index_block();
    let v8_index = delta_index_block();
    let old_index = block_id(&v7_index).to_hex();
    let new_index = block_id(&v8_index).to_hex();
    assert_eq!(
        new_index,
        "d63c2a09f97781232d241a9768d83865f1615b3bcab167bd84033b9f585a10f0"
    );
    let mut events = bridge.events.subscribe();

    let published = publish(bridge.addr, &fixture_manifest(), &v7_blocks, true, true).await;
    assert_eq!(published.status, 200, "publish v7: {:?}", published.json());

    let response = post_delta(bridge.addr, &delta_fixture()).await;
    assert_eq!(response.status, 200, "apply delta: {:?}", response.json());
    let body = response.json();
    assert_eq!(body["ok"], true);
    assert_eq!(body["site"], site);
    assert_eq!(body["version"], 8);
    assert_eq!(body["index"], "index");
    assert_eq!(body["applied"]["updated"], json!(["index"]));
    assert_eq!(body["applied"]["added"], json!([]));
    assert_eq!(body["applied"]["removed"], json!([]));
    assert_eq!(body["applied"]["stale"], json!([old_index]));
    let reused = body["applied"]["reused"].as_array().expect("reused array");
    assert_eq!(reused.len(), 4, "four unchanged page blocks are reused");
    assert!(
        reused.iter().any(
            |block| block == "52bfa65fb26377312547e28ec3f34a47f81a9c33a114cb6a0e66b011af26165e"
        )
    );
    assert_eq!(body["bytes"], delta_fixture().len() as u64);

    // The updated index serves the exact v8 fixture bytes, at version 8.
    let index = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page?path=index"),
        b"",
    )
    .await;
    assert_eq!(index.status, 200);
    assert_eq!(index.body, v8_index);
    assert_eq!(index.header("x-openmesh-version"), Some("8"));

    let detail = raw_http(bridge.addr, "GET", &format!("/api/pages/sites/{site}"), b"").await;
    assert_eq!(detail.status, 200);
    let detail = detail.json();
    assert_eq!(detail["version"], 8);
    assert_eq!(detail["pages"].as_array().unwrap().len(), 5);
    assert!(
        detail["pages"]
            .as_array()
            .unwrap()
            .iter()
            .all(|page| page["available"] == true)
    );
    let about_block = detail["pages"]
        .as_array()
        .unwrap()
        .iter()
        .find(|page| page["path"] == "about")
        .and_then(|page| page["block"].as_str())
        .unwrap()
        .to_string();
    let about = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page?path=about"),
        b"",
    )
    .await;
    assert_eq!(about.status, 200);
    assert_eq!(
        about.body,
        page_bytes(&v7_blocks, &about_block),
        "unchanged pages are reused from the v7 cache"
    );

    // The stale v7 index block stays within the grace period, so it is still counted.
    let cache = raw_http(bridge.addr, "GET", "/api/pages/cache", b"")
        .await
        .json();
    let v7_bytes: u64 = v7_blocks.iter().map(|(_, bytes)| bytes.len() as u64).sum();
    assert_eq!(cache["bytes"], v7_bytes + v8_index.len() as u64);
    assert_eq!(cache["blocks"], 6);
    assert_eq!(cache["sites"], 1);

    let mut saw_v8 = false;
    while let Ok(event) = events.try_recv() {
        let value: Value = serde_json::from_str(&event).unwrap_or(Value::Null);
        if value["type"] == "page_site" && value["data"]["version"] == 8 {
            saw_v8 = true;
        }
    }
    assert!(saw_v8, "the existing page_site event announces the update");

    bridge.shutdown().await;
}

#[test]
fn delta_stale_block_is_evicted_after_the_grace_period() {
    let env = TestEnv::new();
    let store = PageStore::open(&env.data_dir(), PageStoreConfig::default(), None)
        .expect("open page store");
    let site = SiteKey::from_identity(&Identity::from_seed(&FIXTURE_SEED));
    let now = 1_000u64;
    let v8_index = delta_index_block();
    let old_index = block_id(&fixture_index_block());
    let old_path = store
        .dir()
        .join("blocks")
        .join(format!("{}.bin", old_index.to_hex()));

    let published = store
        .publish_bundle(
            &fixture_manifest(),
            blocks_by_id(fixture_blocks()),
            true,
            false,
            now,
        )
        .expect("publish v7");
    assert_eq!(published.version, 7);

    let applied = store
        .ingest_delta(&delta_fixture(), true, now + 10)
        .expect("apply delta");
    assert_eq!(applied.version, 8);
    assert_eq!(applied.applied.stale, vec![old_index.to_hex()]);
    assert!(
        old_path.exists(),
        "the stale block is kept during the grace period"
    );

    // Publish an unrelated site after the grace window: its post-commit GC collects the stale
    // block, exactly like the v0.8 page store's normal maintenance.
    let (manifest, blocks) = generated_bundle(0x57, "later");
    store
        .publish_bundle(
            &manifest,
            blocks_by_id(blocks),
            true,
            false,
            now + 10 + UNREFERENCED_GRACE_MS,
        )
        .expect("publish later site");
    assert!(
        !old_path.exists(),
        "the stale v7 index block is evicted after the grace period"
    );

    let page = store
        .page_read(&site, Some(&PagePath::parse("index").unwrap()))
        .expect("read v8 index");
    match page {
        PageRead::Found(content) => {
            assert_eq!(content.version, 8);
            assert_eq!(content.bytes, v8_index);
        }
        other => panic!("v8 index not readable after GC: {other:?}"),
    }
}

#[tokio::test]
async fn malformed_conflicting_and_oversized_deltas_are_rejected() {
    let env = TestEnv::new();
    let bridge = env.start(true, None).await;
    let site = fixture_site();
    let site_key = SiteKey::from_hex(&site).expect("site key");
    let v7_blocks = fixture_blocks();
    let v7_index = fixture_index_block();
    let v8_index = delta_index_block();
    let published = publish(bridge.addr, &fixture_manifest(), &v7_blocks, true, true).await;
    assert_eq!(published.status, 200);

    let delta = PageDelta::decode(&delta_fixture()).expect("decode fixture delta");

    // Missing confirmation is a 400 before any parsing of the delta itself.
    let unconfirmed = raw_http(
        bridge.addr,
        "POST",
        "/api/pages/delta",
        &delta_body(&delta_fixture(), false),
    )
    .await;
    assert_eq!(unconfirmed.status, 400);
    assert_eq!(unconfirmed.json()["error"], "confirmation_required");

    // Wrong base version and wrong base body hash are conflicts.
    let mut wrong_version = delta.clone();
    wrong_version.from_version = 6;
    let response = post_delta(bridge.addr, &wrong_version.canonical_bytes().unwrap()).await;
    assert_eq!(
        response.status,
        409,
        "wrong base version: {:?}",
        response.json()
    );

    let mut wrong_hash = delta.clone();
    wrong_hash.from_body_hash = block_id(b"not the cached body");
    let response = post_delta(bridge.addr, &wrong_hash.canonical_bytes().unwrap()).await;
    assert_eq!(
        response.status,
        409,
        "wrong base hash: {:?}",
        response.json()
    );

    // A tampered target manifest fails Ed25519 verification (400).
    let mut tampered_manifest = delta.clone();
    let last = tampered_manifest.manifest.len() - 1;
    tampered_manifest.manifest[last] ^= 0xff;
    let response = post_delta(bridge.addr, &tampered_manifest.canonical_bytes().unwrap()).await;
    assert_eq!(
        response.status,
        400,
        "tampered manifest: {:?}",
        response.json()
    );

    // A tampered carried block keeps the CBOR structure but no longer hashes to its id (400).
    let mut tampered_bytes = delta_fixture();
    let carried = &delta.blocks[0].bytes;
    let offset = tampered_bytes
        .windows(carried.len())
        .position(|window| window == carried.as_slice())
        .expect("carried block bytes in delta");
    tampered_bytes[offset] ^= 0xff;
    let response = post_delta(bridge.addr, &tampered_bytes).await;
    assert_eq!(
        response.status,
        400,
        "tampered carried block: {:?}",
        response.json()
    );

    // Oversized deltas are 413 and never partially applied.
    let response = post_delta(bridge.addr, &vec![0u8; delta_limits::MAX_DELTA_BYTES + 1]).await;
    assert_eq!(response.status, 413, "oversized: {:?}", response.json());

    // None of the rejects changed the cached v7 version.
    let detail = raw_http(bridge.addr, "GET", &format!("/api/pages/sites/{site}"), b"").await;
    assert_eq!(detail.json()["version"], 7);
    let index = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page?path=index"),
        b"",
    )
    .await;
    assert_eq!(index.body, v7_index);

    // Apply the valid delta, then exercise replay, rollback and equivocation against v8.
    let response = post_delta(bridge.addr, &delta_fixture()).await;
    assert_eq!(response.status, 200, "valid delta: {:?}", response.json());

    let replay = post_delta(bridge.addr, &delta_fixture()).await;
    assert_eq!(replay.status, 409, "replay: {:?}", replay.json());

    let target = verify_manifest(&delta.manifest, &site_key).expect("target manifest");
    let rollback = PageDelta {
        v: DELTA_FORMAT_VERSION,
        from_version: target.body.version,
        from_body_hash: target.body_hash,
        manifest: fixture_manifest(),
        blocks: Vec::new(),
    };
    let response = post_delta(bridge.addr, &rollback.canonical_bytes().unwrap()).await;
    assert_eq!(response.status, 409, "rollback: {:?}", response.json());

    let identity = Identity::from_seed(&FIXTURE_SEED);
    let equivocating = ManifestBody::new(
        site_key,
        8,
        target.body.updated_ms + 1,
        target.body.index.clone(),
        target.body.pages.clone(),
    );
    let equivocation = PageDelta {
        v: DELTA_FORMAT_VERSION,
        from_version: 8,
        from_body_hash: target.body_hash,
        manifest: equivocating.sign(&identity).unwrap().to_bytes(),
        blocks: Vec::new(),
    };
    let response = post_delta(bridge.addr, &equivocation.canonical_bytes().unwrap()).await;
    assert_eq!(response.status, 409, "equivocation: {:?}", response.json());

    // The valid v8 state survived every conflict.
    let index = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page?path=index"),
        b"",
    )
    .await;
    assert_eq!(index.status, 200);
    assert_eq!(index.body, v8_index);
    assert_eq!(index.header("x-openmesh-version"), Some("8"));

    bridge.shutdown().await;
}

#[test]
fn private_delta_stays_in_the_session_cache_by_default() {
    let env = TestEnv::new();
    let site = SiteKey::from_identity(&Identity::from_seed(&FIXTURE_SEED));
    let v8_index = delta_index_block();
    {
        let store = PageStore::open(&env.data_dir(), PageStoreConfig::default(), None)
            .expect("open page store");
        let published = store
            .publish_bundle(
                &fixture_manifest(),
                blocks_by_id(fixture_blocks()),
                false,
                false,
                1_000,
            )
            .expect("private v7 publish");
        assert!(published.private);
        assert!(!published.persisted);

        let applied = store
            .ingest_delta(&delta_fixture(), false, 2_000)
            .expect("private delta");
        assert_eq!(applied.version, 8);

        let report = store.cache_report().expect("cache report");
        assert!(!report.cache_private);
        assert_eq!(report.bytes, 0, "no private bytes on disk");
        assert_eq!(report.sites, 0);
        assert_eq!(report.session_private.sites, 1);
        assert!(report.session_private.bytes > 0);

        match store
            .page_read(&site, Some(&PagePath::parse("index").unwrap()))
            .expect("read session page")
        {
            PageRead::Found(content) => {
                assert_eq!(content.version, 8);
                assert_eq!(content.bytes, v8_index);
                assert!(content.private);
            }
            other => panic!("private v8 index not readable: {other:?}"),
        }
    }

    // The session-only update is gone after a restart.
    let store = PageStore::open(&env.data_dir(), PageStoreConfig::default(), None)
        .expect("reopen page store");
    assert!(store.site_detail(&site).expect("site detail").is_none());
    let report = store.cache_report().expect("cache report");
    assert_eq!(report.bytes, 0);
    assert_eq!(report.session_private.sites, 0);
}

#[test]
fn delta_enforces_global_quota_and_lru_eviction() {
    // A delta that does not fit the global quota is rejected and leaves the v7 cache untouched.
    let env = TestEnv::new();
    let site = SiteKey::from_identity(&Identity::from_seed(&FIXTURE_SEED));
    let rejected = PageStore::open(
        &env.data_dir(),
        PageStoreConfig {
            max_bytes: 2_000,
            per_site_bytes: 4_096,
            max_sites: 16,
            cache_private: false,
        },
        None,
    )
    .expect("open tiny page store");
    rejected
        .publish_bundle(
            &fixture_manifest(),
            blocks_by_id(fixture_blocks()),
            true,
            false,
            1_000,
        )
        .expect("publish v7");
    let error = rejected
        .ingest_delta(&delta_fixture(), true, 2_000)
        .expect_err("delta over the global quota");
    assert_eq!(error.status(), 413, "quota rejection: {error}");
    assert_eq!(
        rejected.site_detail(&site).unwrap().unwrap().version,
        7,
        "a quota rejection never swaps the version"
    );

    // With one LRU candidate the delta evicts it and still fits.
    let env = TestEnv::new();
    let store = PageStore::open(
        &env.data_dir(),
        PageStoreConfig {
            max_bytes: 2_100,
            per_site_bytes: 4_096,
            max_sites: 16,
            cache_private: false,
        },
        None,
    )
    .expect("open LRU page store");
    store
        .publish_bundle(
            &fixture_manifest(),
            blocks_by_id(fixture_blocks()),
            true,
            false,
            1_000,
        )
        .expect("publish v7");
    let (small_manifest, small_blocks) = generated_bundle(0x58, "a small second site");
    let small = store
        .publish_bundle(
            &small_manifest,
            blocks_by_id(small_blocks),
            true,
            false,
            1_100,
        )
        .expect("publish second site");
    assert_ne!(small.site, site.to_hex());

    let applied = store
        .ingest_delta(&delta_fixture(), true, 2_000)
        .expect("delta with LRU room");
    assert_eq!(applied.version, 8);
    let report = store.cache_report().expect("cache report");
    assert!(report.evictions >= 1, "the LRU site is evicted");
    assert_eq!(report.sites, 1);
    assert_eq!(store.list_sites().unwrap().len(), 1);
    assert_eq!(store.site_detail(&site).unwrap().unwrap().version, 8);
}

#[tokio::test]
async fn applied_delta_survives_a_restart() {
    let env = TestEnv::new();
    let site = fixture_site();
    let v8_index = delta_index_block();
    {
        let bridge = env.start(true, None).await;
        let published = publish(
            bridge.addr,
            &fixture_manifest(),
            &fixture_blocks(),
            true,
            true,
        )
        .await;
        assert_eq!(published.status, 200);
        let response = post_delta(bridge.addr, &delta_fixture()).await;
        assert_eq!(response.status, 200, "apply delta: {:?}", response.json());
        bridge.shutdown().await;
    }

    let bridge = env.start(true, None).await;
    let index = raw_http(
        bridge.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page?path=index"),
        b"",
    )
    .await;
    assert_eq!(index.status, 200, "v8 page after restart");
    assert_eq!(index.body, v8_index);
    assert_eq!(index.header("x-openmesh-version"), Some("8"));
    let detail = raw_http(bridge.addr, "GET", &format!("/api/pages/sites/{site}"), b"")
        .await
        .json();
    assert_eq!(detail["version"], 8);
    let cache = raw_http(bridge.addr, "GET", "/api/pages/cache", b"")
        .await
        .json();
    assert_eq!(cache["sites"], 1);
    assert_eq!(
        cache["blocks"], 5,
        "restart GC drops the stale v7 index block"
    );
    bridge.shutdown().await;
}

#[tokio::test]
async fn delta_resource_from_a_peer_updates_the_page_store() {
    let hub = MeshHub::isolated(MeshConfig {
        loss_pct: 0,
        latency_ms: 5,
        seed: 29,
    });
    let env_a = TestEnv::new();
    let env_b = TestEnv::new();
    env_a.preset_region("US915");
    env_b.preset_region("US915");
    let a = env_a.start(false, Some(hub.clone())).await;
    let site = fixture_site();
    let v8_index = delta_index_block();
    let published = publish(a.addr, &fixture_manifest(), &fixture_blocks(), true, true).await;
    assert_eq!(
        published.status,
        200,
        "publish v7 on A: {:?}",
        published.json()
    );

    let b = env_b.start(false, Some(hub.clone())).await;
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
    for _ in 0..60 {
        if knows(b.addr, &a.node_id).await && knows(a.addr, &b.node_id).await {
            discovered = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        discovered,
        "both bridges must discover each other over the mesh"
    );

    // B uploads the delta as an ordinary Attachment resource and pushes it to A.
    let uploaded = raw_http_with_type(
        b.addr,
        "POST",
        "/api/attachments",
        "application/openmesh-page-delta+cbor",
        &delta_fixture(),
    )
    .await;
    assert_eq!(uploaded.status, 200, "upload delta: {:?}", uploaded.json());
    let attachment_id = uploaded.json()["id"]
        .as_str()
        .expect("attachment id")
        .to_string();
    let sent = raw_http(
        b.addr,
        "POST",
        "/api/messages",
        serde_json::to_string(&json!({
            "to": a.node_id,
            "attachment_id": attachment_id,
        }))
        .unwrap()
        .as_bytes(),
    )
    .await;
    assert_eq!(sent.status, 200, "push delta resource: {:?}", sent.json());

    let mut detail = Value::Null;
    for _ in 0..100 {
        detail = raw_http(a.addr, "GET", &format!("/api/pages/sites/{site}"), b"")
            .await
            .json();
        if detail["version"] == 8 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    assert_eq!(
        detail["version"], 8,
        "delta resource applied on A: {detail:?}"
    );
    let index = raw_http(
        a.addr,
        "GET",
        &format!("/api/pages/sites/{site}/page?path=index"),
        b"",
    )
    .await;
    assert_eq!(index.status, 200);
    assert_eq!(index.body, v8_index);

    // The delta resource never becomes a chat attachment bubble.
    let a_messages = raw_http(
        a.addr,
        "GET",
        &format!("/api/messages?peer={}&limit=200", b.node_id),
        b"",
    )
    .await
    .json();
    assert!(
        !a_messages["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["attachment"].is_object()
                && message["attachment"]["mime"]
                    .as_str()
                    .unwrap_or("")
                    .contains("page-delta")),
        "page deltas must stay out of the chat attachment stream"
    );

    b.shutdown().await;
    a.shutdown().await;
}
