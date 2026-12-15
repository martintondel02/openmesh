//! Backbone server listener: accept loop, per-IP rate limiting, protocol-selecting handshake and
//! sessions.
//!
//! `protocol: "v1"` (the default) takes the unchanged OBB/1 path: the listener calls
//! [`wire::server_handshake`] exactly as before, so its bytes are unchanged. `protocol: "v2"`
//! performs an OBB/2 handshake on every accepted connection and refuses an OBB/1 hello with
//! `auth_failed: unsupported_version`. `protocol: "auto"` decodes the first hello and dispatches
//! once: an `obb/2` hello runs OBB/2, a legacy hello runs OBB/1. There is no in-band fallback
//! after a v2 hello; a peer that fails OBB/2 is refused, not downgraded (`BACKBONE.md` §3b.1).

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::obb2::{self, HandshakeError, HelloRevision, SealedReader, SealedWriter, ServerParams};
use super::wire::{self, ServerHandshakeParams};
use super::{
    BackboneManager, ControlMsg, PeerDirection, PendingHandshakeGuard, Protocol,
    ServerHandshakeConfig, SessionReader, SessionWriter, WireError,
};

/// Handshake step timeout (`BACKBONE.md` §3).
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Accept inbound backbone connections until the listener generation is stopped.
pub async fn accept_loop(
    manager: Arc<BackboneManager>,
    listener: TcpListener,
    mut stop: watch::Receiver<bool>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        let accepted = tokio::select! {
            _ = stop.changed() => break,
            _ = shutdown.changed() => break,
            accepted = listener.accept() => accepted,
        };
        let Ok((stream, addr)) = accepted else {
            continue;
        };
        if !manager.allow_handshake_from(addr.ip()).await {
            tracing::debug!(%addr, "backbone handshake rate limit exceeded; dropping connection");
            drop(stream);
            continue;
        }
        let Some(guard) = manager.begin_handshake() else {
            tracing::debug!(%addr, "too many pending backbone handshakes; dropping connection");
            drop(stream);
            continue;
        };
        let manager = manager.clone();
        tokio::spawn(async move {
            // The guard is moved into handle_incoming and released as soon as the handshake
            // finishes, so established sessions do not occupy pending-handshake slots.
            handle_incoming(manager, stream, addr, guard).await;
        });
    }
    tracing::debug!("backbone accept loop stopped");
}

/// A completed handshake, before the stream is split into a session.
enum Authenticated {
    V1(wire::ServerHandshakeInfo),
    V2(obb2::ServerSession),
}

async fn handle_incoming(
    manager: Arc<BackboneManager>,
    mut stream: TcpStream,
    addr: SocketAddr,
    guard: PendingHandshakeGuard,
) {
    let config = manager.handshake_config().await;
    let peers_connected = manager.peer_total().await;
    let session = manager.new_session_id().await;
    let authenticated = match config.protocol {
        // Default path: exactly the pre-OBB/2 accept behaviour.
        Protocol::V1 => {
            authenticate_v1(
                &manager,
                &mut stream,
                addr,
                &config,
                peers_connected,
                session,
            )
            .await
        }
        Protocol::V2 => {
            authenticate_v2(
                &manager,
                &mut stream,
                addr,
                &config,
                peers_connected,
                session,
                false,
            )
            .await
        }
        Protocol::Auto => {
            authenticate_v2(
                &manager,
                &mut stream,
                addr,
                &config,
                peers_connected,
                session,
                true,
            )
            .await
        }
    };
    let Some(authenticated) = authenticated else {
        return;
    };
    // Handshake complete: free the pending slot before this connection may live for hours as a
    // normal session (otherwise healthy peers exhaust the pending budget).
    drop(guard);
    finish_session(manager, stream, addr, config, authenticated).await;
}

/// The unchanged OBB/1 server handshake (byte-identical to the pre-OBB/2 listener path).
async fn authenticate_v1(
    manager: &Arc<BackboneManager>,
    stream: &mut TcpStream,
    addr: SocketAddr,
    config: &ServerHandshakeConfig,
    peers_connected: usize,
    session: u32,
) -> Option<Authenticated> {
    let params = v1_params(config, peers_connected, session);
    match wire::server_handshake(stream, &params).await {
        Ok(info) => Some(Authenticated::V1(info)),
        Err(WireError::AuthFailed(reason)) => {
            manager.note_auth_failure(addr, &reason).await;
            tracing::info!(%addr, reason, "backbone handshake rejected");
            None
        }
        Err(error) => {
            manager
                .note_handshake_error(addr, &format!("{error}"))
                .await;
            tracing::debug!(%addr, error = %error, "backbone handshake failed");
            None
        }
    }
}

/// OBB/2 handshake for a `v2` listener, or protocol dispatch for `auto`.
///
/// `auto` is the only mode that serves a legacy OBB/1 hello; a v2 listener refuses it. The
/// decision is made once, from the first hello, and never retried in-band.
async fn authenticate_v2(
    manager: &Arc<BackboneManager>,
    stream: &mut TcpStream,
    addr: SocketAddr,
    config: &ServerHandshakeConfig,
    peers_connected: usize,
    session: u32,
    allow_legacy: bool,
) -> Option<Authenticated> {
    let raw = match tokio::time::timeout(HANDSHAKE_TIMEOUT, wire::read_raw_message(stream)).await {
        Err(_) => {
            manager.note_handshake_error(addr, "hello timeout").await;
            return None;
        }
        Ok(Ok(Some(raw))) => raw,
        Ok(Ok(None)) => {
            manager
                .note_handshake_error(addr, "connection closed before hello")
                .await;
            return None;
        }
        Ok(Err(error)) => {
            manager
                .note_handshake_error(addr, &format!("{error}"))
                .await;
            return None;
        }
    };
    if raw.kind != wire::KIND_CONTROL {
        manager
            .note_handshake_error(addr, "expected a control hello")
            .await;
        return None;
    }
    let revision = match obb2::classify_hello(&raw.payload) {
        Ok(revision) => revision,
        Err(error) => {
            let _ = obb2::send_auth_failed(stream, "malformed").await;
            manager
                .note_auth_failure(addr, &format!("malformed: {error}"))
                .await;
            return None;
        }
    };
    match revision {
        HelloRevision::V2(hello) => {
            let features = wire::FEATURES;
            let params = ServerParams {
                identity: manager.signing_identity(),
                server_name: &config.name,
                token: config.token,
                allowlist: &config.allowlist,
                max_peers: config.max_peers,
                peers_connected,
                session,
                features,
                ping_interval_s: config.ping_interval_s,
                max_frame: wire::MAX_OBB_MESSAGE as u16,
                timeout: HANDSHAKE_TIMEOUT,
            };
            match obb2::server_handshake_with_hello(stream, &params, hello).await {
                Ok(session) => Some(Authenticated::V2(session)),
                Err(HandshakeError::AuthFailed(reason)) => {
                    manager.note_auth_failure(addr, &reason).await;
                    tracing::info!(%addr, reason, "OBB/2 handshake rejected");
                    None
                }
                Err(error) => {
                    manager
                        .note_handshake_error(addr, &format!("OBB/2 handshake: {error}"))
                        .await;
                    tracing::debug!(%addr, error = %error, "OBB/2 handshake failed");
                    None
                }
            }
        }
        HelloRevision::V1(hello) if allow_legacy => {
            let params = v1_params(config, peers_connected, session);
            match wire::server_handshake_with_hello(stream, &params, hello).await {
                Ok(info) => Some(Authenticated::V1(info)),
                Err(WireError::AuthFailed(reason)) => {
                    manager.note_auth_failure(addr, &reason).await;
                    tracing::info!(%addr, reason, "backbone handshake rejected");
                    None
                }
                Err(error) => {
                    manager
                        .note_handshake_error(addr, &format!("{error}"))
                        .await;
                    tracing::debug!(%addr, error = %error, "backbone handshake failed");
                    None
                }
            }
        }
        HelloRevision::V1(_) => {
            // v2 listener + legacy hello: fail closed with the documented reason.
            let _ = obb2::send_auth_failed(stream, "unsupported_version").await;
            manager.note_auth_failure(addr, "unsupported_version").await;
            tracing::info!(%addr, "OBB/2 listener refused an OBB/1 hello");
            None
        }
    }
}

fn v1_params(
    config: &ServerHandshakeConfig,
    peers_connected: usize,
    session: u32,
) -> ServerHandshakeParams<'_> {
    ServerHandshakeParams {
        node_id: config.node_id,
        server_name: &config.name,
        auth: config.auth,
        token: config.token,
        allowlist: &config.allowlist,
        max_peers: config.max_peers,
        peers_connected,
        session,
        timeout: HANDSHAKE_TIMEOUT,
    }
}

/// Register the peer and run the sealed/plain session loop.
async fn finish_session(
    manager: Arc<BackboneManager>,
    mut stream: TcpStream,
    addr: SocketAddr,
    config: ServerHandshakeConfig,
    authenticated: Authenticated,
) {
    // Re-check capacity after the handshake (concurrent handshakes may have filled the table).
    if manager.peer_total().await >= config.max_peers {
        match authenticated {
            Authenticated::V1(_) => {
                let _ = wire::write_control(
                    &mut stream,
                    &ControlMsg::Close {
                        reason: "max_peers".into(),
                    },
                )
                .await;
            }
            Authenticated::V2(session) => {
                let (send, _recv) = session.keys.into_server();
                let mut writer = SealedWriter::new(stream, send);
                let _ = writer
                    .send_control(&ControlMsg::Close {
                        reason: "max_peers".into(),
                    })
                    .await;
                let _ = writer.shutdown().await;
            }
        }
        manager.note_auth_failure(addr, "max_peers").await;
        return;
    }

    let remote_addr = addr.to_string();
    let (read_half, write_half) = stream.into_split();
    match authenticated {
        Authenticated::V1(info) => {
            let app = info.app.clone();
            let (peer, outbound_rx) = manager
                .make_peer(
                    info.node_id,
                    app.clone(),
                    PeerDirection::Inbound,
                    None,
                    remote_addr,
                    info.auth.to_string(),
                    app,
                )
                .await;
            manager.publish_peer(peer.clone()).await;
            tracing::info!(%addr, node = %info.node_id, auth = info.auth, "backbone peer connected");
            let shutdown = manager.shutdown_receiver();
            super::run_session(
                manager,
                peer,
                SessionReader::V1(read_half),
                SessionWriter::V1(write_half),
                outbound_rx,
                config.ping_interval_s,
                shutdown,
            )
            .await;
        }
        Authenticated::V2(session) => {
            let app = session.client.app.clone();
            let node_id = session.client.node_id;
            let (send, recv) = session.keys.into_server();
            let (peer, outbound_rx) = manager
                .make_peer(
                    node_id,
                    app.clone(),
                    PeerDirection::Inbound,
                    None,
                    remote_addr,
                    "obb/2".to_string(),
                    app,
                )
                .await;
            manager.publish_peer(peer.clone()).await;
            tracing::info!(%addr, node = %node_id, auth = "obb/2", "backbone peer connected");
            let shutdown = manager.shutdown_receiver();
            super::run_session(
                manager,
                peer,
                SessionReader::V2(SealedReader::new(read_half, recv)),
                SessionWriter::V2(SealedWriter::new(write_half, send)),
                outbound_rx,
                config.ping_interval_s,
                shutdown,
            )
            .await;
        }
    }
}
