//! Mirror configuration (`<data-dir>/pages-mirror.json`, pages-mirroring.md §2).
//!
//! The file is operator policy, not secret, but it names source URLs and the exact host
//! allowlist, so it is written atomically with mode 0600 like the gateway/backbone configs.
//! Mirroring is opt-in: the built-in default is disabled with no entries and no allowlist.
//!
//! Validation is fail-closed (§2.2). A malformed known key, an allowlist violation, more than
//! four pages, a wildcard host, a non-HTTPS/query/userinfo URL, a refresh below the floor or an
//! output budget above 24 KiB rejects the whole document; the caller keeps the previous working
//! configuration instead of applying a partial one.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use url::{Host, Url};

use openmesh_core::pages::{PagePath, limits, validate_mirror_source_url};

/// Mirror config schema version.
pub const MIRROR_CONFIG_VERSION: u32 = 1;
/// Sanitizer profile id used by this bridge (pages-mirroring.md §4).
pub const MIRROR_SANITIZER: &str = "omp-mirror-html/1";
/// Config file name inside the bridge data directory.
pub const MIRROR_CONFIG_FILE: &str = "pages-mirror.json";
/// Dedicated mirror key file name inside the bridge data directory.
pub const MIRROR_KEY_FILE: &str = "pages-mirror.key";

/// Maximum entries in v0.9 (the OMPage schema allows eight; four leaves room for provenance).
pub const MIRROR_MAX_PAGES: usize = 4;
/// Largest output budget the contract permits (largest documented profile cap).
pub const MIRROR_MAX_OUTPUT_BYTES: usize = 24 * 1024;
/// Recommended source cap (256 KiB encoded and decoded).
pub const MIRROR_MAX_SOURCE_BYTES: usize = 256 * 1024;
/// Hard upper bound accepted for `max_source_bytes` (defensive; the default is 256 KiB).
pub const MIRROR_MAX_SOURCE_BYTES_CEILING: usize = 4 * 1024 * 1024;

/// A validated mirror configuration.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MirrorConfig {
    /// Schema version; must be [`MIRROR_CONFIG_VERSION`].
    pub version: u32,
    /// Opt-in switch; no fetch happens while false.
    pub enabled: bool,
    /// Display label in signed provenance and UI (1–64 characters).
    pub operator: String,
    /// Optional contact string in the fetcher `User-Agent` (0–128 characters).
    pub contact: String,
    /// Exact lowercase hostnames; required when enabled, no wildcard or default.
    pub allow_hosts: Vec<String>,
    /// Configured mirror entries.
    pub entries: Vec<MirrorEntry>,
    /// Limits and pacing.
    pub limits: MirrorLimits,
}

impl Default for MirrorConfig {
    fn default() -> Self {
        Self {
            version: MIRROR_CONFIG_VERSION,
            enabled: false,
            operator: String::new(),
            contact: String::new(),
            allow_hosts: Vec::new(),
            entries: Vec::new(),
            limits: MirrorLimits::default(),
        }
    }
}

/// One configured source URL mapped to one OMPage page path.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MirrorEntry {
    /// Stable audit/config id (`[a-z0-9][a-z0-9_-]{0,39}`).
    pub id: String,
    /// OMPage page path; unique, and one must be `index`.
    pub path: String,
    /// Canonical `https` source URL (no userinfo/query/fragment, port 443, ≤256 bytes).
    pub source_url: String,
    /// Per-entry stop switch; a disabled entry stays in the signed page set.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// Refresh interval; `0` means "use `limits.default_refresh_s`" before validation.
    #[serde(default)]
    pub refresh_s: u64,
}

fn default_true() -> bool {
    true
}

/// Mirror limits (pages-mirroring.md §2.1 recommended defaults).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct MirrorLimits {
    /// Maximum entries; may only lower the v0.9 cap of four.
    pub max_pages: usize,
    /// Maximum source bytes read from the network (encoded and decoded).
    pub max_source_bytes: usize,
    /// Nominal maximum output bytes per page; clamped by the profile cap at pack time.
    pub max_output_bytes: usize,
    /// Whole-fetch deadline in milliseconds.
    pub timeout_ms: u64,
    /// Maximum redirects per fetch; every hop is revalidated.
    pub max_redirects: usize,
    /// Global in-flight fetch cap.
    pub max_concurrent_fetches: usize,
    /// Hard refresh floor in seconds.
    pub min_refresh_s: u64,
    /// Refresh interval when an entry does not set one.
    pub default_refresh_s: u64,
    /// Manifest records retained in local state (current + previous).
    pub max_versions: usize,
    /// Minimum interval between manual refreshes per entry in seconds.
    pub manual_refresh_min_interval_s: u64,
    /// Global manual-refresh budget per rolling hour.
    pub max_manual_refreshes_per_hour: usize,
    /// Courtesy window for a staged takedown version.
    pub takedown_grace_days: u64,
    /// Pin the mirrored site (operator content, not LRU filler).
    pub pin: bool,
}

impl Default for MirrorLimits {
    fn default() -> Self {
        Self {
            max_pages: MIRROR_MAX_PAGES,
            max_source_bytes: MIRROR_MAX_SOURCE_BYTES,
            max_output_bytes: 4096,
            timeout_ms: 20_000,
            max_redirects: 3,
            max_concurrent_fetches: 2,
            min_refresh_s: 900,
            default_refresh_s: 86_400,
            max_versions: 2,
            manual_refresh_min_interval_s: 60,
            max_manual_refreshes_per_hour: 10,
            takedown_grace_days: 30,
            pin: true,
        }
    }
}

impl MirrorConfig {
    /// The default disabled config, with the bridge name as the operator label.
    pub fn disabled_for(operator: &str) -> Self {
        Self {
            operator: operator.to_string(),
            ..Self::default()
        }
    }

    /// Normalize defaults and validate the whole document against pages-mirroring.md §2.2.
    ///
    /// `default_operator` is used when `operator` is empty (the documented default is the bridge
    /// name). On success every `refresh_s` and `source_url` is resolved to its canonical value.
    pub fn validate(mut self, default_operator: &str) -> Result<Self, MirrorConfigError> {
        if self.version != MIRROR_CONFIG_VERSION {
            return Err(MirrorConfigError::new(
                "unsupported_version",
                format!("mirror config version {} is not supported", self.version),
            ));
        }
        if self.operator.is_empty() {
            self.operator = default_operator.to_string();
        }
        if self.operator.is_empty()
            || self.operator.chars().count() > limits::MAX_MIRROR_OPERATOR_CHARS
            || !is_safe_label(&self.operator)
        {
            return Err(MirrorConfigError::new(
                "invalid_operator",
                "operator must be 1-64 characters without control or bidi characters",
            ));
        }
        if self.contact.chars().count() > 128 || !is_safe_label(&self.contact) {
            return Err(MirrorConfigError::new(
                "invalid_contact",
                "contact must be at most 128 characters without control or bidi characters",
            ));
        }
        self.allow_hosts = validate_allow_hosts(&self.allow_hosts)?;
        let limits = &mut self.limits;
        if limits.max_pages == 0 || limits.max_pages > MIRROR_MAX_PAGES {
            return Err(MirrorConfigError::new(
                "invalid_limits",
                format!("max_pages must be 1-{MIRROR_MAX_PAGES} (the v0.9 product cap)"),
            ));
        }
        if limits.max_source_bytes == 0 || limits.max_source_bytes > MIRROR_MAX_SOURCE_BYTES_CEILING
        {
            return Err(MirrorConfigError::new(
                "invalid_limits",
                format!("max_source_bytes must be 1-{MIRROR_MAX_SOURCE_BYTES_CEILING} bytes"),
            ));
        }
        if limits.max_output_bytes == 0 || limits.max_output_bytes > MIRROR_MAX_OUTPUT_BYTES {
            return Err(MirrorConfigError::new(
                "invalid_limits",
                format!("max_output_bytes must be 1-{MIRROR_MAX_OUTPUT_BYTES} bytes (24 KiB)"),
            ));
        }
        if limits.timeout_ms == 0 {
            return Err(MirrorConfigError::new(
                "invalid_limits",
                "timeout_ms must be greater than zero",
            ));
        }
        if limits.max_concurrent_fetches == 0 {
            return Err(MirrorConfigError::new(
                "invalid_limits",
                "max_concurrent_fetches must be at least one",
            ));
        }
        if limits.min_refresh_s == 0 || limits.default_refresh_s < limits.min_refresh_s {
            return Err(MirrorConfigError::new(
                "invalid_limits",
                "default_refresh_s must be at least min_refresh_s and min_refresh_s must be positive",
            ));
        }
        if limits.max_versions == 0 || limits.max_versions > 2 {
            return Err(MirrorConfigError::new(
                "invalid_limits",
                "max_versions must be 1-2 (v0.9 retains at most two manifest records)",
            ));
        }
        if limits.manual_refresh_min_interval_s == 0 || limits.max_manual_refreshes_per_hour == 0 {
            return Err(MirrorConfigError::new(
                "invalid_limits",
                "manual refresh limits must be positive",
            ));
        }
        if self.entries.len() > limits.max_pages {
            return Err(MirrorConfigError::new(
                "too_many_entries",
                format!(
                    "mirror config has {} entries; max_pages is {}",
                    self.entries.len(),
                    limits.max_pages
                ),
            ));
        }
        if self.enabled {
            if self.allow_hosts.is_empty() {
                return Err(MirrorConfigError::new(
                    "allowlist_required",
                    "mirroring is enabled but allow_hosts is empty",
                ));
            }
            if !self.entries.iter().any(|entry| entry.enabled) {
                return Err(MirrorConfigError::new(
                    "no_enabled_entries",
                    "mirroring is enabled but no entry is enabled",
                ));
            }
        }
        let mut ids = HashSet::new();
        let mut paths = HashSet::new();
        for entry in &mut self.entries {
            validate_entry_id(&entry.id)?;
            if !ids.insert(entry.id.clone()) {
                return Err(MirrorConfigError::new(
                    "duplicate_id",
                    format!("mirror entry id '{}' is duplicated", entry.id),
                ));
            }
            let path = PagePath::parse(&entry.path).map_err(|error| {
                MirrorConfigError::new(
                    "invalid_path",
                    format!(
                        "mirror entry '{}' has an invalid page path: {error}",
                        entry.id
                    ),
                )
            })?;
            if !paths.insert(path.as_str().to_string()) {
                return Err(MirrorConfigError::new(
                    "duplicate_path",
                    format!("mirror page path '{}' is duplicated", entry.path),
                ));
            }
            if entry.refresh_s == 0 {
                entry.refresh_s = limits.default_refresh_s;
            }
            if entry.refresh_s < limits.min_refresh_s {
                return Err(MirrorConfigError::new(
                    "refresh_too_short",
                    format!(
                        "mirror entry '{}' refresh_s is below the {} s floor",
                        entry.id, limits.min_refresh_s
                    ),
                ));
            }
            entry.source_url =
                normalize_source_url(&entry.source_url, &self.allow_hosts).map_err(|error| {
                    MirrorConfigError::new(
                        error.code,
                        format!("mirror entry '{}': {}", entry.id, error.message),
                    )
                })?;
        }
        if !self.entries.is_empty() && !paths.contains("index") {
            return Err(MirrorConfigError::new(
                "index_required",
                "one mirror entry must use the 'index' page path",
            ));
        }
        Ok(self)
    }

    /// The configured entry for one page path, if any.
    pub fn entry_by_path(&self, path: &str) -> Option<&MirrorEntry> {
        self.entries.iter().find(|entry| entry.path == path)
    }

    /// The configured entry id, if any.
    pub fn entry(&self, id: &str) -> Option<&MirrorEntry> {
        self.entries.iter().find(|entry| entry.id == id)
    }

    /// Effective per-page output cap in bytes, clamped by the target profile.
    pub fn effective_max_output(
        &self,
        profile: &openmesh_core::util::LoraProfile,
        region: &openmesh_core::util::Region,
    ) -> usize {
        self.limits
            .max_output_bytes
            .min(openmesh_core::util::max_attachment_bytes(profile, region))
    }
}

/// A stable configuration error (HTTP status is always 400 at the route layer).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MirrorConfigError {
    /// Stable machine-readable code.
    pub code: &'static str,
    /// Plain-language detail, never contains fetched content.
    pub message: String,
}

impl MirrorConfigError {
    pub fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for MirrorConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for MirrorConfigError {}

fn validate_entry_id(id: &str) -> Result<(), MirrorConfigError> {
    let valid_len = !id.is_empty() && id.len() <= 40;
    let valid_start = id
        .bytes()
        .next()
        .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit());
    let valid_chars = id.bytes().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
    });
    if !valid_len || !valid_start || !valid_chars {
        return Err(MirrorConfigError::new(
            "invalid_id",
            format!("mirror entry id '{id}' must match [a-z0-9][a-z0-9_-]{{0,39}}"),
        ));
    }
    Ok(())
}

fn validate_allow_hosts(hosts: &[String]) -> Result<Vec<String>, MirrorConfigError> {
    let mut out = Vec::with_capacity(hosts.len());
    let mut seen = HashSet::new();
    for host in hosts {
        if host.is_empty()
            || host.len() > 253
            || host.ends_with('.')
            || host.starts_with('.')
            || host.contains('*')
            || host.contains('/')
            || host.contains(':')
            || host.contains('@')
            || host.bytes().any(|byte| byte.is_ascii_uppercase())
            || host.bytes().any(|byte| byte.is_ascii_whitespace())
        {
            return Err(MirrorConfigError::new(
                "invalid_allow_host",
                format!(
                    "allow_hosts entry '{host}' must be an exact lowercase hostname \
                     (no wildcard, port, scheme, path or trailing dot)"
                ),
            ));
        }
        if matches!(
            url::Host::parse(host),
            Ok(url::Host::Ipv4(_) | url::Host::Ipv6(_))
        ) {
            return Err(MirrorConfigError::new(
                "invalid_allow_host",
                format!("allow_hosts entry '{host}' must be a DNS hostname, not an IP literal"),
            ));
        }
        if !host.contains('.')
            || host.split('.').any(|label| {
                label.is_empty()
                    || label.len() > 63
                    || label.starts_with('-')
                    || label.ends_with('-')
                    || !label.bytes().all(|byte| {
                        byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'
                    })
            })
        {
            return Err(MirrorConfigError::new(
                "invalid_allow_host",
                format!("allow_hosts entry '{host}' is not a valid DNS hostname"),
            ));
        }
        if !seen.insert(host.clone()) {
            return Err(MirrorConfigError::new(
                "duplicate_allow_host",
                format!("allow_hosts entry '{host}' is duplicated"),
            ));
        }
        out.push(host.clone());
    }
    Ok(out)
}

/// Normalize and validate one source URL and return its canonical configured string.
///
/// The signed provenance must be the canonical configured URL. We strip an explicit `:443`,
/// normalize the host, and keep the percent-encoded path. A host must be an ASCII DNS name
/// (exact allowlist match); IP literals are rejected because the allowlist is per hostname.
pub fn normalize_source_url(
    raw: &str,
    allow_hosts: &[String],
) -> Result<String, MirrorConfigError> {
    validate_mirror_source_url(raw).map_err(|error| {
        MirrorConfigError::new(
            "invalid_source_url",
            format!("source_url is not a valid mirror URL: {error}"),
        )
    })?;
    let url = Url::parse(raw).map_err(|error| {
        MirrorConfigError::new(
            "invalid_source_url",
            format!("source_url is not a valid URL: {error}"),
        )
    })?;
    if url.scheme() != "https" {
        return Err(MirrorConfigError::new(
            "invalid_source_url",
            "source_url must use https",
        ));
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err(MirrorConfigError::new(
            "invalid_source_url",
            "source_url must not contain userinfo",
        ));
    }
    if url.query().is_some() || url.fragment().is_some() {
        return Err(MirrorConfigError::new(
            "invalid_source_url",
            "source_url must not contain a query or fragment",
        ));
    }
    if url.port().is_some_and(|port| port != 443) {
        return Err(MirrorConfigError::new(
            "invalid_source_url",
            "source_url must use port 443",
        ));
    }
    let Some(Host::Domain(host)) = url.host() else {
        return Err(MirrorConfigError::new(
            "invalid_source_url",
            "source_url must use an ASCII DNS hostname, not an IP literal",
        ));
    };
    let host = host.to_ascii_lowercase();
    if !allow_hosts.iter().any(|allowed| allowed == &host) {
        return Err(MirrorConfigError::new(
            "host_not_allowed",
            format!("source_url host '{host}' is not in allow_hosts"),
        ));
    }
    // The core validator checks the authority but not the path. Reject dot-segment traversal
    // and percent-decoded controls/backslashes in both the raw path (before URL normalization)
    // and the canonical path.
    let raw_path = raw
        .strip_prefix("https://")
        .and_then(|rest| rest.split_once('/').map(|(_, path)| format!("/{path}")))
        .unwrap_or_else(|| "/".to_string());
    validate_path_segments(&raw_path)?;
    let path = url.path();
    if !path.starts_with('/') {
        return Err(MirrorConfigError::new(
            "invalid_source_url",
            "source_url path must be absolute",
        ));
    }
    validate_path_segments(path)?;
    let canonical = format!("https://{host}{path}");
    if canonical.len() > limits::MAX_MIRROR_SOURCE_URL_BYTES {
        return Err(MirrorConfigError::new(
            "invalid_source_url",
            "source_url canonical form is longer than 256 bytes",
        ));
    }
    validate_mirror_source_url(&canonical).map_err(|error| {
        MirrorConfigError::new(
            "invalid_source_url",
            format!("source_url canonical form is invalid: {error}"),
        )
    })?;
    Ok(canonical)
}

fn validate_path_segments(path: &str) -> Result<(), MirrorConfigError> {
    for segment in path.split('/') {
        let decoded = percent_encoding::percent_decode_str(segment)
            .decode_utf8()
            .map_err(|_| {
                MirrorConfigError::new(
                    "invalid_source_url",
                    "source_url path is not valid percent-encoded UTF-8",
                )
            })?;
        if decoded == "." || decoded == ".." {
            return Err(MirrorConfigError::new(
                "invalid_source_url",
                "source_url must not contain dot-segment traversal",
            ));
        }
        if decoded
            .chars()
            .any(|character| character.is_control() || character == '\\')
        {
            return Err(MirrorConfigError::new(
                "invalid_source_url",
                "source_url path contains a control character or backslash",
            ));
        }
    }
    Ok(())
}

/// The exact lowercase host of an already validated source URL.
pub fn source_host(url: &str) -> Option<&str> {
    let rest = url.strip_prefix("https://")?;
    let authority = rest.split('/').next()?;
    if let Some(bracketed) = authority.strip_prefix('[') {
        return bracketed.split_once(']').map(|(host, _)| host);
    }
    match authority.rsplit_once(':') {
        Some((host, "443")) => Some(host),
        Some(_) => None,
        None => Some(authority),
    }
}

/// `true` for text that contains no control or bidi character (labels/contact only).
pub fn is_safe_label(value: &str) -> bool {
    value.chars().all(|character| {
        !matches!(
            character as u32,
            0x00..=0x08
                | 0x0B
                | 0x0C
                | 0x0E..=0x1F
                | 0x7F
                | 0x80..=0x9F
                | 0x061C
                | 0x200E
                | 0x200F
                | 0x202A..=0x202E
                | 0x2066..=0x2069
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(id: &str, path: &str, url: &str) -> MirrorEntry {
        MirrorEntry {
            id: id.into(),
            path: path.into(),
            source_url: url.into(),
            enabled: true,
            refresh_s: 0,
        }
    }

    fn enabled_config() -> MirrorConfig {
        MirrorConfig {
            enabled: true,
            allow_hosts: vec!["example.org".into()],
            entries: vec![
                entry("index", "index", "https://example.org/"),
                entry("notes", "notes", "https://example.org/notes"),
            ],
            ..MirrorConfig::disabled_for("oslo-backbone")
        }
    }

    #[test]
    fn defaults_are_off_and_match_the_contract() {
        let config = MirrorConfig::default();
        assert!(!config.enabled);
        assert!(config.allow_hosts.is_empty());
        assert!(config.entries.is_empty());
        let limits = &config.limits;
        assert_eq!(limits.max_pages, 4);
        assert_eq!(limits.max_source_bytes, 256 * 1024);
        assert_eq!(limits.max_output_bytes, 4096);
        assert_eq!(limits.timeout_ms, 20_000);
        assert_eq!(limits.max_redirects, 3);
        assert_eq!(limits.max_concurrent_fetches, 2);
        assert_eq!(limits.min_refresh_s, 900);
        assert_eq!(limits.default_refresh_s, 86_400);
        assert_eq!(limits.max_versions, 2);
        assert_eq!(limits.manual_refresh_min_interval_s, 60);
        assert_eq!(limits.max_manual_refreshes_per_hour, 10);
        assert_eq!(limits.takedown_grace_days, 30);
        assert!(limits.pin);
        assert_eq!(config.version, MIRROR_CONFIG_VERSION);
    }

    #[test]
    fn valid_config_normalizes_refresh_and_url() {
        let config = MirrorConfig {
            allow_hosts: vec!["example.org".into()],
            entries: vec![MirrorEntry {
                id: "index".into(),
                path: "index".into(),
                source_url: "https://example.org:443/trails/../notes".into(),
                enabled: true,
                refresh_s: 0,
            }],
            ..MirrorConfig::disabled_for("")
        };
        let error = config.clone().validate("bridge").unwrap_err();
        assert_eq!(error.code, "invalid_source_url");

        let config = MirrorConfig {
            allow_hosts: vec!["example.org".into()],
            entries: vec![MirrorEntry {
                id: "index".into(),
                path: "index".into(),
                source_url: "https://example.org:443/trails".into(),
                enabled: true,
                refresh_s: 0,
            }],
            ..MirrorConfig::disabled_for("")
        };
        let config = config.validate("bridge").unwrap();
        assert_eq!(config.operator, "bridge");
        assert_eq!(config.entries[0].source_url, "https://example.org/trails");
        assert_eq!(config.entries[0].refresh_s, 86_400);
    }

    #[test]
    fn enabled_requires_allowlist_and_an_enabled_entry() {
        let mut config = enabled_config();
        config.allow_hosts.clear();
        assert_eq!(
            config.validate("bridge").unwrap_err().code,
            "allowlist_required"
        );

        let mut config = enabled_config();
        for entry in &mut config.entries {
            entry.enabled = false;
        }
        assert_eq!(
            config.validate("bridge").unwrap_err().code,
            "no_enabled_entries"
        );
    }

    #[test]
    fn validation_rejects_contract_violations() {
        let cases: Vec<(MirrorConfig, &str)> = vec![
            (
                MirrorConfig {
                    allow_hosts: vec!["*.example.org".into()],
                    entries: vec![entry("index", "index", "https://example.org/")],
                    ..MirrorConfig::disabled_for("bridge")
                },
                "invalid_allow_host",
            ),
            (
                MirrorConfig {
                    allow_hosts: vec!["example.org".into()],
                    entries: vec![entry("index", "index", "http://example.org/")],
                    ..MirrorConfig::disabled_for("bridge")
                },
                "invalid_source_url",
            ),
            (
                MirrorConfig {
                    allow_hosts: vec!["example.org".into()],
                    entries: vec![entry("index", "index", "https://example.org/?token=1")],
                    ..MirrorConfig::disabled_for("bridge")
                },
                "invalid_source_url",
            ),
            (
                MirrorConfig {
                    allow_hosts: vec!["example.org".into()],
                    entries: vec![entry("index", "index", "https://other.org/")],
                    ..MirrorConfig::disabled_for("bridge")
                },
                "host_not_allowed",
            ),
            (
                MirrorConfig {
                    allow_hosts: vec!["example.org".into()],
                    entries: vec![entry("index", "index", "https://example.org:8443/")],
                    ..MirrorConfig::disabled_for("bridge")
                },
                "invalid_source_url",
            ),
            (
                MirrorConfig {
                    allow_hosts: vec!["example.org".into()],
                    entries: vec![entry("Index", "index", "https://example.org/")],
                    ..MirrorConfig::disabled_for("bridge")
                },
                "invalid_id",
            ),
            (
                MirrorConfig {
                    allow_hosts: vec!["example.org".into()],
                    entries: vec![entry("index", "Index", "https://example.org/")],
                    ..MirrorConfig::disabled_for("bridge")
                },
                "invalid_path",
            ),
            (
                MirrorConfig {
                    allow_hosts: vec!["example.org".into()],
                    entries: vec![entry("index", "notes", "https://example.org/")],
                    ..MirrorConfig::disabled_for("bridge")
                },
                "index_required",
            ),
            (
                MirrorConfig {
                    allow_hosts: vec!["example.org".into()],
                    entries: vec![
                        entry("index", "index", "https://example.org/"),
                        entry("index", "notes", "https://example.org/notes"),
                    ],
                    ..MirrorConfig::disabled_for("bridge")
                },
                "duplicate_id",
            ),
            (
                MirrorConfig {
                    enabled: false,
                    allow_hosts: vec!["example.org".into()],
                    entries: vec![MirrorEntry {
                        enabled: true,
                        refresh_s: 1,
                        ..entry("index", "index", "https://example.org/")
                    }],
                    ..MirrorConfig::disabled_for("bridge")
                },
                "refresh_too_short",
            ),
            (
                MirrorConfig {
                    limits: MirrorLimits {
                        max_output_bytes: 24 * 1024 + 1,
                        ..MirrorLimits::default()
                    },
                    ..MirrorConfig::disabled_for("bridge")
                },
                "invalid_limits",
            ),
            (
                MirrorConfig {
                    limits: MirrorLimits {
                        max_versions: 3,
                        ..MirrorLimits::default()
                    },
                    ..MirrorConfig::disabled_for("bridge")
                },
                "invalid_limits",
            ),
        ];
        for (config, code) in cases {
            let error = config.validate("bridge").unwrap_err();
            assert_eq!(error.code, code, "{}", error.message);
        }
    }

    #[test]
    fn max_pages_can_only_lower_the_product_cap() {
        let mut config = enabled_config();
        config.limits.max_pages = 1;
        assert_eq!(
            config.clone().validate("bridge").unwrap_err().code,
            "too_many_entries"
        );
        config.entries.truncate(1);
        config.validate("bridge").unwrap();

        let mut config = enabled_config();
        config.limits.max_pages = 5;
        assert_eq!(
            config.validate("bridge").unwrap_err().code,
            "invalid_limits"
        );
    }

    #[test]
    fn source_host_extracts_exact_host() {
        assert_eq!(source_host("https://example.org/a"), Some("example.org"));
        assert_eq!(
            source_host("https://example.org:443/a"),
            Some("example.org")
        );
        assert_eq!(source_host("https://example.org:8443/a"), None);
    }
}
