//! Backbone outbound link loop (`openmesh-bridge join <openmesh://backbone?...>` and the
//! `backbone-links.json` multi-link list).
//!
//! Keeps one persistent authenticated TCP link per configured backbone and reconnects with
//! exponential backoff (plus jitter) whenever the link drops. Several links may run at once; the
//! engine's `(src, seq)` dedup suppresses frames that arrive over more than one path.
//!
//! ## OBB revision policy (`BACKBONE.md` §3b.1)
//!
//! * `v=1` (default): the unchanged OBB/1 token handshake.
//! * `v=2`: OBB/2 only. Requires a bootstrap token and `node=` (the server pin); a v2 client that
//!   receives an OBB/1 challenge refuses the connection instead of downgrading.
//! * `v=auto`: the migration mode. Prefer OBB/2, and retry **once** over OBB/1 only when the peer
//!   demonstrably does not speak OBB/2 (`unsupported_version`, `server_full`, a clean EOF, or a
//!   v1 challenge/downgrade answer).
//!   Pin, identity, signature, token and allowlist failures are never retried over OBB/1. Without
//!   both a token and a `node=` pin the link cannot attempt OBB/2 and uses OBB/1 directly; that is
//!   a local configuration fact, logged once per attempt, not an attacker-controlled downgrade.

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::watch;

use openmesh_core::NodeId;

use super::obb2::{self, ClientParams, HandshakeError, SealedReader, SealedWriter};
use super::wire::{self, ClientHandshakeParams};
use super::{
    BackboneManager, ClientLink, PeerDirection, Protocol, SessionReader, SessionWriter, WireError,
};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// A fully negotiated link, before it is published as a peer session.
struct Established {
    node_id: NodeId,
    name: String,
    auth: &'static str,
    ping_interval_s: u16,
    remote: String,
    reader: SessionReader,
    writer: SessionWriter,
}

/// OBB/2 failure, including whether `auto` may retry this target over OBB/1.
struct V2Failure {
    message: String,
    fallback_allowed: bool,
}

fn v2_failure(error: HandshakeError) -> V2Failure {
    V2Failure {
        fallback_allowed: obb2::allows_v1_fallback(&error),
        message: format!("OBB/2 handshake failed: {error}"),
    }
}

/// Run one outbound link's reconnect loop until the link stop flag or bridge shutdown fires.
pub async fn client_loop(
    manager: Arc<BackboneManager>,
    link: Arc<ClientLink>,
    mut shutdown: watch::Receiver<bool>,
) {
    let join = &link.target;
    let protocol = join.connection.protocol;
    let mut backoff = join.reconnect_min_ms;
    let address = join.connection.authority();

    if join.connection.token.is_some() && join.token_key.is_none() {
        // A configured token that does not decode to 32 bytes can never authenticate; treat it
        // as a configuration error instead of silently connecting in a weaker mode.
        link.note_error("backbone token is not a valid base64url 32-byte key".to_string());
        link.mark_disconnected();
        manager.on_link_loop_exit(&link).await;
        return;
    }
    // OBB/2 cannot be attempted without a bootstrap token and a pinned server identity. Refuse
    // an explicit `v=2` link up front rather than falling back to OBB/1.
    if protocol == Protocol::V2 && (join.token_key.is_none() || join.connection.node.is_none()) {
        link.note_error(
            "OBB/2 requires both a bootstrap token and node=<server node id> (server pin)"
                .to_string(),
        );
        link.mark_disconnected();
        manager.on_link_loop_exit(&link).await;
        return;
    }
    if protocol == Protocol::Auto && (join.token_key.is_none() || join.connection.node.is_none()) {
        tracing::warn!(
            link = %link.name,
            "backbone link is v=auto but has no token and/or no node= pin; OBB/2 cannot be \
             attempted, so this link uses OBB/1"
        );
    }

    loop {
        if link.stop.load(Ordering::Relaxed) || *shutdown.borrow() {
            break;
        }
        link.begin_attempt();
        let result = match protocol {
            Protocol::V1 => match connect(&address).await {
                Ok(stream) => handshake_v1(&manager, &link, stream).await,
                Err(error) => Err(error),
            },
            Protocol::V2 => match connect(&address).await {
                Ok(stream) => handshake_v2(&manager, &link, stream)
                    .await
                    .map_err(|failure| failure.message),
                Err(error) => Err(error),
            },
            Protocol::Auto => auto_attempt(&manager, &link, &address).await,
        };
        match result {
            Ok(established) => {
                backoff = join.reconnect_min_ms;
                link.mark_connected();
                let auth = established.auth;
                let (peer, outbound_rx) = manager
                    .make_peer(
                        established.node_id,
                        established.name.clone(),
                        PeerDirection::Outbound,
                        Some(link.name.clone()),
                        established.remote,
                        auth.to_string(),
                        "backbone-server".to_string(),
                    )
                    .await;
                manager.publish_peer(peer.clone()).await;
                tracing::info!(
                    backbone = %established.node_id,
                    name = %established.name,
                    link = %link.name,
                    auth,
                    "backbone outbound link established"
                );
                let shutdown = manager.shutdown_receiver();
                super::run_session(
                    manager.clone(),
                    peer,
                    established.reader,
                    established.writer,
                    outbound_rx,
                    established.ping_interval_s,
                    shutdown,
                )
                .await;
                link.mark_disconnected();
            }
            Err(error) => {
                link.note_error(error);
            }
        }
        if link.stop.load(Ordering::Relaxed) || *shutdown.borrow() {
            break;
        }
        let jitter = rand::random::<u64>() % (backoff / 4 + 1);
        tokio::select! {
            _ = shutdown.changed() => break,
            _ = tokio::time::sleep(Duration::from_millis(backoff + jitter)) => {}
        }
        backoff = backoff
            .saturating_mul(2)
            .min(join.reconnect_max_ms.max(backoff));
    }
    link.mark_disconnected();
    manager.on_link_loop_exit(&link).await;
    tracing::debug!(link = %link.name, "backbone outbound link loop stopped");
}

async fn connect(address: &str) -> Result<TcpStream, String> {
    match tokio::time::timeout(CONNECT_TIMEOUT, TcpStream::connect(address)).await {
        Ok(Ok(stream)) => Ok(stream),
        Ok(Err(error)) => Err(format!("cannot reach backbone {address}: {error}")),
        Err(_) => Err(format!("cannot reach backbone {address}: timeout")),
    }
}

/// `auto` migration mode: prefer OBB/2, retry once over OBB/1 only for a peer that does not speak
/// OBB/2. This is the only place a v1 handshake can follow a v2 attempt.
async fn auto_attempt(
    manager: &Arc<BackboneManager>,
    link: &ClientLink,
    address: &str,
) -> Result<Established, String> {
    let join = &link.target;
    let can_attempt_v2 = join.token_key.is_some() && join.connection.node.is_some();
    if !can_attempt_v2 {
        let stream = connect(address).await?;
        return handshake_v1(manager, link, stream).await;
    }
    let stream = connect(address).await?;
    match handshake_v2(manager, link, stream).await {
        Ok(established) => Ok(established),
        Err(failure) if failure.fallback_allowed => {
            tracing::info!(
                link = %link.name,
                error = %failure.message,
                "peer does not speak OBB/2; retrying once over OBB/1 (auto migration mode)"
            );
            let stream = connect(address).await?;
            handshake_v1(manager, link, stream)
                .await
                .map_err(|error| format!("OBB/2 unavailable and OBB/1 fallback failed: {error}"))
        }
        Err(failure) => Err(failure.message),
    }
}

async fn handshake_v1(
    manager: &Arc<BackboneManager>,
    link: &ClientLink,
    mut stream: TcpStream,
) -> Result<Established, String> {
    let join = &link.target;
    let params = ClientHandshakeParams {
        node_id: manager.own_node_id(),
        app: &join.app,
        caps: 0,
        token: join.token_key,
        timeout: HANDSHAKE_TIMEOUT,
    };
    let welcome = match wire::client_handshake(&mut stream, &params).await {
        Ok(welcome) => welcome,
        Err(WireError::AuthFailed(reason)) => {
            return Err(format!("backbone auth failed: {reason}"));
        }
        Err(error) => return Err(format!("backbone handshake failed: {error}")),
    };
    if let Some(expected) = join.connection.node {
        if expected != welcome.node_id {
            // `node=` in the connection string pins the expected backbone identity. Refuse
            // before registering the peer or relaying any frames.
            tracing::warn!(
                link = %link.name,
                expected = %expected,
                got = %welcome.node_id,
                "backbone identity does not match the configured node pin"
            );
            return Err(format!(
                "backbone identity mismatch: expected {}, got {}",
                expected.to_hex(),
                welcome.node_id.to_hex()
            ));
        }
    }
    let remote = stream
        .peer_addr()
        .map(|addr| addr.to_string())
        .unwrap_or_else(|_| join.connection.authority());
    let auth = if join.connection.token.is_some() {
        "token"
    } else {
        "open"
    };
    let (read_half, write_half) = stream.into_split();
    Ok(Established {
        node_id: welcome.node_id,
        name: welcome.name,
        auth,
        ping_interval_s: welcome.ping_interval_s,
        remote,
        reader: SessionReader::V1(read_half),
        writer: SessionWriter::V1(write_half),
    })
}

async fn handshake_v2(
    manager: &Arc<BackboneManager>,
    link: &ClientLink,
    mut stream: TcpStream,
) -> Result<Established, V2Failure> {
    let join = &link.target;
    if join.token_key.is_none() {
        return Err(V2Failure {
            message: "OBB/2 requires a bootstrap token".to_string(),
            fallback_allowed: false,
        });
    }
    if join.connection.node.is_none() {
        return Err(V2Failure {
            message: "OBB/2 requires node=<server node id> to pin the server identity".to_string(),
            fallback_allowed: false,
        });
    }
    let params = ClientParams {
        identity: manager.signing_identity(),
        app: &join.app,
        caps: 0,
        token: join.token_key,
        expected_server: join.connection.node,
        timeout: HANDSHAKE_TIMEOUT,
    };
    let session = obb2::client_handshake(&mut stream, &params)
        .await
        .map_err(v2_failure)?;
    let remote = stream
        .peer_addr()
        .map(|addr| addr.to_string())
        .unwrap_or_else(|_| join.connection.authority());
    let (read_half, write_half) = stream.into_split();
    let (send, recv) = session.keys.into_client();
    Ok(Established {
        node_id: session.server.node_id,
        name: session.server.name,
        auth: "obb/2",
        ping_interval_s: session.server.ping_interval_s,
        remote,
        reader: SessionReader::V2(SealedReader::new(read_half, recv)),
        writer: SessionWriter::V2(SealedWriter::new(write_half, send)),
    })
}
