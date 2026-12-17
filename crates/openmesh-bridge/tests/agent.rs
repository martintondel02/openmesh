//! v0.3.0 AI-native surface: help + setup + activity + OpenAPI REST APIs and the scripted MCP
//! stdio server (AI-NATIVE.md §5 acceptance, ux-help-system.md §5).

use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::net::TcpStream;
use tokio::process::{Child, ChildStdin, ChildStdout, Command as ProcessCommand};

use openmesh_bridge::transport::backbone::ConfigOverrides;
use openmesh_bridge::{Bridge, BridgeOptions};
use openmesh_core::Identity;
use openmesh_core::pages::{
    Block, CalloutVariant, ListVariant, ManifestBody, Page, PageEntry, PagePath, SiteKey, block_id,
};
use openmesh_core::pages_catalog::{CatalogDocument, CatalogEntry};

const API_TOKEN: &str = "aabbccddeeff00112233445566778899aabbccddeeff00112233445566778899";

// ---------------------------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------------------------

async fn start_bridge(dir: &Path) -> Bridge {
    let options = BridgeOptions {
        listen: SocketAddr::from(([127, 0, 0, 1], 0)),
        token: Some(API_TOKEN.to_string()),
        token_file: dir.join("bridge-token"),
        db_path: dir.join("openmesh.redb"),
        data_dir: dir.to_path_buf(),
        identity_seed_path: dir.join("identity.key"),
        name: None,
        class: None,
        profile: None,
        region: None,
        sim: true,
        demo: false,
        sim_config: Default::default(),
        mesh_hub: None,
        udp_port: None,
        tcp_listen: None,
        serial_port: None,
        serial_tx_min_gap_ms: None,
        serve_web: None,
        api_only: false,
        backbone_enabled: false,
        backbone_overrides: ConfigOverrides::default(),
        backbone_join: None,
        mirror_fetcher: None,
        mirror_operator_key_path: None,
    };
    Bridge::start(options).await.expect("bridge starts")
}

struct HttpResult {
    status: u16,
    content_type: String,
    body: Vec<u8>,
}

impl HttpResult {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
}

async fn http(
    addr: SocketAddr,
    token: &str,
    method: &str,
    path: &str,
    body: Option<Value>,
    headers: &[(&str, &str)],
) -> HttpResult {
    let mut stream = TcpStream::connect(addr).await.expect("connect API");
    let payload = body.map(|value| value.to_string()).unwrap_or_default();
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n"
    );
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    if !payload.is_empty() {
        request.push_str("Content-Type: application/json\r\n");
        request.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    request.push_str("\r\n");
    request.push_str(&payload);
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut response)
        .await
        .unwrap();
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .unwrap_or(response.len());
    let head = String::from_utf8_lossy(&response[..split]).to_string();
    let body = if split + 4 <= response.len() {
        response[split + 4..].to_vec()
    } else {
        Vec::new()
    };
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let content_type = head
        .lines()
        .find_map(|line| {
            let (key, value) = line.split_once(':')?;
            key.eq_ignore_ascii_case("content-type")
                .then(|| value.trim().to_string())
        })
        .unwrap_or_default();
    HttpResult {
        status,
        content_type,
        body,
    }
}

async fn get(addr: SocketAddr, path: &str) -> Value {
    http(addr, API_TOKEN, "GET", path, None, &[]).await.json()
}

async fn post(addr: SocketAddr, path: &str, body: Value) -> HttpResult {
    http(addr, API_TOKEN, "POST", path, Some(body), &[]).await
}

async fn patch_with_agent(addr: SocketAddr, path: &str, body: Value, agent: &str) -> HttpResult {
    http(
        addr,
        API_TOKEN,
        "PATCH",
        path,
        Some(body),
        &[("X-OpenMesh-Agent", agent)],
    )
    .await
}

// --- OpenWeb page fixtures for the MCP page tools -------------------------------------------

/// Signed site key, canonical manifest envelope and `(block id, bytes)` entries.
type PageBundle = (String, Vec<u8>, Vec<(String, Vec<u8>)>);

/// Build a signed two-page site: a CBOR text page plus a JSON page carrying an image reference.
fn pages_bundle(seed: u8) -> PageBundle {
    let identity = Identity::from_seed(&[seed; 32]);
    let index_page = Page::new(vec![
        Block::Heading {
            level: 1,
            text: "Trail notes".into(),
        },
        Block::Paragraph {
            text: "Hello from the pages tool.".into(),
        },
        Block::List {
            variant: ListVariant::Bullet,
            items: vec!["water".into(), "shelter".into()],
        },
        Block::Quote {
            text: "Leave no trace.".into(),
            attribution: Some("rangers".into()),
        },
        Block::Code {
            text: "elevation = 1200".into(),
            lang: Some("text".into()),
        },
        Block::Table {
            columns: vec!["leg".into(), "km".into()],
            rows: vec![vec!["one".into(), "4".into()]],
        },
        Block::Link {
            text: "Camp rules".into(),
            to: "rules".into(),
        },
        Block::Divider,
        Block::Callout {
            variant: CalloutVariant::Info,
            title: Some("Note".into()),
            text: "Check the weather.".into(),
        },
    ]);
    let index_bytes = index_page.to_cbor().expect("encode test page");
    let gallery_page = Page::new(vec![
        Block::Heading {
            level: 2,
            text: "Gallery".into(),
        },
        Block::Image {
            block: block_id(b"trail-map"),
            alt: "trail map".into(),
            caption: Some("map".into()),
        },
    ]);
    let gallery_bytes = gallery_page.to_json().expect("encode JSON page");
    let index = PagePath::parse("index").expect("index path");
    let gallery = PagePath::parse("gallery").expect("gallery path");
    let site = SiteKey::from_identity(&identity);
    let manifest = ManifestBody::new(
        site,
        2,
        1_767_225_600_000,
        index.clone(),
        vec![
            PageEntry {
                path: index,
                title: "Trail notes".into(),
                block: block_id(&index_bytes),
                size: index_bytes.len() as u32,
            },
            PageEntry {
                path: gallery,
                title: "Gallery".into(),
                block: block_id(&gallery_bytes),
                size: gallery_bytes.len() as u32,
            },
        ],
    );
    let envelope = manifest.sign(&identity).expect("sign manifest").to_bytes();
    let blocks = vec![
        (block_id(&index_bytes).to_hex(), index_bytes),
        (block_id(&gallery_bytes).to_hex(), gallery_bytes),
    ];
    (site.to_hex(), envelope, blocks)
}

fn base64_blocks(blocks: &[(String, Vec<u8>)]) -> Value {
    let map: serde_json::Map<String, Value> = blocks
        .iter()
        .map(|(block, bytes)| (block.clone(), json!(openmesh_bridge::json::b64(bytes))))
        .collect();
    Value::Object(map)
}

async fn publish_site_via_rest(
    addr: SocketAddr,
    manifest: &[u8],
    blocks: &[(String, Vec<u8>)],
) -> Value {
    let response = post(
        addr,
        "/api/pages/publish",
        json!({
            "confirm": true,
            "manifest": openmesh_bridge::json::b64(manifest),
            "blocks": base64_blocks(blocks),
            "public": true,
            "pinned": true,
        }),
    )
    .await;
    assert_eq!(response.status, 200, "publish: {:?}", response.json());
    response.json()
}

// --- MCP child process driver ---------------------------------------------------------------

struct Mcp {
    child: Child,
    stdin: ChildStdin,
    lines: Lines<BufReader<ChildStdout>>,
}

async fn spawn_mcp(
    addr: SocketAddr,
    read_only: bool,
    agent: &str,
    write_limit: Option<usize>,
) -> Mcp {
    let mut command = ProcessCommand::new(env!("CARGO_BIN_EXE_openmesh-bridge"));
    command
        .arg("mcp")
        .env("OPENMESH_API", format!("http://{addr}"))
        .env("OPENMESH_TOKEN", API_TOKEN)
        .env("OPENMESH_AGENT_NAME", agent)
        .env("OPENMESH_MCP_READ_ONLY", if read_only { "1" } else { "0" })
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    if let Some(limit) = write_limit {
        command.env("OPENMESH_MCP_WRITE_LIMIT", limit.to_string());
    }
    let mut child = command.spawn().expect("spawn openmesh-bridge mcp");
    let stdin = child.stdin.take().expect("mcp stdin");
    let stdout = child.stdout.take().expect("mcp stdout");
    Mcp {
        child,
        stdin,
        lines: BufReader::new(stdout).lines(),
    }
}

impl Mcp {
    async fn send(&mut self, request: Value) {
        let line = request.to_string();
        self.stdin.write_all(line.as_bytes()).await.unwrap();
        self.stdin.write_all(b"\n").await.unwrap();
        self.stdin.flush().await.unwrap();
    }

    async fn request(&mut self, request: Value) -> Value {
        self.send(request).await;
        self.read().await
    }

    async fn read(&mut self) -> Value {
        let line = tokio::time::timeout(Duration::from_secs(20), self.lines.next_line())
            .await
            .expect("MCP response timeout")
            .expect("MCP stdout read")
            .expect("MCP process exited unexpectedly");
        serde_json::from_str(&line).expect("MCP response is JSON")
    }

    async fn shutdown(mut self) {
        drop(self.stdin);
        let _ = tokio::time::timeout(Duration::from_secs(5), self.child.wait()).await;
        let _ = self.child.kill().await;
    }
}

// ---------------------------------------------------------------------------------------------
// REST: help / openapi / activity / setup
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn help_api_lists_embedded_topics_and_serves_markdown() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;

    let index = get(addr, "/api/help").await;
    let topics = index["topics"].as_array().expect("topics array");
    assert!(
        topics.len() >= 10,
        "embedded content/help index: {topics:?}"
    );
    let slugs: Vec<&str> = topics
        .iter()
        .filter_map(|topic| topic["slug"].as_str())
        .collect();
    assert!(slugs.contains(&"getting-started"));
    assert!(slugs.contains(&"agents"));
    assert!(topics.iter().all(|topic| topic["title"].is_string()));
    assert!(topics.iter().all(|topic| topic["audience"].is_string()));
    assert!(topics.iter().all(|topic| topic["minutes"].is_number()));
    assert!(topics.iter().all(|topic| topic["related"].is_array()));

    let topic = http(
        addr,
        API_TOKEN,
        "GET",
        "/api/help/getting-started",
        None,
        &[],
    )
    .await;
    assert_eq!(topic.status, 200);
    assert!(topic.content_type.contains("application/json"));
    let topic = topic.json();
    assert_eq!(topic["slug"], "getting-started");
    assert!(topic["title"].as_str().unwrap_or("").len() > 3);
    assert_eq!(topic["audience"], "beginner");
    let markdown = topic["markdown"].as_str().expect("markdown");
    assert!(markdown.starts_with("# "), "raw markdown: {markdown:?}");

    let missing = http(addr, API_TOKEN, "GET", "/api/help/no-such-topic", None, &[]).await;
    assert_eq!(missing.status, 404);
    let body = missing.json();
    assert_eq!(body["error"], "not_found");
    assert!(body["code"].is_string());
    assert!(body["help_topic"].is_string());
    assert!(body["hint"].as_str().unwrap_or("").contains("/api/help"));

    bridge.shutdown().await;
}

#[tokio::test]
async fn openapi_is_served_and_activity_attributes_writes() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;

    let openapi = http(addr, API_TOKEN, "GET", "/api/openapi.json", None, &[]).await;
    assert_eq!(openapi.status, 200);
    assert!(openapi.content_type.contains("application/json"));
    let document = openapi.json();
    assert_eq!(document["openapi"], "3.1.0");
    assert_eq!(document["info"]["title"], "OpenMesh Bridge API");
    for path in [
        "/api/health",
        "/api/status",
        "/api/help",
        "/api/help/{slug}",
        "/api/setup/state",
        "/api/setup/quick",
        "/api/activity",
        "/api/openapi.json",
    ] {
        assert!(
            document["paths"].get(path).is_some(),
            "openapi must document {path}"
        );
    }
    assert!(document["components"]["securitySchemes"]["bearerAuth"].is_object());

    // Read calls are not logged.
    let _ = get(addr, "/api/status").await;
    assert_eq!(
        get(addr, "/api/activity").await["entries"]
            .as_array()
            .unwrap()
            .len(),
        0
    );

    // Agent-attributed mutation.
    let patched = patch_with_agent(
        addr,
        "/api/config",
        json!({ "node": { "name": "Agent Node" } }),
        "claude-test",
    )
    .await;
    assert_eq!(patched.status, 200, "patch: {:?}", patched.json());
    assert_eq!(patched.json()["node"]["name"], "Agent Node");
    let activity = get(addr, "/api/activity?limit=10").await;
    let entries = activity["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 1, "one write logged: {activity}");
    assert_eq!(entries[0]["source"], "agent:claude-test");
    assert_eq!(entries[0]["method"], "PATCH");
    assert_eq!(entries[0]["path"], "/api/config");
    assert_eq!(entries[0]["summary"], "update config");
    assert_eq!(entries[0]["ok"], true);
    assert!(entries[0]["error"].is_null());
    assert_eq!(activity["agent_connected"], true);
    assert!(entries[0]["id"].as_u64().unwrap() > 0);
    assert!(entries[0]["at_ms"].as_u64().unwrap() > 0);
    // Never bodies or secrets.
    let raw = activity.to_string();
    assert!(!raw.contains("Agent Node"), "no request bodies in activity");

    // Client attribution and failure tracking.
    let announce = http(
        addr,
        API_TOKEN,
        "POST",
        "/api/announce",
        Some(json!({})),
        &[("X-OpenMesh-Client", "web")],
    )
    .await;
    assert_eq!(announce.status, 200);
    let bad = patch_with_agent(
        addr,
        "/api/config",
        json!({ "node": { "name": "" } }),
        "agent-2",
    )
    .await;
    assert_eq!(bad.status, 400);
    let activity = get(addr, "/api/activity?limit=10").await;
    let entries = activity["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3);
    assert_eq!(entries[0]["source"], "agent:agent-2");
    assert_eq!(entries[0]["ok"], false);
    assert!(
        entries[0]["error"]
            .as_str()
            .unwrap_or("")
            .contains("must not be empty")
    );
    assert_eq!(entries[1]["source"], "web");
    assert_eq!(entries[1]["path"], "/api/announce");

    // setup/state now reports an agent connection.
    let state = get(addr, "/api/setup/state").await;
    assert_eq!(state["checks"]["agent"]["ok"], true);

    bridge.shutdown().await;
}

#[tokio::test]
async fn setup_state_recommend_and_idempotent_quick_setup() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;

    let state = get(addr, "/api/setup/state").await;
    assert_eq!(state["first_run"], true);
    assert_eq!(state["setup_completed"], false);
    for check in [
        "identity",
        "radio",
        "api_token",
        "channel",
        "backbone",
        "agent",
    ] {
        assert!(
            state["checks"].get(check).is_some(),
            "missing check {check}"
        );
        assert!(state["checks"][check]["ok"].is_boolean());
    }
    assert_eq!(state["checks"]["identity"]["ok"], true);
    assert_eq!(state["checks"]["api_token"]["ok"], true);
    assert!(state["recommended"]["region"].is_string());
    assert!(state["recommended"]["profile"].is_string());
    assert!(state["recommended"]["role"].is_string());
    assert!(state["counts"]["channels"].is_number());

    let recommend = get(addr, "/api/setup/recommend?country=NO&role=repeater").await;
    assert_eq!(recommend["region"], "EU868");
    assert_eq!(recommend["profile"], "LONG_FAST");
    assert_eq!(recommend["store_forward"], true);
    assert_eq!(recommend["role"], "repeater");
    assert_eq!(recommend["duty_cycle_pct"], 10);
    let unknown = get(addr, "/api/setup/recommend?country=ZZ&role=client").await;
    assert_eq!(unknown["region"], "EU868");
    assert!(
        unknown["warning"]
            .as_str()
            .unwrap_or("")
            .contains("Unknown country")
    );

    let quick = post(
        addr,
        "/api/setup/quick",
        json!({
            "role": "client",
            "country": "NO",
            "node_name": "Beginner Node",
            "privacy": "private",
            "create_channel": true,
        }),
    )
    .await;
    assert_eq!(quick.status, 200, "quick: {:?}", quick.json());
    let quick = quick.json();
    assert_eq!(quick["applied"]["node_name"], "Beginner Node");
    assert_eq!(quick["applied"]["store_forward"], false);
    assert_eq!(quick["applied"]["position_sharing"], false);
    assert_eq!(quick["applied"]["channel_created"], true);
    assert_eq!(quick["applied"]["announced"], true);
    assert_eq!(quick["setup_completed"], true);
    let channel = &quick["channel"];
    assert_eq!(channel["name"], "general");
    assert_eq!(channel["channel_id"].as_str().unwrap().len(), 16);
    let invite = channel["invite_url"].as_str().expect("invite url");
    assert!(invite.starts_with("openmesh://channel?"), "{invite}");
    assert!(invite.contains("psk="));
    let psk_once = channel["psk_once"].as_str().expect("one-time psk");
    assert!(psk_once.len() >= 40);
    let checklist = quick["checklist"].as_array().unwrap();
    assert!(checklist.len() >= 5);
    assert!(
        checklist
            .iter()
            .any(|item| item["id"] == "channel" && item["ok"] == true)
    );
    let next_steps = quick["next_steps"].as_array().unwrap();
    assert_eq!(next_steps.len(), 4);
    assert!(next_steps.iter().all(|step| step["help_topic"].is_string()));

    // Channel list never exposes the PSK. It contains the built-in Public Mesh channel plus the
    // channel created by quick setup.
    let channels = get(addr, "/api/channels").await;
    let channel_id = channel["channel_id"].as_str().unwrap();
    let listed = channels["channels"].as_array().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(
        listed
            .iter()
            .filter(|c| c["channel_id"] == channel_id)
            .count(),
        1
    );
    assert!(
        listed
            .iter()
            .any(|c| c["name"] == "Public Mesh" && c["public"] == true)
    );
    assert!(listed.iter().all(|c| c["psk_set"] == true));
    assert!(!channels.to_string().contains(psk_once));
    assert!(listed.iter().all(|c| c.get("psk").is_none()));

    // State resumes as completed.
    let state = get(addr, "/api/setup/state").await;
    assert_eq!(state["first_run"], false);
    assert_eq!(state["setup_completed"], true);
    assert_eq!(state["checks"]["channel"]["ok"], true);
    assert_eq!(
        state["counts"]["channels"], 2,
        "Public Mesh + created channel"
    );

    // Idempotent: nothing changes, no duplicate channel, PSK not re-revealed.
    let again = post(
        addr,
        "/api/setup/quick",
        json!({
            "role": "client",
            "country": "NO",
            "node_name": "Beginner Node",
            "privacy": "private",
            "create_channel": true,
        }),
    )
    .await;
    assert_eq!(again.status, 200, "second quick: {:?}", again.json());
    let again = again.json();
    assert!(
        again["applied"].get("channel_created").is_none(),
        "second run must not create a channel: {again}"
    );
    assert_eq!(again["channel"]["psk_once"], Value::Null);
    assert!(
        again["channel"]["invite_url"]
            .as_str()
            .unwrap()
            .contains("psk=")
    );
    assert_eq!(
        get(addr, "/api/channels").await["channels"]
            .as_array()
            .unwrap()
            .len(),
        2,
        "Public Mesh + the quick-setup channel"
    );

    // Bad input is a 400 with code/help_topic.
    let bad = post(
        addr,
        "/api/setup/quick",
        json!({ "role": "wizard", "country": "NO" }),
    )
    .await;
    assert_eq!(bad.status, 400);
    assert_eq!(bad.json()["code"], "bad_request");
    let bad = post(addr, "/api/setup/quick", json!({ "role": "client" })).await;
    assert_eq!(bad.status, 400);
    assert!(bad.json()["message"].as_str().unwrap().contains("country"));

    bridge.shutdown().await;
}

#[tokio::test]
async fn rest_write_endpoints_used_by_mcp_work() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;

    // Channel create returns the invite + PSK exactly once.
    let created = post(addr, "/api/channels", json!({ "name": "family" })).await;
    assert_eq!(created.status, 200);
    let created = created.json();
    assert_eq!(created["shown_once"], true);
    assert!(created["psk_once"].as_str().unwrap().len() >= 40);
    assert!(
        created["invite_url"]
            .as_str()
            .unwrap()
            .starts_with("openmesh://channel?")
    );
    let channel_id = created["channel_id"].as_str().unwrap().to_string();

    // Channel message queues and appears in history.
    let sent = post(
        addr,
        &format!("/api/channels/{channel_id}/messages"),
        json!({ "text": "hello channel" }),
    )
    .await;
    assert_eq!(sent.status, 200, "send channel: {:?}", sent.json());
    assert!(sent.json()["msg_id"].as_u64().unwrap() > 0);
    let history = get(addr, &format!("/api/messages/channel/{channel_id}")).await;
    assert!(
        history["messages"]
            .as_array()
            .unwrap()
            .iter()
            .any(|message| message["text"] == "hello channel")
    );

    // Config patch, mark-read and retry validation paths.
    let patched = http(
        addr,
        API_TOKEN,
        "PATCH",
        "/api/config",
        Some(json!({ "features": { "auto_announce": false } })),
        &[],
    )
    .await;
    assert_eq!(patched.status, 200);
    assert_eq!(patched.json()["features"]["auto_announce"], false);
    let missing = post(addr, "/api/messages/999999/read", json!({})).await;
    assert_eq!(missing.status, 200);
    let bad = post(addr, "/api/messages/not-a-number/read", json!({})).await;
    assert_eq!(bad.status, 400);

    // Join by invite URL works and is idempotent.
    let joined = post(
        addr,
        "/api/channels/join",
        json!({ "url": created["invite_url"] }),
    )
    .await;
    assert_eq!(joined.status, 200, "join: {:?}", joined.json());
    assert_eq!(
        joined.json()["channels"].as_array().unwrap().len(),
        2,
        "Public Mesh + the invited channel"
    );

    // Unauthenticated writes are rejected and not logged.
    let unauth = http(
        addr,
        "wrong-token",
        "POST",
        "/api/announce",
        Some(json!({})),
        &[],
    )
    .await;
    assert_eq!(unauth.status, 401);
    let activity = get(addr, "/api/activity?limit=100").await;
    assert!(
        activity["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["source"] != "user" || entry["path"] != "/api/announce"),
        "unauthorised write must not be logged: {activity}"
    );

    bridge.shutdown().await;
}

// ---------------------------------------------------------------------------------------------
// MCP protocol
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn mcp_initialize_tools_resources_prompts_and_confirm_flow() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;
    let mut mcp = spawn_mcp(addr, false, "test-mcp", None).await;

    // initialize echoes the client protocol version and advertises the capabilities.
    let init = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2025-03-26", "capabilities": {}, "clientInfo": { "name": "test" } }
        }))
        .await;
    assert_eq!(init["jsonrpc"], "2.0");
    assert_eq!(init["id"], 1);
    let result = &init["result"];
    assert_eq!(result["protocolVersion"], "2025-03-26");
    assert_eq!(result["serverInfo"]["name"], "openmesh");
    assert_eq!(result["serverInfo"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(result["capabilities"]["tools"].is_object());
    assert!(result["capabilities"]["resources"].is_object());
    assert!(result["capabilities"]["prompts"].is_object());
    assert!(result["instructions"].as_str().unwrap().contains("confirm"));

    // Notifications are silent; the next response must still be the ping.
    mcp.send(json!({ "jsonrpc": "2.0", "method": "notifications/initialized" }))
        .await;
    let pong = mcp
        .request(json!({ "jsonrpc": "2.0", "id": 2, "method": "ping" }))
        .await;
    assert_eq!(pong["id"], 2);
    assert!(pong["result"].is_object());

    // Full tool catalog.
    let tools = mcp
        .request(json!({ "jsonrpc": "2.0", "id": 3, "method": "tools/list", "params": {} }))
        .await;
    let tools = tools["result"]["tools"].as_array().expect("tools").clone();
    assert_eq!(tools.len(), 33, "full MCP tool catalog");
    let names: Vec<&str> = tools
        .iter()
        .filter_map(|tool| tool["name"].as_str())
        .collect();
    for expected in [
        "openmesh_health",
        "openmesh_status",
        "openmesh_nodes",
        "openmesh_setup_state",
        "openmesh_activity",
        "openmesh_help",
        "openmesh_pages_get",
        "openmesh_pages_catalog",
        "openmesh_pages_cache",
        "openmesh_pages_mirror",
        "openmesh_pages_mirror_refresh",
        "openmesh_pages_publish",
        "openmesh_send_message",
        "openmesh_rotate_backbone_token",
        "openmesh_kick_backbone_peer",
    ] {
        assert!(names.contains(&expected), "missing tool {expected}");
    }
    let rotate = tools
        .iter()
        .find(|tool| tool["name"] == "openmesh_rotate_backbone_token")
        .unwrap();
    assert_eq!(rotate["annotations"]["destructiveHint"], true);
    assert_eq!(rotate["inputSchema"]["required"], json!(["confirm"]));

    // Read tool: human text + structuredContent.
    let health = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": { "name": "openmesh_health", "arguments": {} }
        }))
        .await;
    let result = &health["result"];
    assert_ne!(result["isError"], true, "health failed: {result}");
    assert!(
        result["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains(&format!("Bridge v{}", env!("CARGO_PKG_VERSION")))
    );
    assert_eq!(
        result["structuredContent"]["health"]["version"],
        env!("CARGO_PKG_VERSION")
    );

    let state = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": { "name": "openmesh_setup_state", "arguments": {} }
        }))
        .await;
    assert_eq!(state["result"]["structuredContent"]["first_run"], true);

    // Destructive tool without confirm: isError + code + help_topic.
    let refused = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": { "name": "openmesh_rotate_backbone_token", "arguments": {} }
        }))
        .await;
    assert_eq!(refused["result"]["isError"], true);
    assert_eq!(
        refused["result"]["structuredContent"]["error"]["code"],
        "confirm_required"
    );
    assert_eq!(
        refused["result"]["structuredContent"]["error"]["help_topic"],
        "agents"
    );

    // Write tool attributed as an agent in the activity log.
    let announce = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": { "name": "openmesh_announce", "arguments": {} }
        }))
        .await;
    assert_ne!(announce["result"]["isError"], true);
    let activity = get(addr, "/api/activity?limit=10").await;
    assert_eq!(activity["entries"][0]["source"], "agent:test-mcp");
    assert_eq!(activity["entries"][0]["path"], "/api/announce");

    // HTTP error -> isError with code + help_topic (never a JSON-RPC transport error).
    let missing = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 8, "method": "tools/call",
            "params": { "name": "openmesh_node", "arguments": { "node_id": "00112233445566ff" } }
        }))
        .await;
    assert_ne!(missing["result"]["isError"], false);
    assert!(missing["result"]["structuredContent"]["error"]["code"].is_string());

    // Resources.
    let resources = mcp
        .request(json!({ "jsonrpc": "2.0", "id": 9, "method": "resources/list" }))
        .await;
    let uris: Vec<&str> = resources["result"]["resources"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|resource| resource["uri"].as_str())
        .collect();
    assert!(uris.contains(&"openmesh://help/index"));
    assert!(uris.contains(&"openmesh://status"));
    assert!(uris.contains(&"openmesh://nodes"));
    assert!(uris.iter().any(|uri| uri.starts_with("openmesh://help/")));
    let read = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 10, "method": "resources/read",
            "params": { "uri": "openmesh://help/getting-started" }
        }))
        .await;
    assert_eq!(read["result"]["contents"][0]["mimeType"], "text/markdown");
    assert!(
        read["result"]["contents"][0]["text"]
            .as_str()
            .unwrap()
            .starts_with("# ")
    );
    let unknown_resource = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 11, "method": "resources/read",
            "params": { "uri": "openmesh://nope" }
        }))
        .await;
    assert_eq!(unknown_resource["error"]["code"], -32602);

    // Prompts.
    let prompts = mcp
        .request(json!({ "jsonrpc": "2.0", "id": 12, "method": "prompts/list" }))
        .await;
    let prompt_names: Vec<&str> = prompts["result"]["prompts"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|prompt| prompt["name"].as_str())
        .collect();
    assert_eq!(
        prompt_names,
        vec![
            "manage_my_mesh",
            "set_up_my_node",
            "troubleshoot_mesh",
            "set_up_backbone",
            "invite_someone"
        ]
    );
    let prompt = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 13, "method": "prompts/get",
            "params": { "name": "manage_my_mesh", "arguments": {} }
        }))
        .await;
    let text = prompt["result"]["messages"][0]["content"]["text"]
        .as_str()
        .expect("prompt text");
    assert!(text.contains("Safety rules"));
    assert!(text.contains("openmesh_help"));
    let unknown_prompt = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 14, "method": "prompts/get",
            "params": { "name": "nope", "arguments": {} }
        }))
        .await;
    assert_eq!(unknown_prompt["error"]["code"], -32602);

    // Unknown method -> -32601 per the MCP contract.
    let unknown = mcp
        .request(json!({ "jsonrpc": "2.0", "id": 15, "method": "nope/nothing" }))
        .await;
    assert_eq!(unknown["error"]["code"], -32601);

    // Confirm-required flow with real rotation: backend token is shown once via structuredContent
    // while the read-only setup tool redacts connection strings.
    let configured = post(
        addr,
        "/api/backbone/config",
        json!({ "enabled": true, "bind": "127.0.0.1", "port": 0, "auth": "token" }),
    )
    .await;
    assert_eq!(
        configured.status,
        200,
        "backbone enable: {:?}",
        configured.json()
    );
    let rotated = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 16, "method": "tools/call",
            "params": { "name": "openmesh_rotate_backbone_token", "arguments": { "confirm": true } }
        }))
        .await;
    assert_ne!(rotated["result"]["isError"], true, "rotate: {rotated}");
    let token = rotated["result"]["structuredContent"]["token"]
        .as_str()
        .expect("one-time rotated token");
    assert!(token.len() >= 40);
    let setup = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 17, "method": "tools/call",
            "params": { "name": "openmesh_backbone_setup", "arguments": {} }
        }))
        .await;
    let setup_text = setup["result"]["content"][0]["text"].as_str().unwrap();
    assert!(setup_text.contains("redacted"));
    let connection = setup["result"]["structuredContent"]["connection_string"]
        .as_str()
        .unwrap();
    assert!(
        !connection.contains(token),
        "MCP must not leak the OBB token"
    );
    assert!(connection.contains("redacted"));
    // The setup steps embed the same connection string, so scan the entire tool response.
    let serialized_setup = serde_json::to_string(&setup["result"]).unwrap();
    assert!(
        !serialized_setup.contains(token),
        "MCP setup output must not leak the OBB token anywhere: {serialized_setup}"
    );

    mcp.shutdown().await;
    bridge.shutdown().await;
}

#[tokio::test]
async fn mcp_read_only_hides_and_refuses_writes() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;
    let mut mcp = spawn_mcp(addr, true, "read-only-agent", None).await;

    let init = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }))
        .await;
    assert_eq!(init["result"]["serverInfo"]["name"], "openmesh");

    let tools = mcp
        .request(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
        .await;
    let tools = tools["result"]["tools"].as_array().unwrap();
    assert_eq!(tools.len(), 17, "read-only MCP tool catalog");
    assert!(
        tools
            .iter()
            .all(|tool| tool["annotations"]["readOnlyHint"] == true)
    );
    assert!(!tools.iter().any(|tool| tool["name"] == "openmesh_announce"
        || tool["name"] == "openmesh_send_message"
        || tool["name"] == "openmesh_pages_publish"));
    for expected in [
        "openmesh_pages_get",
        "openmesh_pages_catalog",
        "openmesh_pages_cache",
        "openmesh_pages_mirror",
    ] {
        assert!(
            tools.iter().any(|tool| tool["name"] == expected),
            "read-only mode must keep {expected}"
        );
    }

    // Defense in depth: calling a hidden write anyway is refused.
    let refused = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "openmesh_announce", "arguments": {} }
        }))
        .await;
    assert_eq!(refused["result"]["isError"], true);
    assert_eq!(
        refused["result"]["structuredContent"]["error"]["code"],
        "read_only"
    );
    // No mutation reached the bridge.
    assert!(
        get(addr, "/api/activity").await["entries"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    // Reads still work in read-only mode.
    let nodes = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": { "name": "openmesh_nodes", "arguments": {} }
        }))
        .await;
    assert_ne!(nodes["result"]["isError"], true);

    // The OpenWeb read tools are available and usable with writes disabled.
    let (site, manifest, blocks) = pages_bundle(0x5c);
    publish_site_via_rest(addr, &manifest, &blocks).await;
    let pages_get = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": { "name": "openmesh_pages_get", "arguments": { "site": site } }
        }))
        .await;
    assert_ne!(
        pages_get["result"]["isError"], true,
        "pages_get: {}",
        pages_get["result"]
    );
    assert!(
        pages_get["result"]["structuredContent"]["page"]["outline"]
            .as_str()
            .unwrap()
            .contains("# Trail notes")
    );
    let pages_cache = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": { "name": "openmesh_pages_cache", "arguments": {} }
        }))
        .await;
    assert_ne!(pages_cache["result"]["isError"], true);
    assert_eq!(pages_cache["result"]["structuredContent"]["sites"], 1);

    // The hidden publish tool is refused before it reaches the bridge and is not audited.
    let audit_before = get(addr, "/api/activity?limit=10").await["entries"]
        .as_array()
        .unwrap()
        .len();
    let refused_publish = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 7, "method": "tools/call",
            "params": {
                "name": "openmesh_pages_publish",
                "arguments": {
                    "confirm": true,
                    "manifest": openmesh_bridge::json::b64(&manifest),
                    "blocks": base64_blocks(&blocks),
                }
            }
        }))
        .await;
    assert_eq!(refused_publish["result"]["isError"], true);
    assert_eq!(
        refused_publish["result"]["structuredContent"]["error"]["code"],
        "read_only"
    );
    assert_eq!(
        get(addr, "/api/activity?limit=10").await["entries"]
            .as_array()
            .unwrap()
            .len(),
        audit_before,
        "a read-only refusal must not be logged as a bridge write"
    );

    mcp.shutdown().await;
    bridge.shutdown().await;
}

#[tokio::test]
async fn mcp_pages_get_reads_site_metadata_and_renders_the_page_outline() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;
    let (site, manifest, blocks) = pages_bundle(0x5a);
    publish_site_via_rest(addr, &manifest, &blocks).await;

    let mut mcp = spawn_mcp(addr, false, "pages-reader", None).await;
    let _ = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }))
        .await;

    let tools = mcp
        .request(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
        .await;
    let tools = tools["result"]["tools"].as_array().unwrap();
    let get_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openmesh_pages_get")
        .expect("pages_get in the catalog");
    assert_eq!(get_tool["annotations"]["readOnlyHint"], true);
    assert_eq!(get_tool["inputSchema"]["required"], json!(["site"]));
    assert!(get_tool["inputSchema"]["properties"]["path"].is_object());
    let publish_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openmesh_pages_publish")
        .expect("pages_publish in the catalog");
    assert_eq!(publish_tool["annotations"]["destructiveHint"], true);
    assert_eq!(
        publish_tool["inputSchema"]["required"],
        json!(["manifest", "confirm"])
    );
    assert!(
        tools
            .iter()
            .any(|tool| tool["name"] == "openmesh_pages_cache")
    );

    let get = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "openmesh_pages_get", "arguments": { "site": site } }
        }))
        .await;
    assert_ne!(
        get["result"]["isError"], true,
        "pages_get: {}",
        get["result"]
    );
    let result = &get["result"]["structuredContent"];
    assert_eq!(result["site"]["site"], site);
    assert_eq!(result["site"]["version"], 2);
    assert_eq!(result["site"]["index"], "index");
    assert_eq!(result["site"]["pages"].as_array().unwrap().len(), 2);
    assert_eq!(result["site"]["pages"][0]["title"], "Trail notes");
    assert!(result["site"]["pages"][0]["diagnostics"].is_object());
    assert_eq!(result["page"]["path"], "index");
    assert_eq!(result["page"]["title"], "Trail notes");
    assert_eq!(result["page"]["mime"], "application/openmesh-page+cbor");
    assert_eq!(result["page"]["unsupported_blocks"], 0);
    assert_eq!(result["page"]["blocked_links"], 0);

    let outline = result["page"]["outline"].as_str().unwrap();
    for expected in [
        "# Trail notes",
        "Hello from the pages tool.",
        "- water",
        "> Leave no trace.",
        "> — rangers",
        "```text\nelevation = 1200\n```",
    ] {
        assert!(
            outline.contains(expected),
            "missing {expected:?}: {outline}"
        );
    }
    assert!(outline.contains("leg | km"));
    assert!(outline.contains("Camp rules -> rules"));
    assert!(outline.contains("---"));
    assert!(outline.contains("[INFO] Note"));
    assert!(!outline.contains('<'), "outline must stay plain text");
    let text = get["result"]["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("OpenWeb site"));
    assert!(text.contains("# Trail notes"));

    // An explicit path is validated and forwarded; the JSON page renders its image reference.
    let explicit = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {
                "name": "openmesh_pages_get",
                "arguments": { "site": site, "path": "gallery" }
            }
        }))
        .await;
    assert_ne!(
        explicit["result"]["isError"], true,
        "gallery page: {}",
        explicit["result"]
    );
    let gallery = &explicit["result"]["structuredContent"];
    assert_eq!(gallery["page"]["path"], "gallery");
    assert_eq!(gallery["page"]["title"], "Gallery");
    assert_eq!(gallery["page"]["mime"], "application/openmesh-page+json");
    let gallery_outline = gallery["page"]["outline"].as_str().unwrap();
    assert!(gallery_outline.contains("## Gallery"));
    assert!(gallery_outline.contains("[image: trail map]"));
    assert!(gallery_outline.contains("map"));

    // Unknown site is a tool error, not a transport error.
    let unknown = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": {
                "name": "openmesh_pages_get",
                "arguments": { "site": "00".repeat(32) }
            }
        }))
        .await;
    assert_eq!(unknown["result"]["isError"], true);
    assert_eq!(
        unknown["result"]["structuredContent"]["error"]["code"],
        "not_found"
    );

    // Cache report shape (metadata only).
    let cache = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 6, "method": "tools/call",
            "params": { "name": "openmesh_pages_cache", "arguments": {} }
        }))
        .await;
    assert_ne!(cache["result"]["isError"], true);
    let report = &cache["result"]["structuredContent"];
    for key in [
        "bytes",
        "manifest_bytes",
        "sites",
        "blocks",
        "max_bytes",
        "per_site_bytes",
        "max_sites",
        "cache_private",
        "evictions",
        "evicted_bytes",
        "recent_evictions",
        "session_private",
    ] {
        assert!(report.get(key).is_some(), "cache report missing {key}");
    }
    assert_eq!(report["sites"], 1);
    assert_eq!(report["session_private"]["sites"], 0);
    assert!(
        cache["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Page cache")
    );

    mcp.shutdown().await;
    bridge.shutdown().await;
}

#[tokio::test]
async fn mcp_pages_catalog_marks_hints_unverified_and_never_treats_them_as_authority() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;
    let now = openmesh_core::util::now_ms();
    let first = SiteKey::from_bytes([0x41; 32]);
    let second = SiteKey::from_bytes([0x42; 32]);
    let document = CatalogDocument::new(vec![
        CatalogEntry {
            site: first,
            version: 3,
            title: "Trail hint".into(),
            pages: 2,
            bytes: 512,
            updated_ms: now,
            expires_ms: None,
            channel: None,
            description: Some("unsigned".into()),
        },
        CatalogEntry {
            site: second,
            version: 1,
            title: "Field notes".into(),
            pages: 1,
            bytes: 256,
            updated_ms: now,
            expires_ms: None,
            channel: None,
            description: None,
        },
    ])
    .expect("catalog");
    let bytes = document.canonical_bytes().expect("catalog bytes");
    let announced = post(
        addr,
        "/api/pages/catalog/announce",
        json!({ "confirm": true, "catalog": openmesh_bridge::json::b64(&bytes) }),
    )
    .await;
    assert_eq!(announced.status, 202, "announce: {:?}", announced.json());

    // Read-only mode keeps the catalog tool and exposes all read-only tools.
    let mut mcp = spawn_mcp(addr, true, "catalog-reader", None).await;
    let _ = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }))
        .await;
    let tools = mcp
        .request(json!({ "jsonrpc": "2.0", "id": 2, "method": "tools/list" }))
        .await;
    let tools = tools["result"]["tools"].as_array().expect("tools");
    assert_eq!(tools.len(), 17, "read-only MCP tool catalog");
    let catalog_tool = tools
        .iter()
        .find(|tool| tool["name"] == "openmesh_pages_catalog")
        .expect("catalog tool in read-only mode");
    assert_eq!(catalog_tool["annotations"]["readOnlyHint"], true);
    assert_eq!(catalog_tool["inputSchema"]["required"], json!([]));
    assert!(catalog_tool["inputSchema"]["properties"]["fresh"].is_object());
    assert_eq!(
        catalog_tool["inputSchema"]["properties"]["limit"]["minimum"],
        1
    );
    assert_eq!(
        catalog_tool["inputSchema"]["properties"]["limit"]["maximum"],
        200
    );

    let call = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": {
                "name": "openmesh_pages_catalog",
                "arguments": { "fresh": true, "limit": 1 }
            }
        }))
        .await;
    let result = &call["result"];
    assert_ne!(result["isError"], true, "catalog: {result}");
    let structured = &result["structuredContent"];
    assert_eq!(structured["verified"], false);
    assert_eq!(structured["unverified_hint"], true);
    assert_eq!(structured["authority"], "none");
    assert_eq!(structured["fresh_only"], true);
    assert_eq!(structured["limit"], 1);
    let entries = structured["entries"].as_array().expect("entries");
    assert_eq!(entries.len(), 1, "limit is forwarded to the bridge");
    let entry = &entries[0];
    assert_eq!(entry["site_key"], first.to_hex());
    assert_eq!(entry["verified"], false);
    assert_eq!(entry["unverified_hint"], true);
    assert_eq!(entry["title"], "Trail hint");
    assert_eq!(entry["version"], 3);
    let text = result["content"][0]["text"].as_str().expect("text");
    assert!(text.contains("unverified hint"), "{text}");
    assert!(text.contains("not authority"), "{text}");
    assert!(text.contains(&first.to_hex()), "{text}");
    assert!(text.contains("Trail hint"), "{text}");

    let both = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {
                "name": "openmesh_pages_catalog",
                "arguments": { "fresh": false, "limit": 2 }
            }
        }))
        .await;
    assert_ne!(
        both["result"]["isError"], true,
        "catalog: {}",
        both["result"]
    );
    assert_eq!(
        both["result"]["structuredContent"]["entries"]
            .as_array()
            .map(Vec::len),
        Some(2)
    );
    assert!(
        both["result"]["structuredContent"]["entries"]
            .as_array()
            .unwrap()
            .iter()
            .all(|entry| entry["verified"] == false && entry["unverified_hint"] == true)
    );

    for (index, arguments) in [
        json!({ "limit": 0 }),
        json!({ "limit": 201 }),
        json!({ "limit": "5" }),
        json!({ "fresh": "yes" }),
    ]
    .into_iter()
    .enumerate()
    {
        let rejected = mcp
            .request(json!({
                "jsonrpc": "2.0", "id": 5 + index, "method": "tools/call",
                "params": { "name": "openmesh_pages_catalog", "arguments": arguments }
            }))
            .await;
        assert_eq!(rejected["result"]["isError"], true, "{arguments}");
        assert_eq!(
            rejected["result"]["structuredContent"]["error"]["code"], "bad_request",
            "{arguments}"
        );
        assert_eq!(
            rejected["result"]["structuredContent"]["error"]["help_topic"],
            "pages"
        );
    }

    mcp.shutdown().await;
    bridge.shutdown().await;
}

#[tokio::test]
async fn mcp_pages_catalog_reports_unknown_tool_and_unreachable_bridge_errors() {
    // Reserve an ephemeral port and drop the listener so the MCP child has no bridge to reach.
    let unused = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = unused.local_addr().unwrap();
    drop(unused);
    let mut mcp = spawn_mcp(addr, false, "catalog-unreachable", None).await;
    let _ = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }))
        .await;

    let unknown = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "openmesh_pages_catalog_nope", "arguments": {} }
        }))
        .await;
    assert_eq!(unknown["error"]["code"], -32602);
    assert!(
        unknown["error"]["message"]
            .as_str()
            .unwrap()
            .contains("unknown tool")
    );

    let unreachable = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "openmesh_pages_catalog", "arguments": {} }
        }))
        .await;
    assert_eq!(unreachable["result"]["isError"], true);
    let error = &unreachable["result"]["structuredContent"]["error"];
    assert_eq!(error["code"], "unreachable");
    assert_eq!(error["help_topic"], "troubleshooting");
    assert!(
        error["message"]
            .as_str()
            .unwrap()
            .contains("cannot reach the bridge API"),
        "{error}"
    );
    mcp.shutdown().await;
}

#[tokio::test]
async fn mcp_pages_publish_requires_confirm_and_forwards_to_the_bridge() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;
    let mut mcp = spawn_mcp(addr, false, "pages-publisher", None).await;
    let _ = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }))
        .await;

    let (site, manifest, blocks) = pages_bundle(0x5b);
    let request = |id: u64, confirm: bool| {
        json!({
            "jsonrpc": "2.0", "id": id, "method": "tools/call",
            "params": {
                "name": "openmesh_pages_publish",
                "arguments": {
                    "confirm": confirm,
                    "manifest": openmesh_bridge::json::b64(&manifest),
                    "blocks": base64_blocks(&blocks),
                    "public": true,
                    "pinned": true,
                }
            }
        })
    };

    // Without confirm: refused, nothing stored.
    let refused = mcp.request(request(2, false)).await;
    assert_eq!(refused["result"]["isError"], true);
    assert_eq!(
        refused["result"]["structuredContent"]["error"]["code"],
        "confirm_required"
    );
    let cache = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "openmesh_pages_cache", "arguments": {} }
        }))
        .await;
    assert_eq!(cache["result"]["structuredContent"]["sites"], 0);

    // With confirm: forwarded to POST /api/pages/publish.
    let published = mcp.request(request(4, true)).await;
    assert_ne!(
        published["result"]["isError"], true,
        "publish: {}",
        published["result"]
    );
    let outcome = &published["result"]["structuredContent"];
    assert_eq!(outcome["ok"], true);
    assert_eq!(outcome["site"], site);
    assert_eq!(outcome["version"], 2);
    assert_eq!(outcome["index"], "index");
    assert_eq!(outcome["pages"], 2);
    assert_eq!(outcome["blocks"], 2);
    assert_eq!(outcome["private"], false);
    assert_eq!(outcome["persisted"], true);
    assert_eq!(outcome["unchanged"], false);
    assert!(
        published["result"]["content"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Published OpenWeb site")
    );

    // The write is attributed to the agent.
    let activity = get(addr, "/api/activity?limit=10").await;
    assert_eq!(activity["entries"][0]["source"], "agent:pages-publisher");
    assert_eq!(activity["entries"][0]["path"], "/api/pages/publish");
    assert_eq!(activity["entries"][0]["ok"], true);

    // The published site is readable through the same MCP process.
    let get = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 5, "method": "tools/call",
            "params": { "name": "openmesh_pages_get", "arguments": { "site": site } }
        }))
        .await;
    assert_ne!(get["result"]["isError"], true);
    assert!(
        get["result"]["structuredContent"]["page"]["outline"]
            .as_str()
            .unwrap()
            .contains("Hello from the pages tool.")
    );

    mcp.shutdown().await;
    bridge.shutdown().await;
}

#[tokio::test]
async fn mcp_write_rate_limit_is_enforced() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;
    // Small limit keeps the test fast while proving the 30/min default is configurable.
    let mut mcp = spawn_mcp(addr, false, "rate-agent", Some(2)).await;
    let _ = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 1, "method": "initialize",
            "params": { "protocolVersion": "2024-11-05" }
        }))
        .await;
    for id in 2..=3 {
        let ok = mcp
            .request(json!({
                "jsonrpc": "2.0", "id": id, "method": "tools/call",
                "params": { "name": "openmesh_announce", "arguments": {} }
            }))
            .await;
        assert_ne!(ok["result"]["isError"], true, "write {id} should pass");
    }
    let limited = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": { "name": "openmesh_announce", "arguments": {} }
        }))
        .await;
    assert_eq!(limited["result"]["isError"], true);
    assert_eq!(
        limited["result"]["structuredContent"]["error"]["code"],
        "rate_limited"
    );
    mcp.shutdown().await;
    bridge.shutdown().await;
}

// --- OpenWeb mirroring MCP tools -------------------------------------------------------------

#[tokio::test]
async fn mcp_mirror_read_refresh_confirm_and_activity_attribution() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let mut mcp = spawn_mcp(bridge.addr, false, "mirror-test", None).await;

    let tools = mcp
        .request(json!({ "jsonrpc": "2.0", "id": 1, "method": "tools/list", "params": {} }))
        .await;
    let tools = tools["result"]["tools"].as_array().expect("tools").clone();
    let read_tool = tools
        .iter()
        .find(|tool| tool["name"] == json!("openmesh_pages_mirror"))
        .expect("read-only mirror tool");
    assert_eq!(read_tool["annotations"]["readOnlyHint"], true);
    assert_eq!(read_tool["inputSchema"]["required"], json!([]));
    let refresh_tool = tools
        .iter()
        .find(|tool| tool["name"] == json!("openmesh_pages_mirror_refresh"))
        .expect("confirm-gated mirror refresh tool");
    assert_eq!(refresh_tool["annotations"]["destructiveHint"], true);
    assert_eq!(refresh_tool["inputSchema"]["required"], json!(["confirm"]));

    let read = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 2, "method": "tools/call",
            "params": { "name": "openmesh_pages_mirror", "arguments": {} }
        }))
        .await;
    let result = &read["result"];
    assert_ne!(result["isError"], true, "mirror read failed: {result}");
    let structured = &result["structuredContent"];
    assert_eq!(structured["enabled"], false);
    assert_eq!(structured["configured_enabled"], false);
    assert_eq!(structured["entries"], json!([]));
    assert_eq!(structured["state_available"], true);
    let text = result["content"][0]["text"].as_str().unwrap();
    assert!(text.contains("off (default)"), "{text}");
    assert!(!text.to_lowercase().contains("<html"), "{text}");

    // The write tool is explicitly confirm-gated before dispatch.
    let refused = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 3, "method": "tools/call",
            "params": { "name": "openmesh_pages_mirror_refresh", "arguments": {} }
        }))
        .await;
    assert_eq!(refused["result"]["isError"], true);
    assert_eq!(
        refused["result"]["structuredContent"]["error"]["code"],
        "confirm_required"
    );

    // With confirm the call reaches the bridge; a disabled mirror is a stable error, not a crash.
    let attempted = mcp
        .request(json!({
            "jsonrpc": "2.0", "id": 4, "method": "tools/call",
            "params": {
                "name": "openmesh_pages_mirror_refresh",
                "arguments": { "confirm": true }
            }
        }))
        .await;
    let attempted = &attempted["result"];
    assert_eq!(attempted["isError"], true);
    assert!(
        attempted["structuredContent"]["error"]["code"]
            .as_str()
            .is_some(),
        "{attempted}"
    );
    assert_eq!(
        attempted["structuredContent"]["error"]["help_topic"],
        "pages"
    );

    // Writes are audited with agent attribution and metadata only.
    let activity = get(bridge.addr, "/api/activity?limit=20").await;
    let entries = activity["entries"].as_array().expect("activity entries");
    let refresh = entries
        .iter()
        .find(|entry| entry["path"] == json!("/api/pages/mirror/refresh"))
        .expect("mirror refresh audited");
    assert_eq!(refresh["source"], "agent:mirror-test");
    assert_eq!(refresh["method"], "POST");
    assert!(
        !refresh.to_string().to_lowercase().contains("<html"),
        "{refresh}"
    );

    mcp.shutdown().await;
    bridge.shutdown().await;
}
