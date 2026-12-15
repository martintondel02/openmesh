//! OBB/2 (ADR 0016) in-process duplex tests.
//!
//! These exercise the opt-in `obb2` module over real tokio duplex streams: mutual identity proof,
//! allowlist/token/pin checks, downgrade refusal, sealed frame accounting and configuration.
//! They are deliberately transport-free so they neither need a network port nor touch the live
//! (OBB/1) listener.

use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncWriteExt, DuplexStream};

use openmesh_bridge::transport::backbone::obb2::{
    self, HandshakeError, HandshakeMsg, Hello, SessionError, WireRevision,
};
use openmesh_bridge::transport::backbone::{
    BackboneConfig, BackboneSigner, JoinTarget, Protocol, wire,
};
use openmesh_core::{Identity, NodeId};

const TOKEN: [u8; 32] = [0x42; 32];
const OTHER_TOKEN: [u8; 32] = [0x43; 32];
/// Short handshake timeout so negative tests do not wait the production 10 s.
const STEP: Duration = Duration::from_millis(400);

fn features() -> Vec<&'static str> {
    vec!["frames", "stats", "store_forward", "panel"]
}

fn params<'a>(
    identity: &'a BackboneSigner,
    token: Option<[u8; 32]>,
    allowlist: &'a [NodeId],
) -> obb2::ServerParams<'a> {
    obb2::ServerParams {
        identity,
        server_name: "test-backbone",
        token,
        allowlist,
        max_peers: 8,
        peers_connected: 0,
        session: 7,
        features: &[],
        ping_interval_s: 30,
        max_frame: wire::MAX_OBB_MESSAGE as u16,
        timeout: STEP,
    }
}

struct Outcome {
    client: Result<obb2::ClientSession, HandshakeError>,
    server: Result<obb2::ServerSession, HandshakeError>,
    client_io: DuplexStream,
    server_io: DuplexStream,
}

async fn handshake(
    client_identity: &Identity,
    server_identity: &Identity,
    client_token: Option<[u8; 32]>,
    expected_server: Option<NodeId>,
    server_token: Option<[u8; 32]>,
    allowlist: &[NodeId],
) -> Outcome {
    let (mut client_io, mut server_io) = tokio::io::duplex(1 << 16);
    let client_signer = BackboneSigner::new(client_identity.clone());
    let server_signer = BackboneSigner::new(server_identity.clone());
    // `features` must outlive the params borrow across the join.
    let features = features();
    let server_params = obb2::ServerParams {
        features: &features,
        ..params(&server_signer, server_token, allowlist)
    };
    let client_params = obb2::ClientParams {
        identity: &client_signer,
        app: "obb2-test",
        caps: 0,
        token: client_token,
        expected_server,
        timeout: STEP,
    };
    let (client, server) = tokio::join!(
        obb2::client_handshake(&mut client_io, &client_params),
        obb2::server_handshake(&mut server_io, &server_params),
    );
    Outcome {
        client,
        server,
        client_io,
        server_io,
    }
}

/// Split a successful outcome into sealed reader/writer pairs.
struct Sealed {
    client_writer: obb2::SealedWriter<tokio::io::WriteHalf<DuplexStream>>,
    client_reader: obb2::SealedReader<tokio::io::ReadHalf<DuplexStream>>,
    server_writer: obb2::SealedWriter<tokio::io::WriteHalf<DuplexStream>>,
    server_reader: obb2::SealedReader<tokio::io::ReadHalf<DuplexStream>>,
}

fn seal(outcome: Outcome) -> Sealed {
    let client = outcome.client.expect("client handshake");
    let server = outcome.server.expect("server handshake");
    let (client_send, client_recv) = client.keys.into_client();
    let (server_send, server_recv) = server.keys.into_server();
    let (client_reader, client_writer) = tokio::io::split(outcome.client_io);
    let (server_reader, server_writer) = tokio::io::split(outcome.server_io);
    Sealed {
        client_writer: obb2::SealedWriter::new(client_writer, client_send),
        client_reader: obb2::SealedReader::new(client_reader, client_recv),
        server_writer: obb2::SealedWriter::new(server_writer, server_send),
        server_reader: obb2::SealedReader::new(server_reader, server_recv),
    }
}

async fn successful_pair() -> (Sealed, Identity, Identity) {
    let client_id = Identity::from_seed(&[1u8; 32]);
    let server_id = Identity::from_seed(&[2u8; 32]);
    let outcome = handshake(
        &client_id,
        &server_id,
        Some(TOKEN),
        Some(server_id.node_id()),
        Some(TOKEN),
        &[],
    )
    .await;
    assert!(outcome.client.is_ok(), "client handshake");
    assert!(outcome.server.is_ok(), "server handshake");
    (seal(outcome), client_id, server_id)
}

#[tokio::test]
async fn v2_mutual_auth_and_sealed_frames() {
    let (mut sealed, _, _) = successful_pair().await;

    sealed.client_writer.send_frame(b"omp-frame").await.unwrap();
    match sealed.server_reader.recv().await.unwrap() {
        Some(wire::WireMessage::Frame(frame)) => assert_eq!(frame, b"omp-frame"),
        other => panic!("expected a frame, got {other:?}"),
    }

    sealed.server_writer.send_frame(b"reply").await.unwrap();
    match sealed.client_reader.recv().await.unwrap() {
        Some(wire::WireMessage::Frame(frame)) => assert_eq!(frame, b"reply"),
        other => panic!("expected a frame, got {other:?}"),
    }

    sealed
        .client_writer
        .send_control(&wire::ControlMsg::Close {
            reason: "done".into(),
        })
        .await
        .unwrap();
    match sealed.server_reader.recv().await.unwrap() {
        Some(wire::WireMessage::Control(wire::ControlMsg::Close { reason })) => {
            assert_eq!(reason, "done")
        }
        other => panic!("expected close, got {other:?}"),
    }

    // Clean close: shutting down the writer half gives the peer a clean EOF.
    sealed.client_writer.shutdown().await.unwrap();
    assert!(sealed.server_reader.recv().await.unwrap().is_none());
}

#[tokio::test]
async fn v2_missing_token_is_refused_on_both_sides() {
    let client_id = Identity::from_seed(&[1u8; 32]);
    let server_id = Identity::from_seed(&[2u8; 32]);
    let client_signer = BackboneSigner::new(client_id.clone());

    // Client refuses to even start without a bootstrap token.
    let (mut client_io, _server_io) = tokio::io::duplex(1 << 16);
    let client_params = obb2::ClientParams {
        identity: &client_signer,
        app: "obb2-test",
        caps: 0,
        token: None,
        expected_server: Some(server_id.node_id()),
        timeout: STEP,
    };
    let error = obb2::client_handshake(&mut client_io, &client_params)
        .await
        .unwrap_err();
    assert!(
        matches!(error, HandshakeError::MissingToken),
        "got {error:?}"
    );

    // A server configured without a token refuses the v2 handshake (no tokenless open mode).
    let outcome = handshake(
        &client_id,
        &server_id,
        Some(TOKEN),
        Some(server_id.node_id()),
        None,
        &[],
    )
    .await;
    assert!(
        matches!(outcome.server, Err(HandshakeError::AuthFailed(ref r)) if r.starts_with("bad_token")),
        "server: {:?}",
        outcome.server
    );
    assert!(
        matches!(outcome.client, Err(HandshakeError::AuthFailed(ref r)) if r.starts_with("bad_token")),
        "client: {:?}",
        outcome.client
    );
}

#[tokio::test]
async fn v2_wrong_token_is_refused() {
    let client_id = Identity::from_seed(&[1u8; 32]);
    let server_id = Identity::from_seed(&[2u8; 32]);
    let outcome = handshake(
        &client_id,
        &server_id,
        Some(OTHER_TOKEN),
        Some(server_id.node_id()),
        Some(TOKEN),
        &[],
    )
    .await;
    assert!(matches!(
        outcome.client,
        Err(HandshakeError::AuthFailed(ref reason)) if reason.starts_with("bad_token")
    ));
    assert!(matches!(
        outcome.server,
        Err(HandshakeError::AuthFailed(ref reason)) if reason.starts_with("bad_token")
    ));
}

#[tokio::test]
async fn v2_claimed_node_spoof_is_rejected() {
    // The attacker has a valid identity but claims the allowlisted victim's node id.
    let victim = Identity::from_seed(&[3u8; 32]);
    let attacker = Identity::from_seed(&[4u8; 32]);
    let server_id = Identity::from_seed(&[2u8; 32]);
    let eph = Identity::generate();
    let hello = HandshakeMsg::Hello(Hello {
        proto: obb2::OBB2_PROTO.to_string(),
        v: obb2::OBB2_VERSION,
        node_id: victim.node_id().0.to_vec(),
        app: "spoof".to_string(),
        nonce: [9u8; 32].to_vec(),
        caps: 0,
        identity: attacker.public().to_bytes().to_vec(),
        eph: eph.public().to_bytes().to_vec(),
        versions: vec![obb2::OBB2_VERSION],
    });
    let cbor = obb2::encode_handshake_message(&hello).unwrap();
    let (mut client_io, mut server_io) = tokio::io::duplex(1 << 16);
    wire::write_raw_message(&mut client_io, wire::KIND_CONTROL, &cbor)
        .await
        .unwrap();
    let allowlist = [victim.node_id()];
    let server_signer = BackboneSigner::new(server_id.clone());
    let server_params = params(&server_signer, Some(TOKEN), &allowlist);
    let (server, reply) = tokio::join!(
        obb2::server_handshake(&mut server_io, &server_params),
        wire::read_raw_message(&mut client_io),
    );
    assert!(
        matches!(server, Err(HandshakeError::BadIdentity)),
        "server: {server:?}"
    );
    let reply = reply.unwrap().expect("auth_failed reply");
    let reply = obb2::decode_handshake_message(&reply.payload).unwrap();
    assert!(
        matches!(&reply, HandshakeMsg::AuthFailed { reason } if reason == "bad_identity"),
        "reply: {reply:?}"
    );
}

#[tokio::test]
async fn v2_non_allowlisted_peer_is_rejected() {
    let client_id = Identity::from_seed(&[1u8; 32]);
    let server_id = Identity::from_seed(&[2u8; 32]);
    let allowlist = [Identity::from_seed(&[5u8; 32]).node_id()];
    let outcome = handshake(
        &client_id,
        &server_id,
        Some(TOKEN),
        Some(server_id.node_id()),
        Some(TOKEN),
        &allowlist,
    )
    .await;
    assert!(matches!(
        outcome.client,
        Err(HandshakeError::AuthFailed(ref reason)) if reason.starts_with("not_allowlisted")
    ));
    assert!(matches!(
        outcome.server,
        Err(HandshakeError::AuthFailed(ref reason)) if reason.starts_with("not_allowlisted")
    ));
}

#[tokio::test]
async fn v2_allowlisted_peer_is_accepted() {
    let client_id = Identity::from_seed(&[1u8; 32]);
    let server_id = Identity::from_seed(&[2u8; 32]);
    let allowlist = [client_id.node_id()];
    let outcome = handshake(
        &client_id,
        &server_id,
        Some(TOKEN),
        Some(server_id.node_id()),
        Some(TOKEN),
        &allowlist,
    )
    .await;
    let server = outcome.server.expect("allowlisted server handshake");
    assert_eq!(server.client.node_id, client_id.node_id());
    assert_eq!(server.client.session, 7);
    assert!(outcome.client.is_ok());
}

#[tokio::test]
async fn v2_pinning_is_mandatory_and_mismatch_is_fatal() {
    let client_id = Identity::from_seed(&[1u8; 32]);
    let server_id = Identity::from_seed(&[2u8; 32]);

    let client_signer = BackboneSigner::new(client_id.clone());
    // No pin: the client refuses before connecting, and `auto` must not downgrade this.
    let (mut client_io, _server_io) = tokio::io::duplex(1 << 16);
    let params = obb2::ClientParams {
        identity: &client_signer,
        app: "obb2-test",
        caps: 0,
        token: Some(TOKEN),
        expected_server: None,
        timeout: STEP,
    };
    let error = obb2::client_handshake(&mut client_io, &params)
        .await
        .unwrap_err();
    assert!(matches!(error, HandshakeError::PinRequired));
    assert!(!obb2::allows_v1_fallback(&error));

    // Wrong pin: the client refuses the server's proof even though the handshake is otherwise valid.
    let wrong = Identity::from_seed(&[7u8; 32]).node_id();
    let outcome = handshake(
        &client_id,
        &server_id,
        Some(TOKEN),
        Some(wrong),
        Some(TOKEN),
        &[],
    )
    .await;
    assert!(
        matches!(outcome.client, Err(HandshakeError::PinMismatch { .. })),
        "client: {:?}",
        outcome.client
    );
    if let Err(error) = &outcome.client {
        assert!(!obb2::allows_v1_fallback(error));
    }
}

#[tokio::test]
async fn v2_downgrade_to_v1_challenge_is_refused() {
    let client_id = Identity::from_seed(&[1u8; 32]);
    let server_id = Identity::from_seed(&[2u8; 32]);
    let (mut client_io, mut server_io) = tokio::io::duplex(1 << 16);
    // A server that answers a v2 hello with the OBB/1 challenge must not be followed.
    wire::write_control(
        &mut server_io,
        &wire::ControlMsg::Challenge {
            node_id: server_id.node_id().0.to_vec(),
            nonce: vec![0u8; 16],
            auth: "hmac-sha256".to_string(),
            server: "legacy".to_string(),
        },
    )
    .await
    .unwrap();
    let client_signer = BackboneSigner::new(client_id.clone());
    let params = obb2::ClientParams {
        identity: &client_signer,
        app: "obb2-test",
        caps: 0,
        token: Some(TOKEN),
        expected_server: Some(server_id.node_id()),
        timeout: STEP,
    };
    let error = obb2::client_handshake(&mut client_io, &params)
        .await
        .unwrap_err();
    assert!(matches!(error, HandshakeError::Downgrade));
    // A downgrade is the one case an `auto` client may retry over OBB/1, never a v2 client.
    assert!(obb2::allows_v1_fallback(&error));
}

#[tokio::test]
async fn v2_server_refuses_v1_but_auto_accepts_it() {
    let v1_client = Identity::from_seed(&[1u8; 32]);
    let server_id = Identity::from_seed(&[2u8; 32]);

    // v2 listener: an OBB/1 hello is refused with `unsupported_version`.
    let (mut client_io, mut server_io) = tokio::io::duplex(1 << 16);
    wire::write_control(
        &mut client_io,
        &wire::ControlMsg::Hello {
            proto: wire::OBB_PROTO.to_string(),
            v: wire::OBB_VERSION,
            node_id: v1_client.node_id().0.to_vec(),
            app: "legacy".to_string(),
            nonce: vec![1u8; 16],
            caps: 0,
        },
    )
    .await
    .unwrap();
    let server_signer = BackboneSigner::new(server_id.clone());
    let server_params = params(&server_signer, Some(TOKEN), &[]);
    let (server, reply) = tokio::join!(
        obb2::server_handshake(&mut server_io, &server_params),
        wire::read_message(&mut client_io),
    );
    assert!(
        matches!(server, Err(HandshakeError::AuthFailed(ref reason)) if reason.starts_with("unsupported_version")),
        "server: {server:?}, reply: {reply:?}"
    );
    assert!(
        matches!(
            &reply,
            Ok(Some(wire::WireMessage::Control(
                wire::ControlMsg::AuthFailed { reason }
            ))) if reason == "unsupported_version"
        ),
        "reply: {reply:?}"
    );

    // Policy table: v1 accepts only v1, v2 only v2, auto both.
    assert!(obb2::accepts(Protocol::V1, WireRevision::V1));
    assert!(!obb2::accepts(Protocol::V1, WireRevision::V2));
    assert!(obb2::accepts(Protocol::V2, WireRevision::V2));
    assert!(!obb2::accepts(Protocol::V2, WireRevision::V1));
    assert!(obb2::accepts(Protocol::Auto, WireRevision::V1));
    assert!(obb2::accepts(Protocol::Auto, WireRevision::V2));

    // auto accepts an OBB/1 peer through the same dispatch the accept loop uses.
    let (mut client_io, mut server_io) = tokio::io::duplex(1 << 16);
    let client_params = wire::ClientHandshakeParams {
        node_id: v1_client.node_id(),
        app: "legacy",
        caps: 0,
        token: Some(TOKEN),
        timeout: STEP,
    };
    let v1_params = wire::ServerHandshakeParams {
        node_id: server_id.node_id(),
        server_name: "test-backbone",
        auth: wire::AuthMode::Token,
        token: Some(TOKEN),
        allowlist: &[],
        max_peers: 8,
        peers_connected: 0,
        session: 7,
        timeout: STEP,
    };
    let server_fut = async {
        let raw = wire::read_raw_message(&mut server_io)
            .await
            .unwrap()
            .expect("hello");
        let hello = match obb2::classify_hello(&raw.payload).unwrap() {
            obb2::HelloRevision::V1(hello) => hello,
            obb2::HelloRevision::V2(_) => panic!("expected a v1 hello"),
        };
        wire::server_handshake_with_hello(&mut server_io, &v1_params, hello).await
    };
    let (client, server) = tokio::join!(
        wire::client_handshake(&mut client_io, &client_params),
        server_fut,
    );
    assert!(client.is_ok(), "v1 client: {client:?}");
    assert!(server.is_ok(), "v1 server: {server:?}");
}

#[tokio::test]
async fn v2_replay_of_previous_handshake_is_rejected() {
    let client_id = Identity::from_seed(&[1u8; 32]);
    let server_id = Identity::from_seed(&[2u8; 32]);
    let allowlist: [NodeId; 0] = [];
    let client_signer = BackboneSigner::new(client_id.clone());
    let server_signer = BackboneSigner::new(server_id.clone());

    // Relay the handshake and record the two client messages (hello + proof).
    let (mut client_io, proxy_client) = tokio::io::duplex(1 << 16);
    let (proxy_server, mut server_io) = tokio::io::duplex(1 << 16);
    let relay = tokio::spawn(record_client_records(proxy_client, proxy_server, false));
    let features = features();
    let server_params = obb2::ServerParams {
        features: &features,
        ..params(&server_signer, Some(TOKEN), &allowlist)
    };
    let client_params = obb2::ClientParams {
        identity: &client_signer,
        app: "obb2-test",
        caps: 0,
        token: Some(TOKEN),
        expected_server: Some(server_id.node_id()),
        timeout: STEP,
    };
    let (client, server) = tokio::join!(
        obb2::client_handshake(&mut client_io, &client_params),
        obb2::server_handshake(&mut server_io, &server_params),
    );
    assert!(client.is_ok() && server.is_ok());
    drop(client_io);
    drop(server_io);
    let records = relay.await.expect("relay task");
    assert_eq!(records.len(), 2, "client sends hello then proof");

    // Replay the recorded hello+proof into a fresh connection: the fresh server nonce and
    // ephemeral key make the old token MAC and signature invalid.
    let (mut replay_client, mut replay_server) = tokio::io::duplex(1 << 16);
    let server_params = params(&server_signer, Some(TOKEN), &allowlist);
    let replay = async {
        replay_client.write_all(&records[0]).await.unwrap();
        let _challenge = wire::read_raw_message(&mut replay_client)
            .await
            .unwrap()
            .expect("challenge");
        replay_client.write_all(&records[1]).await.unwrap();
        wire::read_raw_message(&mut replay_client)
            .await
            .unwrap()
            .expect("auth_failed")
    };
    let (server, reply) = tokio::join!(
        obb2::server_handshake(&mut replay_server, &server_params),
        replay
    );
    assert!(matches!(
        server,
        Err(HandshakeError::AuthFailed(ref reason)) if reason.starts_with("bad_token")
    ));
    let reply = obb2::decode_handshake_message(&reply.payload).unwrap();
    assert!(
        matches!(&reply, HandshakeMsg::AuthFailed { reason } if reason == "bad_token"),
        "reply: {reply:?}"
    );
}

#[tokio::test]
async fn v2_tampered_proof_is_rejected() {
    let client_id = Identity::from_seed(&[1u8; 32]);
    let server_id = Identity::from_seed(&[2u8; 32]);
    let allowlist: [NodeId; 0] = [];
    let client_signer = BackboneSigner::new(client_id.clone());
    let server_signer = BackboneSigner::new(server_id.clone());
    let (mut client_io, proxy_client) = tokio::io::duplex(1 << 16);
    let (proxy_server, mut server_io) = tokio::io::duplex(1 << 16);
    let relay = tokio::spawn(record_client_records(proxy_client, proxy_server, true));
    let features = features();
    let server_params = obb2::ServerParams {
        features: &features,
        ..params(&server_signer, Some(TOKEN), &allowlist)
    };
    let client_params = obb2::ClientParams {
        identity: &client_signer,
        app: "obb2-test",
        caps: 0,
        token: Some(TOKEN),
        expected_server: Some(server_id.node_id()),
        timeout: STEP,
    };
    let (client, server) = tokio::join!(
        obb2::client_handshake(&mut client_io, &client_params),
        obb2::server_handshake(&mut server_io, &server_params),
    );
    assert!(
        matches!(client, Err(HandshakeError::AuthFailed(ref reason)) if reason.starts_with("bad_signature")),
        "client: {client:?}"
    );
    assert!(
        matches!(server, Err(HandshakeError::AuthFailed(ref reason)) if reason.starts_with("bad_signature")),
        "server: {server:?}"
    );
    drop(client_io);
    drop(server_io);
    let _ = relay.await;
}

/// Bidirectional relay: records client→server records forward to the server, optionally corrupting
/// the client proof (the second client message).
async fn record_client_records(
    proxy_client: DuplexStream,
    proxy_server: DuplexStream,
    tamper_proof: bool,
) -> Vec<Vec<u8>> {
    let (mut client_read, mut client_write) = tokio::io::split(proxy_client);
    let (mut server_read, mut server_write) = tokio::io::split(proxy_server);
    let server_to_client = tokio::spawn(async move {
        let _ = tokio::io::copy(&mut server_read, &mut client_write).await;
    });
    let mut records = Vec::new();
    loop {
        let mut header = [0u8; 2];
        if client_read.read_exact(&mut header).await.is_err() {
            break;
        }
        let len = u16::from_be_bytes(header) as usize;
        let mut payload = vec![0u8; len];
        if client_read.read_exact(&mut payload).await.is_err() {
            break;
        }
        let mut record = Vec::with_capacity(2 + len);
        record.extend_from_slice(&header);
        record.extend_from_slice(&payload);
        if tamper_proof && records.len() == 1 && payload[0] == wire::KIND_CONTROL {
            record = tamper_proof_record(&payload);
        }
        records.push(record.clone());
        if server_write.write_all(&record).await.is_err() {
            break;
        }
        let _ = server_write.flush().await;
    }
    server_to_client.abort();
    records
}

fn tamper_proof_record(payload: &[u8]) -> Vec<u8> {
    let mut message = obb2::decode_handshake_message(&payload[1..]).expect("proof cbor");
    if let HandshakeMsg::Proof(ref mut proof) = message {
        proof.signature[0] ^= 0xff;
    }
    let cbor = obb2::encode_handshake_message(&message).expect("re-encode proof");
    let len = cbor.len() + 1;
    let mut record = Vec::with_capacity(2 + len);
    record.extend_from_slice(&(len as u16).to_be_bytes());
    record.push(payload[0]);
    record.extend_from_slice(&cbor);
    record
}

#[tokio::test]
async fn v2_sealed_counter_replay_and_reorder_are_rejected() {
    // Replay: the same record twice is a replayed counter.
    let (mut sealed, _, _) = successful_pair().await;
    let record = sealed
        .client_writer
        .seal_record(&wire::encode_frame(b"once").unwrap())
        .unwrap();
    sealed
        .client_writer
        .write_raw_record(&record)
        .await
        .unwrap();
    assert!(matches!(
        sealed.server_reader.recv().await,
        Ok(Some(wire::WireMessage::Frame(frame))) if frame == b"once"
    ));
    sealed
        .client_writer
        .write_raw_record(&record)
        .await
        .unwrap();
    assert!(matches!(
        sealed.server_reader.recv().await,
        Err(SessionError::Replay {
            expected: 1,
            got: 0
        })
    ));

    // Reorder: counter 1 before counter 0.
    let (mut sealed, _, _) = successful_pair().await;
    let first = sealed
        .client_writer
        .seal_record(&wire::encode_frame(b"first").unwrap())
        .unwrap();
    let second = sealed
        .client_writer
        .seal_record(&wire::encode_frame(b"second").unwrap())
        .unwrap();
    sealed
        .client_writer
        .write_raw_record(&second)
        .await
        .unwrap();
    assert!(matches!(
        sealed.server_reader.recv().await,
        Err(SessionError::Reorder {
            expected: 0,
            got: 1
        })
    ));
    let _ = first;
}

#[tokio::test]
async fn v2_sealed_tamper_and_truncation_are_rejected() {
    // Tamper: flip one ciphertext byte.
    let (mut sealed, _, _) = successful_pair().await;
    let mut record = sealed
        .client_writer
        .seal_record(&wire::encode_frame(b"tamper").unwrap())
        .unwrap();
    let last = record.len() - 1;
    record[last] ^= 0x01;
    sealed
        .client_writer
        .write_raw_record(&record)
        .await
        .unwrap();
    assert!(matches!(
        sealed.server_reader.recv().await,
        Err(SessionError::Tamper)
    ));

    // Truncation: a sealed payload shorter than counter + AEAD tag.
    let (mut sealed, _, _) = successful_pair().await;
    let payload = vec![0u8; 8 + openmesh_core::crypto::TAG_LEN - 1];
    let mut record = Vec::with_capacity(3 + payload.len());
    record.extend_from_slice(&((payload.len() + 1) as u16).to_be_bytes());
    record.push(obb2::KIND_SEALED);
    record.extend_from_slice(&payload);
    sealed
        .client_writer
        .write_raw_record(&record)
        .await
        .unwrap();
    assert!(matches!(
        sealed.server_reader.recv().await,
        Err(SessionError::Truncated)
    ));
}

#[tokio::test]
async fn v2_idle_timeout_and_clean_eof() {
    let (mut sealed, _, _) = successful_pair().await;
    assert!(matches!(
        sealed
            .server_reader
            .recv_timeout(Duration::from_millis(30))
            .await,
        Err(SessionError::Timeout)
    ));
    // The session is still usable after an idle read timed out in the caller (no state change).
    sealed
        .client_writer
        .send_frame(b"after-idle")
        .await
        .unwrap();
    assert!(matches!(
        sealed.server_reader.recv().await,
        Ok(Some(wire::WireMessage::Frame(frame))) if frame == b"after-idle"
    ));
    sealed.client_writer.shutdown().await.unwrap();
    assert!(sealed.server_reader.recv().await.unwrap().is_none());
}

#[test]
fn config_protocol_defaults_parse_and_serialize() {
    assert_eq!(Protocol::default(), Protocol::V1);
    let config = BackboneConfig::default();
    assert_eq!(config.protocol, "v1");
    assert_eq!(config.protocol(), Protocol::V1);
    let json = serde_json::to_value(&config).unwrap();
    assert_eq!(json["protocol"], "v1");

    // Legacy files without the key keep working.
    let legacy: BackboneConfig = serde_json::from_str(r#"{"enabled":true,"port":9443}"#).unwrap();
    assert_eq!(legacy.protocol(), Protocol::V1);

    let v2: BackboneConfig = serde_json::from_str(r#"{"enabled":true,"protocol":"v2"}"#).unwrap();
    assert_eq!(v2.protocol(), Protocol::V2);
    let auto: BackboneConfig =
        serde_json::from_str(r#"{"enabled":true,"protocol":"auto"}"#).unwrap();
    assert_eq!(auto.protocol(), Protocol::Auto);

    // Unknown persisted values do not invalidate the file and never select OBB/2.
    let unknown = BackboneConfig {
        protocol: "v9".to_string(),
        ..BackboneConfig::default()
    };
    assert_eq!(unknown.protocol(), Protocol::V1);

    // The connection string carries the revision; v1 stays byte-identical.
    let connection = wire::ConnectionString {
        host: "mesh.example.org".into(),
        port: 9443,
        token: Some("token".into()),
        node: Some(NodeId::new([1, 2, 3, 4, 5, 6, 7, 8])),
        name: None,
        protocol: Protocol::V1,
    };
    let text = wire::format_connection_string(&connection);
    assert!(text.ends_with("&v=1"), "v1 connection string: {text}");
    assert_eq!(wire::parse_connection_string(&text).unwrap(), connection);

    for protocol in [Protocol::V2, Protocol::Auto] {
        let connection = wire::ConnectionString {
            protocol,
            ..connection.clone()
        };
        let text = wire::format_connection_string(&connection);
        assert!(text.ends_with(&format!("&v={}", protocol.as_wire_version())));
        assert_eq!(wire::parse_connection_string(&text).unwrap(), connection);
    }

    let token = wire::generate_token();
    let url = format!(
        "openmesh://backbone?host=mesh.example.org&port=9443&token={token}&node=0102030405060708&v=2"
    );
    let target = JoinTarget::from_url(&url).unwrap();
    assert_eq!(target.connection.protocol, Protocol::V2);
    assert!(
        wire::parse_connection_string("openmesh://backbone?host=mesh.example.org&port=9443&v=v9")
            .is_err()
    );
}
