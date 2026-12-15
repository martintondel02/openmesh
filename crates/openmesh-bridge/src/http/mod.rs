//! Loopback HTTP + WebSocket server.
//!
//! Hand-rolled on tokio + httparse: the bridge only needs GET/POST/OPTIONS on a trusted
//! loopback socket, a WebSocket upgrade, raw attachment uploads and static file serving, so a
//! full web framework would add dependency surface without buying anything. The WebSocket
//! protocol itself is handled by tokio-tungstenite.

pub mod mcp;
pub mod ws;

use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use crate::activity::{self, ActivityLog};
use crate::attachments::{MAX_ATTACHMENT_BYTES, validate_mime};
use crate::catalog::{
    CatalogError, DEFAULT_LIST_LIMIT, MAX_ANNOUNCE_BODY_BYTES, MAX_LIST_LIMIT, decode_catalog,
};
use crate::gateway::{GatewayManager, InboundOutcome};
use crate::json::{b64, error_json, event_json, parse_node_id};
use crate::mirror::MirrorError;
use crate::pages::{
    BlockContent, BlockRead, MAX_DELTA_BODY_BYTES, MAX_PUBLISH_BODY_BYTES, PageError, PageRead,
};
use crate::runtime::{self, CommandError, CommandKind, Shared};
use crate::store::{MessageLookup, Store};
use crate::transport::backbone::BackboneManager;
use openmesh_core::pages::{BlockId, ManifestBody, PagePath, SiteKey, limits};
use openmesh_core::services::cbor_from_bytes;

use serde_json::Value;

/// Maximum HTTP header block we accept.
const MAX_HEADER_BYTES: usize = 64 * 1024;
/// Maximum body for non-attachment endpoints.
const MAX_JSON_BODY: usize = 1024 * 1024;
/// Maximum body for `POST /api/pages/sign` (base64 `ManifestBody` plus JSON framing).
const MAX_SIGN_BODY_BYTES: usize = 16 * 1024;
/// Maximum body for identity backup/restore (one base64 `OMBK1` envelope plus JSON framing).
const MAX_IDENTITY_BACKUP_BODY: usize = 8 * 1024;
/// Maximum body for mirror config writes (four entries plus limits; no page or source bytes).
const MAX_MIRROR_BODY: usize = 64 * 1024;
/// Maximum base64 backup string accepted by restore (the decoded cap is enforced by the module).
const MAX_IDENTITY_BACKUP_B64: usize = 4096;
/// Maximum concurrent HTTP/WS connections handled at once (loopback API; generous but bounded).
const MAX_CONCURRENT_CONNECTIONS: usize = 256;
/// Deadline for receiving a complete request head and body.
const REQUEST_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

/// Everything a connection needs.
pub struct HttpState {
    pub token: Arc<String>,
    pub shared: Arc<Shared>,
    pub backbone: Arc<BackboneManager>,
    /// Bounded transparency log for mutating API calls (AI-NATIVE.md §2).
    pub activity: Arc<ActivityLog>,
    /// Authenticated webhook gateways (remote-operations.md §2).
    pub gateways: Arc<GatewayManager>,
    /// Opt-in remote MCP transport (`docs/design/remote-operations.md` §1).
    pub mcp_http: Arc<mcp::McpHttp>,
    /// Local API address, used by the MCP HTTP dispatcher to reach the REST API in-process.
    pub local_addr: SocketAddr,
    pub web_root: Option<PathBuf>,
    pub shutdown: watch::Receiver<bool>,
}

/// Parsed request head plus body.
pub struct HttpRequest {
    pub method: String,
    pub path: String,
    pub query: HashMap<String, String>,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

impl HttpRequest {
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .get(&name.to_ascii_lowercase())
            .map(|s| s.as_str())
    }

    pub fn query_param(&self, name: &str) -> Option<&str> {
        self.query.get(name).map(|s| s.as_str())
    }
}

pub struct HttpResponse {
    pub status: u16,
    pub content_type: String,
    pub body: Vec<u8>,
    pub extra_headers: Vec<(String, String)>,
}

impl HttpResponse {
    pub fn json(status: u16, value: serde_json::Value) -> Self {
        Self {
            status,
            content_type: "application/json".to_string(),
            body: value.to_string().into_bytes(),
            extra_headers: Vec::new(),
        }
    }

    pub fn raw_json(status: u16, body: String) -> Self {
        Self {
            status,
            content_type: "application/json".to_string(),
            body: body.into_bytes(),
            extra_headers: Vec::new(),
        }
    }

    pub fn text(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8".to_string(),
            body: body.into().into_bytes(),
            extra_headers: Vec::new(),
        }
    }

    pub fn bytes(status: u16, content_type: impl Into<String>, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type: content_type.into(),
            body,
            extra_headers: Vec::new(),
        }
    }

    fn error(status: u16, code: &str) -> Self {
        Self::json(status, serde_json::json!({ "error": code }))
    }
}

fn reason_phrase(status: u16) -> &'static str {
    match status {
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        401 => "Unauthorized",
        404 => "Not Found",
        405 => "Method Not Allowed",
        409 => "Conflict",
        413 => "Payload Too Large",
        429 => "Too Many Requests",
        426 => "Upgrade Required",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        503 => "Service Unavailable",
        _ => "Unknown",
    }
}

enum ReadError {
    Malformed(String),
    TooLarge,
    Io,
}

/// Serve HTTP/WS on an already-bound listener until shutdown.
pub async fn serve(listener: TcpListener, state: Arc<HttpState>) -> anyhow::Result<()> {
    let mut shutdown = state.shutdown.clone();
    let limiter = Arc::new(tokio::sync::Semaphore::new(MAX_CONCURRENT_CONNECTIONS));
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            accepted = listener.accept() => {
                let Ok((stream, peer)) = accepted else { continue };
                let Ok(permit) = limiter.clone().try_acquire_owned() else {
                    // Too many in-flight connections: refuse instead of queueing unbounded tasks.
                    tokio::spawn(async move {
                        let mut stream = stream;
                        let _ = write_response(
                            &mut stream,
                            HttpResponse::error(503, "internal"),
                        )
                        .await;
                    });
                    continue;
                };
                let state = state.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    if let Err(e) = handle_connection(stream, peer, state).await {
                        tracing::debug!(%peer, error = %e, "http connection error");
                    }
                });
            }
        }
    }
    tracing::debug!("http server stopped");
    Ok(())
}

async fn handle_connection(
    mut stream: TcpStream,
    peer: SocketAddr,
    state: Arc<HttpState>,
) -> std::io::Result<()> {
    let _ = stream.set_nodelay(true);
    let read = tokio::time::timeout(
        REQUEST_READ_TIMEOUT,
        read_request(
            &mut stream,
            MAX_HEADER_BYTES + MAX_ATTACHMENT_BYTES.max(MAX_PUBLISH_BODY_BYTES) + MAX_JSON_BODY,
        ),
    )
    .await;
    let request = match read {
        Ok(request) => request,
        Err(_) => {
            tracing::debug!(%peer, "closing a request that did not complete in time");
            return write_response(&mut stream, HttpResponse::error(400, "bad_request")).await;
        }
    };
    let request = match request {
        Ok(Some(request)) => request,
        Ok(None) => return Ok(()),
        Err(ReadError::TooLarge) => {
            let resp = HttpResponse::error(413, "too_large");
            return write_response(&mut stream, resp).await;
        }
        Err(ReadError::Malformed(message)) => {
            tracing::debug!(%peer, message, "rejected malformed HTTP request");
            let resp = HttpResponse::error(400, "bad_request");
            return write_response(&mut stream, resp).await;
        }
        Err(ReadError::Io) => return Ok(()),
    };

    // WebSocket upgrade and SSE are streaming endpoints, handled before the JSON router.
    if request.path == "/api/ws" {
        if request.method != "GET" {
            return write_response(&mut stream, HttpResponse::error(405, "method_not_allowed"))
                .await;
        }
        return ws::upgrade(stream, request, state).await;
    }
    if request.path == "/api/events" && request.method == "GET" {
        if !authorized(&request, &state.token) {
            return write_response(&mut stream, HttpResponse::error(401, "unauthorized")).await;
        }
        return stream_sse(stream, state).await;
    }
    // Remote MCP over HTTP is opt-in and handles its own status/auth/SSE responses. The path is
    // reserved even when disabled so it returns 404 instead of the web SPA fallback.
    if request.path == state.mcp_http.path() {
        return mcp::handle(&mut stream, &request, &state).await;
    }

    let response = route(&request, &state).await;
    record_activity(&request, &response, &state);
    write_response(&mut stream, response).await
}

/// Token check for REST + WS: `Authorization: Bearer <token>` or `?token=<token>`.
pub fn authorized(request: &HttpRequest, token: &str) -> bool {
    if let Some(header) = request.header("authorization") {
        let header = header.trim();
        if let Some(bearer) = header
            .strip_prefix("Bearer ")
            .or_else(|| header.strip_prefix("bearer "))
        {
            if constant_time_eq(bearer.trim().as_bytes(), token.as_bytes()) {
                return true;
            }
        }
    }
    if let Some(query_token) = request.query_param("token") {
        return constant_time_eq(query_token.as_bytes(), token.as_bytes());
    }
    false
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

async fn route(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    let path = request.path.as_str();

    // CORS preflight for the dev-mode web client.
    if request.method == "OPTIONS" {
        return HttpResponse {
            status: 204,
            content_type: "text/plain".to_string(),
            body: Vec::new(),
            extra_headers: vec![
                (
                    "Access-Control-Allow-Methods".into(),
                    "GET, POST, PUT, PATCH, DELETE, OPTIONS".into(),
                ),
                (
                    "Access-Control-Allow-Headers".into(),
                    "Authorization, Content-Type, X-OpenMesh-Filename, X-OpenMesh-Duration-Ms, \
                     X-OpenMesh-Agent, X-OpenMesh-Client, X-OpenMesh-Signature"
                        .into(),
                ),
                ("Access-Control-Max-Age".into(), "86400".into()),
            ],
        };
    }

    if path == "/api/health" {
        return HttpResponse::json(
            200,
            serde_json::json!({ "ok": true, "version": openmesh_core::CRATE_VERSION }),
        );
    }
    // Inbound gateway webhooks authenticate with their own HMAC signature over the raw body
    // (adapters do not hold the bridge API token); everything else under /api/ needs the token.
    let gateway_inbound =
        request.method == "POST" && gateway_route_id(path, Some("/inbound")).is_some();
    if path.starts_with("/api/") && !authorized(request, &state.token) && !gateway_inbound {
        return HttpResponse::error(401, "unauthorized");
    }

    match (request.method.as_str(), path) {
        ("POST", "/api/admin/reset") => {
            let body = match parse_json_body(request) {
                Ok(value) => value,
                Err(response) => return response,
            };
            if body.get("confirm").and_then(|v| v.as_str()) != Some("WIPE") {
                return HttpResponse::json(
                    400,
                    serde_json::json!({
                        "error": "confirmation_required",
                        "code": "confirmation_required",
                        "message": "confirm must be the literal string WIPE",
                        "help_topic": "getting-started",
                    }),
                );
            }
            let new_identity = match body.get("new_identity") {
                Some(value) => match value.as_bool() {
                    Some(value) => value,
                    None => return bad_request("new_identity must be a boolean"),
                },
                None => true,
            };
            let activity_cleared = state.activity.len();
            match runtime::run_command(
                &state.shared,
                CommandKind::ResetData {
                    new_identity,
                    activity_cleared,
                },
            )
            .await
            {
                Ok(value) => {
                    // Clear the in-memory activity log after the wipe; record_activity() then adds
                    // the single successful reset entry for this authenticated request.
                    state.activity.clear();
                    HttpResponse::json(200, value)
                }
                Err(e) => command_error_response(e),
            }
        }
        ("POST", "/api/identity/backup") => identity_backup_export(request, state),
        ("POST", "/api/identity/restore") => identity_backup_restore(request, state),
        ("GET", "/api/status") => {
            let snapshot = state.shared.snapshot.read().await;
            HttpResponse::json(200, crate::json::json_value(&snapshot.status))
        }
        ("GET", "/api/config") => {
            let snapshot = state.shared.snapshot.read().await;
            HttpResponse::json(200, crate::json::json_value(&snapshot.config))
        }
        ("GET", "/api/nodes") => {
            let snapshot = state.shared.snapshot.read().await;
            HttpResponse::json(
                200,
                serde_json::to_value(&snapshot.nodes).unwrap_or_default(),
            )
        }
        ("GET", "/api/contacts") => match runtime::contacts_json(&state.shared.store) {
            Ok(contacts) => HttpResponse::json(200, crate::json::json_value(&contacts)),
            Err(e) => internal_error(e),
        },
        ("GET", "/api/channels") => match runtime::channels_json(&state.shared.store) {
            Ok(channels) => HttpResponse::json(200, crate::json::json_value(&channels)),
            Err(e) => internal_error(e),
        },
        ("GET", "/api/messages") => {
            let peer = request.query_param("peer");
            let limit = request
                .query_param("limit")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(100);
            let before_ms = request
                .query_param("before_ms")
                .and_then(|v| v.parse::<u64>().ok());
            match runtime::messages_payload(&state.shared.store, peer, None, before_ms, limit) {
                Ok(payload) => HttpResponse::json(200, payload),
                Err(e) => HttpResponse::error(400, &format!("{e}")),
            }
        }
        ("POST", "/api/attachments") => upload_attachment(request, state).await,
        ("GET", "/") => serve_static(request, state).await,
        ("GET", _) if path.starts_with("/api/nodes/") => {
            let id = &path["/api/nodes/".len()..];
            let snapshot = state.shared.snapshot.read().await;
            match snapshot.nodes.iter().find(|n| n.node_id == id) {
                Some(node) => HttpResponse::json(200, crate::json::json_value(node)),
                None => HttpResponse::error(404, "not_found"),
            }
        }
        ("GET", _) if path.starts_with("/api/messages/channel/") => {
            let channel = &path["/api/messages/channel/".len()..];
            let limit = request
                .query_param("limit")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(100);
            let before_ms = request
                .query_param("before_ms")
                .and_then(|v| v.parse::<u64>().ok());
            match runtime::messages_payload(
                &state.shared.store,
                None,
                Some(channel),
                before_ms,
                limit,
            ) {
                Ok(payload) => HttpResponse::json(200, payload),
                Err(e) => HttpResponse::error(400, &format!("{e}")),
            }
        }
        ("GET", _) if path.starts_with("/api/attachments/") => {
            let id = &path["/api/attachments/".len()..];
            match state.shared.attachments.read(id).await {
                Ok(Some((meta, bytes))) => {
                    let mut response = HttpResponse::bytes(200, meta.mime.clone(), bytes);
                    if !crate::attachments::safe_inline_mime(&meta.mime) {
                        // Active content (HTML/SVG/scripts/unknown) must never be rendered from
                        // the bridge origin; the web UI fetches to a Blob and is unaffected.
                        response
                            .extra_headers
                            .push(("Content-Disposition".to_string(), "attachment".to_string()));
                    }
                    response
                }
                Ok(None) => HttpResponse::error(404, "not_found"),
                Err(e) => internal_error(e),
            }
        }
        ("GET", "/api/backbone") => HttpResponse::json(200, state.backbone.describe().await),
        ("GET", "/api/backbone/peers") => {
            HttpResponse::json(200, state.backbone.peers_view().await)
        }
        // --- v0.7.0 multiple outbound links (remote-operations.md §3) ---------------------
        ("GET", "/api/backbone/links") => {
            HttpResponse::json(200, state.backbone.links_view().await)
        }
        ("PUT", _) if backbone_link_name(path).is_some() => {
            let name = backbone_link_name(path).unwrap_or_default().to_string();
            let body = match parse_json_body(request) {
                Ok(value) => value,
                Err(response) => return response,
            };
            match state.backbone.upsert_link(&name, &body).await {
                Ok(view) => HttpResponse::json(200, view),
                Err(e) => bad_request(&e),
            }
        }
        ("DELETE", _) if backbone_link_name(path).is_some() => {
            let name = backbone_link_name(path).unwrap_or_default().to_string();
            match state.backbone.delete_link(&name).await {
                Ok(true) => {
                    HttpResponse::json(200, serde_json::json!({ "deleted": true, "name": name }))
                }
                Ok(false) => HttpResponse::json(
                    404,
                    serde_json::json!({ "error": "not_found", "name": name }),
                ),
                Err(e) => HttpResponse::json(
                    500,
                    serde_json::json!({ "error": "internal", "message": e }),
                ),
            }
        }
        ("POST", "/api/backbone/config") => {
            let body: serde_json::Value = match serde_json::from_slice(&request.body) {
                Ok(value) => value,
                Err(e) => {
                    return HttpResponse::json(
                        400,
                        serde_json::json!({ "error": "bad_request", "message": e.to_string() }),
                    );
                }
            };
            match state.backbone.update_config(&body).await {
                Ok((mut view, restarted)) => {
                    if let Some(object) = view.as_object_mut() {
                        object.insert("restarted".into(), serde_json::json!(restarted));
                    }
                    HttpResponse::json(200, view)
                }
                Err(e) => HttpResponse::json(
                    400,
                    serde_json::json!({ "error": "bad_request", "message": e }),
                ),
            }
        }
        ("POST", "/api/backbone/token/rotate") => {
            // Optional body `{"kick_peers": bool}`; older clients POST no body at all, which
            // means "keep established peers" (rotation alone only affects new handshakes).
            let kick_peers = if request.body.is_empty() {
                false
            } else {
                let body = match parse_json_body(request) {
                    Ok(value) => value,
                    Err(response) => return response,
                };
                match body.get("kick_peers") {
                    None => false,
                    Some(value) => match value.as_bool() {
                        Some(value) => value,
                        None => return bad_request("kick_peers must be a boolean"),
                    },
                }
            };
            match state.backbone.rotate_token_with(kick_peers).await {
                Ok(Some(token)) => HttpResponse::json(200, serde_json::json!({ "token": token })),
                Ok(None) => HttpResponse::json(200, serde_json::json!({ "enabled": false })),
                Err(e) => HttpResponse::json(
                    500,
                    serde_json::json!({ "error": "internal", "message": e }),
                ),
            }
        }
        ("GET", "/api/backbone/setup") => HttpResponse::json(200, state.backbone.setup().await),
        ("GET", "/api/backbone/qr.svg") => match state.backbone.setup_qr_svg().await {
            Ok(Some(svg)) => HttpResponse::bytes(200, "image/svg+xml", svg.into_bytes()),
            Ok(None) => HttpResponse::json(200, serde_json::json!({ "enabled": false })),
            Err(e) => HttpResponse::json(
                500,
                serde_json::json!({ "error": "internal", "message": e }),
            ),
        },
        ("DELETE", _) if path.starts_with("/api/backbone/peers/") => {
            let id = &path["/api/backbone/peers/".len()..];
            let Some(node) = crate::json::parse_node_id(id) else {
                return HttpResponse::json(
                    400,
                    serde_json::json!({ "error": "bad_request", "message": "invalid node id" }),
                );
            };
            match state.backbone.kick(node).await {
                Some(true) => HttpResponse::json(200, serde_json::json!({ "disconnected": true })),
                Some(false) => HttpResponse::json(
                    404,
                    serde_json::json!({ "disconnected": false, "error": "not_found" }),
                ),
                None => HttpResponse::json(200, serde_json::json!({ "enabled": false })),
            }
        }
        // --- v0.7.0 gateways: authenticated webhooks (remote-operations.md §2) ------------
        ("GET", "/api/gateways") => HttpResponse::json(200, state.gateways.list_view().await),
        ("PUT", _) if gateway_route_id(path, None).is_some() => {
            let id = gateway_route_id(path, None).unwrap_or_default().to_string();
            let body = match parse_json_body(request) {
                Ok(value) => value,
                Err(response) => return response,
            };
            match state.gateways.upsert(&id, &body).await {
                Ok(view) => HttpResponse::json(200, view),
                Err(e) => bad_request(&e),
            }
        }
        ("DELETE", _) if gateway_route_id(path, None).is_some() => {
            let id = gateway_route_id(path, None).unwrap_or_default().to_string();
            match state.gateways.delete(&id).await {
                Ok(true) => {
                    HttpResponse::json(200, serde_json::json!({ "deleted": true, "id": id }))
                }
                Ok(false) => {
                    HttpResponse::json(404, serde_json::json!({ "error": "not_found", "id": id }))
                }
                Err(e) => HttpResponse::json(
                    500,
                    serde_json::json!({ "error": "internal", "message": e }),
                ),
            }
        }
        ("POST", _) if gateway_route_id(path, Some("/test")).is_some() => {
            let id = gateway_route_id(path, Some("/test"))
                .unwrap_or_default()
                .to_string();
            match state.gateways.test(&id).await {
                Ok(result) => HttpResponse::json(200, result),
                Err(e) if e.contains("not found") => HttpResponse::json(
                    404,
                    serde_json::json!({ "error": "not_found", "message": e }),
                ),
                Err(e) => bad_request(&e),
            }
        }
        ("POST", _) if gateway_route_id(path, Some("/inbound")).is_some() => {
            let id = gateway_route_id(path, Some("/inbound"))
                .unwrap_or_default()
                .to_string();
            let outcome: InboundOutcome = state
                .gateways
                .handle_inbound(
                    &state.shared,
                    &id,
                    request.header("x-openmesh-signature"),
                    &request.body,
                )
                .await;
            HttpResponse::json(outcome.status, outcome.body)
        }
        // --- OpenWeb pages (docs/design/pages.md §8/§10.3) --------------------------------
        // --- OpenWeb URL mirroring (ADR-0019, docs/design/pages-mirroring.md §7.5) -----------
        ("GET", "/api/pages/mirror") => {
            HttpResponse::json(200, state.shared.mirror.config_payload().await)
        }
        ("PUT", "/api/pages/mirror") => mirror_put_route(request, state).await,
        ("POST", "/api/pages/mirror/refresh") => mirror_refresh_route(request, state).await,
        ("GET", "/api/pages/mirror/state") => {
            HttpResponse::json(200, state.shared.mirror.state_payload().await)
        }
        ("DELETE", _) if path.starts_with("/api/pages/mirror/entries/") => {
            mirror_delete_entry_route(request, state).await
        }
        ("GET", "/api/pages/authoring-key") => HttpResponse::json(
            200,
            serde_json::json!({
                "site_key": state.shared.authoring.site_key().to_hex(),
                "algorithm": "ed25519",
            }),
        ),
        ("POST", "/api/pages/sign") => sign_pages(request, state),
        ("POST", "/api/pages/publish") => publish_pages(request, state).await,
        ("POST", "/api/pages/delta") => apply_page_delta(request, state),
        ("GET", "/api/pages/catalog") => catalog_list_route(request, state),
        ("POST", "/api/pages/catalog/announce") => announce_catalog(request, state).await,
        ("DELETE", "/api/pages/catalog") => clear_catalog(state),
        ("GET", "/api/pages/sites") => match state.shared.pages.list_sites() {
            Ok(mut sites) => {
                let hints = match state.shared.catalog.hinted_sites() {
                    Ok(hints) => hints,
                    Err(e) => return catalog_error_response(e),
                };
                for site in &mut sites {
                    if hints.contains(&site.site) && site.source.is_none() {
                        site.source = Some("catalog".to_string());
                    }
                }
                HttpResponse::json(200, serde_json::json!({ "sites": sites }))
            }
            Err(e) => page_error_response(e),
        },
        ("GET", _) if path.starts_with("/api/pages/sites/") => {
            page_site_route(request, state).await
        }
        ("GET", "/api/pages/cache") => match state.shared.pages.cache_report() {
            Ok(report) => HttpResponse::json(
                200,
                serde_json::to_value(report).unwrap_or_else(|_| serde_json::json!({})),
            ),
            Err(e) => page_error_response(e),
        },
        ("DELETE", "/api/pages/cache") => clear_pages_cache(request, state),
        // --- v0.3.0: AI-native + help surface (AI-NATIVE.md, ux-help-system.md §5) ---------
        ("GET", "/api/help") => HttpResponse::json(200, crate::help::index_value()),
        ("GET", _) if path.starts_with("/api/help/") => {
            let slug = &path["/api/help/".len()..];
            match crate::help::topic_value(slug) {
                Some(topic) => HttpResponse::json(200, topic),
                None => HttpResponse::json(
                    404,
                    serde_json::json!({
                        "error": "not_found",
                        "code": "not_found",
                        "message": format!("unknown help topic '{slug}'"),
                        "help_topic": "getting-started",
                        "hint": "GET /api/help lists every topic; MCP resources openmesh://help/{slug}",
                    }),
                ),
            }
        }
        ("GET", "/api/setup/state") => {
            let state_json = crate::setup::state(
                &state.shared,
                &state.backbone,
                &state.activity,
                !state.token.is_empty(),
            )
            .await;
            HttpResponse::json(200, state_json)
        }
        ("GET", "/api/setup/recommend") => {
            let country = request.query_param("country");
            let role = request.query_param("role");
            let snapshot = state.shared.snapshot.read().await;
            let value = crate::setup::recommend(country, role, &snapshot.config);
            HttpResponse::json(200, value)
        }
        ("POST", "/api/setup/quick") => {
            let body = match parse_json_body(request) {
                Ok(value) => value,
                Err(response) => return response,
            };
            match crate::setup::quick(&state.shared, &body).await {
                Ok(value) => HttpResponse::json(200, value),
                Err(e) => command_error_response(e),
            }
        }
        ("GET", "/api/activity") => {
            let limit = request
                .query_param("limit")
                .and_then(|v| v.parse::<usize>().ok())
                .unwrap_or(100);
            HttpResponse::json(200, state.activity.payload(limit))
        }
        ("GET", "/api/openapi.json") => HttpResponse::bytes(
            200,
            "application/json",
            crate::help::openapi_json().as_bytes().to_vec(),
        ),
        // Write endpoints used by the MCP server and CLI/agent clients.
        ("POST", "/api/messages") => {
            let body = match parse_json_body(request) {
                Ok(value) => value,
                Err(response) => return response,
            };
            let data: crate::json::SendMessageData = match serde_json::from_value(body) {
                Ok(data) => data,
                Err(e) => return bad_request(&e.to_string()),
            };
            command_response(state, CommandKind::SendMessage(data)).await
        }
        ("POST", _) if path.starts_with("/api/channels/") && path.ends_with("/messages") => {
            let channel_id =
                path["/api/channels/".len()..path.len() - "/messages".len()].to_string();
            let body = match parse_json_body(request) {
                Ok(value) => value,
                Err(response) => return response,
            };
            let data = crate::json::SendGroupMessageData {
                channel_id,
                text: body
                    .get("text")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
                attachment_id: body
                    .get("attachment_id")
                    .and_then(|v| v.as_str())
                    .map(str::to_string),
            };
            command_response(state, CommandKind::SendGroupMessage(data)).await
        }
        ("POST", "/api/position") => {
            let body = match parse_json_body(request) {
                Ok(value) => value,
                Err(response) => return response,
            };
            let data: crate::json::SendPositionData = match serde_json::from_value(body) {
                Ok(data) => data,
                Err(e) => return bad_request(&e.to_string()),
            };
            command_response(state, CommandKind::SendPosition(data)).await
        }
        ("POST", "/api/announce") => {
            match runtime::queue_command(&state.shared, CommandKind::Announce).await {
                Ok(()) => {
                    HttpResponse::json(200, serde_json::json!({ "ok": true, "queued": true }))
                }
                Err(e) => command_error_response(e),
            }
        }
        ("PATCH", "/api/config") | ("POST", "/api/config") => {
            let body = match parse_json_body(request) {
                Ok(value) => value,
                Err(response) => return response,
            };
            command_response(state, CommandKind::SetConfig(body)).await
        }
        ("POST", "/api/channels") => {
            let body = match parse_json_body(request) {
                Ok(value) => value,
                Err(response) => return response,
            };
            let data: crate::json::ChannelCreateData = match serde_json::from_value(body) {
                Ok(data) => data,
                Err(e) => return bad_request(&e.to_string()),
            };
            match runtime::run_command(&state.shared, CommandKind::CreateChannel(data)).await {
                Ok(created) => {
                    let invite_url = created
                        .get("channel_id")
                        .and_then(|v| v.as_str())
                        .and_then(crate::json::parse_node_id)
                        .zip(
                            created
                                .get("psk")
                                .and_then(|v| v.as_str())
                                .and_then(crate::json::b64_decode)
                                .and_then(|raw| <[u8; 32]>::try_from(raw).ok()),
                        )
                        .map(|(id, psk)| {
                            runtime::channel_url(
                                id,
                                created
                                    .get("name")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("channel"),
                                &psk,
                            )
                        });
                    HttpResponse::json(
                        200,
                        serde_json::json!({
                            "channel_id": created.get("channel_id"),
                            "name": created.get("name"),
                            "psk_once": created.get("psk"),
                            "public": created.get("public"),
                            "invite_url": invite_url,
                            "shown_once": true,
                        }),
                    )
                }
                Err(e) => command_error_response(e),
            }
        }
        ("POST", "/api/channels/join") => {
            let body = match parse_json_body(request) {
                Ok(value) => value,
                Err(response) => return response,
            };
            let (name, psk) = if let Some(url) = body.get("url").and_then(|v| v.as_str()) {
                match runtime::parse_channel_url(url) {
                    Some((name, psk)) => (name, psk),
                    None => return bad_request("invalid channel invite URL"),
                }
            } else {
                let Some(name) = body.get("name").and_then(|v| v.as_str()) else {
                    return bad_request("url or name+psk required");
                };
                let Some(psk) = body
                    .get("psk")
                    .and_then(|v| v.as_str())
                    .and_then(crate::json::b64_decode)
                    .and_then(|raw| <[u8; 32]>::try_from(raw).ok())
                else {
                    return bad_request("psk must be base64 of 32 bytes");
                };
                (name.to_string(), psk)
            };
            let data = crate::json::ChannelCreateData {
                name,
                psk: Some(crate::json::b64(&psk)),
            };
            command_response(state, CommandKind::JoinChannel(data)).await
        }
        ("POST", "/api/contacts") => {
            let body = match parse_json_body(request) {
                Ok(value) => value,
                Err(response) => return response,
            };
            let data = if let Some(url) = body.get("invite_url").and_then(|v| v.as_str()) {
                match runtime::parse_contact_url(url) {
                    Some((node, name, identity)) => crate::json::AddContactData {
                        node_id: node.to_hex(),
                        name,
                        identity: Some(crate::json::identity_to_b64(&identity)),
                        verify_key: true,
                    },
                    None => return bad_request("invalid contact invite URL"),
                }
            } else {
                match serde_json::from_value::<crate::json::AddContactData>(body) {
                    Ok(mut data) => {
                        data.verify_key = true;
                        data
                    }
                    Err(e) => return bad_request(&e.to_string()),
                }
            };
            command_response(state, CommandKind::AddContact(data)).await
        }
        ("POST", _) if path.starts_with("/api/messages/") && path.ends_with("/read") => {
            let id = &path["/api/messages/".len()..path.len() - "/read".len()];
            let Some(msg_id) = id.parse::<u32>().ok() else {
                return bad_request("invalid message id");
            };
            let src = match message_src(request) {
                Ok(src) => src,
                Err(response) => return response,
            };
            // mark_read is queued without waiting for a reply, so resolve the id here to surface
            // the documented ambiguity (409) instead of silently dropping a handler error.
            let src = match state.shared.store.lookup_message(msg_id, src) {
                Ok(MessageLookup::Found(record)) => Some(record.from.to_hex()),
                Ok(MessageLookup::Ambiguous { senders, .. }) => {
                    return ambiguous_message_response(msg_id, &senders);
                }
                Ok(MessageLookup::NotFound) => src.map(|node| node.to_hex()),
                Err(e) => return internal_error(e),
            };
            match runtime::queue_command(
                &state.shared,
                CommandKind::MarkRead(crate::json::MsgIdData { msg_id, src }),
            )
            .await
            {
                Ok(()) => {
                    HttpResponse::json(200, serde_json::json!({ "ok": true, "msg_id": msg_id }))
                }
                Err(e) => command_error_response(e),
            }
        }
        ("POST", _) if path.starts_with("/api/messages/") && path.ends_with("/retry") => {
            let id = &path["/api/messages/".len()..path.len() - "/retry".len()];
            let Some(msg_id) = id.parse::<u32>().ok() else {
                return bad_request("invalid message id");
            };
            let src = match message_src(request) {
                Ok(src) => src,
                Err(response) => return response,
            };
            command_response(
                state,
                CommandKind::Retry(crate::json::MsgIdData {
                    msg_id,
                    src: src.map(|node| node.to_hex()),
                }),
            )
            .await
        }
        ("POST", _) if path.starts_with("/api/messages/") && path.ends_with("/cancel") => {
            let id = &path["/api/messages/".len()..path.len() - "/cancel".len()];
            let Some(msg_id) = id.parse::<u32>().ok() else {
                return bad_request("invalid message id");
            };
            let src = match message_src(request) {
                Ok(src) => src,
                Err(response) => return response,
            };
            command_response(
                state,
                CommandKind::CancelMessage(crate::json::MsgIdData {
                    msg_id,
                    src: src.map(|node| node.to_hex()),
                }),
            )
            .await
        }
        ("GET", _) if path.starts_with("/api/") => HttpResponse::error(404, "not_found"),
        ("GET", _) | ("HEAD", _) => serve_static(request, state).await,
        _ if path.starts_with("/api/") => HttpResponse::error(405, "method_not_allowed"),
        _ => HttpResponse::error(404, "not_found"),
    }
}

/// Extract `{id}` from `/api/gateways/{id}[suffix]`; rejects extra path segments.
fn gateway_route_id<'a>(path: &'a str, suffix: Option<&str>) -> Option<&'a str> {
    let rest = path.strip_prefix("/api/gateways/")?;
    let id = match suffix {
        Some(suffix) => rest.strip_suffix(suffix)?,
        None => rest,
    };
    (!id.is_empty() && !id.contains('/')).then_some(id)
}

/// Extract `{name}` from `/api/backbone/links/{name}`; rejects extra path segments.
fn backbone_link_name(path: &str) -> Option<&str> {
    let name = path.strip_prefix("/api/backbone/links/")?;
    (!name.is_empty() && !name.contains('/')).then_some(name)
}

fn parse_json_body(request: &HttpRequest) -> Result<Value, HttpResponse> {
    serde_json::from_slice(&request.body).map_err(|e| {
        HttpResponse::json(
            400,
            serde_json::json!({
                "error": "bad_request",
                "code": "bad_request",
                "message": e.to_string(),
                "help_topic": "getting-started",
            }),
        )
    })
}

/// Optional `?src=<node id>` sender qualifier for id-addressed message commands (ADR-0015 §2.3).
fn message_src(request: &HttpRequest) -> Result<Option<openmesh_core::NodeId>, HttpResponse> {
    match request.query_param("src") {
        None => Ok(None),
        Some(raw) => match parse_node_id(raw) {
            Some(node) => Ok(Some(node)),
            None => Err(bad_request(
                "src must be a 16-character hexadecimal node id",
            )),
        },
    }
}

/// 409 for an id used by several senders; lists every candidate instead of picking one.
fn ambiguous_message_response(msg_id: u32, senders: &[openmesh_core::NodeId]) -> HttpResponse {
    let candidates: Vec<String> = senders.iter().map(openmesh_core::NodeId::to_hex).collect();
    let message = format!(
        "message id {msg_id} is used by {} senders; retry with ?src=<sender node id>",
        candidates.len()
    );
    HttpResponse::json(
        409,
        serde_json::json!({
            "error": "ambiguous_msg_id",
            "code": "ambiguous_msg_id",
            "message": message,
            "candidates": candidates,
            "help_topic": help_topic_for_code("ambiguous_msg_id"),
        }),
    )
}

fn bad_request(message: &str) -> HttpResponse {
    HttpResponse::json(
        400,
        serde_json::json!({
            "error": "bad_request",
            "code": "bad_request",
            "message": message,
            "help_topic": "getting-started",
        }),
    )
}

/// Map an engine command error to an HTTP response with the MCP-style code/help_topic fields.
fn command_error_response(error: CommandError) -> HttpResponse {
    let regulatory = error.code.starts_with("regulatory_override_");
    let status = match error.code.as_str() {
        "bad_request" => 400,
        "not_found" | "unknown_peer" => 404,
        "radio_busy" | "fetch_in_progress" | "ambiguous_msg_id" => 409,
        "too_many_requests" => 429,
        "unavailable" | "timeout" => 503,
        // Regulatory gating and profile/region legality are validation failures (contract §2.3).
        _ if regulatory || error.code == "profile_not_allowed_in_region" => 422,
        _ => 400,
    };
    let mut body = serde_json::json!({
        "error": error.code,
        "code": error.code,
        "message": error.message,
        "help_topic": help_topic_for_code(&error.code),
    });
    if regulatory {
        body["warning"] = serde_json::json!(openmesh_core::OVERRIDE_WARNING);
    }
    if let Some(candidates) = error.candidates {
        body["candidates"] = serde_json::json!(candidates);
    }
    HttpResponse::json(status, body)
}

fn help_topic_for_code(code: &str) -> &'static str {
    match code {
        "unknown_peer" | "not_contact" => "contacts-identity",
        "not_found" => "troubleshooting",
        "radio_busy" | "radio_unavailable" => "radio-and-region",
        "timeout" | "unavailable" | "internal" => "troubleshooting",
        "confirm_required" => "agents",
        "ambiguous_msg_id" => "troubleshooting",
        "profile_not_allowed_in_region" => "radio-and-region",
        code if code.starts_with("regulatory_override_") => "regulatory-and-emergency",
        _ => "getting-started",
    }
}

async fn command_response(state: &Arc<HttpState>, kind: CommandKind) -> HttpResponse {
    match runtime::run_command(&state.shared, kind).await {
        Ok(value) => HttpResponse::json(200, value),
        Err(e) => command_error_response(e),
    }
}

// --- v1.0 identity backup/restore -------------------------------------------------------------
//
// Both routes are authenticated by the shared middleware, confirm-gated, body-bounded and
// rate-limited in the runtime capability. The response is marked no-store; the passphrase and
// backup never enter the activity log, a URL or an error message. Restore writes the seed file and
// returns `restart_required: true`; it never swaps the running engine's identity.

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityBackupRequest {
    #[serde(default)]
    confirm: bool,
    passphrase: String,
    #[serde(default)]
    label: Option<String>,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct IdentityRestoreRequest {
    #[serde(default)]
    confirm: bool,
    passphrase: String,
    backup: String,
}

/// The bridge stores the identity at `<data-dir>/identity.key`; `AttachmentStore` keeps the
/// canonical data directory, so the backup routes never need a second configuration path.
fn identity_seed_path(state: &HttpState) -> PathBuf {
    state
        .shared
        .attachments
        .dir()
        .parent()
        .map(Path::to_path_buf)
        .unwrap_or_else(|| PathBuf::from("."))
        .join("identity.key")
}

fn mark_no_store(mut response: HttpResponse) -> HttpResponse {
    response
        .extra_headers
        .push(("Cache-Control".into(), "no-store, max-age=0".into()));
    response
        .extra_headers
        .push(("Pragma".into(), "no-cache".into()));
    response
        .extra_headers
        .push(("Referrer-Policy".into(), "no-referrer".into()));
    response
}

fn identity_backup_too_large() -> HttpResponse {
    HttpResponse::json(
        413,
        serde_json::json!({
            "error": "too_large",
            "code": "too_large",
            "message": "That file is too large to be an OpenMesh identity backup.",
            "help_topic": "security",
        }),
    )
}

fn identity_error_response(error: crate::identity_backup::BackupError) -> HttpResponse {
    use crate::identity_backup::BackupError;
    let retry_after = match &error {
        BackupError::RateLimited { retry_after_ms } => Some(*retry_after_ms),
        _ => None,
    };
    let (status, code, message): (u16, &str, &str) = match &error {
        BackupError::TooLarge => (
            413,
            "too_large",
            "That file is too large to be an OpenMesh identity backup.",
        ),
        BackupError::Malformed(_) | BackupError::BadParams(_) => (
            400,
            "invalid_backup",
            "That file is not a valid OpenMesh identity backup. Nothing was changed.",
        ),
        BackupError::BadPassphrase(_) => (
            400,
            "bad_passphrase",
            "Use a passphrase of at least 8 characters (and at most 256 bytes).",
        ),
        BackupError::UnsupportedVersion(_) => (
            409,
            "unsupported_version",
            "This backup was made by a newer OpenMesh version. Update the bridge, then try again. \
             Nothing was changed.",
        ),
        BackupError::UnsupportedKdf => (
            409,
            "unsupported_kdf",
            "This backup uses a key-derivation method this bridge does not support. Nothing was \
             changed.",
        ),
        BackupError::AuthenticationFailed => (
            409,
            "wrong_passphrase_or_tampered",
            "The passphrase did not open this backup, or the file is damaged. Nothing was changed.",
        ),
        BackupError::IdentityMismatch => (
            409,
            "identity_mismatch",
            "The backup seed does not match the node id inside the file. Nothing was changed.",
        ),
        BackupError::RateLimited { .. } => (
            429,
            "rate_limited",
            "Too many identity-backup attempts. Wait a minute, then try again.",
        ),
        BackupError::Crypto => (
            500,
            "internal",
            "The bridge could not process the identity backup.",
        ),
    };
    let mut response = HttpResponse::json(
        status,
        serde_json::json!({
            "error": code,
            "code": code,
            "message": message,
            "help_topic": "security",
        }),
    );
    if let Some(retry_after_ms) = retry_after {
        let seconds = retry_after_ms.div_ceil(1000).max(1);
        response
            .extra_headers
            .push(("Retry-After".into(), seconds.to_string()));
    }
    mark_no_store(response)
}

fn identity_backup_export(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    if request.body.len() > MAX_IDENTITY_BACKUP_BODY {
        return identity_backup_too_large();
    }
    let body: IdentityBackupRequest = match serde_json::from_slice(&request.body) {
        Ok(body) => body,
        Err(_) => {
            return HttpResponse::json(
                400,
                serde_json::json!({
                    "error": "bad_request",
                    "code": "bad_request",
                    "message": "Send JSON { \"confirm\": true, \"passphrase\": \"…\" }.",
                    "help_topic": "security",
                }),
            );
        }
    };
    if !body.confirm {
        return HttpResponse::json(
            400,
            serde_json::json!({
                "error": "confirmation_required",
                "code": "confirmation_required",
                "message": "confirm must be the boolean true to export the identity key.",
                "help_topic": "security",
            }),
        );
    }
    let passphrase = zeroize::Zeroizing::new(body.passphrase);
    let created = match state.shared.authoring.export_identity_backup(
        passphrase.as_bytes(),
        body.label.as_deref(),
        openmesh_core::util::now_ms(),
    ) {
        Ok(created) => created,
        Err(error) => return identity_error_response(error),
    };
    let response = HttpResponse::json(
        200,
        serde_json::json!({
            "format": crate::identity_backup::FORMAT,
            "backup": crate::json::b64(&created.bytes),
            "node_id": created.node_id.to_hex(),
            "created_ms": created.created_ms,
            "kdf": {
                "name": crate::identity_backup::KDF_NAME,
                "m_cost": created.m_cost,
                "t_cost": created.t_cost,
                "p_cost": created.p_cost,
                "salt": crate::json::b64(&created.salt),
            },
        }),
    );
    mark_no_store(response)
}

fn identity_backup_restore(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    if request.body.len() > MAX_IDENTITY_BACKUP_BODY {
        return identity_backup_too_large();
    }
    let body: IdentityRestoreRequest = match serde_json::from_slice(&request.body) {
        Ok(body) => body,
        Err(_) => {
            return HttpResponse::json(
                400,
                serde_json::json!({
                    "error": "bad_request",
                    "code": "bad_request",
                    "message": "Send JSON { \"confirm\": true, \"passphrase\": \"…\", \
                                \"backup\": \"<base64 OMBK1>\" }.",
                    "help_topic": "security",
                }),
            );
        }
    };
    if !body.confirm {
        return HttpResponse::json(
            400,
            serde_json::json!({
                "error": "confirmation_required",
                "code": "confirmation_required",
                "message": "confirm must be the boolean true to restore an identity backup.",
                "help_topic": "security",
            }),
        );
    }
    if body.backup.len() > MAX_IDENTITY_BACKUP_B64 {
        return identity_backup_too_large();
    }
    let Some(backup) = crate::json::b64_decode(&body.backup) else {
        return identity_error_response(crate::identity_backup::BackupError::Malformed(
            "backup is not base64",
        ));
    };
    let passphrase = zeroize::Zeroizing::new(body.passphrase);
    let seed_path = identity_seed_path(state);
    match state
        .shared
        .authoring
        .restore_identity_backup(&seed_path, &backup, passphrase.as_bytes())
    {
        Ok(restored) => mark_no_store(HttpResponse::json(
            202,
            serde_json::json!({
                "ok": true,
                "node_id": restored.node_id.to_hex(),
                "restart_required": true,
            }),
        )),
        Err(runtime::IdentityRestoreError::Backup(error)) => identity_error_response(error),
        Err(runtime::IdentityRestoreError::Write(error)) => {
            // Never include the seed or backup bytes; the error is a filesystem failure.
            tracing::warn!(
                error = %error,
                path = %seed_path.display(),
                "failed to persist a restored identity seed"
            );
            mark_no_store(HttpResponse::json(
                500,
                serde_json::json!({
                    "error": "internal",
                    "code": "internal",
                    "message": "The bridge could not write the restored identity. Nothing was \
                                changed; check the data-directory permissions and try again.",
                    "help_topic": "security",
                }),
            ))
        }
    }
}

/// Record one mutating REST call in the bounded activity log (never bodies or secrets).
fn record_activity(request: &HttpRequest, response: &HttpResponse, state: &HttpState) {
    if !activity::is_write_method(&request.method) {
        return;
    }
    if !request.path.starts_with("/api/") || request.path == "/api/health" {
        return;
    }
    // Only authenticated mutations are logged; failed auth attempts are not actions.
    if !authorized(request, &state.token) {
        return;
    }
    let source = activity::source_from_headers(&request.headers);
    let ok = (200..300).contains(&response.status);
    let error = if ok {
        None
    } else {
        let value: Option<Value> = serde_json::from_slice(&response.body).ok();
        value
            .as_ref()
            .and_then(|value| value.get("message").and_then(|v| v.as_str()))
            .map(|message| message.chars().take(200).collect())
    };
    let summary = summarize_activity(request);
    state
        .activity
        .record(&source, &request.method, &request.path, summary, ok, error);
}

fn summarize_activity(request: &HttpRequest) -> String {
    let path = request.path.as_str();
    let body: Option<Value> = if request.body.len() <= MAX_JSON_BODY {
        serde_json::from_slice(&request.body).ok()
    } else {
        None
    };
    let text = |key: &str| {
        body.as_ref()
            .and_then(|body| body.get(key))
            .and_then(|value| value.as_str())
    };
    match (request.method.as_str(), path) {
        ("POST", "/api/messages") => format!(
            "send direct message to {} ({} bytes)",
            text("to").unwrap_or("?"),
            text("text").map(str::len).unwrap_or(0)
        ),
        ("POST", _) if path.starts_with("/api/channels/") && path.ends_with("/messages") => {
            format!(
                "send channel message ({} bytes)",
                text("text").map(str::len).unwrap_or(0)
            )
        }
        ("POST", "/api/attachments") => format!(
            "upload attachment ({} bytes, {})",
            request.body.len(),
            request.header("content-type").unwrap_or("unknown")
        ),
        ("POST", "/api/pages/publish") => {
            format!("publish page bundle ({} bytes)", request.body.len())
        }
        ("POST", "/api/pages/sign") => {
            format!("sign page manifest ({} bytes)", request.body.len())
        }
        ("POST", "/api/pages/delta") => {
            format!("apply page delta ({} bytes)", request.body.len())
        }
        ("POST", "/api/pages/catalog/announce") => {
            format!("announce page catalog ({} bytes)", request.body.len())
        }
        ("DELETE", "/api/pages/catalog") => "clear page catalog".to_string(),
        ("DELETE", "/api/pages/cache") => "clear page cache".to_string(),
        ("PUT", "/api/pages/mirror") => {
            let enabled = body
                .as_ref()
                .and_then(|body| body.get("config").or(Some(body)))
                .and_then(|config| config.get("enabled"))
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            format!("replace mirror config (enabled={enabled})")
        }
        ("POST", "/api/pages/mirror/refresh") => {
            let id = text("id").or_else(|| text("entry")).unwrap_or("all");
            format!("refresh mirror entries ({id})")
        }
        ("DELETE", _) if path.starts_with("/api/pages/mirror/entries/") => {
            format!(
                "remove mirror entry {} (purge={})",
                &path["/api/pages/mirror/entries/".len()..],
                request.query_param("purge").is_some_and(is_true)
            )
        }
        ("POST", "/api/position") => "share position".to_string(),
        ("POST", "/api/announce") => "announce".to_string(),
        ("POST", "/api/identity/backup") => "export identity backup (OMBK1, Argon2id)".to_string(),
        ("POST", "/api/identity/restore") => {
            "restore identity backup (written; restart required)".to_string()
        }
        ("POST", "/api/admin/reset") => {
            let new_identity = body
                .as_ref()
                .and_then(|body| body.get("new_identity"))
                .and_then(|value| value.as_bool())
                .unwrap_or(true);
            format!("factory reset confirmed (new_identity={new_identity})")
        }
        ("PATCH", "/api/config") | ("POST", "/api/config") => {
            let override_patch = body
                .as_ref()
                .and_then(|body| body.get("regulatory_override"))
                .filter(|value| value.is_object());
            match override_patch {
                Some(patch) => {
                    let enabled = patch.get("enabled").and_then(|v| v.as_bool());
                    let mut summary = String::from("regulatory override");
                    if let Some(enabled) = enabled {
                        summary.push_str(&format!(" enabled={enabled}"));
                    }
                    if let Some(duty) = patch.get("duty_cycle_pct").and_then(|v| v.as_u64()) {
                        summary.push_str(&format!(" duty={duty}%"));
                    }
                    if let Some(power) = patch.get("max_power_dbm").and_then(|v| v.as_i64()) {
                        summary.push_str(&format!(" power={power}dBm"));
                    }
                    if let Some(frequency) = patch.get("frequency_khz").and_then(|v| v.as_u64()) {
                        summary.push_str(&format!(" frequency={frequency}kHz"));
                    }
                    if patch.get("acknowledged").and_then(|v| v.as_bool()) == Some(true)
                        || patch.get("confirm").and_then(|v| v.as_bool()) == Some(true)
                    {
                        summary.push_str(" acknowledged=true");
                    }
                    if let Some(reason) = patch.get("reason").and_then(|v| v.as_str()) {
                        let reason: String = reason.chars().take(80).collect();
                        summary.push_str(&format!(" reason={reason:?}"));
                    }
                    summary
                }
                None => "update config".to_string(),
            }
        }
        ("POST", "/api/channels") => {
            format!("create channel {}", text("name").unwrap_or("?"))
        }
        ("POST", "/api/channels/join") => "join channel".to_string(),
        ("POST", "/api/contacts") => format!(
            "add contact {}",
            text("node_id")
                .or_else(|| text("invite_url"))
                .map(|v| { v.chars().take(40).collect::<String>() })
                .unwrap_or_else(|| "via invite".to_string())
        ),
        ("PUT", _) if path.starts_with("/api/gateways/") => format!(
            "upsert gateway {}",
            gateway_route_id(path, None).unwrap_or("?")
        ),
        ("DELETE", _) if path.starts_with("/api/gateways/") => format!(
            "remove gateway {}",
            gateway_route_id(path, None).unwrap_or("?")
        ),
        ("POST", _) if path.starts_with("/api/gateways/") && path.ends_with("/test") => format!(
            "test gateway {}",
            gateway_route_id(path, Some("/test")).unwrap_or("?")
        ),
        ("PUT", _) if backbone_link_name(path).is_some() => format!(
            "upsert backbone link {}",
            backbone_link_name(path).unwrap_or("?")
        ),
        ("DELETE", _) if backbone_link_name(path).is_some() => format!(
            "remove backbone link {}",
            backbone_link_name(path).unwrap_or("?")
        ),
        ("POST", "/api/backbone/config") => "update backbone config".to_string(),
        ("POST", "/api/backbone/token/rotate") => {
            "rotate backbone token (returned once)".to_string()
        }
        ("DELETE", _) if path.starts_with("/api/backbone/peers/") => format!(
            "kick backbone peer {}",
            &path["/api/backbone/peers/".len()..]
        ),
        ("POST", "/api/setup/quick") => format!(
            "quick setup (role={}, country={})",
            text("role").unwrap_or("client"),
            text("country").unwrap_or("?")
        ),
        ("POST", _) if path.starts_with("/api/messages/") && path.ends_with("/read") => {
            format!(
                "mark message {} read",
                &path["/api/messages/".len()..path.len() - "/read".len()]
            )
        }
        ("POST", _) if path.starts_with("/api/messages/") && path.ends_with("/retry") => {
            format!(
                "retry message {}",
                &path["/api/messages/".len()..path.len() - "/retry".len()]
            )
        }
        ("POST", _) if path.starts_with("/api/messages/") && path.ends_with("/cancel") => {
            format!(
                "cancel message {}",
                &path["/api/messages/".len()..path.len() - "/cancel".len()]
            )
        }
        (method, path) => format!("{method} {path}"),
    }
}

fn internal_error(error: anyhow::Error) -> HttpResponse {
    tracing::warn!(%error, "request failed");
    HttpResponse::json(
        500,
        serde_json::json!({ "error": "internal", "message": error.to_string() }),
    )
}

async fn upload_attachment(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    if request.body.len() > MAX_ATTACHMENT_BYTES {
        return HttpResponse::error(413, "too_large");
    }
    let Some(content_type) = request.header("content-type") else {
        return HttpResponse::json(
            400,
            serde_json::json!({ "error": "bad_request", "message": "Content-Type required" }),
        );
    };
    let content_type = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_string();
    if content_type.is_empty() {
        return HttpResponse::json(
            400,
            serde_json::json!({ "error": "bad_request", "message": "Content-Type required" }),
        );
    }
    if let Err(error) = validate_mime(&content_type) {
        return bad_request(&error.to_string());
    }
    let filename = request.header("x-openmesh-filename").map(|s| s.to_string());
    let duration_ms = request
        .header("x-openmesh-duration-ms")
        .and_then(|v| v.parse::<u32>().ok());
    match state
        .shared
        .attachments
        .put(
            &content_type,
            filename.as_deref(),
            duration_ms,
            &request.body,
        )
        .await
    {
        Ok(meta) => HttpResponse::json(
            200,
            serde_json::json!({ "id": meta.id, "size": meta.size, "sha256": meta.sha256 }),
        ),
        Err(e) => internal_error(e),
    }
}

fn default_true_json() -> bool {
    true
}

#[derive(serde::Deserialize)]
struct PagePublishBody {
    #[serde(default)]
    confirm: bool,
    manifest: String,
    #[serde(default)]
    blocks: HashMap<String, String>,
    #[serde(default = "default_true_json")]
    public: bool,
    #[serde(default = "default_true_json")]
    pinned: bool,
}

fn mirror_error_response(error: MirrorError) -> HttpResponse {
    let mut payload = serde_json::json!({
        "error": error.code,
        "code": error.code,
        "message": error.message,
        "help_topic": "getting-started",
    });
    if let Some(retry_after_ms) = error.retry_after_ms {
        payload["retry_after_ms"] = serde_json::json!(retry_after_ms);
    }
    let mut response = HttpResponse::json(error.status, payload);
    if let Some(retry_after_ms) = error.retry_after_ms {
        let seconds = retry_after_ms.div_ceil(1000).max(1);
        response
            .extra_headers
            .push(("Retry-After".to_string(), seconds.to_string()));
    }
    response
}

fn mirror_profile_region(
    snapshot: &crate::runtime::Snapshot,
) -> (
    &'static openmesh_core::util::LoraProfile,
    &'static openmesh_core::util::Region,
) {
    let profile = openmesh_core::util::PROFILES
        .iter()
        .find(|profile| {
            profile
                .name
                .eq_ignore_ascii_case(&snapshot.config.radio.profile)
        })
        .unwrap_or(&openmesh_core::util::MEDIUM_FAST);
    let region = openmesh_core::util::REGIONS
        .iter()
        .find(|region| {
            region
                .name
                .eq_ignore_ascii_case(&snapshot.config.radio.region)
        })
        .unwrap_or(&openmesh_core::util::REGIONS[0]);
    (profile, region)
}

fn mirror_body_too_large() -> HttpResponse {
    HttpResponse::json(
        413,
        serde_json::json!({
            "error": "too_large",
            "code": "too_large",
            "message": format!("mirror request body exceeds {MAX_MIRROR_BODY} bytes"),
            "help_topic": "getting-started",
        }),
    )
}

async fn mirror_put_route(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    if request.body.len() > MAX_MIRROR_BODY {
        return mirror_body_too_large();
    }
    let body = match parse_json_body(request) {
        Ok(body) => body,
        Err(response) => return response,
    };
    if body.get("confirm").and_then(|value| value.as_bool()) != Some(true) {
        return confirmation_required("replacing the mirror config requires {\"confirm\": true}");
    }
    // Accept both the documented `{"confirm":true,"config":{...}}` envelope and the CLI's
    // `{"confirm":true,"version":1,...}` top-level form. Only a body that actually names config
    // fields is accepted; a bare confirmation must not wipe the operator's policy.
    let config_value = match body.get("config") {
        Some(config) => config.clone(),
        None => {
            let object = body.as_object().cloned().unwrap_or_default();
            let has_config_field = ["version", "entries", "allow_hosts", "limits", "operator"]
                .iter()
                .any(|key| object.contains_key(*key));
            if !has_config_field {
                return bad_request(
                    "mirror config write requires a \"config\" object or the config fields at \
                     the top level",
                );
            }
            let mut object = object;
            object.remove("confirm");
            object.remove("state");
            serde_json::Value::Object(object)
        }
    };
    let config: crate::mirror::config::MirrorConfig = match serde_json::from_value(config_value) {
        Ok(config) => config,
        Err(error) => {
            return HttpResponse::json(
                400,
                serde_json::json!({
                    "error": "invalid_config",
                    "code": "invalid_config",
                    "message": format!("mirror config is malformed: {error}"),
                    "help_topic": "getting-started",
                }),
            );
        }
    };
    match state
        .shared
        .mirror
        .apply_config(openmesh_core::util::now_ms(), config)
        .await
    {
        Ok(payload) => HttpResponse::json(200, payload),
        Err(error) => mirror_error_response(error),
    }
}

async fn mirror_refresh_route(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    if request.body.len() > MAX_MIRROR_BODY {
        return mirror_body_too_large();
    }
    let body = if request.body.is_empty() {
        serde_json::Value::Null
    } else {
        match parse_json_body(request) {
            Ok(body) => body,
            Err(response) => return response,
        }
    };
    if body.get("confirm").and_then(|value| value.as_bool()) != Some(true) {
        return confirmation_required("refreshing a mirror requires {\"confirm\": true}");
    }
    let id = body
        .get("id")
        .or_else(|| body.get("entry"))
        .and_then(|value| value.as_str())
        .map(str::to_string)
        .or_else(|| request.query_param("id").map(str::to_string));
    let (profile, region) = {
        let snapshot = state.shared.snapshot.read().await;
        mirror_profile_region(&snapshot)
    };
    match state
        .shared
        .mirror
        .refresh(
            openmesh_core::util::now_ms(),
            id.as_deref(),
            profile,
            region,
        )
        .await
    {
        Ok(report) => HttpResponse::json(202, serde_json::to_value(report).unwrap_or_default()),
        Err(error) => mirror_error_response(error),
    }
}

fn is_true(value: &str) -> bool {
    value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
}

async fn mirror_delete_entry_route(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    let Some(id) = request
        .path
        .strip_prefix("/api/pages/mirror/entries/")
        .filter(|id| !id.is_empty() && !id.contains('/'))
    else {
        return HttpResponse::error(404, "not_found");
    };
    let mut confirmed = request.query_param("confirm").is_some_and(is_true);
    let mut purge = request.query_param("purge").is_some_and(is_true);
    if !request.body.is_empty() {
        if request.body.len() > MAX_MIRROR_BODY {
            return mirror_body_too_large();
        }
        match parse_json_body(request) {
            Ok(body) => {
                confirmed |= body.get("confirm").and_then(|value| value.as_bool()) == Some(true);
                purge |= body.get("purge").and_then(|value| value.as_bool()) == Some(true);
            }
            Err(response) => return response,
        }
    }
    if !confirmed {
        return confirmation_required(
            "removing a mirror entry requires ?confirm=true (or {\"confirm\": true}); add              ?purge=true to delete the site immediately instead of staging a takedown",
        );
    }
    match state
        .shared
        .mirror
        .remove_entry(openmesh_core::util::now_ms(), id, purge)
        .await
    {
        Ok(payload) => HttpResponse::json(200, payload),
        Err(error) => mirror_error_response(error),
    }
}

fn page_error_response(error: PageError) -> HttpResponse {
    HttpResponse::json(
        error.status(),
        serde_json::json!({
            "error": error.code(),
            "code": error.code(),
            "message": error.to_string(),
            "help_topic": "getting-started",
        }),
    )
}

fn confirmation_required(message: &str) -> HttpResponse {
    HttpResponse::json(
        400,
        serde_json::json!({
            "error": "confirmation_required",
            "code": "confirmation_required",
            "message": message,
            "help_topic": "getting-started",
        }),
    )
}

fn fetch_requested(request: &HttpRequest) -> bool {
    request
        .query_param("fetch")
        .map(|value| {
            value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
        })
        .unwrap_or(false)
}

fn fetch_peer(request: &HttpRequest) -> Result<openmesh_core::NodeId, HttpResponse> {
    request
        .query_param("peer")
        .and_then(parse_node_id)
        .ok_or_else(|| {
            HttpResponse::json(
                400,
                serde_json::json!({
                    "error": "bad_request",
                    "code": "bad_request",
                    "message": "fetch requires a valid ?peer=<node-id> parameter",
                    "help_topic": "getting-started",
                }),
            )
        })
}

#[derive(serde::Deserialize)]
struct PageDeltaBody {
    #[serde(default)]
    confirm: bool,
    delta: String,
}

#[derive(serde::Deserialize)]
struct PageSignBody {
    #[serde(default)]
    confirm: bool,
    manifest_body: String,
}

/// Sign one canonical `ManifestBody` with the bridge authoring identity.
///
/// Token authentication happens before the router; this endpoint adds the bounded-body,
/// `confirm`, v1 manifest-limit and site-key checks from docs/design/pages.md §10.1. The identity
/// seed never appears in the request, the response or the activity log.
fn sign_pages(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    if request.body.len() > MAX_SIGN_BODY_BYTES {
        return HttpResponse::error(413, "too_large");
    }
    let body: PageSignBody = match serde_json::from_slice(&request.body) {
        Ok(body) => body,
        Err(error) => return bad_request(&format!("invalid sign body: {error}")),
    };
    if !body.confirm {
        return confirmation_required("confirm must be true to sign a page manifest");
    }
    let Some(body_bytes) = crate::json::b64_decode(&body.manifest_body) else {
        return bad_request("manifest_body must be base64 of the canonical ManifestBody bytes");
    };
    if body_bytes.len() > limits::MAX_MANIFEST_ENVELOPE_BYTES {
        return page_error_response(PageError::TooLarge(format!(
            "manifest body is {} B, over the hard limit of {} B",
            body_bytes.len(),
            limits::MAX_MANIFEST_ENVELOPE_BYTES
        )));
    }
    let manifest: ManifestBody = match cbor_from_bytes(&body_bytes) {
        Ok(manifest) => manifest,
        Err(error) => {
            return bad_request(&format!(
                "manifest_body is not a valid canonical ManifestBody: {error}"
            ));
        }
    };
    if let Err(error) = manifest.validate() {
        return bad_request(&format!("manifest_body is invalid: {error}"));
    }
    if manifest.canonical_bytes() != body_bytes {
        return bad_request(
            "manifest_body must be canonical CBOR produced from the same ManifestBody fields",
        );
    }
    let site_key = state.shared.authoring.site_key();
    if manifest.site != site_key {
        return page_error_response(PageError::Conflict(format!(
            "manifest site {} does not match the bridge authoring key {}",
            manifest.site.to_hex(),
            site_key.to_hex()
        )));
    }
    match state.shared.authoring.sign(&manifest) {
        Ok(envelope) => {
            let envelope_bytes = envelope.to_bytes();
            HttpResponse::json(
                200,
                serde_json::json!({
                    "site_key": site_key.to_hex(),
                    "signature": b64(&envelope.sig),
                    "envelope": b64(&envelope_bytes),
                }),
            )
        }
        Err(openmesh_core::Error::PayloadTooLarge { size, max }) => {
            page_error_response(PageError::TooLarge(format!(
                "manifest envelope is {size} B, over the hard limit of {max} B"
            )))
        }
        Err(error) => bad_request(&format!("signing the manifest failed: {error}")),
    }
}

async fn publish_pages(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    if request.body.len() > MAX_PUBLISH_BODY_BYTES {
        return HttpResponse::error(413, "too_large");
    }
    let body: PagePublishBody = match serde_json::from_slice(&request.body) {
        Ok(body) => body,
        Err(error) => return bad_request(&format!("invalid publish body: {error}")),
    };
    if !body.confirm {
        return confirmation_required("confirm must be true to publish a page bundle");
    }
    let Some(envelope) = crate::json::b64_decode(&body.manifest) else {
        return bad_request("manifest must be base64 of the canonical manifest envelope");
    };
    let mut blocks = Vec::with_capacity(body.blocks.len());
    for (key, encoded) in &body.blocks {
        let Ok(block) = BlockId::from_hex(key.trim()) else {
            return bad_request("block keys must be 64 hex characters");
        };
        let Some(bytes) = crate::json::b64_decode(encoded) else {
            return bad_request("block values must be base64");
        };
        blocks.push((block, bytes));
    }
    match state.shared.pages.publish_bundle(
        &envelope,
        blocks,
        body.public,
        body.pinned,
        openmesh_core::util::now_ms(),
    ) {
        Ok(outcome) => HttpResponse::json(
            200,
            serde_json::to_value(outcome).unwrap_or_else(|_| serde_json::json!({ "ok": true })),
        ),
        Err(error) => page_error_response(error),
    }
}

/// `POST /api/pages/delta`: apply one canonical block-level page delta to the cached base
/// (pages-deltas.md §6/§8.4). The request is base64 because JSON has no byte strings; the store
/// enforces the 4 KiB delta / 2 KiB manifest bounds and every verification rule.
fn apply_page_delta(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    if request.body.len() > MAX_DELTA_BODY_BYTES {
        return HttpResponse::error(413, "too_large");
    }
    let body: PageDeltaBody = match serde_json::from_slice(&request.body) {
        Ok(body) => body,
        Err(error) => return bad_request(&format!("invalid delta body: {error}")),
    };
    if !body.confirm {
        return confirmation_required("confirm must be true to apply a page delta");
    }
    let Some(delta) = crate::json::b64_decode(&body.delta) else {
        return bad_request("delta must be base64 of the canonical PageDelta CBOR bytes");
    };
    match state
        .shared
        .pages
        .ingest_delta(&delta, true, openmesh_core::util::now_ms())
    {
        Ok(ingest) => HttpResponse::json(
            200,
            serde_json::to_value(ingest).unwrap_or_else(|_| serde_json::json!({ "ok": true })),
        ),
        Err(error) => page_error_response(error),
    }
}

async fn page_site_route(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    let path = request.path.as_str();
    let rest = match path.strip_prefix("/api/pages/sites/") {
        Some(rest) => rest,
        None => return HttpResponse::error(404, "not_found"),
    };
    // Split into exact segments rather than stripping suffixes: `/block/:id` must be one site
    // key and one 64-hex block id, so `..`, an extra slash or a path-looking id can never reach
    // the store as a file name. The block id parser also rejects non-hex input.
    let segments: Vec<&str> = rest.split('/').collect();
    let (key, route) = match segments.as_slice() {
        [key] => (*key, PageRoute::Detail),
        [key, "page"] => (*key, PageRoute::Page),
        [key, "block", id] => (*key, PageRoute::Block(id)),
        _ => return HttpResponse::error(404, "not_found"),
    };
    if key.is_empty() || key.contains('/') {
        return bad_request("site key must be one path segment");
    }
    let site = match SiteKey::from_hex(key) {
        Ok(site) => site,
        Err(error) => return page_error_response(PageError::BadRequest(error.to_string())),
    };
    match route {
        PageRoute::Page => page_content_route(request, state, site).await,
        PageRoute::Block(id) => match BlockId::from_hex(id) {
            Ok(block) => block_content_route(state, site, block).await,
            Err(error) => page_error_response(PageError::BadRequest(error.to_string())),
        },
        PageRoute::Detail => site_detail_route(request, state, site).await,
    }
}

enum PageRoute<'a> {
    Detail,
    Page,
    Block(&'a str),
}

async fn site_detail_route(
    request: &HttpRequest,
    state: &Arc<HttpState>,
    site: SiteKey,
) -> HttpResponse {
    match state.shared.pages.site_detail(&site) {
        Ok(Some(detail)) => HttpResponse::json(
            200,
            serde_json::to_value(detail).unwrap_or_else(|_| serde_json::json!({})),
        ),
        Ok(None) if fetch_requested(request) => {
            let peer = match fetch_peer(request) {
                Ok(peer) => peer,
                Err(response) => return response,
            };
            match runtime::run_command(
                &state.shared,
                CommandKind::PageFetch {
                    site,
                    path: None,
                    peer,
                },
            )
            .await
            {
                Ok(value) => HttpResponse::json(202, value),
                Err(error) => command_error_response(error),
            }
        }
        Ok(None) => HttpResponse::json(
            404,
            serde_json::json!({ "error": "not_found", "message": "unknown site" }),
        ),
        Err(error) => page_error_response(error),
    }
}

async fn page_content_route(
    request: &HttpRequest,
    state: &Arc<HttpState>,
    site: SiteKey,
) -> HttpResponse {
    let path = match request.query_param("path") {
        Some(raw) => match PagePath::parse(raw) {
            Ok(path) => Some(path),
            Err(error) => return page_error_response(PageError::BadRequest(error.to_string())),
        },
        None => None,
    };
    match state.shared.pages.page_read(&site, path.as_ref()) {
        Ok(PageRead::Found(content)) => page_content_response(content),
        Ok(PageRead::UnknownPage) => HttpResponse::json(
            404,
            serde_json::json!({ "error": "not_found", "message": "unknown page path" }),
        ),
        Ok(PageRead::UnknownSite) | Ok(PageRead::BlockMissing(_)) if fetch_requested(request) => {
            let peer = match fetch_peer(request) {
                Ok(peer) => peer,
                Err(response) => return response,
            };
            let request_path = path.or_else(|| PagePath::parse("index").ok());
            match runtime::run_command(
                &state.shared,
                CommandKind::PageFetch {
                    site,
                    path: request_path,
                    peer,
                },
            )
            .await
            {
                Ok(value) => HttpResponse::json(202, value),
                Err(error) => command_error_response(error),
            }
        }
        Ok(PageRead::UnknownSite) => HttpResponse::json(
            404,
            serde_json::json!({ "error": "not_found", "message": "unknown site" }),
        ),
        Ok(PageRead::BlockMissing(page)) => HttpResponse::json(
            404,
            serde_json::json!({
                "error": "not_found",
                "code": "block_missing",
                "message": "the page block is not cached on this bridge",
                "page": page,
            }),
        ),
        Err(error) => page_error_response(error),
    }
}

/// `GET /api/pages/sites/:key/block/:id` — raw bytes of one manifest-referenced block.
///
/// This is the per-block read the web/Android renderers use to load an image tier only after the
/// user explicitly asks for it (pages.md §4.6/§6.3). The route is token-authenticated by the
/// global `/api/` check; it never accepts a URL or a filesystem path. Public sites, session-private
/// sites and opt-in private caches follow the same visibility as the page route.
async fn block_content_route(
    state: &Arc<HttpState>,
    site: SiteKey,
    block: BlockId,
) -> HttpResponse {
    match state.shared.pages.block_read(&site, &block) {
        Ok(BlockRead::Found(content)) => block_content_response(content),
        Ok(BlockRead::UnknownBlock) => HttpResponse::json(
            404,
            serde_json::json!({
                "error": "not_found",
                "code": "block_missing",
                "message": "the block is not cached for this site",
                "block": block.to_hex(),
            }),
        ),
        Ok(BlockRead::UnknownSite) => HttpResponse::json(
            404,
            serde_json::json!({ "error": "not_found", "message": "unknown site" }),
        ),
        Err(error) => page_error_response(error),
    }
}

fn block_content_response(content: BlockContent) -> HttpResponse {
    let mut response = HttpResponse::bytes(200, content.mime, content.bytes);
    response
        .extra_headers
        .push(("X-OpenMesh-Site".to_string(), content.site));
    response
        .extra_headers
        .push(("X-OpenMesh-Block".to_string(), content.block));
    response.extra_headers.push((
        "X-OpenMesh-Version".to_string(),
        content.version.to_string(),
    ));
    response
        .extra_headers
        .push(("X-OpenMesh-Size".to_string(), content.size.to_string()));
    response
        .extra_headers
        .push(("X-OpenMesh-Asset".to_string(), content.asset.to_string()));
    response.extra_headers.push((
        "X-OpenMesh-Private".to_string(),
        content.private.to_string(),
    ));
    response
}

fn page_content_response(content: crate::pages::PageContent) -> HttpResponse {
    let mut response = HttpResponse::bytes(200, content.mime, content.bytes);
    response
        .extra_headers
        .push(("X-OpenMesh-Site".to_string(), content.site));
    response
        .extra_headers
        .push(("X-OpenMesh-Page".to_string(), content.path));
    response
        .extra_headers
        .push(("X-OpenMesh-Block".to_string(), content.block));
    response.extra_headers.push((
        "X-OpenMesh-Version".to_string(),
        content.version.to_string(),
    ));
    // Page documents are data, never active content from the bridge origin.
    response
        .extra_headers
        .push(("Content-Disposition".to_string(), "attachment".to_string()));
    response
}

/// Map a catalog-store error onto the documented REST error envelope.
fn catalog_error_response(error: CatalogError) -> HttpResponse {
    let status = error.status();
    let code = error.code();
    let retry_after_ms = match &error {
        CatalogError::RateLimited { retry_after_ms } => Some(*retry_after_ms),
        _ => None,
    };
    let mut value = serde_json::json!({
        "error": code,
        "code": code,
        "message": error.to_string(),
        "help_topic": "getting-started",
    });
    if let Some(retry_after_ms) = retry_after_ms {
        value["retry_after_ms"] = serde_json::json!(retry_after_ms);
    }
    HttpResponse::json(status, value)
}

/// `GET /api/pages/catalog?fresh=1&limit=50`: untrusted site hints, newest seen first.
fn catalog_list_route(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    let fresh_only = request
        .query_param("fresh")
        .map(|value| {
            value == "1" || value.eq_ignore_ascii_case("true") || value.eq_ignore_ascii_case("yes")
        })
        .unwrap_or(false);
    let limit = match request.query_param("limit") {
        Some(value) => match value.parse::<usize>() {
            Ok(limit) if limit > 0 => limit.min(MAX_LIST_LIMIT),
            _ => return bad_request("limit must be a positive integer"),
        },
        None => DEFAULT_LIST_LIMIT,
    };
    match state
        .shared
        .catalog
        .list(fresh_only, limit, openmesh_core::util::now_ms())
    {
        Ok(list) => HttpResponse::json(
            200,
            serde_json::to_value(list).unwrap_or_else(|_| serde_json::json!({})),
        ),
        Err(error) => catalog_error_response(error),
    }
}

#[derive(serde::Deserialize)]
struct PageCatalogAnnounceBody {
    #[serde(default)]
    confirm: bool,
    catalog: String,
}

/// `POST /api/pages/catalog/announce`: confirm-gated publish of one catalog on the Public Mesh.
///
/// A catalog is a hint list, not a signed page bundle: the request is the exact canonical CBOR
/// (base64 in JSON), bounded to the core 2 KiB catalog limit and to this radio profile's
/// attachment cap. Stale/equal-version-different entries against a tracked hint are `409`; the
/// per-site announce limiter is `429`; the resource is sent as one attachment on the built-in
/// Public Mesh channel with no chat message. `202` means the transfer was queued.
async fn announce_catalog(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    if request.body.len() > MAX_ANNOUNCE_BODY_BYTES {
        return HttpResponse::error(413, "too_large");
    }
    let body: PageCatalogAnnounceBody = match serde_json::from_slice(&request.body) {
        Ok(body) => body,
        Err(error) => return bad_request(&format!("invalid catalog announce body: {error}")),
    };
    if !body.confirm {
        return confirmation_required("confirm must be true to announce a site catalog");
    }
    let Some(bytes) = crate::json::b64_decode(&body.catalog) else {
        return bad_request("catalog must be base64 of the canonical catalog CBOR bytes");
    };
    let document = match decode_catalog(&bytes) {
        Ok(document) => document,
        Err(error) => return catalog_error_response(error),
    };
    // The on-air payload is always the canonical form: a tolerated non-canonical input is
    // normalized once here so every receiver computes the same content id.
    let Ok(canonical) = document.canonical_bytes() else {
        return bad_request("catalog could not be re-encoded as canonical CBOR");
    };
    let now = openmesh_core::util::now_ms();
    if let Err(error) = state.shared.catalog.prepare_announce(&document, now) {
        return catalog_error_response(error);
    }
    match runtime::run_command(
        &state.shared,
        CommandKind::PublishCatalog { catalog: canonical },
    )
    .await
    {
        Ok(_) => match state.shared.catalog.record_announce(&document, now) {
            Ok(outcome) => HttpResponse::json(
                202,
                serde_json::to_value(outcome).unwrap_or_else(|_| serde_json::json!({})),
            ),
            Err(error) => catalog_error_response(error),
        },
        Err(error) if error.code == "too_large" => HttpResponse::json(
            413,
            serde_json::json!({
                "error": "too_large",
                "code": "too_large",
                "message": error.message,
                "help_topic": "getting-started",
            }),
        ),
        Err(error) if matches!(error.code.as_str(), "unavailable" | "timeout") => {
            HttpResponse::json(
                503,
                serde_json::json!({
                    "error": "unavailable",
                    "code": "unavailable",
                    "message": "the bridge engine is not running; start the bridge (not --api-only) to announce",
                    "help_topic": "getting-started",
                }),
            )
        }
        Err(error) => bad_request(&error.message),
    }
}

/// `DELETE /api/pages/catalog`: drop every local hint (never cached sites or pages).
fn clear_catalog(state: &Arc<HttpState>) -> HttpResponse {
    match state.shared.catalog.clear() {
        Ok(cleared) => HttpResponse::json(200, serde_json::json!({ "cleared": cleared })),
        Err(error) => catalog_error_response(error),
    }
}

fn clear_pages_cache(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    let confirmed = if request.body.is_empty() {
        request
            .query_param("confirm")
            .map(|value| {
                value == "1"
                    || value.eq_ignore_ascii_case("true")
                    || value == "CLEAR"
                    || value == "WIPE"
            })
            .unwrap_or(false)
    } else {
        match parse_json_body(request) {
            Ok(body) => body
                .get("confirm")
                .map(|value| {
                    value.as_bool() == Some(true)
                        || value.as_str() == Some("CLEAR")
                        || value.as_str() == Some("WIPE")
                })
                .unwrap_or(false),
            Err(response) => return response,
        }
    };
    if !confirmed {
        return confirmation_required("confirm must be true to clear the page cache");
    }
    match state.shared.pages.clear(openmesh_core::util::now_ms()) {
        Ok(report) => {
            let mut value = serde_json::to_value(report)
                .unwrap_or_else(|_| serde_json::json!({ "cleared": true }));
            if let Some(object) = value.as_object_mut() {
                object.insert("cleared".into(), serde_json::json!(true));
            }
            HttpResponse::json(200, value)
        }
        Err(error) => page_error_response(error),
    }
}

async fn serve_static(request: &HttpRequest, state: &Arc<HttpState>) -> HttpResponse {
    let Some(root) = state.web_root.as_ref() else {
        if request.path == "/" {
            return HttpResponse::text(
                200,
                format!(
                    "OpenMesh bridge {} — API at /api/health. Build apps/web and restart with \
                     --serve-web apps/web/dist to serve the UI.\n",
                    openmesh_core::CRATE_VERSION
                ),
            );
        }
        return HttpResponse::error(404, "not_found");
    };
    let decoded = percent_decode(request.path.trim_start_matches('/'));
    let mut relative = PathBuf::new();
    for component in Path::new(&decoded).components() {
        match component {
            std::path::Component::Normal(part) => relative.push(part),
            std::path::Component::CurDir => {}
            _ => return HttpResponse::error(400, "bad_request"),
        }
    }
    let direct = root.join(&relative);
    let candidate = if direct.is_file() {
        Some(direct)
    } else {
        // SPA fallback: unknown routes serve index.html when it exists.
        let index = root.join("index.html");
        index.is_file().then_some(index)
    };
    let Some(path) = candidate else {
        return HttpResponse::error(404, "not_found");
    };
    match tokio::fs::read(&path).await {
        Ok(bytes) => HttpResponse::bytes(200, mime_for(&path), bytes),
        Err(e) => {
            tracing::debug!(path = %path.display(), error = %e, "static file read failed");
            HttpResponse::error(404, "not_found")
        }
    }
}

fn mime_for(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "html" | "htm" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "webmanifest" => "application/json",
        "map" => "application/json",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "svg" => "image/svg+xml",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "wasm" => "application/wasm",
        "txt" => "text/plain; charset=utf-8",
        "mp3" => "audio/mpeg",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        _ => "application/octet-stream",
    }
}

async fn stream_sse(mut stream: TcpStream, state: Arc<HttpState>) -> std::io::Result<()> {
    let header = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: keep-alive\r\nX-Accel-Buffering: no\r\n\r\n";
    stream.write_all(header.as_bytes()).await?;
    let mut events = state.shared.events.subscribe();
    let mut shutdown = state.shutdown.clone();
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            event = events.recv() => match event {
                Ok(json) => {
                    if stream.write_all(format!("data: {json}\n\n").as_bytes()).await.is_err() {
                        break;
                    }
                }
                Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => continue,
                Err(_) => break,
            }
        }
    }
    Ok(())
}

async fn write_response(stream: &mut TcpStream, response: HttpResponse) -> std::io::Result<()> {
    let mut head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nConnection: close\r\n\
         Access-Control-Allow-Origin: *\r\nX-Content-Type-Options: nosniff\r\n",
        response.status,
        reason_phrase(response.status),
        response.content_type,
        response.body.len()
    );
    for (name, value) in &response.extra_headers {
        head.push_str(&format!("{name}: {value}\r\n"));
    }
    head.push_str("\r\n");
    stream.write_all(head.as_bytes()).await?;
    if response.status != 204 && !response.body.is_empty() {
        stream.write_all(&response.body).await?;
    }
    stream.flush().await
}

/// Parsed HTTP request head, before the body is read.
struct RequestHead {
    consumed: usize,
    method: String,
    target: String,
    headers: HashMap<String, String>,
    content_length: usize,
}

/// Read one HTTP request (headers + body) from a connection.
async fn read_request(
    stream: &mut TcpStream,
    max_total: usize,
) -> Result<Option<HttpRequest>, ReadError> {
    let mut buf: Vec<u8> = Vec::with_capacity(8192);
    let mut read_buf = [0u8; 8192];
    let mut head: Option<RequestHead> = None;

    loop {
        if head.is_none() {
            let mut header_objs = [httparse::EMPTY_HEADER; 64];
            let mut parsed = httparse::Request::new(&mut header_objs);
            match parsed.parse(&buf) {
                Ok(httparse::Status::Complete(consumed)) => {
                    if consumed > MAX_HEADER_BYTES {
                        return Err(ReadError::TooLarge);
                    }
                    let method = parsed.method.unwrap_or("GET").to_string();
                    let target = parsed.path.unwrap_or("/").to_string();
                    let mut headers = HashMap::new();
                    for header in parsed.headers {
                        headers.insert(
                            header.name.to_ascii_lowercase(),
                            String::from_utf8_lossy(header.value).trim().to_string(),
                        );
                    }
                    let content_length = headers
                        .get("content-length")
                        .and_then(|v| v.parse::<usize>().ok())
                        .unwrap_or(0);
                    // Reject oversized bodies before buffering them: only the attachment upload
                    // route may carry more than the JSON limit.
                    let body_cap = match target.split('?').next() {
                        Some("/api/attachments") => MAX_ATTACHMENT_BYTES,
                        Some("/api/pages/publish") => MAX_PUBLISH_BODY_BYTES,
                        Some("/api/pages/delta") => MAX_DELTA_BODY_BYTES,
                        Some("/api/pages/sign") => MAX_SIGN_BODY_BYTES,
                        Some("/api/pages/catalog/announce") => MAX_ANNOUNCE_BODY_BYTES,
                        _ => MAX_JSON_BODY,
                    };
                    if content_length > body_cap
                        || content_length > max_total
                        || consumed + content_length > max_total
                    {
                        return Err(ReadError::TooLarge);
                    }
                    head = Some(RequestHead {
                        consumed,
                        method,
                        target,
                        headers,
                        content_length,
                    });
                }
                Ok(httparse::Status::Partial) => {
                    if buf.len() > MAX_HEADER_BYTES {
                        return Err(ReadError::TooLarge);
                    }
                }
                Err(_) => return Err(ReadError::Malformed("invalid HTTP request".into())),
            }
        }
        if let Some(head) = &head {
            if buf.len() >= head.consumed + head.content_length {
                break;
            }
        }
        let read = stream
            .read(&mut read_buf)
            .await
            .map_err(|_| ReadError::Io)?;
        if read == 0 {
            return if buf.is_empty() {
                Ok(None)
            } else {
                Err(ReadError::Malformed("truncated request".into()))
            };
        }
        buf.extend_from_slice(&read_buf[..read]);
    }

    let RequestHead {
        consumed,
        method,
        target,
        headers,
        content_length,
    } = head.ok_or_else(|| ReadError::Malformed("no request head".into()))?;
    let body = buf[consumed..consumed + content_length].to_vec();
    let (raw_path, query) = match target.split_once('?') {
        Some((path, query)) => (path.to_string(), query.to_string()),
        None => (target, String::new()),
    };
    let path = percent_decode(&raw_path);
    Ok(Some(HttpRequest {
        method,
        path,
        query: parse_query(&query),
        headers,
        body,
    }))
}

fn parse_query(query: &str) -> HashMap<String, String> {
    let mut out = HashMap::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
        out.insert(percent_decode(key), percent_decode(value));
    }
    out
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push(hi * 16 + lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

/// Resolve the web root: explicit flag, else `apps/web/dist` when the workspace is present.
pub fn resolve_web_root(explicit: Option<PathBuf>) -> Option<PathBuf> {
    if let Some(root) = explicit {
        return root.is_dir().then_some(root);
    }
    for candidate in ["apps/web/dist", "../apps/web/dist", "../../apps/web/dist"] {
        let path = PathBuf::from(candidate);
        if path.join("index.html").is_file() {
            return Some(path);
        }
    }
    None
}

/// Build the small JSON response used when a client probes an unknown API path.
pub fn api_not_found() -> HttpResponse {
    HttpResponse::json(404, serde_json::json!({ "error": "not_found" }))
}

/// Utility used by tests and the SSE layer to create a status event envelope.
pub fn static_event(typ: &str, data: serde_json::Value) -> String {
    event_json(typ, Some(data))
}

/// Utility used by tests: base64 encoding of an identity as used in contact records.
pub fn encode_identity(ident: &openmesh_core::PublicIdentity) -> String {
    b64(&ident.to_bytes())
}

/// Utility used by tests: parse a node id from hex.
pub fn parse_id(hex: &str) -> Option<openmesh_core::NodeId> {
    parse_node_id(hex)
}

/// Utility used by tests and diagnostics: attach a DB path to a store.
pub fn store_path(store: &Store) -> PathBuf {
    store.path().to_path_buf()
}

/// Utility used by tests: produce a JSON error envelope.
pub fn error_envelope(id: Option<&str>, code: &str, message: &str) -> String {
    error_json(id, code, message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_parsing_and_percent_decoding() {
        let q = parse_query("peer=aabb&limit=50&name=hello%20world&token=abc");
        assert_eq!(q.get("peer").map(|s| s.as_str()), Some("aabb"));
        assert_eq!(q.get("limit").map(|s| s.as_str()), Some("50"));
        assert_eq!(q.get("name").map(|s| s.as_str()), Some("hello world"));
    }

    #[test]
    fn percent_decode_handles_utf8() {
        assert_eq!(percent_decode("a%2Fb%3Dc"), "a/b=c");
        assert_eq!(percent_decode("caf%C3%A9"), "café");
        assert_eq!(percent_decode("100%"), "100%");
    }

    #[test]
    fn constant_time_eq_matches_semantics() {
        assert!(constant_time_eq(b"abc", b"abc"));
        assert!(!constant_time_eq(b"abc", b"abd"));
        assert!(!constant_time_eq(b"abc", b"ab"));
    }

    #[test]
    fn mime_types_are_assigned() {
        assert_eq!(
            mime_for(Path::new("index.html")),
            "text/html; charset=utf-8"
        );
        assert_eq!(
            mime_for(Path::new("app.js")),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(mime_for(Path::new("x.unknown")), "application/octet-stream");
    }

    #[tokio::test]
    async fn parses_http_get_with_query() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let client = tokio::spawn(async move {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream
                .write_all(b"GET /api/status?x=1 HTTP/1.1\r\nHost: localhost\r\n\r\n")
                .await
                .unwrap();
            let mut buf = Vec::new();
            stream.read_to_end(&mut buf).await.unwrap();
            buf
        });
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = read_request(&mut socket, 1024 * 1024)
            .await
            .ok()
            .flatten()
            .unwrap();
        assert_eq!(request.method, "GET");
        assert_eq!(request.path, "/api/status");
        assert_eq!(request.query.get("x").map(|s| s.as_str()), Some("1"));
        drop(socket);
        let response = client.await.unwrap();
        assert!(response.is_empty());
    }

    #[tokio::test]
    async fn parses_post_body() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        tokio::spawn(async move {
            let mut stream = TcpStream::connect(addr).await.unwrap();
            stream
                .write_all(
                    b"POST /api/attachments HTTP/1.1\r\nHost: x\r\nContent-Type: text/plain\r\nContent-Length: 5\r\n\r\nhello",
                )
                .await
                .unwrap();
        });
        let (mut socket, _) = listener.accept().await.unwrap();
        let request = read_request(&mut socket, 1024 * 1024)
            .await
            .ok()
            .flatten()
            .unwrap();
        assert_eq!(request.method, "POST");
        assert_eq!(request.body, b"hello");
        assert_eq!(request.header("content-type"), Some("text/plain"));
    }

    #[tokio::test]
    async fn invalid_upload_mime_is_a_bad_request() {
        let dir = tempfile::TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        let bridge = crate::Bridge::start(crate::BridgeOptions {
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            token: Some("integration-test-token".to_string()),
            token_file: dir.path().join("bridge-token"),
            db_path: data_dir.join("openmesh.redb"),
            identity_seed_path: data_dir.join("identity.key"),
            data_dir,
            api_only: true,
            ..crate::BridgeOptions::default()
        })
        .await
        .unwrap();
        let mut stream = TcpStream::connect(bridge.addr).await.unwrap();
        stream
            .write_all(
                b"POST /api/attachments HTTP/1.1\r\nHost: localhost\r\nAuthorization: Bearer integration-test-token\r\nContent-Type: not-a-mime\r\nContent-Length: 4\r\nConnection: close\r\n\r\ntest",
            )
            .await
            .unwrap();
        let mut response = Vec::new();
        stream.read_to_end(&mut response).await.unwrap();
        let attachment_count = bridge.shared.store.attachment_count().unwrap();
        bridge.shutdown().await;

        let response = String::from_utf8_lossy(&response);
        assert!(response.starts_with("HTTP/1.1 400 "), "{response}");
        assert!(response.contains("bad_request"), "{response}");
        assert_eq!(attachment_count, 0);
    }

    async fn start_api_only_bridge() -> crate::Bridge {
        let dir = tempfile::TempDir::new().unwrap();
        let data_dir = dir.path().join("data");
        // Keep the tempdir alive by leaking it for this test process; the bridge owns no handle
        // to it and the test binary is short-lived.
        std::mem::forget(dir);
        crate::Bridge::start(crate::BridgeOptions {
            listen: SocketAddr::from(([127, 0, 0, 1], 0)),
            token: Some("integration-test-token".to_string()),
            token_file: data_dir.join("bridge-token"),
            db_path: data_dir.join("openmesh.redb"),
            identity_seed_path: data_dir.join("identity.key"),
            data_dir,
            api_only: true,
            ..crate::BridgeOptions::default()
        })
        .await
        .unwrap()
    }

    async fn raw_request(addr: SocketAddr, head: Vec<u8>) -> String {
        let mut stream = TcpStream::connect(addr).await.unwrap();
        stream.write_all(&head).await.unwrap();
        let mut response = Vec::new();
        let _ = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            stream.read_to_end(&mut response),
        )
        .await;
        String::from_utf8_lossy(&response).into_owned()
    }

    #[tokio::test]
    async fn oversized_header_block_is_rejected_before_buffering() {
        let bridge = start_api_only_bridge().await;
        let mut head = Vec::from(b"GET /api/status HTTP/1.1\r\nHost: x\r\nX-Pad: ".as_slice());
        head.extend(std::iter::repeat_n(b'a', MAX_HEADER_BYTES + 1024));
        head.extend_from_slice(b"\r\nConnection: close\r\n\r\n");
        let response = raw_request(bridge.addr, head).await;
        bridge.shutdown().await;
        assert!(
            response.starts_with("HTTP/1.1 413 "),
            "a header block above the cap must be a 413: {response}"
        );
    }

    #[tokio::test]
    async fn oversized_non_attachment_body_is_rejected_from_headers() {
        let bridge = start_api_only_bridge().await;
        // Declare a body far above the JSON limit and send none: the server must answer 413
        // immediately rather than waiting to buffer it.
        let response = raw_request(
            bridge.addr,
            b"POST /api/config HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer integration-test-token\r\nContent-Type: application/json\r\nContent-Length: 5000000\r\nConnection: close\r\n\r\n"
                .to_vec(),
        )
        .await;
        // Attachment uploads get a larger cap; just above it must fail the same way.
        let upload = raw_request(
            bridge.addr,
            format!(
                "POST /api/attachments HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer integration-test-token\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MAX_ATTACHMENT_BYTES + 1
            )
            .into_bytes(),
        )
        .await;
        bridge.shutdown().await;
        assert!(
            response.starts_with("HTTP/1.1 413 "),
            "oversized JSON body must be a 413: {response}"
        );
        assert!(
            upload.starts_with("HTTP/1.1 413 "),
            "oversized upload body must be a 413: {upload}"
        );
    }

    fn response_json(response: &str) -> Value {
        let (_, body) = response
            .split_once("\r\n\r\n")
            .expect("response has a body");
        serde_json::from_str(body).expect("response JSON")
    }

    fn response_status(response: &str) -> u16 {
        response
            .lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .expect("response status")
    }

    async fn post_pages_sign(addr: SocketAddr, token: Option<&str>, body: &Value) -> String {
        let payload = serde_json::to_vec(body).expect("sign body JSON");
        let auth = token
            .map(|token| format!("Authorization: Bearer {token}\r\n"))
            .unwrap_or_default();
        let head = format!(
            "POST /api/pages/sign HTTP/1.1\r\nHost: x\r\n{auth}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            payload.len()
        );
        let mut request = head.into_bytes();
        request.extend_from_slice(&payload);
        raw_request(addr, request).await
    }

    async fn bridge_authoring_key(addr: SocketAddr, authenticated: bool) -> String {
        let auth = if authenticated {
            "Authorization: Bearer integration-test-token\r\n"
        } else {
            ""
        };
        raw_request(
            addr,
            format!(
                "GET /api/pages/authoring-key HTTP/1.1\r\nHost: x\r\n{auth}Connection: close\r\n\r\n"
            )
            .into_bytes(),
        )
        .await
    }

    #[tokio::test]
    async fn pages_authoring_key_and_sign_returns_a_verifiable_deterministic_envelope() {
        let bridge = start_api_only_bridge().await;

        let response = bridge_authoring_key(bridge.addr, true).await;
        assert_eq!(response_status(&response), 200, "{response}");
        let value = response_json(&response);
        let site_hex = value["site_key"].as_str().expect("site key").to_string();
        assert_eq!(site_hex.len(), 64, "site key must be full 32-byte hex");
        assert!(
            site_hex
                .chars()
                .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase())
        );
        assert_eq!(value["algorithm"], "ed25519");

        let site = SiteKey::from_hex(&site_hex).expect("site key parses");
        let index = PagePath::parse("index").expect("index path");
        let manifest = ManifestBody::new(
            site,
            7,
            1_700_000_000_000,
            index.clone(),
            vec![openmesh_core::pages::PageEntry {
                path: index,
                title: "Bridge signed".into(),
                block: BlockId::from_bytes([7; 32]),
                size: 42,
            }],
        );
        let request = serde_json::json!({
            "confirm": true,
            "manifest_body": b64(&manifest.canonical_bytes()),
        });

        let response = post_pages_sign(bridge.addr, Some("integration-test-token"), &request).await;
        assert_eq!(response_status(&response), 200, "{response}");
        let value = response_json(&response);
        assert_eq!(value["site_key"], site_hex);
        let signature = crate::json::b64_decode(value["signature"].as_str().expect("signature"))
            .expect("signature base64");
        assert_eq!(signature.len(), 64);
        let envelope_bytes = crate::json::b64_decode(value["envelope"].as_str().expect("envelope"))
            .expect("envelope base64");
        let verified = openmesh_core::pages::verify_manifest(&envelope_bytes, &site)
            .expect("bridge signature verifies");
        assert_eq!(verified.body, manifest);
        assert_eq!(&verified.signature[..], &signature[..]);

        // Same body -> same signature and envelope, byte for byte.
        let repeat = post_pages_sign(bridge.addr, Some("integration-test-token"), &request).await;
        assert_eq!(response_status(&repeat), 200, "{repeat}");
        let repeat = response_json(&repeat);
        assert_eq!(repeat["signature"], value["signature"]);
        assert_eq!(repeat["envelope"], value["envelope"]);

        bridge.shutdown().await;
    }

    #[tokio::test]
    async fn pages_sign_rejects_wrong_site_malformed_oversize_and_unauthenticated() {
        let bridge = start_api_only_bridge().await;

        let response = bridge_authoring_key(bridge.addr, true).await;
        let site_hex = response_json(&response)["site_key"]
            .as_str()
            .expect("site key")
            .to_string();
        let index = PagePath::parse("index").expect("index path");
        let valid = |site: SiteKey| {
            ManifestBody::new(
                site,
                7,
                1_700_000_000_000,
                index.clone(),
                vec![openmesh_core::pages::PageEntry {
                    path: index.clone(),
                    title: "Index".into(),
                    block: BlockId::from_bytes([8; 32]),
                    size: 12,
                }],
            )
        };

        // Wrong site: structurally valid, but signed by a different identity -> 409.
        let other = valid(SiteKey::from_bytes([0x11; 32]));
        let request = serde_json::json!({
            "confirm": true,
            "manifest_body": b64(&other.canonical_bytes()),
        });
        let response = post_pages_sign(bridge.addr, Some("integration-test-token"), &request).await;
        assert_eq!(response_status(&response), 409, "{response}");
        assert_eq!(response_json(&response)["code"], "conflict");

        // Malformed base64 -> 400.
        let request = serde_json::json!({ "confirm": true, "manifest_body": "not base64!" });
        let response = post_pages_sign(bridge.addr, Some("integration-test-token"), &request).await;
        assert_eq!(response_status(&response), 400, "{response}");

        // Valid base64 but not canonical ManifestBody CBOR -> 400.
        let request = serde_json::json!({
            "confirm": true,
            "manifest_body": b64(b"not a manifest body"),
        });
        let response = post_pages_sign(bridge.addr, Some("integration-test-token"), &request).await;
        assert_eq!(response_status(&response), 400, "{response}");

        // Unsupported manifest format version -> 400 (core validates v1 only).
        let mut unsupported = valid(SiteKey::from_hex(&site_hex).expect("site"));
        unsupported.v = 2;
        let request = serde_json::json!({
            "confirm": true,
            "manifest_body": b64(&unsupported.canonical_bytes()),
        });
        let response = post_pages_sign(bridge.addr, Some("integration-test-token"), &request).await;
        assert_eq!(response_status(&response), 400, "{response}");

        // Missing confirm -> 400 confirmation_required.
        let good = valid(SiteKey::from_hex(&site_hex).expect("site"));
        let request = serde_json::json!({ "manifest_body": b64(&good.canonical_bytes()) });
        let response = post_pages_sign(bridge.addr, Some("integration-test-token"), &request).await;
        assert_eq!(response_status(&response), 400, "{response}");
        assert_eq!(
            response_json(&response)["code"],
            "confirmation_required",
            "{response}"
        );

        // Unauthenticated -> 401; the key endpoint uses the same normal auth middleware.
        let request = serde_json::json!({
            "confirm": true,
            "manifest_body": b64(&good.canonical_bytes()),
        });
        let response = post_pages_sign(bridge.addr, None, &request).await;
        assert_eq!(response_status(&response), 401, "{response}");
        let response = bridge_authoring_key(bridge.addr, false).await;
        assert_eq!(response_status(&response), 401, "{response}");

        // Oversized body is rejected from the declared Content-Length before buffering -> 413.
        let response = raw_request(
            bridge.addr,
            format!(
                "POST /api/pages/sign HTTP/1.1\r\nHost: x\r\nAuthorization: Bearer integration-test-token\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                MAX_SIGN_BODY_BYTES + 1
            )
            .into_bytes(),
        )
        .await;
        assert_eq!(response_status(&response), 413, "{response}");

        bridge.shutdown().await;
    }

    #[test]
    fn web_root_resolution_handles_missing() {
        assert!(resolve_web_root(Some(PathBuf::from("/definitely/missing"))).is_none());
    }
}
