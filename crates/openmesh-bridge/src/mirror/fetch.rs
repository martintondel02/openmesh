//! HTTPS source fetcher for OpenWeb mirroring (pages-mirroring.md §3).
//!
//! The fetch path is deliberately small and hostile-input aware:
//!
//! * HTTPS only, port 443, no userinfo/query/fragment, exact host allowlist;
//! * the hostname is resolved immediately before each connection, **every** returned address
//!   must be global unicast (fail closed, never "pick a good one"), and the HTTP client is pinned
//!   to the checked addresses so DNS cannot rebind between the check and the connect;
//! * redirects are handled manually: every hop revalidates the URL and resolves/checks again;
//! * no proxy environment variables, cookies, credentials, client certificates or Referer;
//! * `Accept-Encoding: identity` and a streamed body cap, so a compression bomb cannot expand;
//! * one total deadline covers connect, headers, redirects and the last body byte.
//!
//! Tests inject [`MirrorFetcher`] responses and [`HostResolver`] answers; the default suite never
//! performs real network or TLS I/O.

use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::StreamExt;
use serde::{Deserialize, Serialize};

use crate::mirror::config::{MIRROR_MAX_SOURCE_BYTES, normalize_source_url};

/// A boxed sendable future, so the fetcher trait needs no async-trait dependency.
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One per-hop HTTP request. Redirects are orchestrated by [`fetch_source`], not the transport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchRequest {
    /// Absolute canonical HTTPS URL (already validated and allowlisted).
    pub url: String,
    /// Overall remaining deadline for this hop (connect + headers + body).
    pub timeout_ms: u64,
    /// Maximum accepted/streamed body bytes.
    pub max_bytes: usize,
    /// `User-Agent` value (never contains a secret).
    pub user_agent: String,
    /// Conditional-GET validator; sent only on the first hop.
    pub etag: Option<String>,
    /// Conditional-GET validator; sent only on the first hop.
    pub last_modified: Option<String>,
}

/// One per-hop HTTP response. Bodies are bounded by the transport.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct HopResponse {
    /// HTTP status code.
    pub status: u16,
    /// `Location` for a 3xx response.
    pub location: Option<String>,
    /// Raw `Content-Type` header.
    pub content_type: Option<String>,
    /// Raw `Content-Encoding` header.
    pub content_encoding: Option<String>,
    /// Raw `ETag` header.
    pub etag: Option<String>,
    /// Raw `Last-Modified` header.
    pub last_modified: Option<String>,
    /// `Retry-After` in seconds, when present and parseable.
    pub retry_after_s: Option<u64>,
    /// Response body bytes (identity encoding, bounded).
    pub body: Vec<u8>,
}

/// Per-hop transport. The real implementation uses rustls; tests inject deterministic answers.
pub trait MirrorFetcher: Send + Sync {
    /// Perform exactly one GET, without following redirects.
    fn fetch<'a>(&'a self, request: FetchRequest)
    -> BoxFuture<'a, Result<HopResponse, FetchError>>;
}

/// DNS resolution boundary so SSRF checks are testable without a network.
pub trait HostResolver: Send + Sync {
    /// Resolve `host:port` to all returned addresses.
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> BoxFuture<'a, io::Result<Vec<SocketAddr>>>;
}

/// The OS resolver ([`tokio::net::lookup_host`]).
#[derive(Debug, Default)]
pub struct SystemResolver;

impl HostResolver for SystemResolver {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> BoxFuture<'a, io::Result<Vec<SocketAddr>>> {
        Box::pin(async move {
            let addresses = tokio::net::lookup_host((host, port)).await?;
            Ok(addresses.collect())
        })
    }
}

/// Stable fetch error with the HTTP-route-friendly metadata the caller needs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FetchError {
    /// Stable machine-readable code.
    pub code: &'static str,
    /// Plain-language detail: host/status/code only, never a body or query string.
    pub message: String,
    /// HTTP status when the source answered.
    pub status: Option<u16>,
    /// `Retry-After` from the source, in seconds (bounded by the caller's schedule).
    pub retry_after_s: Option<u64>,
}

impl FetchError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            status: None,
            retry_after_s: None,
        }
    }

    fn status(mut self, status: u16) -> Self {
        self.status = Some(status);
        self
    }

    fn retry_after(mut self, seconds: Option<u64>) -> Self {
        self.retry_after_s = seconds;
        self
    }
}

impl std::fmt::Display for FetchError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for FetchError {}

/// Conditional-GET validators stored in local mirror state (never signed, never logged).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conditional {
    /// Stored `ETaget` value.
    pub etag: Option<String>,
    /// Stored `Last-Modified` value.
    pub last_modified: Option<String>,
}

/// A successful fetch: a changed body or a `304 Not Modified`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FetchOutcome {
    /// `200` with a bounded body and its declared charset (if any).
    Modified {
        /// Exact source bytes (identity encoded, bounded).
        body: Vec<u8>,
        /// New `ETag` validator, when present.
        etag: Option<String>,
        /// New `Last-Modified` validator, when present.
        last_modified: Option<String>,
        /// Declared charset label, when present and supported.
        charset: Option<String>,
    },
    /// `304` for a conditional request.
    NotModified,
}

/// Fetch one configured source URL with redirects, conditional GET and the full policy.
#[allow(clippy::too_many_arguments)]
pub async fn fetch_source(
    fetcher: &dyn MirrorFetcher,
    source_url: &str,
    allow_hosts: &[String],
    conditional: &Conditional,
    max_redirects: usize,
    timeout_ms: u64,
    max_bytes: usize,
    user_agent: &str,
) -> Result<FetchOutcome, FetchError> {
    let started = Instant::now();
    let deadline = Duration::from_millis(timeout_ms);
    let mut current = validate_fetch_url(source_url, allow_hosts)?;
    let mut remaining_redirects = max_redirects;
    let mut sent_conditionally = conditional.etag.is_some() || conditional.last_modified.is_some();
    let mut first_hop = true;
    loop {
        let elapsed = started.elapsed();
        let Some(remaining) = deadline.checked_sub(elapsed) else {
            return Err(FetchError::new(
                "timeout",
                "the mirror fetch deadline expired before the response completed",
            ));
        };
        if remaining.is_zero() {
            return Err(FetchError::new(
                "timeout",
                "the mirror fetch deadline expired before the response completed",
            ));
        }
        let request = FetchRequest {
            url: current.to_string(),
            timeout_ms: u64::max(1, remaining.as_millis() as u64),
            max_bytes,
            user_agent: user_agent.to_string(),
            etag: if first_hop {
                conditional.etag.clone()
            } else {
                None
            },
            last_modified: if first_hop {
                conditional.last_modified.clone()
            } else {
                None
            },
        };
        let hop = tokio::time::timeout(remaining, fetcher.fetch(request))
            .await
            .map_err(|_| {
                FetchError::new(
                    "timeout",
                    "the mirror fetch deadline expired before the response completed",
                )
            })??;
        first_hop = false;
        if hop.body.len() > max_bytes {
            return Err(FetchError::new(
                "too_large",
                format!("source body exceeds the {max_bytes}-byte mirror cap"),
            ));
        }
        match hop.status {
            200 => {
                validate_content_encoding(hop.content_encoding.as_deref())?;
                let (charset, content_type) = parse_content_type(hop.content_type.as_deref())?;
                if content_type != "text/html" && content_type != "application/xhtml+xml" {
                    return Err(FetchError::new(
                        "unsupported_content_type",
                        format!("unsupported source Content-Type '{content_type}'"),
                    ));
                }
                if let Some(charset) = &charset {
                    if encoding_rs::Encoding::for_label(charset.as_bytes()).is_none() {
                        return Err(FetchError::new(
                            "unsupported_charset",
                            format!("unsupported source charset '{charset}'"),
                        ));
                    }
                }
                return Ok(FetchOutcome::Modified {
                    body: hop.body,
                    etag: hop.etag,
                    last_modified: hop.last_modified,
                    charset,
                });
            }
            304 => {
                if !sent_conditionally {
                    return Err(FetchError::new(
                        "http_status",
                        "source answered 304 without a conditional request",
                    )
                    .status(304));
                }
                return Ok(FetchOutcome::NotModified);
            }
            301 | 302 | 303 | 307 | 308 => {
                if remaining_redirects == 0 {
                    return Err(FetchError::new(
                        "too_many_redirects",
                        format!("source exceeded the {max_redirects}-redirect limit"),
                    )
                    .status(hop.status));
                }
                remaining_redirects -= 1;
                let Some(location) = hop.location.as_deref().filter(|value| !value.is_empty())
                else {
                    return Err(FetchError::new(
                        "invalid_redirect",
                        "source redirect has no Location header",
                    )
                    .status(hop.status));
                };
                let next = current.join(location).map_err(|_| {
                    FetchError::new(
                        "invalid_redirect",
                        "source redirect target is not a valid URL",
                    )
                    .status(hop.status)
                })?;
                current = validate_fetch_url(next.as_str(), allow_hosts)?;
                sent_conditionally = false;
            }
            status if (300..400).contains(&status) => {
                return Err(FetchError::new(
                    "http_status",
                    format!("source answered unsupported redirect status {status}"),
                )
                .status(status));
            }
            status => {
                return Err(FetchError::new(
                    "http_status",
                    format!("source answered HTTP {status}"),
                )
                .status(status)
                .retry_after(hop.retry_after_s));
            }
        }
    }
}

/// Validate one absolute or already-joined URL against the mirror URL policy and allowlist.
pub fn validate_fetch_url(raw: &str, allow_hosts: &[String]) -> Result<url::Url, FetchError> {
    let canonical = normalize_source_url(raw, allow_hosts).map_err(|error| {
        let code = match error.code {
            "host_not_allowed" => "blocked_host",
            "invalid_source_url" => "invalid_url",
            _ => "invalid_url",
        };
        FetchError::new(code, error.message)
    })?;
    url::Url::parse(&canonical)
        .map_err(|error| FetchError::new("invalid_url", format!("invalid source URL: {error}")))
}

fn validate_content_encoding(header: Option<&str>) -> Result<(), FetchError> {
    match header {
        None => Ok(()),
        Some(value) if value.trim().eq_ignore_ascii_case("identity") => Ok(()),
        Some(value) => Err(FetchError::new(
            "unsupported_content_encoding",
            format!(
                "source used Content-Encoding '{}'; the mirror only accepts identity",
                value.chars().take(40).collect::<String>()
            ),
        )),
    }
}

fn parse_content_type(header: Option<&str>) -> Result<(Option<String>, String), FetchError> {
    let Some(header) = header else {
        return Err(FetchError::new(
            "unsupported_content_type",
            "source response has no Content-Type",
        ));
    };
    let mut parts = header.split(';');
    let essence = parts.next().unwrap_or_default().trim().to_ascii_lowercase();
    let mut charset = None;
    for parameter in parts {
        let Some((name, value)) = parameter.split_once('=') else {
            continue;
        };
        if name.trim().eq_ignore_ascii_case("charset") {
            let value = value.trim().trim_matches('"').trim();
            if !value.is_empty() {
                charset = Some(value.to_ascii_lowercase());
            }
        }
    }
    Ok((charset, essence))
}

/// `true` when an IP is global unicast and therefore safe to connect to for a public mirror.
///
/// Explicitly rejects loopback, private, link-local, CGNAT, multicast, broadcast, unspecified,
/// documentation/test, benchmarking and reserved ranges, plus IPv4-mapped IPv6 addresses.
pub fn is_global_unicast(address: IpAddr) -> bool {
    match address {
        IpAddr::V4(address) => is_global_v4(address),
        IpAddr::V6(address) => is_global_v6(address),
    }
}

fn is_global_v4(address: Ipv4Addr) -> bool {
    let octets = address.octets();
    if octets[0] == 0
        || octets[0] == 10
        || octets[0] == 127
        || octets[0] >= 240
        || (octets[0] == 100 && (64..=127).contains(&octets[1]))
        || (octets[0] == 169 && octets[1] == 254)
        || (octets[0] == 172 && (16..=31).contains(&octets[1]))
        || (octets[0] == 192 && octets[1] == 168)
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 0)
        || (octets[0] == 192 && octets[1] == 0 && octets[2] == 2)
        || (octets[0] == 192 && octets[1] == 88 && octets[2] == 99)
        || (octets[0] == 198 && (octets[1] == 18 || octets[1] == 19))
        || (octets[0] == 198 && octets[1] == 51 && octets[2] == 100)
        || (octets[0] == 203 && octets[1] == 0 && octets[2] == 113)
        || (octets[0] == 255 && octets[1] == 255 && octets[2] == 255 && octets[3] == 255)
    {
        return false;
    }
    // 224.0.0.0/4 multicast is covered by `>= 240` only for 240/4; reject 224-239 explicitly.
    if (224..=239).contains(&octets[0]) {
        return false;
    }
    true
}

fn is_global_v6(address: Ipv6Addr) -> bool {
    if let Some(mapped) = address.to_ipv4_mapped() {
        return is_global_v4(mapped);
    }
    let segments = address.segments();
    // Global unicast is 2000::/3. Everything outside is unspecified, loopback, link-local,
    // unique-local, multicast, documentation or otherwise non-public.
    if segments[0] & 0xe000 != 0x2000 {
        return false;
    }
    // Documentation (2001:db8::/32), Teredo (2001::/32), ORCHID (2001:10::/28, 2001:20::/28),
    // 6to4 (2002::/16), NAT64 (64:ff9b::/96 is outside 2000::/3 anyway) and IPv4-translated.
    if segments[0] == 0x2001 && (segments[1] == 0x0db8 || segments[1] == 0x0000) {
        return false;
    }
    if segments[0] == 0x2001 && (segments[1] == 0x0010 || segments[1] == 0x0020) {
        return false;
    }
    // 2001:2::/48 benchmarking, 3fff::/20 documentation (RFC 9637).
    if segments[0] == 0x2001 && segments[1] == 0x0002 && segments[2] == 0 {
        return false;
    }
    if segments[0] == 0x3fff && (segments[1] & 0xf000) == 0 {
        return false;
    }
    if segments[0] == 0x2002 {
        return false;
    }
    if segments[0] == 0x0064 && segments[1] == 0xff9b {
        return false;
    }
    true
}

/// Resolve a host and reject the whole answer if any address is not global unicast.
pub async fn resolve_and_check(
    resolver: &dyn HostResolver,
    host: &str,
) -> Result<Vec<SocketAddr>, FetchError> {
    let addresses = resolver.resolve(host, 443).await.map_err(|error| {
        FetchError::new(
            "dns",
            format!("cannot resolve source host '{host}': {error}"),
        )
    })?;
    if addresses.is_empty() {
        return Err(FetchError::new(
            "dns",
            format!("source host '{host}' resolved to no addresses"),
        ));
    }
    for address in &addresses {
        if !is_global_unicast(address.ip()) {
            return Err(FetchError::new(
                "blocked_address",
                format!(
                    "source host '{host}' resolved to a non-public address ({})",
                    address.ip()
                ),
            ));
        }
    }
    Ok(addresses)
}

/// The production fetcher: `reqwest` with rustls, no proxy, no redirects, identity encoding.
pub struct ReqwestFetcher {
    resolver: Arc<dyn HostResolver>,
}

impl ReqwestFetcher {
    /// A fetcher using the OS resolver.
    pub fn new() -> Self {
        Self {
            resolver: Arc::new(SystemResolver),
        }
    }

    /// A fetcher with an injected resolver (tests; never connects if the resolver rejects).
    pub fn with_resolver(resolver: Arc<dyn HostResolver>) -> Self {
        Self { resolver }
    }
}

impl Default for ReqwestFetcher {
    fn default() -> Self {
        Self::new()
    }
}

impl MirrorFetcher for ReqwestFetcher {
    fn fetch<'a>(
        &'a self,
        request: FetchRequest,
    ) -> BoxFuture<'a, Result<HopResponse, FetchError>> {
        Box::pin(async move {
            let url = url::Url::parse(&request.url).map_err(|error| {
                FetchError::new("invalid_url", format!("invalid source URL: {error}"))
            })?;
            let host = url
                .host_str()
                .ok_or_else(|| FetchError::new("invalid_url", "source URL has no host"))?
                .to_string();
            let addresses = resolve_and_check(self.resolver.as_ref(), &host).await?;
            let timeout = Duration::from_millis(request.timeout_ms);
            let mut builder = reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .https_only(true)
                .no_proxy()
                .connect_timeout(timeout)
                .timeout(timeout)
                .resolve_to_addrs(&host, &addresses);
            // rustls' default root store is used; no custom verifier, no client certificate.
            builder = builder.https_only(true);
            let client = builder.build().map_err(|error| {
                FetchError::new("internal", format!("cannot build fetch client: {error}"))
            })?;
            let mut headers = reqwest::header::HeaderMap::new();
            headers.insert(
                reqwest::header::ACCEPT,
                reqwest::header::HeaderValue::from_static("text/html, application/xhtml+xml;q=0.9"),
            );
            headers.insert(
                reqwest::header::ACCEPT_ENCODING,
                reqwest::header::HeaderValue::from_static("identity"),
            );
            headers.insert(
                reqwest::header::CONNECTION,
                reqwest::header::HeaderValue::from_static("close"),
            );
            headers.insert(
                reqwest::header::USER_AGENT,
                reqwest::header::HeaderValue::from_str(&request.user_agent)
                    .map_err(|_| FetchError::new("internal", "invalid mirror User-Agent"))?,
            );
            if let Some(etag) = &request.etag {
                if let Ok(value) = reqwest::header::HeaderValue::from_str(etag) {
                    headers.insert(reqwest::header::IF_NONE_MATCH, value);
                }
            }
            if let Some(last_modified) = &request.last_modified {
                if let Ok(value) = reqwest::header::HeaderValue::from_str(last_modified) {
                    headers.insert(reqwest::header::IF_MODIFIED_SINCE, value);
                }
            }
            let response = client
                .get(url)
                .headers(headers)
                .send()
                .await
                .map_err(map_reqwest_error)?;
            let status = response.status().as_u16();
            let header = |name: reqwest::header::HeaderName| {
                response
                    .headers()
                    .get(name)
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string)
            };
            let content_length = header(reqwest::header::CONTENT_LENGTH)
                .and_then(|value| value.parse::<usize>().ok());
            let location = header(reqwest::header::LOCATION);
            let content_type = header(reqwest::header::CONTENT_TYPE);
            let content_encoding = header(reqwest::header::CONTENT_ENCODING);
            let etag = header(reqwest::header::ETAG);
            let last_modified = header(reqwest::header::LAST_MODIFIED);
            let retry_after_s = header(reqwest::header::RETRY_AFTER)
                .and_then(|value| value.trim().parse::<u64>().ok())
                .map(|seconds| seconds.min(24 * 60 * 60));
            if content_length.is_some_and(|length| length > request.max_bytes) {
                return Err(FetchError::new(
                    "too_large",
                    format!(
                        "source Content-Length exceeds the {}-byte mirror cap",
                        request.max_bytes
                    ),
                )
                .status(status));
            }
            let mut body = Vec::new();
            let mut stream = response.bytes_stream();
            while let Some(chunk) = stream.next().await {
                let chunk = chunk.map_err(map_reqwest_error)?;
                if body.len().saturating_add(chunk.len()) > request.max_bytes {
                    return Err(FetchError::new(
                        "too_large",
                        format!(
                            "source body exceeds the {}-byte mirror cap",
                            request.max_bytes
                        ),
                    )
                    .status(status));
                }
                body.extend_from_slice(&chunk);
            }
            Ok(HopResponse {
                status,
                location,
                content_type,
                content_encoding,
                etag,
                last_modified,
                retry_after_s,
                body,
            })
        })
    }
}

fn map_reqwest_error(error: reqwest::Error) -> FetchError {
    if error.is_timeout() {
        return FetchError::new("timeout", "the mirror fetch timed out");
    }
    if error.is_connect() {
        let text = error.to_string().to_ascii_lowercase();
        if text.contains("certificate") || text.contains("tls") {
            return FetchError::new("tls", "source TLS certificate verification failed");
        }
        return FetchError::new("network", "cannot connect to the source host");
    }
    FetchError::new("network", "source request failed")
}

/// The default source cap is re-exported for the scheduler.
pub const DEFAULT_SOURCE_CAP: usize = MIRROR_MAX_SOURCE_BYTES;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn private_and_special_addresses_are_rejected() {
        for address in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "255.255.255.255",
            "192.0.2.1",
            "198.51.100.1",
            "203.0.113.1",
            "198.18.0.1",
        ] {
            assert!(
                !is_global_unicast(address.parse().unwrap()),
                "{address} must be rejected"
            );
        }
        for address in ["93.184.216.34", "1.1.1.1", "2606:4700:4700::1111"] {
            assert!(
                is_global_unicast(address.parse().unwrap()),
                "{address} must be accepted"
            );
        }
        for address in [
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(
                !is_global_unicast(address.parse().unwrap()),
                "{address} must be rejected"
            );
        }
    }

    #[test]
    fn content_type_and_encoding_policy() {
        assert_eq!(
            parse_content_type(Some("text/html; charset=UTF-8")).unwrap(),
            (Some("utf-8".to_string()), "text/html".to_string())
        );
        assert_eq!(
            parse_content_type(Some("application/xhtml+xml")).unwrap(),
            (None, "application/xhtml+xml".to_string())
        );
        assert_eq!(
            parse_content_type(Some("application/pdf")).unwrap().1,
            "application/pdf"
        );
        assert!(validate_content_encoding(None).is_ok());
        assert!(validate_content_encoding(Some("identity")).is_ok());
        assert_eq!(
            validate_content_encoding(Some("gzip")).unwrap_err().code,
            "unsupported_content_encoding"
        );
    }

    #[test]
    fn url_policy_rejects_scheme_port_query_userinfo_and_foreign_hosts() {
        let allow = vec!["example.org".to_string()];
        for url in [
            "http://example.org/",
            "https://example.org:8443/",
            "https://example.org/?q=1",
            "https://example.org/#f",
            "https://user:pass@example.org/",
            "https://other.org/",
            "https://example.org/a/../b",
            "https://127.0.0.1/",
        ] {
            assert!(
                validate_fetch_url(url, &allow).is_err(),
                "{url} must be rejected"
            );
        }
        assert!(validate_fetch_url("https://example.org/a/b", &allow).is_ok());
    }
}
