//! Live OBB/2 wiring tests: two in-process bridges over real TCP, the v2 listener/client path,
//! `auto` migration policy, downgrade/refusal cases, live sealed-session tamper/replay rejection
//! and the REST `protocol` route.
//!
//! These are the integration counterpart to `backbone_obb2.rs` (module-level duplex tests) and to
//! `backbone.rs`/`backbone_links.rs` (OBB/1 regression). No external network is used.

use std::net::SocketAddr;
use std::path::Path;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::net::tcp::{OwnedReadHalf, OwnedWriteHalf};

use openmesh_bridge::transport::backbone::obb2::{self, SealedReader, SealedWriter};
use openmesh_bridge::transport::backbone::{BackboneSigner, ConfigOverrides, JoinTarget, wire};
use openmesh_bridge::{Bridge, BridgeOptions};
use openmesh_core::{Identity, NodeId};

const API_TOKEN: &str = "00112233445566778899aabbccddeeff00112233445566778899aabbccddeeff";

// ---------------------------------------------------------------------------------------------
// Bridge helpers
// ---------------------------------------------------------------------------------------------

async fn start_bridge(dir: &Path, configure: impl FnOnce(&mut BridgeOptions)) -> Bridge {
    let mut options = BridgeOptions {
        listen: SocketAddr::from(([127, 0, 0, 1], 0)),
        token: Some(API_TOKEN.to_string()),
        token_file: dir.join("bridge-token"),
        db_path: dir.join("openmesh.redb"),
        data_dir: dir.to_path_buf(),
        identity_seed_path: dir.join("identity.key"),
        sim: false,
        demo: false,
        udp_port: None,
        ..Default::default()
    };
    configure(&mut options);
    Bridge::start(options).await.expect("bridge starts")
}

fn server_overrides(token: &str, protocol: &str) -> ConfigOverrides {
    ConfigOverrides {
        enabled: Some(true),
        bind: Some("127.0.0.1".to_string()),
        port: Some(0),
        auth: Some("token".to_string()),
        token: Some(token.to_string()),
        name: Some("obb2-test-backbone".to_string()),
        store_forward: Some(true),
        protocol: Some(protocol.to_string()),
        ..ConfigOverrides::default()
    }
}

async fn start_server(dir: &Path, token: &str, protocol: &str) -> Bridge {
    let token = token.to_string();
    let protocol = protocol.to_string();
    start_bridge(dir, move |options| {
        options.backbone_enabled = true;
        options.backbone_overrides = server_overrides(&token, &protocol);
    })
    .await
}

async fn start_server_with(
    dir: &Path,
    token: &str,
    configure: impl FnOnce(&mut ConfigOverrides),
) -> Bridge {
    let token = token.to_string();
    start_bridge(dir, move |options| {
        options.backbone_enabled = true;
        let mut overrides = server_overrides(&token, "v2");
        configure(&mut overrides);
        options.backbone_overrides = overrides;
    })
    .await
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

async fn http(addr: SocketAddr, method: &str, path: &str, body: Option<Value>) -> HttpResponse {
    let mut stream = TcpStream::connect(addr)
        .await
        .expect("connect to bridge API");
    let payload = body.map(|value| value.to_string()).unwrap_or_default();
    let mut request = format!(
        "{method} {path} HTTP/1.1\r\nHost: localhost\r\n\
         Authorization: Bearer {API_TOKEN}\r\nConnection: close\r\n"
    );
    if !payload.is_empty() {
        request.push_str("Content-Type: application/json\r\n");
        request.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    request.push_str("\r\n");
    request.push_str(&payload);
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .expect("http response headers");
    let head = String::from_utf8_lossy(&response[..split]).to_string();
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    HttpResponse {
        status,
        body: response[split + 4..].to_vec(),
    }
}

async fn get(addr: SocketAddr, path: &str) -> Value {
    http(addr, "GET", path, None).await.json()
}

async fn post(addr: SocketAddr, path: &str, body: Value) -> (u16, Value) {
    let response = http(addr, "POST", path, Some(body)).await;
    (response.status, response.json())
}

async fn poll<F>(addr: SocketAddr, path: &str, timeout: Duration, predicate: F) -> Value
where
    F: Fn(&Value) -> bool,
{
    let deadline = Instant::now() + timeout;
    loop {
        let value = get(addr, path).await;
        if predicate(&value) {
            return value;
        }
        if Instant::now() >= deadline {
            panic!("timed out waiting for {path}; last response: {value}");
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

async fn backbone_port(addr: SocketAddr) -> u16 {
    let config = get(addr, "/api/backbone").await;
    config["port"].as_u64().expect("backbone port") as u16
}

fn connection_url(port: u16, token: &str, node: &str, protocol: &str) -> String {
    format!(
        "openmesh://backbone?host=127.0.0.1&port={port}&token={token}&node={node}&name=obb2&v={protocol}"
    )
}

async fn start_join(dir: &Path, url: String) -> Bridge {
    let target = JoinTarget::from_url(&url)
        .expect("connection string")
        .with_backoff(100, 500);
    start_bridge(dir, move |options| {
        options.backbone_join = Some(target);
    })
    .await
}

fn peer_rows(value: &Value) -> Vec<Value> {
    value.as_array().cloned().unwrap_or_default()
}

fn has_peer(peers: &Value, node_id: &str, auth: &str) -> bool {
    peer_rows(peers)
        .iter()
        .any(|peer| peer["node_id"] == node_id && peer["auth"] == auth)
}

fn link_error(value: &Value) -> Option<String> {
    value
        .as_array()
        .and_then(|links| links.first())
        .and_then(|link| link["last_error"].as_str())
        .map(|error| error.to_string())
}

async fn poll_link_error(addr: SocketAddr, needle: &str) -> String {
    let value = poll(
        addr,
        "/api/backbone/links",
        Duration::from_secs(10),
        |links| link_error(links).is_some_and(|error| error.contains(needle)),
    )
    .await;
    link_error(&value).expect("link error")
}

fn hex_node(node: &str) -> NodeId {
    NodeId::from_hex(node).expect("bridge node id")
}

// ---------------------------------------------------------------------------------------------
// Low-level OBB/2 client against the live listener
// ---------------------------------------------------------------------------------------------

async fn open_sealed(
    port: u16,
    token: &str,
    server_node: NodeId,
    identity: &Identity,
) -> (
    SealedReader<OwnedReadHalf>,
    SealedWriter<OwnedWriteHalf>,
    NodeId,
) {
    let signer = BackboneSigner::new(identity.clone());
    let mut stream = TcpStream::connect(("127.0.0.1", port))
        .await
        .expect("connect to v2 listener");
    let params = obb2::ClientParams {
        identity: &signer,
        app: "obb2-live-test",
        caps: 0,
        token: Some(wire::token_key(token).expect("token")),
        expected_server: Some(server_node),
        timeout: Duration::from_secs(5),
    };
    let session = obb2::client_handshake(&mut stream, &params)
        .await
        .expect("OBB/2 handshake");
    let (read_half, write_half) = stream.into_split();
    let (send, recv) = session.keys.into_client();
    (
        SealedReader::new(read_half, recv),
        SealedWriter::new(write_half, send),
        session.server.node_id,
    )
}

async fn wait_peer_present(addr: SocketAddr, node_id: &str) {
    poll(
        addr,
        "/api/backbone/peers",
        Duration::from_secs(5),
        |peers| {
            peer_rows(peers)
                .iter()
                .any(|peer| peer["node_id"] == node_id)
        },
    )
    .await;
}

async fn wait_peer_gone(addr: SocketAddr, node_id: &str) {
    poll(
        addr,
        "/api/backbone/peers",
        Duration::from_secs(5),
        |peers| {
            !peer_rows(peers)
                .iter()
                .any(|peer| peer["node_id"] == node_id)
        },
    )
    .await;
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[tokio::test]
async fn v2_bridge_link_relays_omp_frames_and_reports_sealed_auth() {
    let dir_server = TempDir::new().unwrap();
    let dir_client = TempDir::new().unwrap();
    let token = wire::generate_token();
    let server = start_server(dir_server.path(), &token, "v2").await;
    let server_addr = server.addr;
    let server_node = server.node_id.clone();
    let port = backbone_port(server_addr).await;

    let config = get(server_addr, "/api/backbone").await;
    assert_eq!(config["protocol"], "v2");
    assert_eq!(config["running"], true);

    let client = start_join(
        dir_client.path(),
        connection_url(port, &token, &server_node, "2"),
    )
    .await;
    let client_addr = client.addr;
    let client_node = client.node_id.clone();

    // Both sides show an OBB/2 session (not token/open), i.e. the link spoke the sealed path.
    let peers = poll(
        server_addr,
        "/api/backbone/peers",
        Duration::from_secs(10),
        |peers| has_peer(peers, &client_node, "obb/2"),
    )
    .await;
    let peer = peer_rows(&peers)
        .into_iter()
        .find(|peer| peer["node_id"] == client_node)
        .expect("server peer row");
    assert_eq!(peer["direction"], "inbound");
    assert_eq!(peer["auth"], "obb/2");

    let peers = poll(
        client_addr,
        "/api/backbone/peers",
        Duration::from_secs(10),
        |peers| has_peer(peers, &server_node, "obb/2"),
    )
    .await;
    let peer = peer_rows(&peers)
        .into_iter()
        .find(|peer| peer["node_id"] == server_node)
        .expect("client peer row");
    assert_eq!(peer["direction"], "outbound");

    // Announces are ordinary OMP/1 frames; crossing the link proves the session relays frames
    // through the sealed codec in both directions.
    poll(
        server_addr,
        "/api/nodes",
        Duration::from_secs(10),
        |nodes| {
            nodes
                .as_array()
                .is_some_and(|list| list.iter().any(|node| node["node_id"] == client_node))
        },
    )
    .await;
    poll(
        client_addr,
        "/api/nodes",
        Duration::from_secs(10),
        |nodes| {
            nodes
                .as_array()
                .is_some_and(|list| list.iter().any(|node| node["node_id"] == server_node))
        },
    )
    .await;

    let config = get(server_addr, "/api/backbone").await;
    assert!(config["totals"]["frames_in"].as_u64().unwrap_or(0) > 0);
    assert!(config["totals"]["frames_out"].as_u64().unwrap_or(0) > 0);

    client.shutdown().await;
    server.shutdown().await;
}

#[tokio::test]
async fn v2_live_session_seals_control_and_rejects_tamper_replay_and_plaintext() {
    let dir = TempDir::new().unwrap();
    let token = wire::generate_token();
    let server = start_server(dir.path(), &token, "v2").await;
    let addr = server.addr;
    let server_node = hex_node(&server.node_id);
    let port = backbone_port(addr).await;

    // Sealed control + OMP frame on a live session, then a clean close.
    let client = Identity::from_seed(&[0x51; 32]);
    let client_node = client.node_id().to_hex();
    let (mut reader, mut writer, _) = open_sealed(port, &token, server_node, &client).await;
    wait_peer_present(addr, &client_node).await;
    writer
        .send_control(&wire::ControlMsg::Ping { nonce: 7 })
        .await
        .expect("sealed ping");
    // Registration triggers an announce (a sealed OMP frame), so skip frames until the pong.
    let mut pong = None;
    for _ in 0..10 {
        match reader.recv_timeout(Duration::from_secs(5)).await {
            Ok(Some(wire::WireMessage::Control(wire::ControlMsg::Pong { nonce, .. }))) => {
                pong = Some(nonce);
                break;
            }
            Ok(Some(_)) => continue,
            other => panic!("expected a sealed pong, got {other:?}"),
        }
    }
    assert_eq!(pong, Some(7), "sealed pong missing");
    writer
        .send_frame(b"omp-through-sealed-session")
        .await
        .unwrap();
    let peers = poll(
        addr,
        "/api/backbone/peers",
        Duration::from_secs(5),
        |peers| {
            peer_rows(peers).iter().any(|peer| {
                peer["node_id"] == client_node && peer["frames_in"].as_u64().unwrap_or(0) > 0
            })
        },
    )
    .await;
    assert!(has_peer(&peers, &client_node, "obb/2"));
    writer
        .send_control(&wire::ControlMsg::Close {
            reason: "done".into(),
        })
        .await
        .unwrap();
    writer.shutdown().await.unwrap();
    wait_peer_gone(addr, &client_node).await;

    // Tamper: flip a ciphertext byte in a valid record.
    let tampered_client = Identity::from_seed(&[0x52; 32]);
    let tampered_node = tampered_client.node_id().to_hex();
    let (_reader, mut writer, _) = open_sealed(port, &token, server_node, &tampered_client).await;
    wait_peer_present(addr, &tampered_node).await;
    let mut record = writer
        .seal_record(&wire::encode_frame(b"tamper").unwrap())
        .unwrap();
    let last = record.len() - 1;
    record[last] ^= 0x01;
    writer.write_raw_record(&record).await.unwrap();
    wait_peer_gone(addr, &tampered_node).await;

    // Replay: send the same valid counter twice.
    let replay_client = Identity::from_seed(&[0x53; 32]);
    let replay_node = replay_client.node_id().to_hex();
    let (_reader, mut writer, _) = open_sealed(port, &token, server_node, &replay_client).await;
    wait_peer_present(addr, &replay_node).await;
    let record = writer
        .seal_record(&wire::encode_frame(b"once").unwrap())
        .unwrap();
    writer.write_raw_record(&record).await.unwrap();
    writer.write_raw_record(&record).await.unwrap();
    wait_peer_gone(addr, &replay_node).await;

    // Non-sealed kind inside a v2 session is a protocol error; it must close the session.
    let plaintext_client = Identity::from_seed(&[0x54; 32]);
    let plaintext_node = plaintext_client.node_id().to_hex();
    let (_reader, mut writer, _) = open_sealed(port, &token, server_node, &plaintext_client).await;
    wait_peer_present(addr, &plaintext_node).await;
    writer
        .write_raw_record(&{
            let frame = wire::encode_frame(b"plaintext-in-v2").unwrap();
            let mut record = Vec::with_capacity(2 + frame.len());
            record.extend_from_slice(&(frame.len() as u16).to_be_bytes());
            record.extend_from_slice(&frame);
            record
        })
        .await
        .unwrap();
    wait_peer_gone(addr, &plaintext_node).await;

    server.shutdown().await;
}

#[tokio::test]
async fn v2_wrong_token_pin_and_allowlist_are_rejected_with_no_peer() {
    // Wrong token.
    {
        let dir_server = TempDir::new().unwrap();
        let dir_client = TempDir::new().unwrap();
        let token = wire::generate_token();
        let other = wire::generate_token();
        let server = start_server(dir_server.path(), &token, "v2").await;
        let server_addr = server.addr;
        let port = backbone_port(server_addr).await;
        let client = start_join(
            dir_client.path(),
            connection_url(port, &other, &server.node_id, "2"),
        )
        .await;
        let error = poll_link_error(client.addr, "bad_token").await;
        assert!(error.contains("OBB/2 handshake failed"), "{error}");
        let config = poll(
            server_addr,
            "/api/backbone",
            Duration::from_secs(5),
            |config| config["totals"]["auth_failures"].as_u64().unwrap_or(0) > 0,
        )
        .await;
        assert_eq!(config["totals"]["peers"].as_u64(), Some(0));
        assert!(peer_rows(&get(server_addr, "/api/backbone/peers").await).is_empty());
        client.shutdown().await;
        server.shutdown().await;
    }

    // Wrong pin: the client refuses before sending its proof.
    {
        let dir_server = TempDir::new().unwrap();
        let dir_client = TempDir::new().unwrap();
        let token = wire::generate_token();
        let server = start_server(dir_server.path(), &token, "v2").await;
        let server_addr = server.addr;
        let port = backbone_port(server_addr).await;
        let wrong = Identity::from_seed(&[0x77; 32]).node_id().to_hex();
        let client = start_join(dir_client.path(), connection_url(port, &token, &wrong, "2")).await;
        let error = poll_link_error(client.addr, "pinned server node id mismatch").await;
        assert!(error.contains("OBB/2 handshake failed"), "{error}");
        assert!(peer_rows(&get(server_addr, "/api/backbone/peers").await).is_empty());
        client.shutdown().await;
        server.shutdown().await;
    }

    // Allowlist miss: a valid token and pin are not enough.
    {
        let dir_server = TempDir::new().unwrap();
        let dir_client = TempDir::new().unwrap();
        let token = wire::generate_token();
        let other = Identity::from_seed(&[0x78; 32]).node_id().to_hex();
        let server = start_server_with(dir_server.path(), &token, move |overrides| {
            overrides.allowlist = Some(vec![other]);
        })
        .await;
        let server_addr = server.addr;
        let port = backbone_port(server_addr).await;
        let client = start_join(
            dir_client.path(),
            connection_url(port, &token, &server.node_id, "2"),
        )
        .await;
        let error = poll_link_error(client.addr, "not_allowlisted").await;
        assert!(error.contains("not_allowlisted"), "{error}");
        assert!(peer_rows(&get(server_addr, "/api/backbone/peers").await).is_empty());
        client.shutdown().await;
        server.shutdown().await;
    }
}

#[tokio::test]
async fn v1_and_v2_listeners_refuse_each_other() {
    // A v2 listener refuses a legacy OBB/1 handshake with the documented reason.
    {
        let dir = TempDir::new().unwrap();
        let token = wire::generate_token();
        let server = start_server(dir.path(), &token, "v2").await;
        let port = backbone_port(server.addr).await;
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let params = wire::ClientHandshakeParams {
            node_id: Identity::from_seed(&[0x61; 32]).node_id(),
            app: "legacy",
            caps: 0,
            token: Some(wire::token_key(&token).unwrap()),
            timeout: Duration::from_secs(5),
        };
        let error = wire::client_handshake(&mut stream, &params)
            .await
            .expect_err("v1 handshake against a v2 listener");
        assert!(
            matches!(&error, wire::WireError::AuthFailed(reason) if reason == "unsupported_version"),
            "unexpected error: {error:?}"
        );
        server.shutdown().await;
    }

    // A v1 listener refuses an OBB/2 hello through the unchanged OBB/1 rejection path.
    {
        let dir = TempDir::new().unwrap();
        let token = wire::generate_token();
        let server = start_server(dir.path(), &token, "v1").await;
        let port = backbone_port(server.addr).await;
        let client = Identity::from_seed(&[0x62; 32]);
        let signer = BackboneSigner::new(client.clone());
        let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let params = obb2::ClientParams {
            identity: &signer,
            app: "obb2-client",
            caps: 0,
            token: Some(wire::token_key(&token).unwrap()),
            expected_server: Some(hex_node(&server.node_id)),
            timeout: Duration::from_secs(5),
        };
        let error = obb2::client_handshake(&mut stream, &params)
            .await
            .expect_err("v2 handshake against a v1 listener");
        assert!(
            matches!(&error, obb2::HandshakeError::AuthFailed(reason) if reason == "server_full"),
            "unexpected error: {error:?}"
        );
        assert!(peer_rows(&get(server.addr, "/api/backbone/peers").await).is_empty());
        server.shutdown().await;
    }

    // A v=2 bridge link against a v1 listener reports a failure and never connects over OBB/1.
    {
        let dir_server = TempDir::new().unwrap();
        let dir_client = TempDir::new().unwrap();
        let token = wire::generate_token();
        let server = start_server(dir_server.path(), &token, "v1").await;
        let port = backbone_port(server.addr).await;
        let client = start_join(
            dir_client.path(),
            connection_url(port, &token, &server.node_id, "2"),
        )
        .await;
        let error = poll_link_error(client.addr, "OBB/2 handshake failed").await;
        assert!(error.contains("server_full"), "{error}");
        assert!(peer_rows(&get(server.addr, "/api/backbone/peers").await).is_empty());
        assert!(peer_rows(&get(client.addr, "/api/backbone/peers").await).is_empty());
        client.shutdown().await;
        server.shutdown().await;
    }
}

#[tokio::test]
async fn auto_server_serves_v1_and_v2_and_auto_client_prefers_v2_then_falls_back() {
    // auto listener: both a legacy and an OBB/2 peer are accepted, with distinct auth labels.
    {
        let dir = TempDir::new().unwrap();
        let token = wire::generate_token();
        let server = start_server(dir.path(), &token, "auto").await;
        let addr = server.addr;
        let server_node = hex_node(&server.node_id);
        let port = backbone_port(addr).await;

        let v1_client = Identity::from_seed(&[0x71; 32]);
        let mut v1_stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
        let v1_params = wire::ClientHandshakeParams {
            node_id: v1_client.node_id(),
            app: "legacy",
            caps: 0,
            token: Some(wire::token_key(&token).unwrap()),
            timeout: Duration::from_secs(5),
        };
        wire::client_handshake(&mut v1_stream, &v1_params)
            .await
            .expect("auto accepts a v1 hello");

        let v2_client = Identity::from_seed(&[0x72; 32]);
        let (_reader, _writer, _) = open_sealed(port, &token, server_node, &v2_client).await;

        let peers = poll(
            addr,
            "/api/backbone/peers",
            Duration::from_secs(5),
            |peers| peer_rows(peers).len() >= 2,
        )
        .await;
        assert!(has_peer(&peers, &v1_client.node_id().to_hex(), "token"));
        assert!(has_peer(&peers, &v2_client.node_id().to_hex(), "obb/2"));
        drop(v1_stream);
        server.shutdown().await;
    }

    // auto client against a v2 server: prefers OBB/2.
    {
        let dir_server = TempDir::new().unwrap();
        let dir_client = TempDir::new().unwrap();
        let token = wire::generate_token();
        let server = start_server(dir_server.path(), &token, "v2").await;
        let port = backbone_port(server.addr).await;
        let client = start_join(
            dir_client.path(),
            connection_url(port, &token, &server.node_id, "auto"),
        )
        .await;
        poll(
            server.addr,
            "/api/backbone/peers",
            Duration::from_secs(10),
            |peers| has_peer(peers, &client.node_id, "obb/2"),
        )
        .await;
        client.shutdown().await;
        server.shutdown().await;
    }

    // auto client against a v1 server: one bounded fallback to OBB/1, labelled `token`.
    {
        let dir_server = TempDir::new().unwrap();
        let dir_client = TempDir::new().unwrap();
        let token = wire::generate_token();
        let server = start_server(dir_server.path(), &token, "v1").await;
        let port = backbone_port(server.addr).await;
        let client = start_join(
            dir_client.path(),
            connection_url(port, &token, &server.node_id, "auto"),
        )
        .await;
        poll(
            server.addr,
            "/api/backbone/peers",
            Duration::from_secs(10),
            |peers| has_peer(peers, &client.node_id, "token"),
        )
        .await;
        client.shutdown().await;
        server.shutdown().await;
    }
}

#[tokio::test]
async fn protocol_route_enables_v2_for_new_handshakes() {
    let dir = TempDir::new().unwrap();
    let token = wire::generate_token();
    let server = start_server(dir.path(), &token, "v1").await;
    let addr = server.addr;
    let server_node = hex_node(&server.node_id);
    let port = backbone_port(addr).await;

    // The default remains v1 and the OBB/1 path works.
    assert_eq!(get(addr, "/api/backbone").await["protocol"], "v1");

    let (status, updated) = post(addr, "/api/backbone/config", json!({"protocol": "v2"})).await;
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["protocol"], "v2");
    assert_eq!(updated["enabled"], true);
    // No listener restart is needed: the accept loop reads the policy per handshake.
    assert_eq!(get(addr, "/api/backbone").await["protocol"], "v2");

    // A v1 handshake is now refused and an OBB/2 handshake succeeds on the same listener.
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let v1_params = wire::ClientHandshakeParams {
        node_id: Identity::from_seed(&[0x81; 32]).node_id(),
        app: "legacy",
        caps: 0,
        token: Some(wire::token_key(&token).unwrap()),
        timeout: Duration::from_secs(5),
    };
    assert!(
        wire::client_handshake(&mut stream, &v1_params)
            .await
            .is_err()
    );

    let v2_client = Identity::from_seed(&[0x82; 32]);
    let (_reader, _writer, _) = open_sealed(port, &token, server_node, &v2_client).await;
    wait_peer_present(addr, &v2_client.node_id().to_hex()).await;

    // An unknown value is rejected by the existing route, not silently coerced.
    let (status, body) = post(addr, "/api/backbone/config", json!({"protocol": "v9"})).await;
    assert_eq!(status, 400, "{body}");

    server.shutdown().await;
}

#[tokio::test]
async fn v2_peer_cap_rejects_the_next_handshake() {
    let dir = TempDir::new().unwrap();
    let token = wire::generate_token();
    let server = start_server_with(dir.path(), &token, |overrides| {
        overrides.max_peers = Some(1);
    })
    .await;
    let addr = server.addr;
    let server_node = hex_node(&server.node_id);
    let port = backbone_port(addr).await;

    let first = Identity::from_seed(&[0x91; 32]);
    let (_reader, _writer, _) = open_sealed(port, &token, server_node, &first).await;
    wait_peer_present(addr, &first.node_id().to_hex()).await;

    let second = Identity::from_seed(&[0x92; 32]);
    let signer = BackboneSigner::new(second.clone());
    let mut stream = TcpStream::connect(("127.0.0.1", port)).await.unwrap();
    let params = obb2::ClientParams {
        identity: &signer,
        app: "obb2-live-test",
        caps: 0,
        token: Some(wire::token_key(&token).unwrap()),
        expected_server: Some(server_node),
        timeout: Duration::from_secs(5),
    };
    let error = obb2::client_handshake(&mut stream, &params)
        .await
        .expect_err("second peer over the cap");
    assert!(
        matches!(&error, obb2::HandshakeError::AuthFailed(reason) if reason.starts_with("max_peers")),
        "unexpected error: {error:?}"
    );
    let peers = get(addr, "/api/backbone/peers").await;
    assert_eq!(peer_rows(&peers).len(), 1);

    server.shutdown().await;
}
