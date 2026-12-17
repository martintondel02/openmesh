//! Optional TCP transport for WAN bridges: 2-byte big-endian length prefix per frame.
//!
//! The bridge listens on an explicit address (`--tcp-listen`) and fans every outbound frame to
//! all connected peers. Inbound frames are tagged with the link and their source address.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{Context, Result};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio::sync::{Mutex, mpsc, watch};

use openmesh_core::{LinkId, LinkInfo};

use super::{INBOUND_CHANNEL_CAPACITY, Inbound, TransportFrame, TransportHandle, make_link_stats};

/// Maximum accepted frame length on a length-prefixed link.
const MAX_TCP_FRAME: usize = 4096;
/// Maximum concurrent TCP peers (each peer costs a socket, task pair and a queue).
const MAX_TCP_PEERS: usize = 64;
/// Bound one write so a peer that stops reading cannot block its writer task forever.
const WRITE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

type PeerWriters = Arc<Mutex<HashMap<SocketAddr, mpsc::Sender<Vec<u8>>>>>;

/// Start the TCP listener transport task.
pub fn spawn(
    listen: SocketAddr,
    link: LinkId,
    inbound: mpsc::Sender<Inbound>,
    mut shutdown: watch::Receiver<bool>,
) -> Result<TransportHandle> {
    let (tx, mut outbound) = mpsc::channel::<TransportFrame>(INBOUND_CHANNEL_CAPACITY);
    let stats = make_link_stats();
    let peers: PeerWriters = Arc::new(Mutex::new(HashMap::new()));

    // Bind synchronously so configuration errors surface before the daemon claims to be up.
    let listener = std::net::TcpListener::bind(listen)
        .with_context(|| format!("binding TCP listener {listen}"))?;
    listener.set_nonblocking(true)?;

    let stats_task = stats.clone();
    let peers_task = peers.clone();
    let link_id = link;
    tokio::spawn(async move {
        let listener = match TcpListener::from_std(listener) {
            Ok(l) => l,
            Err(e) => {
                tracing::error!(error = %e, "failed to adopt TCP listener");
                return;
            }
        };
        const SHUTDOWN_TICK_MS: u64 = 1_000;
        loop {
            if *shutdown.borrow() {
                break;
            }
            tokio::select! {
                _ = shutdown.changed() => break,
                accepted = listener.accept() => {
                    let Ok((stream, addr)) = accepted else { continue };
                    let (write_tx, mut write_rx) = mpsc::channel::<Vec<u8>>(INBOUND_CHANNEL_CAPACITY);
                    {
                        let mut peers = peers_task.lock().await;
                        if peers.len() >= MAX_TCP_PEERS {
                            tracing::warn!(%addr, cap = MAX_TCP_PEERS, "tcp peer cap reached; rejecting connection");
                            drop(stream);
                            continue;
                        }
                        peers.insert(addr, write_tx);
                    }
                    tracing::info!(%addr, "tcp peer connected");
                    let inbound = inbound.clone();
                    let stats_conn = stats_task.clone();
                    let peers_conn = peers_task.clone();
                    let mut conn_shutdown = shutdown.clone();
                    tokio::spawn(async move {
                        let (mut read_half, mut write_half) = stream.into_split();
                        let writer_shutdown = conn_shutdown.clone();
                        let writer = tokio::spawn(async move {
                            let mut writer_shutdown = writer_shutdown;
                            loop {
                                let bytes = tokio::select! {
                                    _ = writer_shutdown.changed() => break,
                                    bytes = write_rx.recv() => match bytes {
                                        Some(bytes) => bytes,
                                        None => break,
                                    },
                                };
                                let len = bytes.len() as u16;
                                let written = tokio::time::timeout(WRITE_TIMEOUT, async {
                                    write_half.write_all(&len.to_be_bytes()).await?;
                                    write_half.write_all(&bytes).await
                                })
                                .await;
                                if !matches!(written, Ok(Ok(()))) {
                                    break;
                                }
                            }
                        });
                        let mut len_buf = [0u8; 2];
                        loop {
                            let read = tokio::select! {
                                _ = conn_shutdown.changed() => break,
                                read = async {
                                    if read_half.read_exact(&mut len_buf).await.is_err() {
                                        return None;
                                    }
                                    let len = u16::from_be_bytes(len_buf) as usize;
                                    if len == 0 || len > MAX_TCP_FRAME {
                                        return Some(Err(len));
                                    }
                                    let mut frame = vec![0u8; len];
                                    if read_half.read_exact(&mut frame).await.is_err() {
                                        return None;
                                    }
                                    Some(Ok(frame))
                                } => read,
                            };
                            match read {
                                None => break,
                                Some(Err(len)) => {
                                    tracing::warn!(%addr, len, "tcp frame length out of range, closing");
                                    break;
                                }
                                Some(Ok(frame)) => {
                                    stats_conn.record_rx(None, None);
                                    let msg = Inbound {
                                        bytes: frame,
                                        link: Some(LinkInfo { link: link_id, peer: None, rssi: None, snr: None }),
                                    };
                                    if inbound.send(msg).await.is_err() {
                                        break;
                                    }
                                }
                            }
                        }
                        writer.abort();
                        peers_conn.lock().await.remove(&addr);
                        tracing::info!(%addr, "tcp peer disconnected");
                    });
                }
                frame = outbound.recv() => {
                    let Some(frame) = frame else { break };
                    if frame.link.is_some_and(|preferred| preferred != link) {
                        continue;
                    }
                    stats_task.record_tx();
                    // Copy the senders out under the lock, then fan out without holding it: a peer
                    // whose queue is full must not block delivery to every other peer (and a slow
                    // peer's frames are dropped by try_send instead of stalling the transport).
                    let writers: Vec<mpsc::Sender<Vec<u8>>> = {
                        let peers = peers_task.lock().await;
                        peers.values().cloned().collect()
                    };
                    for writer in writers {
                        if writer.try_send(frame.bytes.clone()).is_err() {
                            tracing::debug!("tcp peer queue full; dropping frame");
                        }
                    }
                }
                _ = tokio::time::sleep(std::time::Duration::from_millis(SHUTDOWN_TICK_MS)) => {}
            }
        }
        peers_task.lock().await.clear();
        tracing::debug!("tcp transport stopped");
    });
    Ok(TransportHandle {
        id: link,
        kind: "tcp",
        label: format!("TCP {listen}"),
        tx,
        stats,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use openmesh_core::SendMode;
    use std::time::Duration;
    use tokio::io::AsyncReadExt;

    const TEST_LINK: LinkId = 7;

    fn frame(bytes: Vec<u8>) -> TransportFrame {
        TransportFrame {
            relay: false,
            bytes,
            mode: SendMode::Flood,
            link: Some(TEST_LINK),
            exclude: None,
        }
    }

    /// Bind an ephemeral port, then start the transport on it.
    async fn start_transport() -> (
        TransportHandle,
        watch::Sender<bool>,
        mpsc::Receiver<Inbound>,
        u16,
    ) {
        let probe = std::net::TcpListener::bind(("127.0.0.1", 0)).expect("probe bind");
        let port = probe.local_addr().expect("probe addr").port();
        drop(probe);
        let (inbound_tx, inbound_rx) = mpsc::channel(64);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let handle = spawn(
            SocketAddr::from(([127, 0, 0, 1], port)),
            TEST_LINK,
            inbound_tx,
            shutdown_rx,
        )
        .expect("transport starts");
        (handle, shutdown_tx, inbound_rx, port)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn slow_peer_does_not_block_other_peers() {
        let (handle, shutdown, _inbound, port) = start_transport().await;
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        // This peer never reads: its socket/queue will back up.
        let slow = tokio::net::TcpStream::connect(addr)
            .await
            .expect("slow peer");
        let mut fast = tokio::net::TcpStream::connect(addr)
            .await
            .expect("fast peer");
        tokio::time::sleep(Duration::from_millis(150)).await;

        let reader = tokio::spawn(async move {
            let mut len_buf = [0u8; 2];
            loop {
                if fast.read_exact(&mut len_buf).await.is_err() {
                    return false;
                }
                let len = u16::from_be_bytes(len_buf) as usize;
                let mut body = vec![0u8; len];
                if fast.read_exact(&mut body).await.is_err() {
                    return false;
                }
                if body == b"MARK" {
                    return true;
                }
            }
        });

        // More frames than the per-peer outbound queue: with head-of-line blocking the fan-out
        // would stall on the slow peer before the marker is queued.
        for _ in 0..4000 {
            handle
                .tx
                .send(frame(vec![0x11; 4000]))
                .await
                .expect("queue flood frame");
        }
        handle
            .tx
            .send(frame(b"MARK".to_vec()))
            .await
            .expect("marker");

        // The flood above intentionally exceeds the per-peer queue. A slow CI runner can need a
        // while to drain it through the loopback socket, so allow generous headroom: the assertion
        // is about head-of-line blocking, not about throughput.
        let received = tokio::time::timeout(Duration::from_secs(30), reader)
            .await
            .expect("the marker must reach the healthy peer")
            .expect("reader task");
        assert!(received, "healthy peer must receive the marker frame");
        drop(slow);
        let _ = shutdown.send(true);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn peer_cap_rejects_extra_connections() {
        let (_handle, shutdown, _inbound, port) = start_transport().await;
        let addr = SocketAddr::from(([127, 0, 0, 1], port));
        let mut streams = Vec::new();
        for _ in 0..MAX_TCP_PEERS {
            streams.push(tokio::net::TcpStream::connect(addr).await.expect("peer"));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
        let mut extra = tokio::net::TcpStream::connect(addr)
            .await
            .expect("extra peer");
        let mut byte = [0u8; 1];
        let closed = tokio::time::timeout(Duration::from_secs(3), extra.read(&mut byte))
            .await
            .expect("the rejected connection must close");
        match closed {
            Ok(0) => {}
            Err(_) => {} // reset is also an acceptable rejection
            Ok(n) => panic!("rejected peer received {n} unexpected byte(s)"),
        }
        drop(streams);
        let _ = shutdown.send(true);
    }
}
