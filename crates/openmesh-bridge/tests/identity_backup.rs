//! v1.0 identity backup/restore contract tests.
//!
//! These cover the authenticated, confirm-gated `POST /api/identity/backup` and
//! `POST /api/identity/restore` routes end-to-end against an isolated bridge: envelope roundtrip,
//! wrong-passphrase/tamper/version errors, size/auth/confirm gates, no-store headers, the absence
//! of secrets in the activity log, the 0600 seed write and the deliberate "restart required"
//! semantics. Contract: `docs/design/identity-backup.md`.

use std::net::SocketAddr;
use std::path::Path;

use openmesh_bridge::identity_backup;
use openmesh_bridge::{Bridge, BridgeOptions, token};
use openmesh_core::Identity;
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

const TOKEN: &str = "identity-backup-test-token-0123456789abcdef";
const PASS: &str = "correct horse battery staple";

async fn start_bridge(dir: &Path) -> Bridge {
    Bridge::start(BridgeOptions {
        listen: SocketAddr::from(([127, 0, 0, 1], 0)),
        token: Some(TOKEN.to_string()),
        token_file: dir.join("bridge-token"),
        db_path: dir.join("openmesh.redb"),
        data_dir: dir.to_path_buf(),
        identity_seed_path: dir.join("identity.key"),
        api_only: true,
        ..Default::default()
    })
    .await
    .expect("bridge starts")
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

    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).to_string()
    }
}

async fn raw_http(
    addr: SocketAddr,
    method: &str,
    path: &str,
    token: Option<&str>,
    body: &[u8],
) -> HttpResponse {
    let mut stream = TcpStream::connect(addr).await.expect("connect to bridge");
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
        .expect("response headers");
    let head = String::from_utf8_lossy(&response[..split]).to_string();
    let body = response[split + 4..].to_vec();
    let mut lines = head.lines();
    let status = lines
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|value| value.parse().ok())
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

async fn post_json(addr: SocketAddr, path: &str, body: Value) -> HttpResponse {
    raw_http(
        addr,
        "POST",
        path,
        Some(TOKEN),
        &serde_json::to_vec(&body).unwrap(),
    )
    .await
}

async fn export(addr: SocketAddr) -> HttpResponse {
    post_json(
        addr,
        "/api/identity/backup",
        json!({ "confirm": true, "passphrase": PASS, "label": "test backup" }),
    )
    .await
}

fn load_seed(dir: &Path) -> [u8; 32] {
    token::load_or_create_seed(&dir.join("identity.key")).expect("load identity seed")
}

fn fixture_backup(seed: &[u8; 32]) -> Vec<u8> {
    identity_backup::create_backup_with_params(
        seed,
        Identity::from_seed(seed).node_id(),
        None,
        PASS.as_bytes(),
        1_767_500_000_000,
        identity_backup::Argon2Params {
            m_cost: 8_192,
            t_cost: 2,
            p_cost: 1,
        },
    )
    .expect("create a restore fixture")
    .bytes
}

#[tokio::test]
async fn export_returns_a_portable_envelope_and_never_store_headers() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;
    let seed = load_seed(dir.path());
    let expected_node = Identity::from_seed(&seed).node_id().to_hex();

    let response = export(addr).await;
    assert_eq!(response.status, 200, "{}", response.text());
    assert_eq!(
        response.header("cache-control"),
        Some("no-store, max-age=0"),
        "backup responses must never be cached"
    );
    assert_eq!(response.header("pragma"), Some("no-cache"));

    let body = response.json();
    assert_eq!(body["format"], "OMBK1");
    assert_eq!(body["node_id"], expected_node);
    assert!(body["created_ms"].as_u64().unwrap() > 0);
    assert_eq!(body["kdf"]["name"], "argon2id");
    assert_eq!(body["kdf"]["m_cost"], 19_456);
    assert_eq!(body["kdf"]["t_cost"], 2);
    assert_eq!(body["kdf"]["p_cost"], 1);
    assert_eq!(body["kdf"]["salt"].as_str().unwrap().len(), 24);

    let backup_b64 = body["backup"].as_str().expect("backup string");
    let bytes = openmesh_bridge::json::b64_decode(backup_b64).expect("base64 backup");
    assert!(bytes.starts_with(b"OMBK1"));
    let restored = identity_backup::open_backup(&bytes, PASS.as_bytes()).expect("open export");
    assert_eq!(restored.node_id.to_hex(), expected_node);
    assert_eq!(restored.label.as_deref(), Some("test backup"));

    // The response and the activity log must never contain the seed or the passphrase.
    let seed_hex = hex::encode(seed);
    assert!(!response.text().contains(&seed_hex));
    let activity = raw_http(addr, "GET", "/api/activity?limit=20", Some(TOKEN), &[]).await;
    let activity_text = activity.text();
    assert_eq!(activity.status, 200);
    assert!(!activity_text.contains(&seed_hex));
    assert!(!activity_text.contains(PASS));
    assert!(!activity_text.contains(backup_b64));
    if let Some(last) = activity.json()["entries"]
        .as_array()
        .and_then(|entries| entries.first())
    {
        assert_eq!(last["summary"], "export identity backup (OMBK1, Argon2id)");
    }

    bridge.shutdown().await;
}

#[tokio::test]
async fn restore_writes_the_seed_and_leaves_the_running_identity_until_restart() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;
    let old_node = bridge.node_id.clone();
    let old_seed = load_seed(dir.path());

    let new_seed = [0x42u8; 32];
    let new_node = Identity::from_seed(&new_seed).node_id().to_hex();
    let backup = openmesh_bridge::json::b64(&fixture_backup(&new_seed));

    let response = post_json(
        addr,
        "/api/identity/restore",
        json!({ "confirm": true, "passphrase": PASS, "backup": backup }),
    )
    .await;
    assert_eq!(response.status, 202, "{}", response.text());
    assert_eq!(
        response.header("cache-control"),
        Some("no-store, max-age=0")
    );
    let body = response.json();
    assert_eq!(body["ok"], true);
    assert_eq!(body["node_id"], new_node);
    assert_eq!(body["restart_required"], true);

    // Deliberate restore: the running engine keeps the old identity and the snapshot is untouched.
    assert_eq!(bridge.node_id, old_node);
    assert_eq!(bridge.snapshot.read().await.node_id, old_node);
    assert_eq!(load_seed(dir.path()), new_seed);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(dir.path().join("identity.key"))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "restored seed must be owner-only");
    }
    let activity = raw_http(addr, "GET", "/api/activity?limit=5", Some(TOKEN), &[]).await;
    let text = activity.text();
    assert!(!text.contains(PASS));
    assert!(!text.contains(hex::encode(old_seed).as_str()));
    assert!(!text.contains(hex::encode(new_seed).as_str()));
    assert!(text.contains("restore identity backup"));

    // Only a restart activates the restored identity.
    bridge.shutdown().await;
    let restarted = start_bridge(dir.path()).await;
    assert_eq!(restarted.node_id, new_node);
    assert_ne!(restarted.node_id, old_node);
    restarted.shutdown().await;
}

#[tokio::test]
async fn wrong_passphrase_tampering_and_version_mismatch_are_409() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;
    let seed_before = std::fs::read(dir.path().join("identity.key")).unwrap();
    let exported = export(addr).await.json();
    let backup = exported["backup"].as_str().unwrap().to_string();
    let bytes = openmesh_bridge::json::b64_decode(&backup).unwrap();

    let wrong = post_json(
        addr,
        "/api/identity/restore",
        json!({ "confirm": true, "passphrase": "definitely wrong passphrase", "backup": backup }),
    )
    .await;
    assert_eq!(wrong.status, 409, "{}", wrong.text());
    assert_eq!(wrong.json()["code"], "wrong_passphrase_or_tampered");

    // Ciphertext tampering (last byte) and header tampering (last header byte: created_ms) both
    // fail authentication rather than silently restoring a different identity.
    let mut ciphertext_tamper = bytes.clone();
    let last = ciphertext_tamper.len() - 1;
    ciphertext_tamper[last] ^= 0x01;
    let mut header_tamper = bytes.clone();
    let header_len = u32::from_be_bytes(header_tamper[5..9].try_into().unwrap()) as usize;
    header_tamper[9 + header_len - 1] ^= 0x01;
    for tampered in [ciphertext_tamper, header_tamper] {
        let response = post_json(
            addr,
            "/api/identity/restore",
            json!({
                "confirm": true,
                "passphrase": PASS,
                "backup": openmesh_bridge::json::b64(&tampered),
            }),
        )
        .await;
        assert_eq!(response.status, 409, "{}", response.text());
        assert_eq!(response.json()["code"], "wrong_passphrase_or_tampered");
    }

    // The format version is checked before the KDF; the canonical header starts with map, "v", 1.
    let mut newer = bytes.clone();
    assert_eq!(newer[10], 0x61);
    assert_eq!(newer[11], b'v');
    assert_eq!(newer[12], 1);
    newer[12] = 2;
    let version = post_json(
        addr,
        "/api/identity/restore",
        json!({
            "confirm": true,
            "passphrase": PASS,
            "backup": openmesh_bridge::json::b64(&newer),
        }),
    )
    .await;
    assert_eq!(version.status, 409, "{}", version.text());
    assert_eq!(version.json()["code"], "unsupported_version");

    // A structurally broken envelope is a 400 (bad file), not an authentication failure.
    let mut broken = bytes.clone();
    broken[0] = b'X';
    let malformed = post_json(
        addr,
        "/api/identity/restore",
        json!({
            "confirm": true,
            "passphrase": PASS,
            "backup": openmesh_bridge::json::b64(&broken),
        }),
    )
    .await;
    assert_eq!(malformed.status, 400, "{}", malformed.text());
    assert_eq!(malformed.json()["code"], "invalid_backup");

    let garbage = post_json(
        addr,
        "/api/identity/restore",
        json!({ "confirm": true, "passphrase": PASS, "backup": "not base64!!" }),
    )
    .await;
    assert_eq!(garbage.status, 400);
    assert_eq!(garbage.json()["code"], "invalid_backup");

    // Nothing above changed the persisted or running identity.
    assert_eq!(
        std::fs::read(dir.path().join("identity.key")).unwrap(),
        seed_before
    );
    assert_eq!(bridge.node_id, exported["node_id"].as_str().unwrap());
    bridge.shutdown().await;
}

#[tokio::test]
async fn auth_confirm_size_and_passphrase_gates() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;

    let unauthorized = raw_http(
        addr,
        "POST",
        "/api/identity/backup",
        None,
        &serde_json::to_vec(&json!({ "confirm": true, "passphrase": PASS })).unwrap(),
    )
    .await;
    assert_eq!(unauthorized.status, 401);

    let unconfirmed = post_json(addr, "/api/identity/backup", json!({ "passphrase": PASS })).await;
    assert_eq!(unconfirmed.status, 400);
    assert_eq!(unconfirmed.json()["code"], "confirmation_required");

    let short = post_json(
        addr,
        "/api/identity/backup",
        json!({ "confirm": true, "passphrase": "short" }),
    )
    .await;
    assert_eq!(short.status, 400);
    assert_eq!(short.json()["code"], "bad_passphrase");

    let unknown_field = post_json(
        addr,
        "/api/identity/backup",
        json!({ "confirm": true, "passphrase": PASS, "seed": "00" }),
    )
    .await;
    assert_eq!(unknown_field.status, 400);

    // Body-level cap: a 9 KiB JSON document is rejected before parsing/Argon2.
    let oversized_body = vec![b'x'; 9 * 1024];
    let response = raw_http(
        addr,
        "POST",
        "/api/identity/backup",
        Some(TOKEN),
        &oversized_body,
    )
    .await;
    assert_eq!(response.status, 413, "{}", response.text());
    assert_eq!(response.json()["code"], "too_large");

    // A base64 envelope above the decoded `OMBK1` cap is 413, not a generic parse error.
    let oversized_backup =
        openmesh_bridge::json::b64(&vec![0u8; identity_backup::MAX_BACKUP_BYTES + 64]);
    assert!(oversized_backup.len() < 4096);
    let response = post_json(
        addr,
        "/api/identity/restore",
        json!({ "confirm": true, "passphrase": PASS, "backup": oversized_backup }),
    )
    .await;
    assert_eq!(response.status, 413, "{}", response.text());
    assert_eq!(response.json()["code"], "too_large");

    bridge.shutdown().await;
}

#[tokio::test]
async fn repeated_restore_attempts_are_rate_limited() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;
    // Valid base64 of one byte: decoding succeeds, so each attempt reaches and consumes the
    // capability's rate limiter before the envelope is rejected.
    let body = json!({ "confirm": true, "passphrase": PASS, "backup": "eA==" });
    for attempt in 0..identity_backup::RATE_LIMIT {
        let response = post_json(addr, "/api/identity/restore", body.clone()).await;
        assert_eq!(
            response.status,
            400,
            "attempt {attempt}: {}",
            response.text()
        );
    }
    let limited = post_json(addr, "/api/identity/restore", body).await;
    assert_eq!(limited.status, 429, "{}", limited.text());
    assert_eq!(limited.json()["code"], "rate_limited");
    assert!(limited.header("retry-after").is_some());
    assert!(
        limited.json()["message"]
            .as_str()
            .unwrap()
            .contains("Wait a minute")
    );
    bridge.shutdown().await;
}

#[tokio::test]
async fn export_is_rate_limited_too() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;
    for attempt in 0..identity_backup::RATE_LIMIT {
        let response = export(addr).await;
        assert_eq!(
            response.status,
            200,
            "attempt {attempt}: {}",
            response.text()
        );
    }
    let limited = export(addr).await;
    assert_eq!(limited.status, 429);
    assert_eq!(limited.json()["code"], "rate_limited");
    bridge.shutdown().await;
}

#[tokio::test]
async fn invalid_export_input_does_not_echo_the_passphrase() {
    let dir = TempDir::new().unwrap();
    let bridge = start_bridge(dir.path()).await;
    let addr = bridge.addr;
    let passphrase = "short-but-secret";
    let response = post_json(
        addr,
        "/api/identity/backup",
        json!({ "confirm": true, "passphrase": passphrase, "label": "x".repeat(80) }),
    )
    .await;
    assert_eq!(response.status, 400);
    assert!(!response.text().contains(passphrase));
    let activity = raw_http(addr, "GET", "/api/activity?limit=5", Some(TOKEN), &[]).await;
    assert!(!activity.text().contains(passphrase));
    bridge.shutdown().await;
}
