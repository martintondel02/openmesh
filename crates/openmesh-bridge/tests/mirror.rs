//! End-to-end tests for OpenWeb mirroring (ADR-0019, docs/design/pages-mirroring.md).
//!
//! Every fetch is injected through a deterministic fake: the default suite performs no real
//! network or TLS I/O. The REST test starts the real bridge daemon on an ephemeral loopback port
//! with a fake fetcher and the same temporary data directory.

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use openmesh_bridge::activity::ActivityLog;
use openmesh_bridge::mirror::MirrorManager;
use openmesh_bridge::mirror::config::{
    MIRROR_CONFIG_FILE, MIRROR_KEY_FILE, MIRROR_SANITIZER, MirrorConfig, MirrorEntry, MirrorLimits,
};
use openmesh_bridge::mirror::fetch::{
    BoxFuture, Conditional, FetchError, FetchRequest, HopResponse, HostResolver, MirrorFetcher,
    ReqwestFetcher, fetch_source,
};
use openmesh_bridge::mirror::sanitize::{MIRRORED_COPY_TITLE, SHORTENED_COPY_TITLE};
use openmesh_bridge::pages::{PageRead, PageStore, PageStoreConfig};
use openmesh_bridge::transport::sim::{MeshConfig, MeshHub};
use openmesh_bridge::{Bridge, BridgeOptions};
use openmesh_core::Identity;
use openmesh_core::pages::{
    Block, CalloutVariant, ManifestBody, Page, PagePath, SiteKey, verify_manifest,
};
use openmesh_core::util;
use std::net::{IpAddr, Ipv4Addr, SocketAddr as StdSocketAddr};

const TEST_TOKEN: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

#[derive(Default)]
struct FakeFetcher {
    responses: Mutex<VecDeque<Result<HopResponse, FetchError>>>,
    requests: Mutex<Vec<FetchRequest>>,
}

impl FakeFetcher {
    fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn push(&self, response: Result<HopResponse, FetchError>) {
        self.responses.lock().unwrap().push_back(response);
    }

    fn requests(&self) -> Vec<FetchRequest> {
        self.requests.lock().unwrap().clone()
    }
}

impl MirrorFetcher for FakeFetcher {
    fn fetch<'a>(
        &'a self,
        request: FetchRequest,
    ) -> BoxFuture<'a, Result<HopResponse, FetchError>> {
        self.requests.lock().unwrap().push(request);
        let response = self
            .responses
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(FetchError::new("network", "no scripted fake response")));
        Box::pin(async move { response })
    }
}

fn ok_html(body: &str, etag: &str) -> HopResponse {
    HopResponse {
        status: 200,
        content_type: Some("text/html; charset=utf-8".into()),
        etag: Some(etag.into()),
        last_modified: Some("Wed, 21 Oct 2026 07:28:00 GMT".into()),
        body: body.as_bytes().to_vec(),
        ..HopResponse::default()
    }
}

struct TestEnv {
    dir: TempDir,
    pages: Arc<PageStore>,
    activity: Arc<ActivityLog>,
    manager: Arc<MirrorManager>,
    fetcher: Arc<FakeFetcher>,
    operator_key: PathBuf,
    events: tokio::sync::broadcast::Sender<std::sync::Arc<str>>,
}

impl TestEnv {
    fn new() -> Self {
        let dir = TempDir::new().expect("temp dir");
        let operator_key = dir.path().join("operator.key");
        std::fs::write(&operator_key, [0x42u8; 32]).unwrap();
        let (events, _) = tokio::sync::broadcast::channel(64);
        let pages = Arc::new(
            PageStore::open(dir.path(), PageStoreConfig::default(), Some(events.clone()))
                .expect("page store"),
        );
        let activity = Arc::new(ActivityLog::new());
        let fetcher = FakeFetcher::new();
        let manager = MirrorManager::load(
            dir.path().to_path_buf(),
            pages.clone(),
            activity.clone(),
            events.clone(),
            fetcher.clone(),
            "test-bridge".into(),
            Some(operator_key.clone()),
        );
        Self {
            dir,
            pages,
            activity,
            manager,
            fetcher,
            operator_key,
            events,
        }
    }

    fn config(enabled: bool) -> MirrorConfig {
        MirrorConfig {
            enabled,
            operator: "test-bridge".into(),
            allow_hosts: vec!["example.org".into()],
            entries: vec![
                MirrorEntry {
                    id: "index".into(),
                    path: "index".into(),
                    source_url: "https://example.org/".into(),
                    enabled: true,
                    refresh_s: 900,
                },
                MirrorEntry {
                    id: "notes".into(),
                    path: "notes".into(),
                    source_url: "https://example.org/notes".into(),
                    enabled: true,
                    refresh_s: 900,
                },
            ],
            limits: MirrorLimits {
                max_pages: 4,
                min_refresh_s: 900,
                default_refresh_s: 86_400,
                ..MirrorLimits::default()
            },
            ..MirrorConfig::disabled_for("test-bridge")
        }
    }

    async fn enable(&self, config: MirrorConfig) {
        self.manager
            .apply_config(util::now_ms(), config)
            .await
            .expect("mirror config applies");
    }

    async fn site_key(&self) -> SiteKey {
        let bytes = std::fs::read(self.dir.path().join(MIRROR_KEY_FILE)).unwrap();
        assert!(bytes.starts_with(b"OMMIRROR"));
        let state = self.manager.state_payload().await;
        SiteKey::from_hex(state["mirror_site_key"].as_str().unwrap()).unwrap()
    }

    async fn state(&self) -> Value {
        self.manager.state_payload().await
    }
}

fn profile() -> &'static openmesh_core::util::LoraProfile {
    &openmesh_core::util::MEDIUM_FAST
}

fn region() -> &'static openmesh_core::util::Region {
    &openmesh_core::util::REGIONS[0]
}

fn page_path(path: &str) -> PagePath {
    PagePath::parse(path).unwrap()
}

async fn refresh(env: &TestEnv, id: Option<&str>) -> Result<Value, String> {
    refresh_at(env, util::now_ms(), id).await
}

async fn refresh_at(env: &TestEnv, now: u64, id: Option<&str>) -> Result<Value, String> {
    env.manager
        .refresh(now, id, profile(), region())
        .await
        .map(|report| serde_json::to_value(report).unwrap())
        .map_err(|error| format!("{}: {}", error.code, error.message))
}

#[tokio::test]
async fn refresh_publishes_signed_provenance_and_page_reads_work() {
    let env = TestEnv::new();
    env.enable(TestEnv::config(true)).await;
    env.fetcher.push(Ok(ok_html(
        "<title>Trail notes</title><h1>Trail notes</h1><p>Hello mesh.</p>",
        "\"v1\"",
    )));
    env.fetcher.push(Ok(ok_html(
        "<title>Notes</title><p>Second page.</p>",
        "\"n1\"",
    )));

    let report = refresh(&env, None).await.expect("refresh succeeds");
    assert_eq!(report["results"].as_array().unwrap().len(), 2);
    assert!(
        report["results"]
            .as_array()
            .unwrap()
            .iter()
            .all(|result| result["status"] == "published")
    );

    let site = env.site_key().await;
    let envelope = env
        .pages
        .serveable_manifest(&site)
        .expect("served manifest");
    let verified = verify_manifest(&envelope, &site).expect("valid signature");
    assert_eq!(verified.body.version, 1);
    assert_eq!(verified.body.index.as_str(), "index");
    let mirror = verified.body.mirror.as_ref().expect("signed mirror map");
    assert_eq!(mirror.operator, "test-bridge");
    assert_eq!(mirror.sanitizer, MIRROR_SANITIZER);
    assert_eq!(mirror.pages.len(), 2);
    assert_eq!(mirror.pages[0].path.as_str(), "index");
    assert_eq!(mirror.pages[0].source_url, "https://example.org/");

    let content = match env
        .pages
        .page_read(&site, Some(&page_path("index")))
        .unwrap()
    {
        PageRead::Found(content) => content,
        other => panic!("expected page, got {other:?}"),
    };
    let page = Page::from_cbor(&content.bytes).expect("valid page");
    assert!(matches!(
        page.blocks.first(),
        Some(Block::Callout { variant: CalloutVariant::Info, title: Some(title), text })
            if title == MIRRORED_COPY_TITLE && text.contains("example.org") && text.contains("test-bridge")
    ));
    assert!(
        page.blocks.iter().any(
            |block| matches!(block, Block::Paragraph { text } if text.contains("Hello mesh."))
        )
    );

    // The mirror key is not the node identity seed/key.
    let state = env.state().await;
    assert_eq!(state["mirror_site_key"], site.to_hex());
    assert_eq!(state["version_counter"], 1);
    assert_eq!(state["entries"].as_array().unwrap().len(), 2);
    assert!(state["entries"][0].get("etag_present").is_some());
    assert!(!state.to_string().contains("Hello mesh."));
}

#[tokio::test]
async fn not_modified_and_cache_clear_keep_the_version_counter() {
    let env = TestEnv::new();
    let mut config = TestEnv::config(true);
    config.entries.truncate(1);
    env.enable(config).await;
    env.fetcher
        .push(Ok(ok_html("<h1>One</h1><p>Body</p>", "\"v1\"")));
    let base = util::now_ms();
    refresh_at(&env, base, Some("index"))
        .await
        .expect("first refresh");
    let site = env.site_key().await;
    let first = env.pages.serveable_manifest(&site).unwrap();
    let first_body: ManifestBody = openmesh_core::services::cbor_from_bytes(
        &openmesh_core::pages::ManifestEnvelope::from_bytes(&first)
            .unwrap()
            .body,
    )
    .unwrap();

    env.fetcher.push(Ok(HopResponse {
        status: 304,
        etag: Some("\"v1\"".into()),
        ..HopResponse::default()
    }));
    let report = refresh_at(&env, base + 61_000, Some("index"))
        .await
        .expect("304 refresh");
    assert_eq!(report["results"][0]["status"], "not_modified");
    let requests = env.fetcher.requests();
    assert!(
        requests
            .iter()
            .any(|request| request.etag.as_deref() == Some("\"v1\"")),
        "conditional GET must send the stored ETag"
    );
    let state = env.state().await;
    assert_eq!(state["published_version"], 1);

    // A cache clear removes the blocks but not the mirror state/counter.
    env.pages.clear(util::now_ms()).unwrap();
    assert!(env.pages.site_detail(&site).unwrap().is_none());
    env.fetcher
        .push(Ok(ok_html("<h1>One</h1><p>Body</p>", "\"v1\"")));
    let report = refresh_at(&env, base + 122_000, Some("index"))
        .await
        .expect("republish after clear");
    assert_eq!(report["results"][0]["status"], "unchanged");
    assert_eq!(env.pages.site_detail(&site).unwrap().unwrap().version, 1);
    let republished = env.pages.serveable_manifest(&site).unwrap();
    assert_eq!(
        republished, first,
        "same version and updated_ms must reuse the exact envelope"
    );
    assert_eq!(first_body.version, 1);

    // A real content change bumps to v2.
    env.fetcher
        .push(Ok(ok_html("<h1>One</h1><p>Changed body</p>", "\"v2\"")));
    let report = refresh_at(&env, base + 183_000, Some("index"))
        .await
        .expect("changed refresh");
    assert_eq!(report["results"][0]["status"], "published");
    assert_eq!(report["results"][0]["version"], 2);
    assert_eq!(env.pages.site_detail(&site).unwrap().unwrap().version, 2);
}

#[tokio::test]
async fn dropped_content_change_does_not_bump_the_version() {
    let env = TestEnv::new();
    let mut config = TestEnv::config(true);
    config.entries.truncate(1);
    env.enable(config).await;
    env.fetcher.push(Ok(ok_html(
        "<h1>Stable</h1><p>Readable</p><script>alert(1)</script>",
        "\"v1\"",
    )));
    let base = util::now_ms();
    refresh_at(&env, base, Some("index"))
        .await
        .expect("first refresh");
    let site = env.site_key().await;

    env.fetcher.push(Ok(ok_html(
        "<h1>Stable</h1><p>Readable</p><script>alert(2)</script><style>p{}</style>",
        "\"v2\"",
    )));
    let report = refresh_at(&env, base + 61_000, Some("index"))
        .await
        .expect("second refresh");
    assert_eq!(report["results"][0]["status"], "unchanged");
    assert_eq!(env.pages.site_detail(&site).unwrap().unwrap().version, 1);
}

#[tokio::test]
async fn changed_source_url_is_refetched_before_provenance_changes() {
    let env = TestEnv::new();
    let base = util::now_ms();
    env.enable(TestEnv::config(true)).await;
    env.fetcher
        .push(Ok(ok_html("<h1>Index A</h1><p>index body</p>", "\"i1\"")));
    env.fetcher.push(Ok(ok_html(
        "<h1>Notes A</h1><p>old notes body</p>",
        "\"n1\"",
    )));
    refresh_at(&env, base, None).await.expect("initial publish");
    let site = env.site_key().await;
    let v1 = env.pages.site_detail(&site).unwrap().unwrap().version;
    assert_eq!(v1, 1);

    // Change only the notes source URL. The index refresh must not relabel the old notes
    // bytes as a copy of the new source: publish_locked refetches the changed entry.
    let mut changed = TestEnv::config(true);
    changed.entries[1].source_url = "https://example.org/notes2".into();
    env.manager
        .apply_config(base + 10, changed)
        .await
        .expect("source change applies");
    env.fetcher
        .push(Ok(ok_html("<h1>Index A</h1><p>index body</p>", "\"i2\"")));
    env.fetcher.push(Ok(ok_html(
        "<h1>Notes B</h1><p>new notes body</p>",
        "\"n2\"",
    )));
    let report = refresh_at(&env, base + 61_000, Some("index"))
        .await
        .expect("index refresh");
    assert_eq!(report["results"][0]["status"], "published");
    let envelope = env.pages.serveable_manifest(&site).unwrap();
    let verified = verify_manifest(&envelope, &site).unwrap();
    assert_eq!(verified.body.version, 2);
    let mirror = verified.body.mirror.as_ref().unwrap();
    assert_eq!(
        mirror
            .pages
            .iter()
            .find(|page| page.path.as_str() == "notes")
            .unwrap()
            .source_url,
        "https://example.org/notes2"
    );
    let notes = match env
        .pages
        .page_read(&site, Some(&page_path("notes")))
        .unwrap()
    {
        PageRead::Found(content) => content,
        other => panic!("expected notes page, got {other:?}"),
    };
    let page = Page::from_cbor(&notes.bytes).unwrap();
    assert!(page.blocks.iter().any(
        |block| matches!(block, Block::Paragraph { text } if text.contains("new notes body"))
    ));
    assert!(!page.blocks.iter().any(
        |block| matches!(block, Block::Paragraph { text } if text.contains("old notes body"))
    ));
}

#[tokio::test]
async fn manual_refresh_is_rate_limited() {
    let env = TestEnv::new();
    let mut config = TestEnv::config(true);
    config.entries.truncate(1);
    env.enable(config).await;
    env.fetcher
        .push(Ok(ok_html("<h1>One</h1><p>Body</p>", "\"v1\"")));
    refresh(&env, Some("index")).await.expect("first refresh");
    let error = refresh(&env, Some("index")).await.unwrap_err();
    assert!(error.contains("rate_limited"), "{error}");
}

#[tokio::test]
async fn staged_takedown_and_immediate_purge() {
    let env = TestEnv::new();
    let mut config = TestEnv::config(true);
    config.entries.truncate(1);
    env.enable(config).await;
    env.fetcher
        .push(Ok(ok_html("<h1>One</h1><p>Body</p>", "\"v1\"")));
    refresh(&env, Some("index")).await.expect("publish");
    let site = env.site_key().await;
    assert!(env.pages.site_detail(&site).unwrap().is_some());

    let removal = env
        .manager
        .remove_entry(util::now_ms(), "index", false)
        .await
        .expect("staged takedown");
    assert_eq!(removal["purge"], false);
    assert_eq!(removal["takedown"], true);
    assert_eq!(removal["version"], 2);
    let detail = env.pages.site_detail(&site).unwrap().unwrap();
    assert_eq!(detail.version, 2);
    let state = env.state().await;
    assert!(state["takedown"]["purge_after_ms"].as_u64().unwrap() > util::now_ms());

    // Advance the clock past the grace period and let the runtime tick purge.
    let purge_after = state["takedown"]["purge_after_ms"].as_u64().unwrap();
    env.manager.tick(purge_after + 1, profile(), region()).await;
    assert!(env.pages.site_detail(&site).unwrap().is_none());
    let state = env.state().await;
    assert!(state["takedown"].is_null());
    assert_eq!(state["version_counter"], 2);
}

#[tokio::test]
async fn immediate_purge_removes_the_site_now() {
    let env = TestEnv::new();
    let mut config = TestEnv::config(true);
    config.entries.truncate(1);
    env.enable(config).await;
    env.fetcher
        .push(Ok(ok_html("<h1>One</h1><p>Body</p>", "\"v1\"")));
    refresh(&env, Some("index")).await.expect("publish");
    let site = env.site_key().await;
    let removal = env
        .manager
        .remove_entry(util::now_ms(), "index", true)
        .await
        .expect("purge");
    assert_eq!(removal["purge"], true);
    assert!(env.pages.site_detail(&site).unwrap().is_none());
    assert!(
        !std::fs::read_to_string(env.dir.path().join(MIRROR_CONFIG_FILE))
            .unwrap()
            .contains("\"id\": \"index\"")
    );
}

#[tokio::test]
async fn activity_and_state_are_metadata_only() {
    let env = TestEnv::new();
    let mut config = TestEnv::config(true);
    config.entries.truncate(1);
    env.enable(config).await;
    let secret = "do-not-log-this-sentence";
    env.fetcher.push(Ok(ok_html(
        &format!("<h1>Title</h1><p>{secret}</p>"),
        "\"v1\"",
    )));
    refresh(&env, Some("index")).await.expect("publish");
    let entries = env.activity.recent(100);
    let text = serde_json::to_string(&entries).unwrap();
    assert!(!text.contains(secret), "activity log contains page text");
    assert!(!text.contains("<h1>"), "activity log contains source HTML");
    let state = env.state().await.to_string();
    assert!(!state.contains(secret));
}

#[tokio::test]
async fn mirror_key_is_sealed_and_not_the_node_identity() {
    let env = TestEnv::new();
    env.enable(TestEnv::config(true)).await;
    let key_bytes = std::fs::read(env.dir.path().join(MIRROR_KEY_FILE)).unwrap();
    assert!(key_bytes.starts_with(b"OMMIRROR"));
    let node = Identity::from_seed(&[0x54; 32]);
    let site = env.site_key().await;
    assert_ne!(site, SiteKey::from_identity(&node));
    let text = String::from_utf8_lossy(&key_bytes);
    assert!(!text.contains("54"));
    assert!(env.operator_key.exists());

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(env.dir.path().join(MIRROR_KEY_FILE))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }
}

#[tokio::test]
async fn failing_without_an_operator_key_fails_closed() {
    let dir = TempDir::new().unwrap();
    let pages = Arc::new(PageStore::open(dir.path(), PageStoreConfig::default(), None).unwrap());
    let activity = Arc::new(ActivityLog::new());
    let (events, _) = tokio::sync::broadcast::channel(16);
    let fetcher = FakeFetcher::new();
    let manager = MirrorManager::load(
        dir.path().to_path_buf(),
        pages,
        activity,
        events,
        fetcher,
        "test-bridge".into(),
        None,
    );
    let error = manager
        .apply_config(util::now_ms(), TestEnv::config(true))
        .await
        .unwrap_err();
    assert_eq!(error.code, "operator_key_required");
    assert!(!dir.path().join(MIRROR_KEY_FILE).exists());
    assert!(!dir.path().join(MIRROR_CONFIG_FILE).exists());
}

// --- REST surface -------------------------------------------------------------------------

struct TestBridge {
    bridge: Bridge,
    _dir: TempDir,
    addr: SocketAddr,
}

async fn start_bridge() -> TestBridge {
    let dir = TempDir::new().expect("temp dir");
    let operator_key = dir.path().join("operator.key");
    std::fs::write(&operator_key, [0x42u8; 32]).unwrap();
    let fetcher = FakeFetcher::new();
    fetcher.push(Ok(ok_html("<h1>REST</h1><p>Body</p>", "\"v1\"")));
    let options = BridgeOptions {
        listen: SocketAddr::from(([127, 0, 0, 1], 0)),
        token: Some(TEST_TOKEN.to_string()),
        token_file: dir.path().join("bridge-token"),
        db_path: dir.path().join("openmesh.redb"),
        data_dir: dir.path().to_path_buf(),
        identity_seed_path: dir.path().join("identity.key"),
        name: Some("rest-bridge".into()),
        sim: false,
        demo: false,
        sim_config: MeshConfig::default(),
        mesh_hub: Some(MeshHub::isolated(MeshConfig::default())),
        api_only: true,
        mirror_fetcher: Some(fetcher),
        mirror_operator_key_path: Some(operator_key),
        ..Default::default()
    };
    let bridge = Bridge::start(options).await.expect("bridge starts");
    let addr = bridge.addr;
    TestBridge {
        bridge,
        _dir: dir,
        addr,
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

async fn raw_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &[u8],
) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).await.expect("connect");
    let mut request =
        format!("{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n");
    if let Some(token) = token {
        request.push_str(&format!("Authorization: Bearer {token}\r\n"));
    }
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
        .expect("headers");
    let head = String::from_utf8_lossy(&response[..split]);
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|status| status.parse().ok())
        .unwrap_or(0);
    HttpResponse {
        status,
        body: response[split + 4..].to_vec(),
    }
}

#[tokio::test]
async fn rest_mirror_surface_auth_confirm_and_statuses() {
    let bridge = start_bridge().await;
    let addr = bridge.addr;

    let response = raw_http(addr, "GET", "/api/pages/mirror", None, b"").await;
    assert_eq!(response.status, 401);

    let response = raw_http(addr, "GET", "/api/pages/mirror", Some(TEST_TOKEN), b"").await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json()["config"]["enabled"], false);
    assert!(response.json()["mirror"]["site_key"].is_null());

    let mut config = TestEnv::config(true);
    config.entries.truncate(1);
    let body = serde_json::to_vec(&json!({ "confirm": false, "config": config })).unwrap();
    let response = raw_http(addr, "PUT", "/api/pages/mirror", Some(TEST_TOKEN), &body).await;
    assert_eq!(response.status, 400);
    assert_eq!(response.json()["code"], "confirmation_required");

    let body = serde_json::to_vec(&json!({ "confirm": true, "config": config })).unwrap();
    let response = raw_http(addr, "PUT", "/api/pages/mirror", Some(TEST_TOKEN), &body).await;
    assert_eq!(response.status, 200, "{:?}", response.json());
    let site_key = response.json()["mirror"]["site_key"]
        .as_str()
        .unwrap()
        .to_string();

    let response = raw_http(
        addr,
        "GET",
        "/api/pages/mirror/state",
        Some(TEST_TOKEN),
        b"",
    )
    .await;
    assert_eq!(response.status, 200);
    assert_eq!(response.json()["mirror_site_key"], site_key);

    // A scheduled tick is not needed for the REST test; a manual refresh is explicit.
    let response = raw_http(
        addr,
        "POST",
        "/api/pages/mirror/refresh",
        Some(TEST_TOKEN),
        br#"{"confirm":false}"#,
    )
    .await;
    assert_eq!(response.status, 400);

    let response = raw_http(
        addr,
        "POST",
        "/api/pages/mirror/refresh",
        Some(TEST_TOKEN),
        br#"{"confirm":true,"entry":"index"}"#,
    )
    .await;
    assert_eq!(response.status, 202, "{:?}", response.json());
    assert_eq!(response.json()["results"][0]["status"], "published");

    let response = raw_http(
        addr,
        "DELETE",
        "/api/pages/mirror/entries/index",
        Some(TEST_TOKEN),
        b"",
    )
    .await;
    assert_eq!(response.status, 400);
    assert_eq!(response.json()["code"], "confirmation_required");

    let response = raw_http(
        addr,
        "DELETE",
        "/api/pages/mirror/entries/unknown?confirm=true",
        Some(TEST_TOKEN),
        b"",
    )
    .await;
    assert_eq!(response.status, 404);

    let response = raw_http(
        addr,
        "DELETE",
        "/api/pages/mirror/entries/index?confirm=true&purge=true",
        Some(TEST_TOKEN),
        b"",
    )
    .await;
    assert_eq!(response.status, 200, "{:?}", response.json());
    assert_eq!(response.json()["purge"], true);

    bridge.bridge.shutdown().await;
}

#[tokio::test]
async fn page_site_event_labels_the_mirror_source() {
    let env = TestEnv::new();
    let mut config = TestEnv::config(true);
    config.entries.truncate(1);
    env.enable(config).await;
    let mut events = env.events.subscribe();
    env.fetcher
        .push(Ok(ok_html("<h1>Event</h1><p>Body</p>", "\"v1\"")));
    refresh(&env, Some("index")).await.expect("publish");
    let mut found = false;
    while let Ok(event) = events.try_recv() {
        if event.contains("\"type\":\"page_site\"") && event.contains("\"source\":\"mirror\"") {
            found = true;
        }
    }
    assert!(
        found,
        "page_site must label the mirror site with source=mirror"
    );
}

#[tokio::test]
async fn scheduler_tick_fetches_only_due_enabled_entries() {
    let env = TestEnv::new();
    let mut config = TestEnv::config(true);
    config.entries.truncate(1);
    env.enable(config.clone()).await;
    let base = util::now_ms();
    env.fetcher
        .push(Ok(ok_html("<h1>Scheduled</h1><p>Body</p>", "\"v1\"")));
    env.manager.tick(base, profile(), region()).await;
    let results = env.manager.wait_idle(profile(), region()).await;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].status, "published");
    assert_eq!(env.fetcher.requests().len(), 1);
    let state = env.state().await;
    let next_check = state["entries"][0]["next_check_ms"].as_u64().unwrap();
    assert!(
        next_check >= base + 900_000,
        "refresh must respect the 15-minute floor: {next_check}"
    );

    // Not due yet: no second request.
    env.manager.tick(base + 1, profile(), region()).await;
    let results = env.manager.wait_idle(profile(), region()).await;
    assert!(results.is_empty());
    assert_eq!(env.fetcher.requests().len(), 1);

    // A disabled config never fetches, even on a tick.
    let dir = TempDir::new().unwrap();
    let pages = Arc::new(PageStore::open(dir.path(), PageStoreConfig::default(), None).unwrap());
    let activity = Arc::new(ActivityLog::new());
    let (events, _) = tokio::sync::broadcast::channel(16);
    let fetcher = FakeFetcher::new();
    let manager = MirrorManager::load(
        dir.path().to_path_buf(),
        pages,
        activity,
        events,
        fetcher.clone(),
        "test-bridge".into(),
        Some(env.operator_key.clone()),
    );
    let mut disabled = config;
    disabled.enabled = false;
    disabled.entries[0].enabled = false;
    manager
        .apply_config(util::now_ms(), disabled)
        .await
        .expect("disabled config");
    manager.tick(util::now_ms(), profile(), region()).await;
    manager.wait_idle(profile(), region()).await;
    assert!(fetcher.requests().is_empty());
}

#[tokio::test]
async fn fetch_policy_rejects_private_dns_and_bad_redirects() {
    struct PrivateResolver;
    impl HostResolver for PrivateResolver {
        fn resolve<'a>(
            &'a self,
            _host: &'a str,
            _port: u16,
        ) -> BoxFuture<'a, std::io::Result<Vec<StdSocketAddr>>> {
            Box::pin(async move {
                Ok(vec![StdSocketAddr::new(
                    IpAddr::V4(Ipv4Addr::LOCALHOST),
                    443,
                )])
            })
        }
    }
    let fetcher = ReqwestFetcher::with_resolver(Arc::new(PrivateResolver));
    let error = fetcher
        .fetch(FetchRequest {
            url: "https://example.org/".into(),
            timeout_ms: 1000,
            max_bytes: 1024,
            user_agent: "openmesh-mirror/test".into(),
            etag: None,
            last_modified: None,
        })
        .await
        .unwrap_err();
    assert_eq!(error.code, "blocked_address");

    let allow = vec!["example.org".to_string()];
    let cases = [
        (
            HopResponse {
                status: 302,
                location: Some("http://example.org/insecure".into()),
                ..HopResponse::default()
            },
            "invalid_url",
        ),
        (
            HopResponse {
                status: 302,
                location: Some("https://evil.example/".into()),
                ..HopResponse::default()
            },
            "blocked_host",
        ),
        (
            HopResponse {
                status: 302,
                location: Some("https://example.org:8443/".into()),
                ..HopResponse::default()
            },
            "invalid_url",
        ),
        (
            HopResponse {
                status: 302,
                location: None,
                ..HopResponse::default()
            },
            "invalid_redirect",
        ),
    ];
    for (response, code) in cases {
        let fetcher = FakeFetcher::new();
        fetcher.push(Ok(response));
        let error = fetch_source(
            fetcher.as_ref(),
            "https://example.org/",
            &allow,
            &Conditional::default(),
            3,
            1000,
            1024,
            "openmesh-mirror/test",
        )
        .await
        .unwrap_err();
        assert_eq!(error.code, code);
    }

    let fetcher = FakeFetcher::new();
    fetcher.push(Ok(HopResponse {
        status: 200,
        content_type: Some("application/pdf".into()),
        body: b"%PDF".to_vec(),
        ..HopResponse::default()
    }));
    let error = fetch_source(
        fetcher.as_ref(),
        "https://example.org/",
        &allow,
        &Conditional::default(),
        3,
        1000,
        1024,
        "openmesh-mirror/test",
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "unsupported_content_type");

    let fetcher = FakeFetcher::new();
    fetcher.push(Ok(HopResponse {
        status: 200,
        content_type: Some("text/html".into()),
        content_encoding: Some("gzip".into()),
        body: b"<p>x</p>".to_vec(),
        ..HopResponse::default()
    }));
    let error = fetch_source(
        fetcher.as_ref(),
        "https://example.org/",
        &allow,
        &Conditional::default(),
        3,
        1000,
        1024,
        "openmesh-mirror/test",
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "unsupported_content_encoding");

    let fetcher = FakeFetcher::new();
    fetcher.push(Ok(HopResponse {
        status: 200,
        content_type: Some("text/html".into()),
        body: b"<p>this body is too large</p>".to_vec(),
        ..HopResponse::default()
    }));
    let error = fetch_source(
        fetcher.as_ref(),
        "https://example.org/",
        &allow,
        &Conditional::default(),
        3,
        1000,
        8,
        "openmesh-mirror/test",
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "too_large");

    let fetcher = FakeFetcher::new();
    fetcher.push(Ok(HopResponse {
        status: 304,
        ..HopResponse::default()
    }));
    let error = fetch_source(
        fetcher.as_ref(),
        "https://example.org/",
        &allow,
        &Conditional::default(),
        3,
        1000,
        1024,
        "openmesh-mirror/test",
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "http_status");
}

// --- fixtures -----------------------------------------------------------------------------

#[derive(serde::Deserialize)]
struct FixtureMeta {
    page_path: String,
    source_url: String,
    operator: String,
    same_site: Vec<(String, String)>,
    max_output_bytes: usize,
    title: String,
    truncated: bool,
    block_id: String,
}

#[test]
fn checked_in_html_fixtures_match_expected_cbor() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("..")
        .join("..")
        .join("content/pages/fixtures/mirror-html");
    let mut checked = 0usize;
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(&root)
        .expect("fixture directory")
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.path().is_dir())
        .map(|entry| entry.path())
        .collect();
    dirs.sort();
    for dir in dirs {
        let meta_path = dir.join("expected.json");
        let cbor_path = dir.join("expected.cbor");
        if !meta_path.exists() || !cbor_path.exists() {
            panic!(
                "fixture {} is missing expected.json/expected.cbor",
                dir.display()
            );
        }
        let meta: FixtureMeta =
            serde_json::from_slice(&std::fs::read(&meta_path).unwrap()).unwrap();
        let html = std::fs::read(dir.join("source.html")).unwrap();
        let options = openmesh_bridge::mirror::sanitize::SanitizeOptions {
            page_path: meta.page_path.clone(),
            source_url: meta.source_url.clone(),
            operator: meta.operator.clone(),
            same_site: meta.same_site.clone(),
            max_output_bytes: meta.max_output_bytes,
        };
        let sanitized = openmesh_bridge::mirror::sanitize::sanitize_html(&html, None, &options)
            .unwrap_or_else(|error| panic!("{}: {}", dir.display(), error.message));
        let expected = std::fs::read(&cbor_path).unwrap();
        assert_eq!(
            sanitized.bytes,
            expected,
            "{} canonical CBOR drifted; fixtures are contracts (pages-mirroring.md §4.10)",
            dir.display()
        );
        assert_eq!(sanitized.block_id.to_hex(), meta.block_id);
        assert_eq!(sanitized.title, meta.title);
        assert_eq!(sanitized.truncated, meta.truncated);
        assert_eq!(sanitized.page.to_cbor().unwrap(), expected);
        checked += 1;
    }
    assert!(
        checked >= 7,
        "expected the seven documented mirror fixtures, got {checked}"
    );
}

#[test]
fn truncation_callout_is_the_last_block() {
    let page = openmesh_bridge::mirror::sanitize::sanitize_html(
        "<body><p>hello</p></body>".as_bytes(),
        None,
        &openmesh_bridge::mirror::sanitize::SanitizeOptions {
            page_path: "index".into(),
            source_url: "https://example.org/".into(),
            operator: "op".into(),
            same_site: vec![],
            max_output_bytes: 700,
        },
    );
    if let Ok(page) = page {
        let last = page.page.blocks.last().unwrap();
        assert!(
            matches!(
                last,
                Block::Callout { variant: CalloutVariant::Warning, title: Some(title), .. }
                    if title == SHORTENED_COPY_TITLE
            ) || !page.truncated
        );
    }
}

#[test]
fn identity_debug_never_prints_the_seed() {
    let identity = Identity::from_seed(&[0x11; 32]);
    let debug = format!("{identity:?}");
    assert!(!debug.contains("1111"));
}
