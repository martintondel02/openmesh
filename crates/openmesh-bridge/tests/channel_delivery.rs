//! Regression tests for bridge-side channel-message delivery.
//!
//! * Inbound channel messages are stored with `signature_valid: true` because the core verified
//!   the outer `GroupMessage.signature`; the bridge must not re-verify the unused inner
//!   `AppMessage.sender`/`signature` fields (PROTOCOL.md §7.3).
//! * Engine-created long-text resources are tracked so resource progress resolves to the stored
//!   channel message and its completion marks that message delivered.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

use openmesh_bridge::transport::sim::{MeshConfig, MeshHub};
use openmesh_bridge::{Bridge, BridgeOptions};

const TEST_TOKEN: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

struct TestBridge {
    bridge: Bridge,
    _dir: TempDir,
}

async fn start_bridge(hub: Arc<MeshHub>) -> TestBridge {
    let dir = TempDir::new().expect("temp dir");
    let bridge = start_bridge_in(hub, &dir, None).await;
    TestBridge { bridge, _dir: dir }
}

/// Start a bridge on a caller-owned data directory so a test can stop it and restart it on the
/// same database (identity, node table, contacts, channels).
async fn start_bridge_in(hub: Arc<MeshHub>, dir: &TempDir, name: Option<&str>) -> Bridge {
    let data_dir = dir.path().to_path_buf();
    Bridge::start(BridgeOptions {
        listen: SocketAddr::from(([127, 0, 0, 1], 0)),
        token: Some(TEST_TOKEN.to_string()),
        token_file: data_dir.join("bridge-token"),
        db_path: data_dir.join("openmesh.redb"),
        data_dir: data_dir.clone(),
        identity_seed_path: data_dir.join("identity.key"),
        name: name.map(str::to_string),
        sim: true,
        sim_config: MeshConfig {
            loss_pct: 0,
            latency_ms: 5,
            seed: 43,
        },
        mesh_hub: Some(hub),
        ..BridgeOptions::default()
    })
    .await
    .expect("bridge starts")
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

async fn request(addr: SocketAddr, method: &str, path: &str, body: Option<&Value>) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).await.expect("connect to bridge");
    let payload = body
        .map(|value| serde_json::to_vec(value).expect("json body"))
        .unwrap_or_default();
    let mut head = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
         Authorization: Bearer {TEST_TOKEN}\r\n"
    );
    if body.is_some() {
        head.push_str("Content-Type: application/json\r\n");
        head.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await.unwrap();
    if !payload.is_empty() {
        stream.write_all(&payload).await.unwrap();
    }
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("response headers");
    let head = String::from_utf8_lossy(&response[..split]).to_string();
    let body = response[split + 4..].to_vec();
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|status| status.parse().ok())
        .unwrap_or(0);
    HttpResponse { status, body }
}

async fn get_json(addr: SocketAddr, path: &str) -> Value {
    let response = request(addr, "GET", path, None).await;
    assert_eq!(
        response.status,
        200,
        "GET {path} failed: {}",
        String::from_utf8_lossy(&response.body)
    );
    response.json()
}

async fn announce(addr: SocketAddr) {
    let response = request(addr, "POST", "/api/announce", None).await;
    assert_eq!(
        response.status,
        200,
        "announce failed: {:?}",
        response.json()
    );
}

async fn knows(addr: SocketAddr, node_id: &str) -> bool {
    get_json(addr, "/api/nodes")
        .await
        .as_array()
        .map(|nodes| nodes.iter().any(|node| node["node_id"] == node_id))
        .unwrap_or(false)
}

async fn connect_peers(a: &Bridge, b: &Bridge) {
    for _ in 0..100 {
        announce(a.addr).await;
        announce(b.addr).await;
        if knows(a.addr, &b.node_id).await && knows(b.addr, &a.node_id).await {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("bridges did not discover each other");
}

async fn start_pair() -> (TestBridge, TestBridge) {
    let hub = MeshHub::isolated(MeshConfig {
        loss_pct: 0,
        latency_ms: 5,
        seed: 43,
    });
    let a = start_bridge(hub.clone()).await;
    let b = start_bridge(hub).await;
    connect_peers(&a.bridge, &b.bridge).await;
    (a, b)
}

async fn wait_for_channel_message(addr: SocketAddr, channel: &str, text: &str) -> Value {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let payload = get_json(addr, &format!("/api/messages/channel/{channel}?limit=50")).await;
        if let Some(message) = payload["messages"]
            .as_array()
            .and_then(|messages| messages.iter().find(|message| message["text"] == text))
        {
            return message.clone();
        }
        if tokio::time::Instant::now() >= deadline {
            panic!("channel message {text:?} did not arrive at {addr}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

fn assert_canonical_sender_key(message: &Value) {
    let sender_key = message["sender_key"]
        .as_str()
        .expect("received channel message must carry the sender identity");
    let decoded = base64::engine::general_purpose::STANDARD
        .decode(sender_key)
        .expect("sender_key is standard base64");
    assert_eq!(
        decoded.len(),
        72,
        "sender_key must be the canonical 72-byte public identity"
    );
}

#[tokio::test]
async fn received_channel_message_is_marked_signature_valid_and_stays_single_frame() {
    let (a, b) = start_pair().await;
    let public = openmesh_core::public_channel();
    let text = "short bridge channel text";
    let mut events = a.bridge.events.subscribe();

    let sent = request(
        a.bridge.addr,
        "POST",
        &format!("/api/channels/{}/messages", public.id_hex),
        Some(&json!({ "text": text })),
    )
    .await;
    assert_eq!(sent.status, 200, "send failed: {:?}", sent.json());
    let msg_id = sent.json()["msg_id"].as_u64().expect("send_result msg_id");

    let received = wait_for_channel_message(b.bridge.addr, public.id_hex, text).await;
    // The core verified the outer GroupMessage signature before emitting the event; the bridge
    // must not mark a canonical (inner sender/signature = None) message invalid.
    assert_eq!(
        received["signature_valid"], true,
        "core-verified channel message must be stored signature_valid=true: {received}"
    );
    assert_eq!(received["outgoing"], false);
    assert_eq!(received["from"], a.bridge.node_id);
    assert_canonical_sender_key(&received);

    // A short channel text with the canonical inner AppMessage shape fits one Data frame (plus
    // repeats); it must not have entered the long-text resource path.
    while let Ok(raw) = events.try_recv() {
        let value: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        assert!(
            !(value["type"] == "resource_progress"
                && value["data"]["msg_id"].as_u64() == Some(msg_id)),
            "short channel text must not become a resource: {value}"
        );
    }

    a.bridge.shutdown().await;
    b.bridge.shutdown().await;
}

/// F18: a bridge restart must not forget peer identities it already persisted. The engine's peer
/// book is in-memory while `/api/nodes` is served from the persisted node table, so before the
/// fix a restart left `mesh.known_nodes` at 0 while `/api/nodes` still listed the peer — and the
/// peer's channel messages were rejected as "unknown signer" until it re-announced or was added
/// as a contact. Seeding the peer book from the node table at startup keeps the peer verifiable
/// without a re-announce, without a Probe and without a contact.
#[tokio::test]
async fn restarted_bridge_accepts_a_channel_message_from_a_persisted_peer() {
    let hub = MeshHub::isolated(MeshConfig {
        loss_pct: 0,
        latency_ms: 5,
        seed: 43,
    });
    let dir_a = TempDir::new().expect("temp dir a");
    let dir_b = TempDir::new().expect("temp dir b");
    let a = start_bridge_in(hub.clone(), &dir_a, Some("bridge-a")).await;
    let b = start_bridge_in(hub.clone(), &dir_b, Some("bridge-b")).await;
    connect_peers(&a, &b).await;
    let public = openmesh_core::public_channel();

    // B announced during discovery, so A's persisted node table has B's identity and name.
    let nodes_before = get_json(a.addr, "/api/nodes").await;
    let persisted = nodes_before
        .as_array()
        .expect("/api/nodes array")
        .iter()
        .find(|node| node["node_id"] == b.node_id)
        .cloned()
        .expect("A persists B in its node table");
    assert_eq!(
        persisted["name"], "bridge-b",
        "stored display name: {persisted}"
    );
    assert!(
        persisted["public_key"]
            .as_str()
            .is_some_and(|key| !key.is_empty()),
        "persisted row carries the public identity: {persisted}"
    );
    assert_eq!(persisted["is_contact"], false);

    // A first message works while A still has B in its live peer book.
    let first_text = "before the restart";
    let sent = request(
        b.addr,
        "POST",
        &format!("/api/channels/{}/messages", public.id_hex),
        Some(&json!({ "text": first_text })),
    )
    .await;
    assert_eq!(sent.status, 200, "send failed: {:?}", sent.json());
    wait_for_channel_message(a.addr, public.id_hex, first_text).await;

    // Restart A on the same data directory; B keeps running and does not re-announce.
    a.shutdown().await;
    let restarted = start_bridge_in(hub.clone(), &dir_a, Some("bridge-a")).await;

    // `/api/nodes` and `mesh.known_nodes` must agree right after startup, before any message:
    // the persisted peer is seeded into the engine's peer book, and is not a contact.
    let status = get_json(restarted.addr, "/api/status").await;
    let known = status["mesh"]["known_nodes"].as_u64().unwrap_or(u64::MAX);
    let nodes = get_json(restarted.addr, "/api/nodes").await;
    let nodes = nodes.as_array().expect("/api/nodes array");
    assert_eq!(
        known,
        nodes.len() as u64,
        "mesh.known_nodes must match the /api/nodes rows: status={status}, nodes={nodes:?}"
    );
    assert_eq!(
        nodes.len(),
        1,
        "only B is persisted (A never stores itself): {nodes:?}"
    );
    let seeded = &nodes[0];
    assert_eq!(seeded["node_id"], b.node_id);
    assert_eq!(
        seeded["name"], "bridge-b",
        "the stored display name survives the restart, not the hex placeholder: {seeded}"
    );
    assert_eq!(
        seeded["is_contact"], false,
        "seeding must not create a contact"
    );
    let contacts = get_json(restarted.addr, "/api/contacts").await;
    assert!(
        contacts["contacts"]
            .as_array()
            .is_some_and(|c| c.is_empty()),
        "no contact was added: {contacts}"
    );

    // B sends another channel message without re-announcing. The restarted bridge must verify
    // it against the seeded identity and attribute it to the stored name (not the hex id that
    // `add_contact` would have produced).
    let text = "after the restart, no re-announce";
    let sent = request(
        b.addr,
        "POST",
        &format!("/api/channels/{}/messages", public.id_hex),
        Some(&json!({ "text": text })),
    )
    .await;
    assert_eq!(sent.status, 200, "send failed: {:?}", sent.json());
    let received = wait_for_channel_message(restarted.addr, public.id_hex, text).await;
    assert_eq!(received["from"], b.node_id);
    assert_eq!(
        received["from_name"], "bridge-b",
        "from_name must be the stored name, not the hex placeholder: {received}"
    );
    assert_eq!(received["signature_valid"], true);
    assert_canonical_sender_key(&received);

    restarted.shutdown().await;
    b.shutdown().await;
}

#[tokio::test]
async fn tracked_long_channel_text_resource_reports_msg_id_and_is_marked_delivered() {
    let (a, b) = start_pair().await;
    let public = openmesh_core::public_channel();
    // Long enough to exceed the 185-byte single-frame channel plaintext budget, short enough
    // to stay a two-chunk resource so the initial batch completes without waiting for pacing.
    let text = "x".repeat(128);
    let mut events = a.bridge.events.subscribe();

    let sent = request(
        a.bridge.addr,
        "POST",
        &format!("/api/channels/{}/messages", public.id_hex),
        Some(&json!({ "text": text })),
    )
    .await;
    assert_eq!(sent.status, 200, "send failed: {:?}", sent.json());
    let msg_id = sent.json()["msg_id"].as_u64().expect("send_result msg_id");

    // The receiver must surface the reassembled long text as a valid channel message.
    let received = wait_for_channel_message(b.bridge.addr, public.id_hex, &text).await;
    assert_eq!(received["msg_id"].as_u64(), Some(msg_id));
    assert_eq!(
        received["signature_valid"], true,
        "core-verified channel message must be stored signature_valid=true: {received}"
    );
    assert_canonical_sender_key(&received);

    // The bridge must attribute the engine-generated resource to the stored message, and the
    // receiver's resource-complete ACK must mark that channel text delivered.
    let mut saw_progress = false;
    let mut saw_delivered = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while (!saw_progress || !saw_delivered) && tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        match tokio::time::timeout(remaining, events.recv()).await {
            Ok(Ok(raw)) => {
                let value: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
                if value["type"] == "resource_progress"
                    && value["data"]["msg_id"].as_u64() == Some(msg_id)
                {
                    assert_eq!(value["data"]["direction"], "out");
                    assert!(value["data"]["total"].as_u64().unwrap_or(0) > 0);
                    saw_progress = true;
                } else if value["type"] == "message_update"
                    && value["data"]["msg_id"].as_u64() == Some(msg_id)
                    && value["data"]["delivered"] == true
                {
                    saw_delivered = true;
                }
            }
            Ok(Err(tokio::sync::broadcast::error::RecvError::Lagged(_))) => {}
            Ok(Err(_)) => break,
            Err(_) => break,
        }
    }
    assert!(
        saw_progress,
        "resource progress for the tracked long-text resource must resolve to the message"
    );
    assert!(
        saw_delivered,
        "resource completion must mark the channel text delivered"
    );

    a.bridge.shutdown().await;
    b.bridge.shutdown().await;
}
