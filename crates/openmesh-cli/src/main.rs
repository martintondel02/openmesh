//! `openmesh-cli` — terminal client and diagnostics for the OpenMesh bridge.
//!
//! Two modes:
//! * connected to a running bridge over its documented WebSocket API (`--ws ws://...`), or
//! * standalone (`--sim`), running the protocol in-process through the mesh simulator so the
//!   commands work with no daemon at all.
//!
//! ```text
//! openmesh-cli send --to aabbccddeeff0011 --text "hello"
//! openmesh-cli listen
//! openmesh-cli announce
//! openmesh-cli nodes
//! openmesh-cli airtime --profile MEDIUM_FAST --bytes 5120
//! openmesh-cli --sim send --to local --text "hello"       # no bridge needed
//!
//! Backbone diagnostics (token from ~/.config/openmesh/bridge-token, --token or $OPENMESH_TOKEN):
//!
//! ```text
//! openmesh-cli backbone info
//! openmesh-cli backbone peers
//! openmesh-cli backbone kick <node_id>
//! openmesh-cli backbone rotate-token
//! openmesh-cli backbone connect 'openmesh://backbone?host=...&port=9443&token=...'
//! openmesh-cli backbone disconnect <node_id>
//! openmesh-cli backbone links list|add --url ... [--name ...]|remove <name>
//! ```
//!
//! Gateway connectors (authenticated webhooks; secrets are env-var names only):
//!
//! ```text
//! openmesh-cli gateways list
//! openmesh-cli gateways show <id>
//! openmesh-cli gateways set <id> --from-file gateways.json
//! openmesh-cli gateways set sms-ops --url https://adapter/hook --secret-env OUT=NAME \
//!       --secret-env IN=NAME --inbound --inbound-channel <channel_id>
//! openmesh-cli gateways test <id>
//! openmesh-cli gateways remove <id>
//! ```

use std::collections::BTreeMap;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{Context, Result, bail};
use clap::{Parser, Subcommand};
use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;

use openmesh_core::crypto::Identity;
use openmesh_core::pages::{
    AssetEntry, Block, BlockId, ChannelHint, LinkTarget, MIME_PAGE_BUNDLE_CBOR, MIME_PAGE_CBOR,
    ManifestBody, ManifestEnvelope, Page, PageAddress, PageEncoding, PageEntry, PagePath, SiteKey,
    VerifiedManifest, block_id, is_image_asset_mime, limits, parse_link_target,
    validate_mirror_source_url, validate_pack, verify_block, verify_manifest,
};
use openmesh_core::pages_catalog::{
    CatalogDocument, CatalogEntry, MIME_PAGE_CATALOG_CBOR, catalog_limits,
};
use openmesh_core::pages_delta::{
    DeltaBlock, MIME_PAGE_DELTA_CBOR, PageDelta, TYPICAL_DELTA_PAYLOAD_MAX_BYTES,
    TYPICAL_DELTA_PAYLOAD_MIN_BYTES, VersionManifest, delta_limits,
};
use openmesh_core::services::{cbor_bytes, cbor_from_bytes};
use openmesh_core::util;
use openmesh_sim::{MeshSim, SimConfig};

#[derive(Debug, Parser)]
#[command(
    name = "openmesh-cli",
    version,
    about = "OpenMesh terminal client, diagnostics and airtime calculator",
    // `help [topic]` is an explicit subcommand reading the help center from the bridge, so
    // clap's generated help subcommand must be disabled to avoid the duplicate-name panic.
    disable_help_subcommand = true
)]
struct Cli {
    /// Bridge WebSocket URL (default ws://127.0.0.1:8787/api/ws).
    #[arg(long, global = true, value_name = "URL")]
    ws: Option<String>,

    /// Bridge REST API base URL (default http://127.0.0.1:8787, or derived from --ws).
    #[arg(long, global = true, value_name = "URL")]
    api: Option<String>,

    /// API bearer token (overrides the token file).
    #[arg(long, global = true, value_name = "TOKEN")]
    token: Option<String>,

    /// File holding the API bearer token.
    #[arg(long, global = true, value_name = "PATH")]
    token_file: Option<std::path::PathBuf>,

    /// Standalone mode: run the protocol in-process, no bridge daemon needed.
    #[arg(long, global = true)]
    sim: bool,

    /// Print raw JSON responses/events instead of human output.
    #[arg(long, global = true)]
    json: bool,

    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Clone, Subcommand)]
enum BackboneCommand {
    /// Show backbone configuration, mode and live totals.
    Info,
    /// List connected backbone peers.
    Peers,
    /// Disconnect one peer by node id.
    Kick {
        /// Peer node id (hex, 8 bytes).
        node_id: String,
    },
    /// Rotate the backbone token (returned once; old token invalid for new handshakes).
    RotateToken,
    /// Add an outbound link to a backbone connection string.
    Connect {
        /// `openmesh://backbone?host=...&port=...&token=...` URL.
        url: String,
    },
    /// Disconnect an outbound backbone link by node id.
    Disconnect {
        /// Backbone server node id (hex).
        node_id: String,
    },
    /// Manage multiple outbound backbone links (redundancy, separate communities, failover).
    Links {
        #[command(subcommand)]
        command: Option<LinksCommand>,
    },
}

#[derive(Debug, Clone, Subcommand)]
enum LinksCommand {
    /// List configured outbound links (bearer tokens are redacted).
    List,
    /// Add or update one outbound link.
    Add {
        /// `openmesh://backbone?host=...&port=...&token=...` connection URL.
        #[arg(long, value_name = "URL")]
        url: String,
        /// Link name (default: derived from the connection string).
        #[arg(long, value_name = "NAME")]
        name: Option<String>,
        /// Store the link disabled: kept in config, no reconnect loop.
        #[arg(long)]
        disabled: bool,
    },
    /// Remove one outbound link by name.
    Remove {
        /// Link name.
        name: String,
    },
}

#[derive(Debug, Clone, Subcommand)]
enum GatewaysCommand {
    /// List webhook gateway connectors and their delivery status.
    List,
    /// Show one gateway connector (secrets are shown as env-var names only).
    Show {
        /// Connector id, e.g. sms-ops.
        id: String,
    },
    /// Add or update a gateway connector (from a JSON file and/or individual flags).
    Set {
        /// Connector id, e.g. sms-ops.
        id: String,
        /// Full connector JSON (see docs/design/remote-operations.md §2).
        #[arg(long, value_name = "FILE")]
        from_file: Option<std::path::PathBuf>,
        /// Outbound webhook URL.
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Outbound secret env-var name as `OUT=NAME` (never the secret value).
        #[arg(long = "secret-env", value_name = "OUT=NAME")]
        secret_env: Vec<String>,
        /// Channel id to mirror; repeatable. Omit to mirror all channels.
        #[arg(long = "channel", value_name = "ID")]
        channel: Vec<String>,
        /// Also forward incoming direct messages.
        #[arg(long)]
        include_direct: bool,
        /// Include attachment metadata (mime/size) in outbound payloads.
        #[arg(long)]
        include_attachments: bool,
        /// Outbound request timeout in milliseconds.
        #[arg(long, value_name = "MS")]
        timeout_ms: Option<u64>,
        /// Outbound retry count after the first attempt.
        #[arg(long, value_name = "N")]
        max_retries: Option<u32>,
        /// Enable the inbound webhook endpoint.
        #[arg(long)]
        inbound: bool,
        /// Inbound channel id (required for a new inbound endpoint).
        #[arg(long, value_name = "ID")]
        inbound_channel: Option<String>,
        /// Inbound secret env-var name as `IN=NAME` (never the secret value).
        #[arg(long = "inbound-secret-env", value_name = "IN=NAME")]
        inbound_secret_env: Option<String>,
        /// Maximum inbound text length in characters.
        #[arg(long, value_name = "N")]
        max_chars: Option<usize>,
        /// Disable the connector (kept in config).
        #[arg(long)]
        disable: bool,
    },
    /// Remove one gateway connector.
    Remove {
        /// Connector id.
        id: String,
    },
    /// Send one signed test payload to the outbound webhook and show the result.
    Test {
        /// Connector id.
        id: String,
    },
}

#[derive(Debug, Clone, Subcommand)]
enum AgentCommand {
    /// Print a ready-to-paste system prompt for an AI agent (beginner or advanced).
    Prompt {
        /// Audience tier: beginner explains jargon, advanced includes exact numbers.
        #[arg(long, default_value = "beginner", value_name = "TIER")]
        tier: String,
    },
    /// Print the MCP client config JSON for this bridge.
    Config {
        /// MCP client: claude, cursor, dsh or generic.
        #[arg(long, default_value = "generic", value_name = "CLIENT")]
        client: String,
        /// MCP transport: stdio (default, local process) or http (remote, opt-in on the bridge).
        #[arg(long, default_value = "stdio", value_name = "TRANSPORT")]
        transport: String,
        /// Full remote MCP URL for --transport http (default: <api>/mcp).
        #[arg(long, value_name = "URL")]
        url: Option<String>,
    },
    /// Show recent mutating actions (source, action, result).
    Activity {
        /// How many entries to show (max 256).
        #[arg(long, default_value_t = 20, value_name = "N")]
        limit: usize,
    },
}

#[derive(Debug, Clone, Subcommand)]
enum PagesCommand {
    /// Validate an OMPage JSON/CBOR file, a packed .ompb bundle, a .ompd page delta, or a site
    /// directory.
    ///
    /// This is offline: no bridge or network is contacted. A directory must contain a
    /// `site.json` authoring descriptor (pages/*.json); if it also has packed
    /// `manifest-envelope.cbor` + `blocks/*.cbor`, those bytes and the signature are verified
    /// too. A page delta can only be validated against its base: pass `--base <base.ompb>`.
    /// Errors name the file, block index and limit, and exit non-zero.
    Validate {
        /// Page file (.json/.cbor), .ompb bundle, .ompd delta, or site directory.
        path: PathBuf,
        /// Also enforce the transport cap for this radio profile.
        #[arg(long, value_name = "PROFILE")]
        profile: Option<String>,
        /// Region used with --profile for the effective attachment cap (default EU868).
        #[arg(long, default_value = "EU868", value_name = "REGION")]
        region: String,
        /// Packed .ompb base version a page delta applies to (required for a delta).
        #[arg(long, value_name = "PATH")]
        base: Option<PathBuf>,
        /// Cross-check a packed .ompb bundle or site directory against a canonical-CBOR
        /// catalog hint file (v0.9, pages-catalog.md).
        ///
        /// The catalog is only an untrusted hint list: this checks that it names the site key,
        /// then reports version/page/byte/expiry differences. A missing hint is an error; a
        /// stale, expired or mismatched hint is a warning, never a signature check.
        #[arg(long, value_name = "CATALOG_CBOR")]
        catalog: Option<PathBuf>,
    },
    /// Pack a site directory into a deterministic .ompb bundle (canonical CBOR + signed manifest).
    ///
    /// The source directory holds `site.json` (version, updated_ms, index, pages) and the
    /// authoring page files it lists. For production authoring (no TEST-ONLY `test_key` in
    /// site.json) the command asks the bridge at --api/--token for its authoring site key
    /// (`GET /api/pages/authoring-key`) and a detached signature over the canonical manifest
    /// body (`POST /api/pages/sign`); the identity seed never leaves the bridge. The checked-in
    /// TEST-ONLY `test_key.seed_hex` fixture path remains for deterministic offline tests. If no
    /// bridge is reachable, the command fails with an actionable message; it never reads identity
    /// files or seeds.
    ///
    /// With `--delta-from <base.ompb>`, packs the target and writes only the canonical v0.9 page
    /// delta (`.ompd`, `application/openmesh-page-delta+cbor`): the embedded signed target
    /// manifest plus exactly the changed page blocks. The target must be newer than the verified
    /// base, and an update that would need an asset or image block is refused (use a full pack).
    Pack {
        /// Site directory with site.json and its authoring pages.
        site_dir: PathBuf,
        /// Output bundle path (conventionally .ompb, or .ompd with --delta-from).
        #[arg(long, value_name = "PATH")]
        out: PathBuf,
        /// Target radio profile whose attachment cap every block must fit.
        #[arg(long, default_value = "MEDIUM_FAST", value_name = "PROFILE")]
        profile: String,
        /// Region used with --profile for the effective attachment cap.
        #[arg(long, default_value = "EU868", value_name = "REGION")]
        region: String,
        /// Write a canonical page delta from this verified .ompb base bundle instead of a bundle.
        #[arg(long, value_name = "BASE_OMPB")]
        delta_from: Option<PathBuf>,
    },
    /// Publish a packed .ompb bundle or a .ompd page delta to the bridge page store.
    ///
    /// Uploads a bundle to POST /api/pages/publish or a delta to POST /api/pages/delta with the
    /// bearer token. This is a write, so it asks for confirmation unless --yes is given. HTTP
    /// 400/401/404/409/413/422 are translated into actionable messages. The token is never
    /// printed and no identity file is read.
    Publish {
        /// Packed .ompb bundle or canonical .ompd page delta.
        bundle: PathBuf,
        /// Skip the interactive confirmation (required when stdin is not a terminal).
        #[arg(long)]
        yes: bool,
    },
    /// Resolve an om://site/page address through the bridge and render it as text.
    Browse {
        /// om://<site-key>/<page-path> (bare om://<site-key> opens the index page).
        address: String,
    },
    /// Pull one om:// address over the mesh (flow C) through the bridge, then render it.
    ///
    /// Sends an explicit `?fetch=1&peer=<node-id>` request and waits (up to 25 seconds)
    /// for the bridge to cache the verified manifest and page, polling with plain GET
    /// requests. A bare om://<site-key> fetches the manifest first, then the manifest's
    /// index page. The peer must be a known node (announce or contact); the bridge API
    /// token is never printed and no page bytes are written by this command.
    Fetch {
        /// om://<site-key>/<page-path> (bare om://<site-key> fetches the index page).
        address: String,
        /// Known peer node id (16 hex characters) to ask for the page.
        #[arg(long, value_name = "NODE_ID")]
        peer: String,
    },
    /// List sites in the bridge page store.
    Sites,
    /// Show page-cache statistics, or clear the cache with confirmation.
    Cache {
        #[command(subcommand)]
        command: Option<PagesCacheCommand>,
    },
    /// Inspect and configure OpenWeb URL mirroring (opt-in; off by default).
    ///
    /// Reads the bridge's mirror config, mirror site key and per-entry refresh state, or
    /// changes the operator policy after an explicit confirmation. Configuring a mirror
    /// never fetches a page by itself; the bridge schedules fetches only while enabled.
    /// No page text, fetched HTML, token or source body is ever printed.
    Mirror {
        #[command(subcommand)]
        command: PagesMirrorCommand,
    },
    /// List, export, import, announce and clear v0.9 public site catalog hints.
    ///
    /// A catalog is an unsigned, canonical-CBOR hint list (pages-catalog.md §4). The signed site
    /// manifest is still the only provenance: every displayed field is unverified publisher
    /// metadata. Reads need the bridge bearer token; announce and clear ask for confirmation
    /// unless --yes is given.
    Catalog {
        #[command(subcommand)]
        command: PagesCatalogCommand,
    },
    /// Serve an authoring site directory over loopback HTTP for browser preview (no bridge).
    ///
    /// Builds the pages locally (site.json + page JSON, no signing and no seed), binds
    /// 127.0.0.1:<port> (default 4321) and serves plain HTTP only on this machine. Routes:
    /// `/` lists pages, `/<page-path>` renders a page as safe HTML, `/<page-path>.json` returns
    /// the canonical page JSON, `/site.json` returns a sanitized descriptor (never a signing key
    /// or seed) and `/manifest.json` returns the unsigned manifest body. HTML escapes all text
    /// and uses no scripts, stylesheets or remote assets. Ctrl-C stops the server cleanly.
    Serve {
        /// Site directory with site.json and its authoring pages.
        site_dir: PathBuf,
        /// Loopback TCP port (0 picks an ephemeral port for tests).
        #[arg(long, default_value_t = 4321, value_name = "PORT")]
        port: u16,
        /// Radio profile whose attachment cap every page must fit (preview only).
        #[arg(long, default_value = "MEDIUM_FAST", value_name = "PROFILE")]
        profile: String,
        /// Region used with --profile for the effective attachment cap.
        #[arg(long, default_value = "EU868", value_name = "REGION")]
        region: String,
    },
}

#[derive(Debug, Clone, Subcommand)]
enum PagesCatalogCommand {
    /// List public site hints tracked by the bridge (unverified; never authority).
    ///
    /// Reads `GET /api/pages/catalog?limit=50` with the bearer token and prints the site key
    /// short form, version, title, page count, byte hint, freshness and source. With --json the
    /// endpoint body is printed unchanged. An empty catalog is a normal, non-destructive result;
    /// a missing bridge or missing catalog endpoint is a clear error and changes nothing.
    List {
        /// Ask the bridge for fresh hints only (`fresh=1`).
        #[arg(long)]
        fresh: bool,
    },
    /// Export the bridge's catalog hints as one canonical-CBOR catalog document.
    ///
    /// The bridge GET returns a hint listing, not a CatalogDocument, so this command rebuilds a
    /// v1 catalog from the returned entries (the fields a catalog document carries), sorts by
    /// site key, validates it with the core limits and writes its canonical CBOR. The file is
    /// unsigned hint metadata: it contains no signature and proves nothing; opening a site still
    /// verifies its signed manifest. The format is printed as a header comment when the file is
    /// written. At most 8 hints fit in one v1 document; a larger bridge list is refused rather
    /// than silently truncated. An existing output file is never overwritten.
    Export {
        /// Destination for the canonical-CBOR catalog document (.cbor).
        #[arg(long, value_name = "PATH")]
        out: PathBuf,
    },
    /// Validate and announce a canonical-CBOR catalog document on the Public Mesh.
    ///
    /// Reads a catalog written by `pages catalog export` or another v1 implementation, decodes it
    /// with the core limits (size, entries, text safety, site-key order) and reports freshness
    /// against the local 7-day window. It then POSTs
    /// `/api/pages/catalog/announce` with `{confirm:true,catalog:<base64 canonical bytes>}`.
    /// Announcing is a public write and asks for confirmation unless --yes is given. Freshness
    /// and expiry are hints: stale entries are warned about, not silently rewritten. Catalogs are
    /// unsigned and never carry private sites or private channel ids; a receiver cannot verify a
    /// private site from one, so publish public hints only.
    Import {
        /// Canonical-CBOR catalog document.
        path: PathBuf,
        /// Skip the interactive confirmation (required when stdin is not a terminal).
        #[arg(long)]
        yes: bool,
    },
    /// Alias for `pages catalog import` (announce a canonical-CBOR catalog).
    Announce {
        /// Canonical-CBOR catalog document.
        cbor: PathBuf,
        /// Skip the interactive confirmation (required when stdin is not a terminal).
        #[arg(long)]
        yes: bool,
    },
    /// Delete every catalog hint tracked by the bridge (sites and cached pages are untouched).
    ///
    /// Sends `DELETE /api/pages/catalog` with the bearer token and a confirm flag. This clears
    /// only the local hint list; it never deletes a site, a page block or a cached manifest.
    Clear {
        /// Skip the interactive confirmation (required when stdin is not a terminal).
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Clone, Subcommand)]
enum PagesCacheCommand {
    /// Delete cached pages and manifests after a confirmation prompt.
    Clear {
        /// Skip the interactive confirmation (required when stdin is not a terminal).
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Clone, Subcommand)]
enum PagesMirrorCommand {
    /// Show mirror config, mirror site key and per-entry state summary.
    ///
    /// Reads `GET /api/pages/mirror` and `GET /api/pages/mirror/state` with the bearer
    /// token. Mirroring is off by default; "off" is a normal result, not an error. With
    /// --json the bridge response is printed unchanged (config plus the state object).
    #[command(visible_alias = "list")]
    Status,
    /// Add one configured mirror entry and allowlist its exact source host.
    ///
    /// Replaces the bridge config with the same policy plus this entry (`PUT
    /// /api/pages/mirror`, `confirm:true`). The source URL must be a canonical HTTPS URL
    /// (port 443, no userinfo/query/fragment). The exact source host must already be in
    /// the allowlist or be passed with --allow-host; this command never widens the
    /// allowlist implicitly. Nothing is fetched until mirroring is enabled.
    Add {
        /// Stable audit entry id (`[a-z0-9][a-z0-9_-]{0,39}`).
        #[arg(long, value_name = "ID")]
        id: String,
        /// Canonical HTTPS source URL to mirror (one URL, no query/fragment).
        #[arg(long, value_name = "URL")]
        source_url: String,
        /// OMPage page path for the copied page (defaults to index).
        #[arg(long, default_value = "index", value_name = "PAGE_PATH")]
        path: String,
        /// Refresh interval in seconds (the bridge applies its 15 min floor and default).
        #[arg(long, value_name = "SECS")]
        refresh_s: Option<u64>,
        /// Allowlist an exact source host (repeatable). The source host must be covered.
        #[arg(long, value_name = "HOST")]
        allow_host: Vec<String>,
        /// Operator display label for signed provenance (keeps the current one when omitted).
        #[arg(long, value_name = "LABEL")]
        operator: Option<String>,
        /// Add the entry disabled, then enable it later with the bridge config.
        #[arg(long)]
        disabled: bool,
        /// Also set enabled=true in the same config replacement.
        #[arg(long)]
        enable: bool,
        /// Skip the interactive confirmation (required when stdin is not a terminal).
        #[arg(long)]
        yes: bool,
    },
    /// Remove one mirror entry (optionally purge its site immediately).
    ///
    /// Sends `DELETE /api/pages/mirror/entries/{id}` with the bearer token and a confirm
    /// header. Without --purge the bridge keeps a staged takedown courtesy version (when
    /// its configured grace allows); `--purge` asks for immediate removal. Removal never
    /// deletes copies already cached by peers.
    Remove {
        /// Configured entry id.
        id: String,
        /// Skip the courtesy version and purge the mirrored site now.
        #[arg(long)]
        purge: bool,
        /// Skip the interactive confirmation (required when stdin is not a terminal).
        #[arg(long)]
        yes: bool,
    },
    /// Refresh one mirror entry, or every due entry when no id is given.
    ///
    /// Sends `POST /api/pages/mirror/refresh` with `confirm:true` and the entry id. The
    /// bridge applies its manual-refresh limits (one per entry per minute, ten per hour
    /// by default) and returns 429 when the budget is spent. This is a network action by
    /// the bridge, not an immediate radio transmission.
    Refresh {
        /// Configured entry id; omit to refresh all due entries.
        id: Option<String>,
        /// Skip the interactive confirmation (required when stdin is not a terminal).
        #[arg(long)]
        yes: bool,
    },
}

#[derive(Debug, Clone, Subcommand)]
enum ConfigCommand {
    /// Show the current config, legal maxima for the region and override state.
    Show,
    /// Change the regulatory override (emergency use; requires --i-understand-risk when it
    /// exceeds the legal maxima, otherwise the command exits 2 without changing anything).
    Override {
        /// Override duty cycle in percent (0 = no transmissions, legal way to go silent).
        #[arg(long, value_name = "PCT")]
        duty_pct: Option<u8>,
        /// Override TX power ceiling in dBm EIRP.
        #[arg(long, value_name = "DBM")]
        power_dbm: Option<i8>,
        /// Override centre frequency in kHz.
        #[arg(long, value_name = "KHZ")]
        frequency_khz: Option<u32>,
        /// Short reason stored in the activity log (max 120 characters).
        #[arg(long, value_name = "TEXT")]
        reason: Option<String>,
        /// Required acknowledgement when the override exceeds the legal maxima.
        #[arg(long = "i-understand-risk")]
        i_understand_risk: bool,
        /// Disable the override (always allowed, no acknowledgement needed).
        #[arg(long)]
        disable: bool,
    },
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Send a direct message (and wait for the delivery ack).
    Send {
        /// Recipient node id (hex, 8 bytes).
        #[arg(long, value_name = "ID")]
        to: String,
        /// Message text.
        #[arg(long, value_name = "TEXT", conflicts_with = "attachment")]
        text: Option<String>,
        /// Attach a file (uploaded via POST /api/attachments, then sent as an attachment message).
        #[arg(long, value_name = "PATH")]
        attachment: Option<std::path::PathBuf>,
        /// Only wait for `send_result`, not for the delivery ack.
        #[arg(long)]
        no_wait: bool,
        /// Ack wait timeout in seconds.
        #[arg(long, default_value_t = 30, value_name = "SECS")]
        timeout: u64,
    },
    /// Stream bridge events (messages, acks, nodes, ...) to the terminal.
    Listen {
        /// Only print these event types (comma separated), e.g. message,group_message,ack.
        #[arg(long, value_name = "TYPES")]
        types: Option<String>,
        /// In --sim mode, number of simulated messages before exiting.
        #[arg(long, default_value_t = 5, value_name = "N")]
        count: u32,
    },
    /// Force a mesh announce now.
    Announce,
    /// List nodes known to the bridge (or to the local simulator).
    Nodes,
    /// Show bridge/driver statistics.
    Stats,
    /// List joined channels.
    Channels,
    /// Inspect and control backbone mode through the bridge REST API.
    Backbone {
        #[command(subcommand)]
        command: Option<BackboneCommand>,
    },
    /// Manage authenticated webhook gateways (outbound + inbound webhooks).
    Gateways {
        #[command(subcommand)]
        command: GatewaysCommand,
    },
    /// Agent/AI-native helpers: system prompt, MCP config, activity log.
    Agent {
        #[command(subcommand)]
        command: AgentCommand,
    },
    /// Inspect and change the bridge config (including the regulatory override).
    Config {
        #[command(subcommand)]
        command: ConfigCommand,
    },
    /// Validate, pack, publish and read OpenWeb pages (OMPage v1).
    Pages {
        #[command(subcommand)]
        command: PagesCommand,
    },
    /// Read the help center topics (same content as the web Help tab and MCP tools).
    Help {
        /// Topic slug, e.g. getting-started; omit to list all topics.
        topic: Option<String>,
    },
    /// Estimate LoRa airtime for a payload.
    Airtime {
        /// Radio profile: LONG_SLOW, LONG_FAST, MEDIUM_FAST, SHORT_FAST, SHORT_TURBO.
        #[arg(long, default_value = "MEDIUM_FAST", value_name = "PROFILE")]
        profile: String,
        /// Payload size in bytes.
        #[arg(long, default_value_t = 5120, value_name = "BYTES")]
        bytes: usize,
        /// Regulatory region for duty-cycle budgeting.
        #[arg(long, default_value = "EU868", value_name = "REGION")]
        region: String,
        /// Override duty cycle in percent (shows legal maxima + effective duty).
        #[arg(long, value_name = "PCT")]
        duty_override: Option<u8>,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let runtime = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(runtime) => runtime,
        Err(e) => {
            eprintln!("openmesh-cli: failed to start tokio runtime: {e}");
            return ExitCode::from(1);
        }
    };
    match runtime.block_on(run(cli)) {
        Ok(code) => ExitCode::from(code),
        Err(e) => {
            eprintln!("openmesh-cli: {e:#}");
            ExitCode::from(1)
        }
    }
}

async fn run(cli: Cli) -> Result<u8> {
    match &cli.command {
        Command::Backbone { command } => backbone_command(&cli, command.as_ref()).await,
        Command::Gateways { command } => gateways_command(&cli, command).await,
        Command::Agent { command } => agent_command(&cli, command).await,
        Command::Config { command } => config_command(&cli, command).await,
        Command::Pages { command } => pages_command(&cli, command).await,
        Command::Help { topic } => help_command(&cli, topic.as_deref()).await,
        Command::Airtime {
            profile,
            bytes,
            region,
            duty_override,
        } => airtime(profile, *bytes, region, *duty_override),
        Command::Send {
            to,
            text,
            attachment,
            no_wait,
            timeout,
        } => {
            if text.is_none() && attachment.is_none() {
                bail!("send: provide --text or --attachment");
            }
            if let Some(path) = attachment {
                let data = tokio::fs::read(path)
                    .await
                    .with_context(|| format!("reading attachment {}", path.display()))?;
                let mime = mime_for_path(path);
                if cli.sim {
                    sim_send_attachment(&cli, text.as_deref(), &mime, &data)
                } else {
                    ws_send(
                        &cli,
                        to,
                        text.as_deref(),
                        Some((mime, data)),
                        *no_wait,
                        *timeout,
                    )
                    .await
                }
            } else if cli.sim {
                sim_send_text(&cli, text.as_deref().unwrap_or(""))
            } else {
                ws_send(&cli, to, text.as_deref(), None, *no_wait, *timeout).await
            }
        }
        Command::Listen { types, count } => {
            if cli.sim {
                sim_listen(&cli, *count).await
            } else {
                ws_listen(&cli, types.as_deref()).await
            }
        }
        Command::Announce => {
            if cli.sim {
                let mut sim = two_node_sim(1);
                sim.announce_all();
                sim.run_until(500);
                println!("announced {} nodes on the simulated mesh", sim.nodes.len());
                Ok(0)
            } else {
                ws_command(&cli, "announce", json!({}), |typ, _data| typ == "sync_done").await
            }
        }
        Command::Nodes => {
            if cli.sim {
                let mut sim = two_node_sim(17);
                sim.announce_all();
                sim.run_until(5_000);
                print_node_table(&sim, 0);
                Ok(0)
            } else {
                let mut ws = WsClient::connect(&cli).await?;
                ws.send_command("get_nodes", json!({}), "n1").await?;
                let (typ, mut data) = ws.wait_for(&["nodes", "error"], "n1", 5_000).await?;
                if typ == "error" {
                    bail!("bridge error: {data}");
                }
                print_nodes(&mut data);
                Ok(0)
            }
        }
        Command::Stats => match ws_stats(&cli).await {
            Ok(()) => Ok(0),
            Err(e) => {
                if cli.sim {
                    bail!("stats: {e:#} (stats needs a running bridge; try --ws)");
                }
                Err(e)
            }
        },
        Command::Channels => {
            if cli.sim {
                let mut sim = two_node_sim(1);
                let channel_id = sim.add_channel_all("demo-channel", &[7u8; 32]);
                sim.announce_all();
                sim.run_until(200);
                println!(
                    "{}  {:<16} psk_set=true",
                    channel_id.to_hex(),
                    "demo-channel"
                );
                return Ok(0);
            }
            let mut ws = WsClient::connect(&cli).await?;
            ws.send_command("get_channels", json!({}), "c1").await?;
            let (typ, data) = ws.wait_for(&["channels", "error"], "c1", 5_000).await?;
            if typ == "error" {
                bail!("bridge error: {data}");
            }
            let channels = data
                .get("channels")
                .and_then(|v| v.as_array())
                .cloned()
                .unwrap_or_default();
            if channels.is_empty() {
                println!("no channels");
            } else {
                for channel in channels {
                    println!(
                        "{}  {:<16} psk_set={}",
                        channel
                            .get("channel_id")
                            .and_then(|v| v.as_str())
                            .unwrap_or("?"),
                        channel.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                        channel
                            .get("psk_set")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false)
                    );
                }
            }
            Ok(0)
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Airtime calculator (works offline)
// ---------------------------------------------------------------------------------------------

fn airtime(
    profile_name: &str,
    bytes: usize,
    region_name: &str,
    duty_override: Option<u8>,
) -> Result<u8> {
    let Some(profile) = util::PROFILES
        .iter()
        .find(|p| p.name.eq_ignore_ascii_case(profile_name))
    else {
        bail!(
            "unknown profile '{profile_name}' (choose from {})",
            util::PROFILES
                .iter()
                .map(|p| p.name)
                .collect::<Vec<_>>()
                .join(", ")
        );
    };
    let Some(region) = util::REGIONS
        .iter()
        .find(|r| r.name.eq_ignore_ascii_case(region_name))
    else {
        bail!(
            "unknown region '{region_name}' (choose from {})",
            util::REGIONS
                .iter()
                .map(|r| r.name)
                .collect::<Vec<_>>()
                .join(", ")
        );
    };
    if profile.bw_khz > region.bw_khz {
        let allowed: Vec<&str> = util::PROFILES
            .iter()
            .filter(|candidate| candidate.bw_khz <= region.bw_khz)
            .map(|candidate| candidate.name)
            .collect();
        bail!(
            "profile {} needs {} kHz but {} allows at most {} kHz; allowed profiles: {}",
            profile.name,
            profile.bw_khz,
            region.name,
            region.bw_khz,
            allowed.join(", ")
        );
    }
    if let Some(duty) = duty_override {
        if duty > 100 {
            bail!("--duty-override must be 0..=100");
        }
        if duty > region.duty_cycle_pct.unwrap_or(100) {
            println!("warning       {OVERRIDE_WARNING}");
        }
    }
    let chunk_bytes = 180usize;
    let chunks = bytes.div_ceil(chunk_bytes).max(1);
    let frames = chunks + 4; // manifest + ~3 ACKs for a direct attachment
    let per_frame_ms = util::lora_airtime_ms(profile, 240);
    let total_ms = frames as u64 * per_frame_ms as u64;
    let legal_duty = region.duty_cycle_pct;
    let duty_pct = duty_override.or(legal_duty).unwrap_or(100);
    let legal_text = match legal_duty {
        Some(duty) => format!("{duty}%"),
        None => "fair use (no numeric duty cycle)".to_string(),
    };
    // Wall-clock time needed to stay inside the effective duty cycle.
    let legal_wait_s = if duty_pct == 0 {
        0.0
    } else {
        total_ms as f64 / 1000.0 * (100.0 / duty_pct as f64)
    };
    println!(
        "profile       {} (SF{} / {} kHz / CR4/{})",
        profile.name, profile.sf, profile.bw_khz, profile.coding_rate
    );
    println!(
        "region        {} ({} MHz, max {} dBm EIRP, legal duty {})",
        region.name,
        region.freq_khz as f64 / 1000.0,
        region.max_power_dbm,
        legal_text
    );
    println!(
        "max bw        {} kHz (profile uses {} kHz)",
        region.bw_khz, profile.bw_khz
    );
    if let Some(override_pct) = duty_override {
        println!(
            "effective     duty override {}% (legal {}) — REGULATORY OVERRIDE, verify local law",
            override_pct, legal_text
        );
        let _ = legal_duty;
    } else {
        println!("effective     legal duty {legal_text}");
    }
    println!(
        "payload       {} ({} chunk(s) of {} B)",
        util::format_bytes(bytes),
        chunks,
        chunk_bytes
    );
    println!(
        "frames        {} ({} chunks + manifest + ACKs)",
        frames, chunks
    );
    println!("per frame     {} ms at full 240-byte frame", per_frame_ms);
    println!(
        "total airtime {} ({} ms)",
        util::format_duration_ms(total_ms),
        total_ms
    );
    if legal_duty.is_some() || duty_override.is_some() {
        println!(
            "wall clock    ~{} at the effective {}% duty cycle",
            util::format_duration_ms((legal_wait_s * 1000.0) as u64),
            duty_pct
        );
    }
    Ok(0)
}

// ---------------------------------------------------------------------------------------------
// Standalone simulator mode
// ---------------------------------------------------------------------------------------------

fn two_node_sim(seed: u64) -> MeshSim {
    let mut sim = MeshSim::new(
        2,
        SimConfig {
            seed,
            latency_ms: 20,
            loss_pct: 0,
            ..Default::default()
        },
    );
    sim.set_full_topology();
    sim
}

fn sim_send_text(cli: &Cli, text: &str) -> Result<u8> {
    let mut sim = two_node_sim(1);
    sim.announce_all();
    sim.run_until(200);
    let msg_id = sim.send_text(0, 1, text).context("simulated send")?;
    let delivered = sim.run_until_cond(10_000, |sim| {
        sim.deliveries().iter().any(|d| d.msg_id == msg_id)
    });
    if delivered {
        sim.run_until_cond(sim.now_ms + 5_000, |sim| {
            sim.acks()
                .iter()
                .any(|a| a.msg_id == msg_id && a.kind == "delivered")
        });
    }
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "msg_id": msg_id,
                "delivered": delivered,
                "delivery": sim.delivered_text(msg_id),
                "acks": sim.acks(),
                "airtime_total_ms": sim.total_airtime_ms(),
            }))?
        );
    } else {
        println!("sent msg {msg_id} to node-1 over the simulated mesh");
        match sim.delivered_text(msg_id) {
            Some(delivery) => println!(
                "delivered in {}ms ({} hops, {} frame airtime)",
                delivery.delivered_at_ms - delivery.sent_at_ms,
                delivery
                    .hops
                    .map(|h| h.to_string())
                    .unwrap_or_else(|| "?".into()),
                util::format_duration_ms(sim.total_airtime_ms())
            ),
            None => println!("not delivered"),
        }
        let acked = sim
            .acks()
            .iter()
            .any(|a| a.msg_id == msg_id && a.kind == "delivered");
        println!("delivery ack: {}", if acked { "yes" } else { "no" });
    }
    Ok(if delivered { 0 } else { 1 })
}

fn sim_send_attachment(cli: &Cli, text: Option<&str>, mime: &str, data: &[u8]) -> Result<u8> {
    let mut sim = two_node_sim(2);
    sim.announce_all();
    sim.run_until(200);
    if let Some(text) = text {
        sim.send_text(0, 1, text)?;
    }
    let (_msg_id, res_id) = sim
        .send_resource(0, 1, mime, data)
        .context("simulated resource send")?;
    let delivered = sim.run_until_cond(120_000, |sim| {
        sim.resource_deliveries().iter().any(|r| r.res_id == res_id)
    });
    let delivery = sim
        .resource_deliveries()
        .iter()
        .find(|r| r.res_id == res_id);
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "res_id": res_id,
                "delivered": delivered,
                "bytes": delivery.map(|d| d.bytes),
                "sha_ok": delivery.map(|d| d.sha_ok),
                "airtime_total_ms": sim.total_airtime_ms(),
            }))?
        );
    } else {
        println!(
            "sent {} attachment over the simulated mesh",
            util::format_bytes(data.len())
        );
        if let Some(delivery) = delivery {
            println!(
                "delivered {} bytes in {}ms (sha ok: {}), {} airtime",
                delivery.bytes,
                delivery.at_ms,
                delivery.sha_ok,
                util::format_duration_ms(sim.total_airtime_ms())
            );
        } else {
            println!("transfer did not complete");
        }
    }
    Ok(if delivered { 0 } else { 1 })
}

async fn sim_listen(cli: &Cli, count: u32) -> Result<u8> {
    let mut sim = two_node_sim(3);
    sim.announce_all();
    sim.run_until(500);
    println!(
        "listening on the simulated mesh ({} messages, Ctrl-C to stop)",
        count
    );
    for i in 0..count {
        let msg_id = sim
            .send_text(1, 0, &format!("simulated peer message #{i}"))
            .context("send")?;
        sim.run_until_cond(10_000, |sim| {
            sim.deliveries().iter().any(|d| d.msg_id == msg_id)
        });
        if let Some(delivery) = sim.delivered_text(msg_id) {
            let stamp = clock(delivery.sent_at_ms);
            println!(
                "{stamp} node-1 -> you   {:?}   (msg {msg_id})",
                delivery.text.as_deref().unwrap_or("")
            );
        }
        if cli.json {
            println!("{}", serde_json::to_string(&json!({"msg_id": msg_id}))?);
        }
        tokio::time::sleep(Duration::from_millis(400)).await;
    }
    let acked = sim.acks().len();
    println!(
        "done: {} message(s), {} ack(s), {} airtime",
        count,
        acked,
        util::format_duration_ms(sim.total_airtime_ms())
    );
    Ok(0)
}

fn print_node_table(sim: &MeshSim, index: usize) {
    let mut nodes = sim.known_nodes(index);
    nodes.sort_by(|a, b| a.name.cmp(&b.name));
    println!(
        "{:<18} {:<14} {:<10} {:>4}  last seen",
        "node id", "name", "class", "hops"
    );
    for node in &nodes {
        println!(
            "{:<18} {:<14} {:<10} {:>4}  {}ms ago",
            node.node_id.to_hex(),
            node.name,
            node.class.as_str(),
            node.hops,
            sim.now_ms.saturating_sub(node.last_seen_ms)
        );
    }
    if nodes.is_empty() {
        println!("(no nodes yet)");
    }
}

// ---------------------------------------------------------------------------------------------
// WebSocket client
// ---------------------------------------------------------------------------------------------

struct WsClient {
    stream: tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<TcpStream>>,
    next_id: u64,
}

impl WsClient {
    async fn connect(cli: &Cli) -> Result<Self> {
        let base = cli
            .ws
            .clone()
            .unwrap_or_else(|| "ws://127.0.0.1:8787/api/ws".to_string());
        let token = resolve_token(cli)?;
        let url = if base.contains("token=") {
            base
        } else {
            format!(
                "{base}{}token={token}",
                if base.contains('?') { '&' } else { '?' }
            )
        };
        let (stream, _response) = connect_async(&url).await.with_context(|| {
            format!(
                "connecting to bridge at {} (is openmesh-bridge running?)",
                redact_url_credentials(&url)
            )
        })?;
        Ok(Self { stream, next_id: 1 })
    }

    async fn send_command(&mut self, typ: &str, data: Value, id: &str) -> Result<()> {
        let envelope = json!({ "v": 1, "type": typ, "id": id, "data": data }).to_string();
        self.stream
            .send(Message::Text(envelope))
            .await
            .context("sending command to bridge")
    }

    /// Read the next JSON frame, or `None` on timeout/close/error.
    async fn next_value(&mut self, timeout: Duration) -> Option<Value> {
        let frame = tokio::time::timeout(timeout, self.stream.next())
            .await
            .ok()??
            .ok()?;
        let text = frame.to_text().ok()?;
        serde_json::from_str(text).ok()
    }

    /// Read frames until a matching `type` arrives (or the timeout expires).
    async fn wait_for(
        &mut self,
        types: &[&str],
        id: &str,
        timeout_ms: u64,
    ) -> Result<(String, Value)> {
        let deadline = tokio::time::Instant::now() + Duration::from_millis(timeout_ms);
        loop {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                bail!("timed out waiting for {}", types.join("/"));
            }
            let frame = tokio::time::timeout(remaining, self.stream.next())
                .await
                .map_err(|_| anyhow::anyhow!("timed out waiting for {}", types.join("/")))?;
            let Some(Ok(message)) = frame else {
                bail!("bridge closed the connection");
            };
            let Ok(text) = message.to_text() else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<Value>(text) else {
                continue;
            };
            let typ = value
                .get("type")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let matches_type = types.contains(&typ.as_str());
            let matches_id = value.get("id").and_then(|v| v.as_str()) == Some(id);
            if matches_type && (matches_id || types.contains(&"hello") || value.get("id").is_none())
            {
                if typ == "error" {
                    let code = value
                        .pointer("/data/code")
                        .and_then(|v| v.as_str())
                        .unwrap_or("error");
                    let message = value
                        .pointer("/data/message")
                        .and_then(|v| v.as_str())
                        .unwrap_or("");
                    bail!("bridge error {code}: {message}");
                }
                return Ok((typ, value.get("data").cloned().unwrap_or(Value::Null)));
            }
        }
    }
}

fn resolve_token(cli: &Cli) -> Result<String> {
    if let Some(token) = &cli.token {
        return Ok(token.clone());
    }
    if let Ok(token) = std::env::var("OPENMESH_TOKEN") {
        if !token.trim().is_empty() {
            return Ok(token.trim().to_string());
        }
    }
    let path = cli.token_file.clone().unwrap_or_else(default_token_path);
    let token = std::fs::read_to_string(&path).with_context(|| {
        format!(
            "reading bridge token {} (use --token or --token-file)",
            path.display()
        )
    })?;
    Ok(token.trim().to_string())
}

fn default_token_path() -> std::path::PathBuf {
    if let Some(dir) = std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()) {
        std::path::PathBuf::from(dir)
            .join("openmesh")
            .join("bridge-token")
    } else if let Some(home) = std::env::var_os("HOME").filter(|v| !v.is_empty()) {
        std::path::PathBuf::from(home)
            .join(".config")
            .join("openmesh")
            .join("bridge-token")
    } else {
        std::path::PathBuf::from(".config")
            .join("openmesh")
            .join("bridge-token")
    }
}

/// Display-safe URL: keep scheme/host/path, drop query and fragment.
///
/// Connection strings and WebSocket URLs carry bearer tokens in their query (`?token=...`), so
/// this is the only form that may appear in errors and logs.
fn redact_url_credentials(url: &str) -> String {
    let without_fragment = url.split('#').next().unwrap_or(url);
    without_fragment
        .split('?')
        .next()
        .unwrap_or(without_fragment)
        .to_string()
}

/// Parse `ws://host:port/api/ws` into `host:port` for the REST helper.
fn ws_authority(ws: &str) -> Result<String> {
    if ws.starts_with("wss://") || ws.starts_with("https://") {
        // The raw HTTP helpers have no TLS; refuse rather than write a token in plaintext.
        bail!(
            "attachment upload does not support TLS ({ws}); use a loopback ws:// bridge, \
             or reach a remote bridge through an SSH tunnel/VPN"
        );
    }
    let rest = ws
        .strip_prefix("ws://")
        .or_else(|| ws.strip_prefix("http://"))
        .unwrap_or(ws);
    let authority = rest
        .split('/')
        .next()
        .unwrap_or(rest)
        .split('?')
        .next()
        .unwrap_or(rest);
    if authority.is_empty() {
        bail!("invalid bridge URL '{ws}'");
    }
    Ok(if authority.contains(':') {
        authority.to_string()
    } else {
        format!("{authority}:80")
    })
}

fn ws_base(cli: &Cli) -> Result<String> {
    let ws = cli
        .ws
        .clone()
        .unwrap_or_else(|| "ws://127.0.0.1:8787/api/ws".to_string());
    Ok(ws)
}

async fn http_post_attachment(cli: &Cli, mime: &str, filename: &str, data: &[u8]) -> Result<Value> {
    let authority = ws_authority(&ws_base(cli)?)?;
    let token = resolve_token(cli)?;
    let mut stream = TcpStream::connect(&authority)
        .await
        .with_context(|| format!("connecting to {authority}"))?;
    let mut request = format!(
        "POST /api/attachments HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Bearer {token}\r\n\
         Content-Type: {mime}\r\nX-OpenMesh-Filename: {filename}\r\nContent-Length: {}\r\n\
         Connection: close\r\n\r\n",
        data.len()
    )
    .into_bytes();
    request.extend_from_slice(data);
    stream.write_all(&request).await?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let text = String::from_utf8_lossy(&response);
    let body = text
        .split_once("\r\n\r\n")
        .map(|(_, body)| body)
        .unwrap_or("");
    let value: Value =
        serde_json::from_str(body).with_context(|| format!("bad attachment response: {body}"))?;
    if let Some(error) = value.get("error") {
        bail!("attachment upload failed: {error}");
    }
    Ok(value)
}

/// Terminal outcome of a send after one bridge event.
#[derive(Debug, PartialEq, Eq)]
enum SendCompletion {
    /// The message/attachment is fully accepted (payload included).
    Complete,
    /// The user cancelled the message before it completed.
    Cancelled,
    /// Progress/ack event that must not end the wait.
    Interim,
}

/// Classify one event while waiting for send confirmation.
///
/// Text messages complete on a delivery/read ack (or a delivered `message_update`). Attachments
/// only complete on `resource_complete` or a `message_update` that is delivered *and* reports
/// `attachment.progress == 1.0`: the per-window acks and the announcement's delivery ack arrive
/// while chunks are still in flight.
fn classify_send_event(
    typ: &str,
    data: &Value,
    msg_id: u64,
    is_attachment: bool,
) -> SendCompletion {
    if data.get("msg_id").and_then(|v| v.as_u64()) != Some(msg_id) {
        return SendCompletion::Interim;
    }
    match typ {
        "message_update" if data.get("cancelled").and_then(|v| v.as_bool()) == Some(true) => {
            SendCompletion::Cancelled
        }
        "ack" => {
            let kind = data.get("kind").and_then(|v| v.as_str()).unwrap_or("");
            let terminal = if is_attachment {
                kind == "resource_complete"
            } else {
                matches!(kind, "delivered" | "read")
            };
            if terminal {
                SendCompletion::Complete
            } else {
                SendCompletion::Interim
            }
        }
        "message_update" => {
            let delivered = data.get("delivered").and_then(|v| v.as_bool()) == Some(true);
            if is_attachment {
                let progress = data
                    .get("attachment")
                    .and_then(|attachment| attachment.get("progress"))
                    .and_then(|progress| progress.as_f64());
                if delivered && progress.is_some_and(|progress| progress >= 1.0) {
                    SendCompletion::Complete
                } else {
                    SendCompletion::Interim
                }
            } else if delivered {
                SendCompletion::Complete
            } else {
                SendCompletion::Interim
            }
        }
        _ => SendCompletion::Interim,
    }
}

async fn ws_send(
    cli: &Cli,
    to: &str,
    text: Option<&str>,
    attachment: Option<(String, Vec<u8>)>,
    no_wait: bool,
    timeout_s: u64,
) -> Result<u8> {
    let mut ws = WsClient::connect(cli).await?;
    let is_attachment = attachment.is_some();
    let mut attachment_id = None;
    if let Some((mime, data)) = attachment {
        let filename = "attachment.bin";
        let meta = http_post_attachment(cli, &mime, filename, &data).await?;
        let id = meta
            .get("id")
            .and_then(|v| v.as_str())
            .ok_or_else(|| anyhow::anyhow!("attachment upload returned no id"))?
            .to_string();
        if !cli.json {
            println!(
                "uploaded {} attachment {} ({})",
                util::format_bytes(data.len()),
                id,
                meta.get("sha256").and_then(|v| v.as_str()).unwrap_or("")
            );
        }
        attachment_id = Some(id);
    }
    let id = format!("cli-{}", ws.next_id);
    ws.next_id += 1;
    ws.send_command(
        "send_message",
        json!({ "to": to, "text": text, "attachment_id": attachment_id }),
        &id,
    )
    .await?;
    let (_typ, result) = ws.wait_for(&["send_result"], &id, 10_000).await?;
    let msg_id = result.get("msg_id").and_then(|v| v.as_u64()).unwrap_or(0);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&result)?);
    } else {
        println!(
            "queued msg {msg_id} to {to} (est. airtime {}ms)",
            result
                .get("est_airtime_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0)
        );
    }
    if no_wait {
        return Ok(0);
    }
    if !cli.json {
        println!("waiting for delivery confirmation (timeout {timeout_s}s)...");
    }
    let deadline = tokio::time::Instant::now() + Duration::from_secs(timeout_s);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            if !cli.json {
                println!("no delivery confirmation yet (message is queued/retrying)");
            }
            return Ok(0);
        }
        let Some(value) = ws.next_value(remaining).await else {
            if !cli.json {
                println!("bridge connection closed while waiting for delivery confirmation");
            }
            return Ok(0);
        };
        let typ = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
        let data = value.get("data").cloned().unwrap_or(Value::Null);
        match classify_send_event(typ, &data, msg_id, is_attachment) {
            SendCompletion::Cancelled => {
                bail!("message {msg_id} was cancelled before it completed");
            }
            SendCompletion::Complete => {
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&data)?);
                } else if is_attachment {
                    println!("delivered msg {msg_id} (attachment fully acknowledged)");
                } else {
                    println!(
                        "delivered msg {msg_id} ({})",
                        data.get("kind")
                            .or_else(|| data.get("type"))
                            .and_then(|value| value.as_str())
                            .unwrap_or("ack")
                    );
                }
                return Ok(0);
            }
            SendCompletion::Interim => {}
        }
    }
}

async fn ws_stats(cli: &Cli) -> Result<()> {
    let mut ws = WsClient::connect(cli).await?;
    ws.send_command("get_stats", json!({}), "s1").await?;
    let (_typ, data) = ws.wait_for(&["stats"], "s1", 5_000).await?;
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&data)?);
    } else {
        println!(
            "frames tx {:<6} rx {:<6} forwarded {:<6} dropped {:<4} known nodes {}",
            data.get("tx_frames").and_then(|v| v.as_u64()).unwrap_or(0),
            data.get("rx_frames").and_then(|v| v.as_u64()).unwrap_or(0),
            data.get("forwarded").and_then(|v| v.as_u64()).unwrap_or(0),
            data.get("dropped").and_then(|v| v.as_u64()).unwrap_or(0),
            data.get("known_nodes")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
        );
        println!(
            "duty cycle {:.2}%   stored envelopes {}   channels {}",
            data.get("duty_cycle_pct")
                .and_then(|v| v.as_f64())
                .unwrap_or(0.0),
            data.get("stored_envelopes")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            data.get("channels").and_then(|v| v.as_u64()).unwrap_or(0),
        );
        if let Some(links) = data.get("links").and_then(|v| v.as_array()) {
            for link in links {
                println!(
                    "  link {} {}: tx {} rx {} rssi {:?} snr {:?}",
                    link.get("link").and_then(|v| v.as_u64()).unwrap_or(0),
                    link.get("kind").and_then(|v| v.as_str()).unwrap_or(""),
                    link.get("tx_frames").and_then(|v| v.as_u64()).unwrap_or(0),
                    link.get("rx_frames").and_then(|v| v.as_u64()).unwrap_or(0),
                    link.get("rssi"),
                    link.get("snr"),
                );
            }
        }
    }
    Ok(())
}

async fn ws_command(
    cli: &Cli,
    typ: &str,
    data: Value,
    done: impl Fn(&str, &Value) -> bool,
) -> Result<u8> {
    let mut ws = WsClient::connect(cli).await?;
    let id = "cli-announce";
    ws.send_command(typ, data, id).await?;
    println!("sent {typ} to the bridge");
    // Wait for any confirmation-ish frame or a short idle period; announces have no response.
    let deadline = tokio::time::Instant::now() + Duration::from_millis(500);
    loop {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        if remaining.is_zero() {
            break;
        }
        match tokio::time::timeout(remaining, ws.stream.next()).await {
            Ok(Some(Ok(message))) => {
                if let Ok(text) = message.to_text() {
                    if let Ok(value) = serde_json::from_str::<Value>(text) {
                        let event_type = value.get("type").and_then(|v| v.as_str()).unwrap_or("");
                        if done(event_type, &value) {
                            break;
                        }
                    }
                }
            }
            _ => break,
        }
    }
    Ok(0)
}

async fn ws_listen(cli: &Cli, types: Option<&str>) -> Result<u8> {
    let filter: Vec<String> = match types {
        Some(types) => types
            .split(',')
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
        None => vec![
            "message".into(),
            "group_message".into(),
            "ack".into(),
            "node".into(),
            "position".into(),
            "telemetry".into(),
            "store_offer".into(),
            "resource_progress".into(),
        ],
    };
    let mut ws = WsClient::connect(cli).await?;
    println!("connected; streaming events (Ctrl-C to stop)");
    loop {
        let frame = tokio::time::timeout(Duration::from_secs(3600), ws.stream.next()).await;
        let Ok(Some(Ok(message))) = frame else {
            break;
        };
        let Ok(text) = message.to_text() else {
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(text) else {
            continue;
        };
        let typ = value
            .get("type")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        let data = value.get("data").cloned().unwrap_or(Value::Null);
        if cli.sim {
            let _ = &data;
        }
        if !filter.iter().any(|f| f == &typ) {
            continue;
        }
        if cli.json {
            println!("{}", serde_json::to_string(&value)?);
            continue;
        }
        match typ.as_str() {
            "message" => {
                let text = data.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let outgoing = data
                    .get("outgoing")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                let peer = short(data.get("peer").and_then(|v| v.as_str()).unwrap_or(""));
                let stamp = clock(data.get("sent_at_ms").and_then(|v| v.as_u64()).unwrap_or(0));
                if outgoing {
                    println!("{stamp} you -> {peer}: {text}");
                } else {
                    println!("{stamp} {peer} -> you: {text}");
                }
            }
            "group_message" => {
                let text = data.get("text").and_then(|v| v.as_str()).unwrap_or("");
                let channel = data
                    .get("channel_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("channel");
                let from = data
                    .get("from_name")
                    .and_then(|v| v.as_str())
                    .unwrap_or("?");
                let stamp = clock(data.get("sent_at_ms").and_then(|v| v.as_u64()).unwrap_or(0));
                println!("{stamp} #{channel} {from}: {text}");
            }
            "ack" => println!(
                "ack {} for msg {} from {}",
                data.get("kind").and_then(|v| v.as_str()).unwrap_or(""),
                data.get("msg_id").and_then(|v| v.as_u64()).unwrap_or(0),
                short(data.get("peer").and_then(|v| v.as_str()).unwrap_or(""))
            ),
            "node" => println!(
                "+ node {} '{}' ({}) hops={}",
                short(data.get("node_id").and_then(|v| v.as_str()).unwrap_or("")),
                data.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                data.get("class").and_then(|v| v.as_str()).unwrap_or(""),
                data.get("hops").and_then(|v| v.as_u64()).unwrap_or(0)
            ),
            "position" => println!(
                "position from {}: lat {:.5} lon {:.5}",
                short(data.get("node_id").and_then(|v| v.as_str()).unwrap_or("")),
                data.pointer("/position/lat")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0),
                data.pointer("/position/lon")
                    .and_then(|v| v.as_f64())
                    .unwrap_or(0.0)
            ),
            "store_offer" => println!(
                "store offer: relay {} holds {} envelope(s) for you",
                short(data.get("relay").and_then(|v| v.as_str()).unwrap_or("")),
                data.get("count").and_then(|v| v.as_u64()).unwrap_or(0)
            ),
            "resource_progress" => println!(
                "resource {} {}/{} chunks ({})",
                data.get("res_id").and_then(|v| v.as_u64()).unwrap_or(0),
                data.get("received").and_then(|v| v.as_u64()).unwrap_or(0),
                data.get("total").and_then(|v| v.as_u64()).unwrap_or(0),
                data.get("direction").and_then(|v| v.as_str()).unwrap_or("")
            ),
            other => println!("{other}: {data}"),
        }
    }
    Ok(0)
}

fn print_nodes(data: &mut Value) {
    let nodes = data
        .get_mut("nodes")
        .and_then(|v| v.as_array_mut())
        .cloned()
        .unwrap_or_default();
    if nodes.is_empty() {
        println!("(no nodes yet — wait for announces)");
        return;
    }
    println!(
        "{:<18} {:<16} {:<10} {:>4}  last seen",
        "node id", "name", "class", "hops"
    );
    for node in &nodes {
        println!(
            "{:<18} {:<16} {:<10} {:>4}  {}ms ago",
            node.get("node_id").and_then(|v| v.as_str()).unwrap_or(""),
            node.get("name").and_then(|v| v.as_str()).unwrap_or(""),
            node.get("class").and_then(|v| v.as_str()).unwrap_or(""),
            node.get("hops").and_then(|v| v.as_u64()).unwrap_or(0),
            now_ms().saturating_sub(
                node.get("last_seen_ms")
                    .and_then(|v| v.as_u64())
                    .unwrap_or(0)
            )
        );
    }
}

fn now_ms() -> u64 {
    util::now_ms()
}

fn short(id: &str) -> String {
    if id.len() > 12 {
        format!("{}…", &id[..12])
    } else {
        id.to_string()
    }
}

/// Format a Unix-millisecond timestamp as `HH:MM:SS` in UTC without pulling in a date library.
fn clock(ms: u64) -> String {
    let secs = ms / 1000 % 86_400;
    format!(
        "{:02}:{:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

fn mime_for_path(path: &std::path::Path) -> String {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "opus" | "ogg" => "audio/ogg",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "txt" => "text/plain",
        "json" => "application/json",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
    .to_string()
}

// ---------------------------------------------------------------------------------------------
// Agent helpers + help center (AI-NATIVE.md §3.2, ux-help-system.md §5)
// ---------------------------------------------------------------------------------------------

/// Locate the `openmesh-bridge` binary for MCP client configs.
fn bridge_binary_path() -> String {
    if let Ok(exe) = std::env::current_exe() {
        if let Some(parent) = exe.parent() {
            for name in ["openmesh-bridge", "openmesh-bridge.exe"] {
                let candidate = parent.join(name);
                if candidate.is_file() {
                    return candidate.display().to_string();
                }
            }
        }
    }
    if let Some(path) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path) {
            for name in ["openmesh-bridge", "openmesh-bridge.exe"] {
                let candidate = dir.join(name);
                if candidate.is_file() {
                    return candidate.display().to_string();
                }
            }
        }
    }
    "openmesh-bridge".to_string()
}

fn mcp_client_config(api: &str, token_file: &str) -> Value {
    json!({
        "mcpServers": {
            "openmesh": {
                "command": bridge_binary_path(),
                "args": ["mcp"],
                "env": {
                    "OPENMESH_API": api,
                    "OPENMESH_TOKEN_FILE": token_file,
                    "OPENMESH_MCP_READ_ONLY": "0",
                },
            }
        }
    })
}

/// Remote MCP-over-HTTP client config (`remote-operations.md` §1). The token is a placeholder:
/// clients send `Authorization: Bearer <bridge token>`; never print the token itself.
fn mcp_http_client_config(url: &str) -> Value {
    json!({
        "mcpServers": {
            "openmesh": {
                "type": "http",
                "url": url,
                "headers": {
                    "Authorization": "Bearer ${OPENMESH_TOKEN}",
                },
            }
        }
    })
}

fn tier_is_advanced(tier: &str) -> Result<bool> {
    match tier.trim().to_ascii_lowercase().as_str() {
        "beginner" => Ok(false),
        "advanced" => Ok(true),
        other => bail!("unknown tier '{other}': use beginner or advanced"),
    }
}

fn help_topic_list(help: &Value) -> Vec<String> {
    help.get("topics")
        .and_then(|v| v.as_array())
        .map(|topics| {
            topics
                .iter()
                .filter_map(|topic| {
                    topic
                        .get("slug")
                        .and_then(|v| v.as_str())
                        .map(str::to_string)
                })
                .collect()
        })
        .unwrap_or_default()
}

fn build_agent_prompt(
    tier: &str,
    api: &str,
    config: &Value,
    status: &Value,
    setup: &Value,
    help: &Value,
    mcp_config: &Value,
) -> Value {
    let advanced = tier_is_advanced(tier).unwrap_or(false);
    let node_name = setup
        .get("node_name")
        .and_then(|v| v.as_str())
        .filter(|name| !name.is_empty())
        .or_else(|| config.pointer("/node/name").and_then(|v| v.as_str()))
        .unwrap_or("openmesh");
    let node_id = setup
        .get("node_id")
        .and_then(|v| v.as_str())
        .or_else(|| status.pointer("/node_id").and_then(|v| v.as_str()))
        .unwrap_or("unknown");
    let region = config
        .pointer("/radio/region")
        .and_then(|v| v.as_str())
        .unwrap_or("EU868");
    let profile = config
        .pointer("/radio/profile")
        .and_then(|v| v.as_str())
        .unwrap_or("MEDIUM_FAST");
    let help_topics = help_topic_list(help);
    let safety = vec![
        "Always ask the human before destructive changes: rotating the backbone token, kicking peers, changing radio region/profile, disabling auth.".to_string(),
        "Never paste API tokens, backbone tokens, PSKs or identity seeds into chat logs. Rotate outputs are shown once; write them to a file and tell the human where.".to_string(),
        "Prefer read-only tools for diagnosis; write tools are explicit and every mutation is attributed in the activity log (GET /api/activity).".to_string(),
        "If you need a capability that is not in the tool list, tell the human instead of guessing.".to_string(),
    ];
    let mut text = String::new();
    text.push_str(&format!(
        "You are an OpenMesh operations assistant connected to the bridge at {api} (node \"{node_name}\", id {node_id}).\n"
    ));
    if advanced {
        text.push_str(&format!(
            "This is the ADVANCED tier: answer with exact values and protocol terms. Radio: region {region}, profile {profile}. \n"
        ));
    } else {
        text.push_str(
            "This is the BEGINNER tier: explain any jargon in plain language, keep answers short, and never blame the user. Offer a next step and a help topic for every question.\n",
        );
    }
    text.push_str("\nLive state (from the bridge API):\n");
    text.push_str(&format!(
        "- Uptime: {}s; radio connected: {}; airtime: {:.1}%.\n",
        status.get("uptime_s").and_then(|v| v.as_u64()).unwrap_or(0),
        status
            .pointer("/radio/connected")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        status
            .pointer("/radio/airtime_used_pct")
            .and_then(|v| v.as_f64())
            .unwrap_or(0.0),
    ));
    text.push_str(&format!(
        "- Setup complete: {}; channels: {}; known nodes: {}.\n",
        setup
            .get("setup_completed")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        setup
            .pointer("/counts/channels")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
        setup
            .pointer("/counts/nodes")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
    ));
    if setup.get("first_run").and_then(|v| v.as_bool()) == Some(true) {
        text.push_str("- The node is not set up yet: ask for role/country/name, then call `openmesh_setup_quick`.\n");
    }
    text.push_str("\nMCP client config (paste into your MCP client):\n");
    text.push_str(&serde_json::to_string_pretty(mcp_config).unwrap_or_default());
    text.push_str("\n\nKey tools:\n");
    text.push_str("- Read: openmesh_health, openmesh_status, openmesh_nodes, openmesh_messages, openmesh_channels, openmesh_contacts, openmesh_backbone_status, openmesh_setup_state, openmesh_activity, openmesh_help.\n");
    text.push_str("- Write: openmesh_send_message, openmesh_send_channel_message, openmesh_announce, openmesh_set_config, openmesh_setup_quick, openmesh_create_channel, openmesh_join_channel, openmesh_add_contact, openmesh_backbone_config.\n");
    text.push_str("- Destructive (require confirm:true): openmesh_rotate_backbone_token, openmesh_kick_backbone_peer.\n");
    text.push_str("\nSafety rules:\n");
    for (index, rule) in safety.iter().enumerate() {
        text.push_str(&format!("{}. {rule}\n", index + 1));
    }
    text.push_str(&format!(
        "\nHelp topics (call openmesh_help with one slug): {}.\n",
        help_topics.join(", ")
    ));
    if advanced {
        text.push_str("\nAdvanced notes: OBB/1 control channel for backbone, HMAC-SHA256 token auth, per-peer frame/byte counters, 30 mutating MCP calls/minute, 10s API timeout. Read docs/architecture/AI-NATIVE.md for the full tool contract.\n");
    } else {
        text.push_str("\nIf something looks wrong, say what happened and what to try next, then offer the `troubleshooting` help topic.\n");
    }
    json!({
        "tier": if advanced { "advanced" } else { "beginner" },
        "api": api,
        "node": { "name": node_name, "node_id": node_id, "region": region, "profile": profile },
        "prompt": text,
        "mcp_config": mcp_config,
        "tools": {
            "read": ["openmesh_health","openmesh_status","openmesh_nodes","openmesh_node","openmesh_messages","openmesh_channels","openmesh_contacts","openmesh_backbone_status","openmesh_backbone_peers","openmesh_backbone_setup","openmesh_setup_state","openmesh_activity","openmesh_help"],
            "write": ["openmesh_send_message","openmesh_send_channel_message","openmesh_share_position","openmesh_announce","openmesh_mark_read","openmesh_retry_message","openmesh_set_config","openmesh_setup_quick","openmesh_create_channel","openmesh_join_channel","openmesh_add_contact","openmesh_backbone_config"],
            "destructive": ["openmesh_rotate_backbone_token","openmesh_kick_backbone_peer"],
        },
        "safety_rules": safety,
        "help_topics": help_topics,
    })
}

async fn agent_command(cli: &Cli, command: &AgentCommand) -> Result<u8> {
    let base = api_base(cli);
    match command {
        AgentCommand::Prompt { tier } => {
            let token = resolve_token(cli)?;
            tier_is_advanced(tier)?;
            let config = http_json("GET", &base, "/api/config", &token, None).await?;
            let status = http_json("GET", &base, "/api/status", &token, None).await?;
            let setup = http_json("GET", &base, "/api/setup/state", &token, None).await?;
            let help = http_json("GET", &base, "/api/help", &token, None).await?;
            let token_file = cli
                .token_file
                .clone()
                .unwrap_or_else(default_token_path)
                .display()
                .to_string();
            let mcp_config = mcp_client_config(&base, &token_file);
            let value =
                build_agent_prompt(tier, &base, &config, &status, &setup, &help, &mcp_config);
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!("{}", value["prompt"].as_str().unwrap_or(""));
            }
        }
        AgentCommand::Config {
            client,
            transport,
            url,
        } => {
            let client = client.trim().to_ascii_lowercase();
            if !matches!(client.as_str(), "claude" | "cursor" | "dsh" | "generic") {
                bail!("unknown client '{client}': use claude, cursor, dsh or generic");
            }
            let token_file = cli
                .token_file
                .clone()
                .unwrap_or_else(default_token_path)
                .display()
                .to_string();
            match transport.trim().to_ascii_lowercase().as_str() {
                "stdio" => {
                    let config = mcp_client_config(&base, &token_file);
                    // stdout stays valid JSON so it can be redirected straight into a client config.
                    println!("{}", serde_json::to_string_pretty(&config)?);
                    eprintln!(
                        "openmesh-cli: paste this into the {client} MCP configuration (mcpServers). \
                         It runs `{} mcp` with OPENMESH_API={base} and reads the token from {token_file}.",
                        bridge_binary_path()
                    );
                }
                "http" => {
                    let url = url
                        .clone()
                        .unwrap_or_else(|| format!("{}/mcp", base.trim_end_matches('/')));
                    if !url.starts_with("http://") && !url.starts_with("https://") {
                        bail!("--url must start with http:// or https:// (got '{url}')");
                    }
                    let config = mcp_http_client_config(&url);
                    println!("{}", serde_json::to_string_pretty(&config)?);
                    eprintln!(
                        "openmesh-cli: paste this into the {client} MCP configuration (mcpServers). \
                         Remote MCP must be enabled in <data-dir>/mcp-http.json (enabled:true) and is \
                         read-only unless allow_write:true. Replace the Authorization placeholder with \
                         'Bearer <token>' using the bridge token from {token_file} (never commit it)."
                    );
                }
                other => bail!("unknown --transport '{other}': use stdio or http"),
            }
        }
        AgentCommand::Activity { limit } => {
            let token = resolve_token(cli)?;
            let limit = (*limit).clamp(1, 256);
            let value = http_json(
                "GET",
                &base,
                &format!("/api/activity?limit={limit}"),
                &token,
                None,
            )
            .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                let entries = value
                    .get("entries")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                if entries.is_empty() {
                    println!("(no recorded actions yet)");
                } else {
                    for entry in entries {
                        println!(
                            "[{}] {:<24} {:<7} {:<28} {}",
                            entry.get("at_ms").and_then(|v| v.as_u64()).unwrap_or(0),
                            entry.get("source").and_then(|v| v.as_str()).unwrap_or("?"),
                            entry.get("method").and_then(|v| v.as_str()).unwrap_or(""),
                            entry.get("path").and_then(|v| v.as_str()).unwrap_or(""),
                            if entry.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
                                entry
                                    .get("summary")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_string()
                            } else {
                                format!(
                                    "FAILED: {}",
                                    entry
                                        .get("error")
                                        .and_then(|v| v.as_str())
                                        .unwrap_or("error")
                                )
                            },
                        );
                    }
                }
            }
        }
    }
    Ok(0)
}

async fn help_command(cli: &Cli, topic: Option<&str>) -> Result<u8> {
    let base = api_base(cli);
    let token = resolve_token(cli)?;
    match topic {
        Some(topic) => {
            let value = http_json("GET", &base, &format!("/api/help/{topic}"), &token, None)
                .await
                .with_context(|| format!("unknown or unavailable help topic '{topic}'"))?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                let title = value.get("title").and_then(|v| v.as_str()).unwrap_or(topic);
                let markdown = value.get("markdown").and_then(|v| v.as_str()).unwrap_or("");
                if !markdown.trim_start().starts_with("# ") {
                    println!("# {title}\n");
                }
                println!("{markdown}");
            }
        }
        None => {
            let value = http_json("GET", &base, "/api/help", &token, None).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                if let Some(topics) = value.get("topics").and_then(|v| v.as_array()) {
                    println!("OpenMesh help topics (openmesh-cli help <slug>):");
                    for topic in topics {
                        println!(
                            "  {:<24} {:<10} {}",
                            topic.get("slug").and_then(|v| v.as_str()).unwrap_or("?"),
                            topic
                                .get("audience")
                                .and_then(|v| v.as_str())
                                .unwrap_or("both"),
                            topic.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                        );
                    }
                }
            }
        }
    }
    Ok(0)
}

// ---------------------------------------------------------------------------------------------
// Config + regulatory override (regulatory-and-regions.md §2.4)
// ---------------------------------------------------------------------------------------------

/// Verbatim warning shown whenever an override may exceed the legal maxima.
const OVERRIDE_WARNING: &str = "Regulatory override active — transmissions may violate local radio regulations and void your radio's certification. Use only in a life-threatening emergency where local law permits. You are responsible for compliance and for any interference or damage.";

fn region_legal(region_name: &str) -> Option<&'static util::Region> {
    util::REGIONS
        .iter()
        .find(|region| region.name.eq_ignore_ascii_case(region_name))
}

/// Whether the requested values exceed the legal maxima for the region.
///
/// A frequency different from the region centre is treated as exceeding; reducing power or duty
/// is not. Unknown regions are treated conservatively (exceeds) so the CLI never silently bypasses
/// the acknowledgement.
fn override_values_exceed_legal(
    region_name: &str,
    duty_pct: Option<u8>,
    power_dbm: Option<i8>,
    frequency_khz: Option<u32>,
) -> bool {
    let Some(region) = region_legal(region_name) else {
        return true;
    };
    if let Some(duty) = duty_pct {
        if region.duty_cycle_pct.is_some_and(|legal| duty > legal) {
            return true;
        }
    }
    if let Some(power) = power_dbm {
        if power > region.max_power_dbm {
            return true;
        }
    }
    if let Some(frequency) = frequency_khz {
        if frequency != region.freq_khz {
            return true;
        }
    }
    false
}

/// The `--i-understand-risk` flag is mandatory when the requested values exceed the legal maxima
/// (regulatory-and-regions.md §2.4). Safe reductions/zero-TX stay usable without it.
fn override_requires_risk(desired_enabled: bool, exceeds: bool) -> bool {
    desired_enabled && exceeds
}

fn print_override_summary(config: &Value) {
    let current = &config["regulatory_override"];
    let active = config["override_active"].as_bool().unwrap_or(false);
    println!(
        "override      enabled={} acknowledged={} duty={} power={} frequency={}{}{}",
        current["enabled"].as_bool().unwrap_or(false),
        current["acknowledged"].as_bool().unwrap_or(false),
        current["duty_cycle_pct"]
            .as_u64()
            .map(|value| format!("{value}%"))
            .unwrap_or_else(|| "legal".to_string()),
        current["max_power_dbm"]
            .as_i64()
            .map(|value| format!("{value} dBm"))
            .unwrap_or_else(|| "legal".to_string()),
        current["frequency_khz"]
            .as_u64()
            .map(|value| format!("{value}kHz"))
            .unwrap_or_else(|| "legal".to_string()),
        current["reason"]
            .as_str()
            .map(|reason| format!(" reason={reason:?}"))
            .unwrap_or_default(),
        if active { " ACTIVE" } else { "" },
    );
    if active {
        println!("WARNING       {OVERRIDE_WARNING}");
    }
    if let Some(warning) = config["override_warning"]
        .as_str()
        .filter(|warning| *warning != OVERRIDE_WARNING)
    {
        println!("warning       {warning}");
    }
}

fn format_config_show(config: &Value) -> String {
    let mut out = String::new();
    out.push_str(&format!(
        "node          {} ({})  announce {}s\n",
        config
            .pointer("/node/name")
            .and_then(|v| v.as_str())
            .unwrap_or("?"),
        config
            .pointer("/node/class")
            .and_then(|v| v.as_str())
            .unwrap_or("?"),
        config
            .pointer("/node/announce_interval_s")
            .and_then(|v| v.as_u64())
            .unwrap_or(0),
    ));
    out.push_str(&format!(
        "radio         profile={} region={} tx_power={} dBm frequency={} MHz interface={}\n",
        config
            .pointer("/radio/profile")
            .and_then(|v| v.as_str())
            .unwrap_or("?"),
        config
            .pointer("/radio/region")
            .and_then(|v| v.as_str())
            .unwrap_or("?"),
        config
            .pointer("/radio/tx_power_dbm")
            .and_then(|v| v.as_i64())
            .map(|value| value.to_string())
            .unwrap_or_else(|| "?".to_string()),
        config
            .pointer("/radio/frequency_mhz")
            .and_then(|v| v.as_f64())
            .map(|value| format!("{value:.3}"))
            .unwrap_or_else(|| "?".to_string()),
        config
            .pointer("/radio/interface")
            .and_then(|v| v.as_str())
            .unwrap_or("?"),
    ));
    let legal = &config["legal"];
    out.push_str(&format!(
        "legal         region={} max_power={} dBm duty={} max_bw={} kHz  ({})\n",
        legal.get("region").and_then(|v| v.as_str()).unwrap_or("?"),
        legal
            .get("max_power_dbm")
            .and_then(|v| v.as_i64())
            .map(|value| value.to_string())
            .unwrap_or_else(|| "?".to_string()),
        legal
            .get("duty_cycle_pct")
            .and_then(|v| v.as_u64())
            .map(|value| format!("{value}%"))
            .unwrap_or_else(|| "fair use".to_string()),
        legal
            .get("max_bw_khz")
            .and_then(|v| v.as_u64())
            .map(|value| value.to_string())
            .unwrap_or_else(|| "?".to_string()),
        legal
            .get("source")
            .and_then(|v| v.as_str())
            .unwrap_or("verify local law"),
    ));
    out.push_str(&format!(
        "features      auto_announce={} store_forward={} position_sharing={}\n",
        config
            .pointer("/features/auto_announce")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        config
            .pointer("/features/store_forward")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        config
            .pointer("/features/position_sharing")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    ));
    out.push_str(&format!(
        "channels      {}\n",
        config
            .get("channels")
            .and_then(|v| v.as_array())
            .map(Vec::len)
            .unwrap_or(0)
    ));
    let current = &config["regulatory_override"];
    out.push_str(&format!(
        "override      enabled={} acknowledged={} duty={} power={} frequency={} reason={}\n",
        current
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        current
            .get("acknowledged")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        current
            .get("duty_cycle_pct")
            .and_then(|v| v.as_u64())
            .map(|value| format!("{value}%"))
            .unwrap_or_else(|| "legal".to_string()),
        current
            .get("max_power_dbm")
            .and_then(|v| v.as_i64())
            .map(|value| format!("{value} dBm"))
            .unwrap_or_else(|| "legal".to_string()),
        current
            .get("frequency_khz")
            .and_then(|v| v.as_u64())
            .map(|value| format!("{value} kHz"))
            .unwrap_or_else(|| "legal".to_string()),
        current
            .get("reason")
            .and_then(|v| v.as_str())
            .unwrap_or("-"),
    ));
    if config
        .get("override_active")
        .and_then(|v| v.as_bool())
        .unwrap_or(false)
    {
        out.push_str(&format!("WARNING       {OVERRIDE_WARNING}\n"));
    }
    if let Some(warning) = config
        .get("override_warning")
        .and_then(|v| v.as_str())
        .filter(|warning| *warning != OVERRIDE_WARNING)
    {
        out.push_str(&format!("warning       {warning}\n"));
    }
    out
}

async fn config_command(cli: &Cli, command: &ConfigCommand) -> Result<u8> {
    let base = api_base(cli);
    let token = resolve_token(cli)?;
    match command {
        ConfigCommand::Show => {
            let config = http_json("GET", &base, "/api/config", &token, None).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&config)?);
            } else {
                print!("{}", format_config_show(&config));
            }
        }
        ConfigCommand::Override {
            duty_pct,
            power_dbm,
            frequency_khz,
            reason,
            i_understand_risk,
            disable,
        } => {
            if *disable {
                let body = json!({ "regulatory_override": { "enabled": false } });
                let updated = http_json("PATCH", &base, "/api/config", &token, Some(body)).await?;
                if cli.json {
                    println!("{}", serde_json::to_string_pretty(&updated)?);
                } else {
                    println!("Regulatory override disabled.");
                    print_override_summary(&updated);
                }
                return Ok(0);
            }
            if let Some(reason) = reason {
                if reason.chars().count() > 120 {
                    bail!("reason must be at most 120 characters");
                }
            }
            if duty_pct.is_none()
                && power_dbm.is_none()
                && frequency_khz.is_none()
                && reason.is_none()
            {
                bail!(
                    "nothing to change: pass --duty-pct/--power-dbm/--frequency-khz/--reason, or --disable"
                );
            }
            let config = http_json("GET", &base, "/api/config", &token, None).await?;
            if let Some(duty) = duty_pct {
                if *duty > 100 {
                    bail!("--duty-pct must be 0..=100");
                }
            }
            let region_name = config
                .pointer("/legal/region")
                .and_then(|v| v.as_str())
                .or_else(|| config.pointer("/radio/region").and_then(|v| v.as_str()))
                .unwrap_or("EU868")
                .to_string();
            let current_enabled = config
                .pointer("/regulatory_override/enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let exceeds =
                override_values_exceed_legal(&region_name, *duty_pct, *power_dbm, *frequency_khz);
            let _ = current_enabled;
            let requires_risk = override_requires_risk(true, exceeds);
            if requires_risk && !i_understand_risk {
                println!(
                    "Regulatory override NOT applied — this needs an explicit acknowledgement."
                );
                println!(
                    "Requested values exceed the legal maxima for {region_name} (or enable the override)."
                );
                println!("warning: {OVERRIDE_WARNING}");
                println!(
                    "Re-run with --i-understand-risk to apply it anyway; nothing was changed."
                );
                return Ok(2);
            }
            let mut override_patch = serde_json::Map::new();
            override_patch.insert("enabled".into(), json!(true));
            if *i_understand_risk {
                override_patch.insert("acknowledged".into(), json!(true));
            }
            if let Some(duty) = duty_pct {
                override_patch.insert("duty_cycle_pct".into(), json!(duty));
            }
            if let Some(power) = power_dbm {
                override_patch.insert("max_power_dbm".into(), json!(power));
            }
            if let Some(frequency) = frequency_khz {
                override_patch.insert("frequency_khz".into(), json!(frequency));
            }
            if let Some(reason) = reason {
                override_patch.insert("reason".into(), json!(reason));
            }
            let body = json!({ "regulatory_override": Value::Object(override_patch) });
            let updated = http_json("PATCH", &base, "/api/config", &token, Some(body)).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&updated)?);
            } else {
                println!("Regulatory override updated.");
                print_override_summary(&updated);
            }
        }
    }
    Ok(0)
}

// ---------------------------------------------------------------------------------------------
// Backbone diagnostics (REST)
// ---------------------------------------------------------------------------------------------

/// Resolve the REST API base URL, deriving it from `--ws` when `--api` is not given.
///
/// The scheme is preserved: a `wss://`/`https://` target stays secure and is rejected by
/// [`http_json`] (this CLI has no TLS stack) instead of being silently downgraded to plaintext.
fn api_base(cli: &Cli) -> String {
    if let Some(api) = &cli.api {
        return api.trim_end_matches('/').to_string();
    }
    if let Some(ws) = &cli.ws {
        if let Some(rest) = ws.strip_prefix("wss://") {
            let authority = rest.split('/').next().unwrap_or(rest);
            return format!("https://{authority}");
        }
        let rest = ws.strip_prefix("ws://").unwrap_or(ws);
        if let Some((authority, _)) = rest.split_once('/') {
            return format!("http://{authority}");
        }
        return format!("http://{rest}");
    }
    "http://127.0.0.1:8787".to_string()
}

async fn http_json(
    method: &str,
    base: &str,
    path: &str,
    token: &str,
    body: Option<Value>,
) -> Result<Value> {
    if base.starts_with("https://") || base.starts_with("wss://") {
        // Refuse before connecting or writing the Authorization header: silently sending a
        // bearer token over plaintext after a secure URL would be a downgrade, not a fallback.
        bail!(
            "the REST API helper does not support TLS ({base}); use a loopback http:// bridge, \
             or reach a remote bridge through an SSH tunnel/VPN"
        );
    }
    let rest = base.strip_prefix("http://").unwrap_or(base);
    let (authority, prefix) = rest.split_once('/').unwrap_or((rest, ""));
    let mut stream = TcpStream::connect(authority)
        .await
        .with_context(|| format!("connecting to bridge API at {base}"))?;
    let payload = body.map(|value| value.to_string()).unwrap_or_default();
    let mut request = format!(
        "{method} {prefix}{path} HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n"
    );
    if !payload.is_empty() {
        request.push_str("Content-Type: application/json\r\n");
        request.push_str(&format!("Content-Length: {}\r\n", payload.len()));
    }
    request.push_str("\r\n");
    request.push_str(&payload);
    stream.write_all(request.as_bytes()).await?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let text = String::from_utf8_lossy(&response);
    let (head, body) = text.split_once("\r\n\r\n").unwrap_or((text.as_ref(), ""));
    let status: u16 = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let value: Value = serde_json::from_str(body).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        let message = value
            .get("message")
            .and_then(|v| v.as_str())
            .or_else(|| value.get("error").and_then(|v| v.as_str()))
            .unwrap_or(body.trim());
        bail!(
            "bridge API {method} {path} failed with HTTP {status}: {}",
            redact_secret(message, token)
        );
    }
    Ok(value)
}

// ---------------------------------------------------------------------------------------------
// OpenWeb pages: local validation, packing, publishing and terminal rendering.
//
// The normative contract is docs/design/pages.md and ADR-0013. `validate` and `pack` are
// offline. `publish`, `browse`, `sites` and `cache` use the documented bridge REST routes.
// Page text is user content: it is rendered to the terminal but never logged or put in errors.
// ---------------------------------------------------------------------------------------------

/// Local `.ompb` container version written by [`pages_pack`].
///
/// The contract names the MIME type (`application/openmesh-page-bundle+cbor`) but does not pin a
/// CBOR schema. This CLI therefore uses a small, deterministic local container: a CBOR map with
/// `v`, `kind`, `site`, `version`, optional `profile`, the signed manifest envelope as hex, and
/// the referenced page blocks as hex (deduplicated, in manifest page order). It is never a wire
/// object; `pages publish` re-validates it and maps it to the bridge's JSON publish request
/// (base64 manifest envelope plus a block-id -> base64 map).
const BUNDLE_FORMAT_VERSION: u64 = 1;

async fn pages_command(cli: &Cli, command: &PagesCommand) -> Result<u8> {
    match command {
        PagesCommand::Validate {
            path,
            profile,
            region,
            base,
            catalog,
        } => pages_validate_with_catalog(
            path,
            profile.as_deref(),
            region,
            base.as_deref(),
            catalog.as_deref(),
        ),
        PagesCommand::Pack {
            site_dir,
            out,
            profile,
            region,
            delta_from,
        } => match delta_from {
            Some(base) => pages_pack_delta(cli, site_dir, out, base, profile, region).await,
            None => pages_pack(cli, site_dir, out, profile, region).await,
        },
        PagesCommand::Publish { bundle, yes } => pages_publish(cli, bundle, *yes).await,
        PagesCommand::Browse { address } => pages_browse(cli, address).await,
        PagesCommand::Fetch { address, peer } => pages_fetch(cli, address, peer).await,
        PagesCommand::Sites => pages_sites(cli).await,
        PagesCommand::Cache { command } => match command {
            None => pages_cache_stats(cli).await,
            Some(PagesCacheCommand::Clear { yes }) => pages_cache_clear(cli, *yes).await,
        },
        PagesCommand::Mirror { command } => pages_mirror(cli, command).await,
        PagesCommand::Catalog { command } => match command {
            PagesCatalogCommand::List { fresh } => pages_catalog_list(cli, *fresh).await,
            PagesCatalogCommand::Export { out } => pages_catalog_export(cli, out).await,
            PagesCatalogCommand::Import { path, yes } => {
                pages_catalog_import(cli, path, *yes).await
            }
            PagesCatalogCommand::Announce { cbor, yes } => {
                pages_catalog_import(cli, cbor, *yes).await
            }
            PagesCatalogCommand::Clear { yes } => pages_catalog_clear(cli, *yes).await,
        },
        PagesCommand::Serve {
            site_dir,
            port,
            profile,
            region,
        } => pages_serve(site_dir, *port, profile, region).await,
    }
}

/// A page-authoring `site.json` descriptor (same shape used by `content/pages/fixtures/`).
#[derive(Debug, Clone)]
struct SiteDescriptor {
    version: u64,
    updated_ms: u64,
    index: String,
    channel: Option<[u8; 8]>,
    test_key: Option<[u8; 32]>,
    test_key_warning: Option<String>,
    pages: Vec<SitePageDescriptor>,
    assets: Vec<SiteAssetDescriptor>,
}

#[derive(Debug, Clone)]
struct SitePageDescriptor {
    path: String,
    title: String,
    file: String,
}

/// One v0.9 image asset in the authoring `site.json`.
///
/// The descriptor entry is the signed manifest asset entry minus the computed `size`, plus the
/// site-relative image file to read:
///
/// ```json
/// { "block": "<64-hex SHA-256 of the file>", "mime": "image/png", "file": "images/ridge.png" }
/// ```
///
/// `block` is required and is checked against the file bytes; the packer never invents a hash.
/// `size` in the signed manifest is always computed from the file, so it cannot drift.
#[derive(Debug, Clone)]
struct SiteAssetDescriptor {
    block: BlockId,
    mime: String,
    file: String,
}

/// One image asset loaded from a site descriptor and verified against its declared block id.
#[derive(Debug, Clone)]
struct BuiltAsset {
    block: BlockId,
    mime: String,
    source: PathBuf,
    bytes: Vec<u8>,
}

/// One page block inside a local `.ompb` bundle.
#[derive(Debug, Clone)]
struct BundleBlock {
    block: BlockId,
    mime: String,
    bytes: Vec<u8>,
}

/// A site descriptor rebuilt from its authoring files, before signing.
struct BuiltSite {
    descriptor: SiteDescriptor,
    pages: Vec<BuiltPage>,
    assets: Vec<BuiltAsset>,
    manifest: ManifestBody,
    envelope: Option<ManifestEnvelope>,
}

/// A parsed and structurally checked local `.ompb` bundle.
#[derive(Debug, Clone)]
struct LoadedBundle {
    manifest_bytes: Vec<u8>,
    body: ManifestBody,
    blocks: Vec<BundleBlock>,
    profile: Option<String>,
}

fn pages_validate(
    path: &Path,
    profile: Option<&str>,
    region: &str,
    base: Option<&Path>,
) -> Result<u8> {
    let cap = match profile {
        Some(name) => {
            let (profile, region) = page_profile(name, region)?;
            Some(util::max_attachment_bytes(profile, region))
        }
        None => None,
    };
    if path.is_dir() {
        if base.is_some() {
            bail!(
                "--base is only meaningful for a page delta file; {} is a site directory",
                path.display()
            );
        }
        validate_site_dir(path, cap)
    } else if path.is_file() {
        validate_page_file(path, cap, base)
    } else {
        bail!(
            "{}: no such file or directory (expected a page file, .ompb bundle, .ompd delta or \
             site directory)",
            path.display()
        )
    }
}

/// Run the normal offline validation and then cross-check the site against a catalog hint.
///
/// The catalog is deliberately consulted *after* the bundle/directory has been validated on its
/// own. It can never make an invalid site valid, and its metadata is reported only as a hint:
/// a stale/expired/mismatched entry is a warning, while a missing site key is an error because
/// the user asked to cross-check a site the catalog does not mention.
fn pages_validate_with_catalog(
    path: &Path,
    profile: Option<&str>,
    region: &str,
    base: Option<&Path>,
    catalog: Option<&Path>,
) -> Result<u8> {
    if catalog.is_some() && base.is_some() {
        bail!(
            "--catalog cross-checks a site bundle or directory, not a page delta; --base is only \
             for a page delta"
        );
    }
    let code = pages_validate(path, profile, region, base)?;
    let Some(catalog_path) = catalog else {
        return Ok(code);
    };
    let check = load_site_check(path)?;
    cross_check_catalog(catalog_path, &check)?;
    Ok(code)
}

/// Site identity/scale facts a catalog hint can be compared against.
#[derive(Debug)]
struct SiteCheck {
    site: SiteKey,
    version: u64,
    pages: usize,
    bytes: usize,
    updated_ms: u64,
    manifest_hash: BlockId,
    label: String,
}

/// Read the site key, manifest version, page count and page-byte total from a bundle or directory.
///
/// Only a packed `.ompb` bundle, a manifest envelope or a site directory carries these facts; a
/// standalone page or a `.ompd` delta has no site identity to compare and is refused with a clear
/// message instead of inventing one.
fn load_site_check(path: &Path) -> Result<SiteCheck> {
    let check =
        |site: SiteKey, body: &ManifestBody, manifest_hash: BlockId, label: String| -> SiteCheck {
            SiteCheck {
                site,
                version: body.version,
                pages: body.pages.len(),
                bytes: body.pages.iter().map(|page| page.size as usize).sum(),
                updated_ms: body.updated_ms,
                manifest_hash,
                label,
            }
        };

    if path.is_dir() {
        let envelope_path = path.join("manifest-envelope.cbor");
        if envelope_path.is_file() {
            let bytes = std::fs::read(&envelope_path)
                .with_context(|| format!("reading {}", envelope_path.display()))?;
            let envelope = ManifestEnvelope::from_bytes(&bytes)
                .with_context(|| format!("{}: not a manifest envelope", envelope_path.display()))?;
            let body: ManifestBody = cbor_from_bytes(&envelope.body).with_context(|| {
                format!(
                    "{}: manifest body is not valid CBOR",
                    envelope_path.display()
                )
            })?;
            let verified = verify_manifest(&bytes, &body.site).with_context(|| {
                format!(
                    "{}: manifest signature/body check failed",
                    envelope_path.display()
                )
            })?;
            return Ok(check(
                verified.body.site,
                &verified.body,
                verified.body_hash,
                envelope_path.display().to_string(),
            ));
        }
        let descriptor_path = path.join("site.json");
        if descriptor_path.is_file() {
            let built = build_site_from_descriptor(path, None, None, limits::MAX_IMAGE_ASSET_BYTES)
                .with_context(|| {
                    format!("{}: cannot rebuild the site", descriptor_path.display())
                })?;
            if built.manifest.site.as_bytes().iter().all(|byte| *byte == 0) {
                bail!(
                    "{}: this authoring site has no TEST-ONLY test_key and no packed \
                     manifest-envelope.cbor, so its site key is unknown locally; the bridge \
                     authoring key is not exposed here. Pack the site through the bridge (or \
                     pass the packed bundle with --catalog) to cross-check the real key",
                    descriptor_path.display()
                );
            }
            let body_bytes = built.manifest.canonical_bytes();
            return Ok(check(
                built.manifest.site,
                &built.manifest,
                block_id(&body_bytes),
                descriptor_path.display().to_string(),
            ));
        }
        bail!(
            "{}: --catalog needs a site.json authoring descriptor or a packed \
             manifest-envelope.cbor + blocks/ directory",
            path.display()
        );
    }

    if !path.is_file() {
        bail!("{}: no such file or directory", path.display());
    }
    let bytes =
        std::fs::read(path).with_context(|| format!("reading page file {}", path.display()))?;
    if PageDelta::decode(&bytes).is_ok() || is_delta_path(path) {
        bail!(
            "{}: --catalog cross-checks a packed .ompb bundle or site directory, not a page \
             delta (.ompd); a delta has no independent site identity to check",
            path.display()
        );
    }
    if let Some(value) = try_parse_bundle_value(&bytes) {
        let bundle = validate_bundle_value(&value, None)
            .with_context(|| format!("{}: invalid .ompb bundle", path.display()))?;
        let body_bytes = bundle.body.canonical_bytes();
        return Ok(check(
            bundle.body.site,
            &bundle.body,
            block_id(&body_bytes),
            path.display().to_string(),
        ));
    }
    if ManifestEnvelope::from_bytes(&bytes).is_ok() {
        let body: ManifestBody = {
            let envelope = ManifestEnvelope::from_bytes(&bytes)?;
            cbor_from_bytes(&envelope.body).context("manifest body is not valid CBOR")?
        };
        let verified = verify_manifest(&bytes, &body.site)
            .with_context(|| format!("{}: manifest signature check failed", path.display()))?;
        return Ok(check(
            verified.body.site,
            &verified.body,
            verified.body_hash,
            path.display().to_string(),
        ));
    }
    bail!(
        "{}: --catalog needs a packed .ompb bundle, a manifest envelope or a site directory; a \
         standalone authoring page has no site key/version to cross-check",
        path.display()
    )
}

/// Compare the catalog hint for this site with the bundle facts and return human warnings.
///
/// This is a consistency check, not an authority check: the catalog has no signature and no
/// manifest hash, so a matching hint proves nothing. A missing entry is an error because the
/// requested cross-check cannot be answered.
fn catalog_hint_warnings(
    document: &CatalogDocument,
    check: &SiteCheck,
    now_ms: u64,
) -> Result<Vec<String>> {
    let entry = document.entry(&check.site).ok_or_else(|| {
        anyhow::anyhow!(
            "catalog has no hint for site {} ({}); a hint list is not a directory and cannot \
             authorize a site",
            check.site.to_hex(),
            check.site.short_hex()
        )
    })?;
    let mut warnings = Vec::new();
    if entry.is_stale_against(check.version) {
        warnings.push(format!(
            "hint is stale: catalog v{} is older than this site's v{}; the bundle version wins",
            entry.version, check.version
        ));
    } else if entry.version > check.version {
        warnings.push(format!(
            "hint claims a newer version (catalog v{} > this site's v{}); verify the newer \
             manifest before treating it as current",
            entry.version, check.version
        ));
    }
    if entry.updated_ms != check.updated_ms {
        let relation = if entry.updated_ms < check.updated_ms {
            "older than"
        } else {
            "newer than"
        };
        warnings.push(format!(
            "hint updated_ms {} is {relation} this site's updated_ms {} (both are author claims)",
            entry.updated_ms, check.updated_ms
        ));
    }
    if entry.pages as usize != check.pages {
        warnings.push(format!(
            "hint page count {} differs from this site's {} page(s)",
            entry.pages, check.pages
        ));
    }
    if entry.bytes as usize != check.bytes {
        warnings.push(format!(
            "hint page bytes {} differ from this site's {} B total (hints are not a measurement)",
            entry.bytes, check.bytes
        ));
    }
    if entry.is_expired(now_ms) {
        warnings.push(format!(
            "hint expired at {} ms (expiry is a display hint; it never invalidates a signed \
             manifest)",
            entry.expires_ms.unwrap_or_default()
        ));
    } else if !entry.is_fresh(now_ms, catalog_limits::DEFAULT_MAX_AGE_MS) {
        warnings.push(format!(
            "hint is older than the {}-day freshness window; recipients may hide it",
            catalog_limits::DEFAULT_MAX_AGE_MS / (24 * 60 * 60 * 1_000)
        ));
    }
    Ok(warnings)
}

fn cross_check_catalog(catalog_path: &Path, check: &SiteCheck) -> Result<()> {
    let bytes = std::fs::read(catalog_path)
        .with_context(|| format!("reading catalog {}", catalog_path.display()))?;
    let document = CatalogDocument::decode(&bytes).with_context(|| {
        format!(
            "{}: not a valid v1 canonical-CBOR catalog (max {} B, {} entries, unique site keys, \
             safe text)",
            catalog_path.display(),
            catalog_limits::MAX_CATALOG_BYTES,
            catalog_limits::MAX_CATALOG_ENTRIES
        )
    })?;
    let canonical = document.canonical_bytes()?;
    let now = now_ms();
    let warnings = catalog_hint_warnings(&document, check, now)
        .with_context(|| format!("{}", catalog_path.display()))?;
    let entry = document
        .entry(&check.site)
        .ok_or_else(|| anyhow::anyhow!("catalog entry disappeared during the cross-check"))?;
    let id = document.id()?;
    println!(
        "catalog: {} (v1, {} hint(s), {}, id {}; content address, not a signature and not a \
         manifest hash)",
        catalog_path.display(),
        document.entries.len(),
        util::format_bytes(bytes.len()),
        id.to_hex()
    );
    println!(
        "site:    {} v{}, {} page(s), {} page bytes, manifest body {}",
        check.site.to_hex(),
        check.version,
        check.pages,
        check.bytes,
        check.manifest_hash.to_hex()
    );
    if canonical != bytes {
        println!(
            "note:    the catalog file is valid but not canonical; re-encoding would change its \
             bytes"
        );
    }
    println!(
        "hint:    v{}, {} page(s), {} bytes, updated_ms {}, {}",
        entry.version,
        entry.pages,
        entry.bytes,
        entry.updated_ms,
        entry
            .expires_ms
            .map(|expires| format!("expires_ms {expires}"))
            .unwrap_or_else(|| "no expiry".to_string())
    );
    println!("         checked: {}", check.label);
    if warnings.is_empty() {
        println!(
            "catalog cross-check: the hint matches this site's key, version, page count and byte \
             total; this is a consistency check, not a signature check"
        );
    } else {
        for warning in warnings {
            println!("warning: {warning}");
        }
        println!(
            "catalog cross-check: hints are not authority; the signed manifest remains the only \
             provenance"
        );
    }
    Ok(())
}

fn validate_site_dir(dir: &Path, cap: Option<usize>) -> Result<u8> {
    let descriptor_path = dir.join("site.json");
    let envelope_path = dir.join("manifest-envelope.cbor");
    if !descriptor_path.is_file() && !envelope_path.is_file() {
        bail!(
            "{}: not a site directory (expected site.json for authoring, or \
             manifest-envelope.cbor for a packed site)",
            dir.display()
        );
    }

    let mut issues = Vec::new();
    let mut summary = Vec::new();

    if descriptor_path.is_file() {
        match build_site_from_descriptor(
            dir,
            None,
            None,
            cap.unwrap_or(limits::MAX_IMAGE_ASSET_BYTES),
        ) {
            Ok(BuiltSite {
                pages,
                assets,
                manifest,
                envelope,
                ..
            }) => {
                let mut total = 0usize;
                for (index, page) in pages.iter().enumerate() {
                    total += page.bytes.len();
                    if let Some(cap) = cap
                        && page.bytes.len() > cap
                    {
                        issues.push(format!(
                            "{}: block {index} ({}) is {} B, over the transport cap of {} B for \
                             this profile; trim the page or choose a faster profile",
                            page.source.display(),
                            page.path,
                            page.bytes.len(),
                            cap
                        ));
                    }
                    if page.bytes.len() > limits::PAGE_TARGET_BYTES {
                        summary.push(format!(
                            "warning: page '{}' is {} B (target ≤ {} B)",
                            page.path,
                            page.bytes.len(),
                            limits::PAGE_TARGET_BYTES
                        ));
                    }
                }
                if let Some(envelope) = &envelope {
                    if envelope.size() > limits::MANIFEST_TARGET_BYTES {
                        summary.push(format!(
                            "warning: manifest envelope is {} B (target ≤ {} B)",
                            envelope.size(),
                            limits::MANIFEST_TARGET_BYTES
                        ));
                    }
                } else {
                    summary.push(
                        "warning: site.json has no authoring key, so the manifest cannot be \
                         signed or verified offline (pages.md §5.1 / ADR-0013 §9 item 5)"
                            .to_string(),
                    );
                }
                if !assets.is_empty() {
                    let total: usize = assets.iter().map(|asset| asset.bytes.len()).sum();
                    summary.push(format!(
                        "images: {} image asset(s), {} total ({} limit per profile)",
                        assets.len(),
                        util::format_bytes(total),
                        cap.map_or_else(
                            || format!(
                                "{} absolute",
                                util::format_bytes(limits::MAX_IMAGE_ASSET_BYTES)
                            ),
                            util::format_bytes,
                        )
                    ));
                    for asset in &assets {
                        summary.push(format!(
                            "  image {:<12} {:>6}  {}  {}{}",
                            asset.mime,
                            util::format_bytes(asset.bytes.len()),
                            asset.block.to_hex(),
                            asset.source.display(),
                            cap.and_then(|cap| {
                                (cap > 0).then(|| {
                                    format!(
                                        "  ({} % of the target profile cap)",
                                        asset.bytes.len() * 100 / cap
                                    )
                                })
                            })
                            .unwrap_or_default()
                        ));
                    }
                }
                summary.push(format!(
                    "authoring site: {} page(s), {}, manifest v{}, site {}, index '{}', {} B total",
                    pages.len(),
                    if assets.is_empty() {
                        "no image assets".to_string()
                    } else {
                        format!("{} image asset(s)", assets.len())
                    },
                    manifest.version,
                    manifest.site.to_hex().chars().take(8).collect::<String>() + "…",
                    manifest.index,
                    total
                ));
            }
            Err(error) => issues.push(format!("{}: {error:#}", descriptor_path.display())),
        }
    }

    if envelope_path.is_file() {
        match validate_packed_site(dir, cap) {
            Ok(lines) => summary.extend(lines),
            Err(error) => issues.push(format!("{}: {error:#}", envelope_path.display())),
        }
    }

    for line in summary {
        println!("{line}");
    }
    if issues.is_empty() {
        let checks = usize::from(descriptor_path.is_file()) + usize::from(envelope_path.is_file());
        println!(
            "valid: {} ({checks} check{})",
            dir.display(),
            if checks == 1 { "" } else { "s" }
        );
        Ok(0)
    } else {
        bail!(
            "{}: {} problem(s)\n  {}",
            dir.display(),
            issues.len(),
            issues.join("\n  ")
        )
    }
}

fn validate_page_file(path: &Path, cap: Option<usize>, base: Option<&Path>) -> Result<u8> {
    let bytes =
        std::fs::read(path).with_context(|| format!("reading page file {}", path.display()))?;

    // A delta is its own CBOR envelope, not a page/manifest/bundle. Probe it before the generic
    // readers; a `.ompd` extension makes a decode failure a clear delta error instead of a
    // confusing page error.
    match PageDelta::decode(&bytes) {
        Ok(delta) => return validate_delta_file(path, &bytes, &delta, base, cap),
        Err(error) if is_delta_path(path) => {
            bail!(
                "{}: not a valid page delta ({}): {error:#}",
                path.display(),
                MIME_PAGE_DELTA_CBOR
            )
        }
        Err(_) => {}
    }
    if let Some(base) = base {
        bail!(
            "{}: --base {} was given, but this file is not a page delta (.ompd, {}); --base only \
             validates a delta against the packed base version it updates",
            path.display(),
            base.display(),
            MIME_PAGE_DELTA_CBOR
        );
    }

    if let Some(value) = try_parse_bundle_value(&bytes) {
        let bundle = validate_bundle_value(&value, cap)
            .with_context(|| format!("{}: invalid .ompb bundle", path.display()))?;
        println!(
            "valid: {} (bundle, site {}, v{}, {} page block(s), manifest {} B)",
            path.display(),
            bundle.body.site.to_hex(),
            bundle.body.version,
            bundle.body.pages.len(),
            bundle.manifest_bytes.len()
        );
        return Ok(0);
    }

    match parse_standalone_page(path, &bytes) {
        Ok(page) => {
            if let Some(cap) = cap
                && bytes.len() > cap
            {
                bail!(
                    "{}: page document is {} B, over the transport cap of {} B for this profile; \
                     trim it or choose a faster profile",
                    path.display(),
                    bytes.len(),
                    cap
                );
            }
            report_page_issues(path, &page)?;
            if bytes.len() > limits::PAGE_TARGET_BYTES {
                println!(
                    "warning: {} B is above the {} B page target (a soft target, not a cap)",
                    bytes.len(),
                    limits::PAGE_TARGET_BYTES
                );
            }
            println!(
                "valid: {} (page v{}, {} block(s), {}, {})",
                path.display(),
                page.v,
                page.blocks.len(),
                util::format_bytes(bytes.len()),
                encoding_label(encoding_for(path, &bytes))
            );
            Ok(0)
        }
        Err(page_error) => {
            // A standalone manifest is a legitimate page-store object too. Verify the envelope
            // signature against its own site key (there is no address to compare against here).
            if let Ok(envelope) = ManifestEnvelope::from_bytes(&bytes) {
                let body: ManifestBody = cbor_from_bytes(&envelope.body).with_context(|| {
                    format!("{}: manifest body is not valid CBOR", path.display())
                })?;
                let verified = verify_manifest(&bytes, &body.site).with_context(|| {
                    format!("{}: manifest signature check failed", path.display())
                })?;
                println!(
                    "valid: {} (manifest envelope, site {}, v{}, index '{}', {} page(s), {} B)",
                    path.display(),
                    verified.body.site.to_hex(),
                    verified.body.version,
                    verified.body.index,
                    verified.body.pages.len(),
                    bytes.len()
                );
                return Ok(0);
            }
            if let Ok(body) = cbor_from_bytes::<ManifestBody>(&bytes) {
                body.validate()
                    .with_context(|| format!("{}: invalid manifest body", path.display()))?;
                println!(
                    "valid: {} (unsigned manifest body, {} page(s), index '{}')",
                    path.display(),
                    body.pages.len(),
                    body.index
                );
                return Ok(0);
            }
            Err(page_error)
        }
    }
}

/// True when a path uses the proposed local page-delta extension (`.ompd`).
fn is_delta_path(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("ompd"))
}

/// Load and verify the signed base version a delta applies to.
fn load_verified_base(path: &Path) -> Result<(LoadedBundle, VerifiedManifest)> {
    let bytes =
        std::fs::read(path).with_context(|| format!("reading base bundle {}", path.display()))?;
    let value = try_parse_bundle_value(&bytes).ok_or_else(|| {
        anyhow::anyhow!(
            "{}: not an .ompb bundle written by `openmesh-cli pages pack` (a delta base must be \
             the packed version it updates)",
            path.display()
        )
    })?;
    let bundle = validate_bundle_value(&value, None)
        .with_context(|| format!("{}: refusing to use an invalid base bundle", path.display()))?;
    let verified =
        verify_manifest(&bundle.manifest_bytes, &bundle.body.site).with_context(|| {
            format!(
                "{}: base bundle manifest signature/body check failed",
                path.display()
            )
        })?;
    Ok((bundle, verified))
}

/// Validate a page delta against its packed base and report the applied version and block sets.
fn validate_delta_file(
    path: &Path,
    bytes: &[u8],
    delta: &PageDelta,
    base_path: Option<&Path>,
    cap: Option<usize>,
) -> Result<u8> {
    let Some(base_path) = base_path else {
        bail!(
            "{}: this is an OMPage page delta ({}), but a delta has no base of its own; pass \
             --base <base.ompb> with the packed version it updates, or publish it to a bridge \
             that already has that version",
            path.display(),
            MIME_PAGE_DELTA_CBOR
        );
    };
    if let Some(cap) = cap
        && bytes.len() > cap
    {
        bail!(
            "{}: delta envelope is {} B, over the transport cap of {} B for this profile; send \
             the full target manifest and changed blocks instead, or choose a faster profile",
            path.display(),
            bytes.len(),
            cap
        );
    }

    let (base_bundle, base) = load_verified_base(base_path)?;
    let cached_blocks: Vec<BlockId> = base_bundle.blocks.iter().map(|block| block.block).collect();
    let applied = delta
        .apply(&base.body.site, &base, &cached_blocks)
        .with_context(|| {
            format!(
                "{}: page delta does not apply to base bundle {} (site {}, v{})",
                path.display(),
                base_path.display(),
                base.body.site.to_hex(),
                base.body.version
            )
        })?;
    let carried_payload: usize = delta.blocks.iter().map(|block| block.bytes.len()).sum();
    println!(
        "valid: {} (page delta v{}, site {}, v{} -> v{}, delta {}, embedded manifest {}, \
         carried payload {})",
        path.display(),
        delta.v,
        applied.manifest.body.site.to_hex(),
        delta.from_version,
        applied.manifest.body.version,
        util::format_bytes(bytes.len()),
        util::format_bytes(delta.manifest.len()),
        util::format_bytes(carried_payload)
    );
    println!(
        "applied: {} updated, {} added, {} removed page(s); {} reused block(s), {} stale block(s)",
        applied.version.updated.len(),
        applied.version.added.len(),
        applied.version.removed.len(),
        applied.version.reused_blocks.len(),
        applied.version.stale_blocks.len()
    );
    for block in &delta.blocks {
        match applied
            .manifest
            .body
            .pages
            .iter()
            .find(|entry| entry.block == block.block)
        {
            Some(entry) => println!(
                "  carried {:>6}  {}  {}",
                util::format_bytes(block.bytes.len()),
                block.block.to_hex(),
                entry.path
            ),
            None => println!(
                "  carried {:>6}  {}",
                util::format_bytes(block.bytes.len()),
                block.block.to_hex()
            ),
        }
    }
    for entry in &applied.version.updated {
        println!(
            "  updated {:>6}  {}  {}",
            util::format_bytes(entry.size as usize),
            entry.block.to_hex(),
            entry.path
        );
    }
    for entry in &applied.version.added {
        println!(
            "  added   {:>6}  {}  {}",
            util::format_bytes(entry.size as usize),
            entry.block.to_hex(),
            entry.path
        );
    }
    for path in &applied.version.removed {
        println!("  removed           {path}");
    }
    for block in applied.stale_blocks() {
        let size = base
            .body
            .pages
            .iter()
            .find(|entry| entry.block == *block)
            .map(|entry| entry.size)
            .or_else(|| {
                base.body
                    .assets
                    .iter()
                    .find(|entry| entry.block == *block)
                    .map(|entry| entry.size)
            });
        match size {
            Some(size) => println!(
                "  stale   {:>6}  {}  (evictable after the manifest swap)",
                util::format_bytes(size as usize),
                block.to_hex()
            ),
            None => println!(
                "  stale           {}  (evictable after the manifest swap)",
                block.to_hex()
            ),
        }
    }
    Ok(0)
}

fn report_page_issues(path: &Path, page: &Page) -> Result<()> {
    let issues = page_issues(page);
    if issues.is_empty() {
        return Ok(());
    }
    bail!(
        "{}: {} problem(s)\n  {}",
        path.display(),
        issues.len(),
        issues
            .into_iter()
            .map(|issue| format!("{}: {issue}", path.display()))
            .collect::<Vec<_>>()
            .join("\n  ")
    )
}

fn page_issues(page: &Page) -> Vec<String> {
    let mut issues = Vec::new();
    if page.v != 1 {
        issues.push(format!(
            "document format v{} is not supported (this app implements v1); refusing to guess",
            page.v
        ));
    }
    if page.blocks.len() > limits::MAX_BLOCKS_PER_PAGE {
        issues.push(format!(
            "page has {} blocks, over the limit of {}",
            page.blocks.len(),
            limits::MAX_BLOCKS_PER_PAGE
        ));
    }
    for (index, block) in page.blocks.iter().enumerate() {
        for issue in block_issues(block) {
            issues.push(format!(
                "block {index} ({}): {issue}",
                block_type_name(block)
            ));
        }
    }
    if issues.is_empty()
        && let Err(error) = page.validate()
    {
        issues.push(error.to_string());
    }
    issues
}

/// Strict (packer) issues for one decoded block, without the block index.
fn block_issues(block: &Block) -> Vec<String> {
    let mut issues = Vec::new();
    if let Block::Link { to, .. } = block
        && parse_link_target(to).is_err()
    {
        issues.push(format!(
            "target {to:?} is not allowed; use a same-site page path (for example \"about\") or \
             an om://<site-key>/<page> address, never http(s), javascript:, data: or blob:"
        ));
        return issues;
    }
    let one = Page::new(vec![block.clone()]);
    if let Err(error) = one.validate()
        && !issues
            .iter()
            .any(|issue| issue.contains(&error.to_string()))
    {
        issues.push(format!(
            "{error}; limits: {}",
            limits_hint(block_type_name(block))
        ));
    }
    issues
}

fn block_type_name(block: &Block) -> &'static str {
    match block {
        Block::Heading { .. } => "heading",
        Block::Paragraph { .. } => "paragraph",
        Block::List { .. } => "list",
        Block::Quote { .. } => "quote",
        Block::Code { .. } => "code",
        Block::Table { .. } => "table",
        Block::Image { .. } => "image",
        Block::Link { .. } => "link",
        Block::Divider => "divider",
        Block::Callout { .. } => "callout",
        Block::Unsupported => "unsupported",
    }
}

fn page_profile(
    profile_name: &str,
    region_name: &str,
) -> Result<(&'static util::LoraProfile, &'static util::Region)> {
    let profile = util::PROFILES
        .iter()
        .find(|profile| profile.name.eq_ignore_ascii_case(profile_name))
        .ok_or_else(|| {
            anyhow::anyhow!(
                "unknown profile '{profile_name}' (expected one of {})",
                util::PROFILES
                    .iter()
                    .map(|profile| profile.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        })?;
    let region = util::region(region_name).ok_or_else(|| {
        anyhow::anyhow!(
            "unknown region '{region_name}' (expected one of {})",
            util::REGIONS
                .iter()
                .map(|region| region.name)
                .collect::<Vec<_>>()
                .join(", ")
        )
    })?;
    util::validate_profile(region, profile).with_context(|| {
        format!(
            "profile {} is not legal in region {region_name}",
            profile.name
        )
    })?;
    Ok((profile, region))
}

fn encoding_label(encoding: PageEncoding) -> &'static str {
    match encoding {
        PageEncoding::Cbor => "canonical CBOR",
        PageEncoding::Json => "JSON",
    }
}

fn encoding_for(path: &Path, bytes: &[u8]) -> PageEncoding {
    match path.extension().and_then(|extension| extension.to_str()) {
        Some("json") => PageEncoding::Json,
        Some("cbor") => PageEncoding::Cbor,
        _ if bytes
            .iter()
            .find(|byte| !byte.is_ascii_whitespace())
            .is_some_and(|byte| *byte == b'{') =>
        {
            PageEncoding::Json
        }
        _ => PageEncoding::Cbor,
    }
}

fn parse_standalone_page(path: &Path, bytes: &[u8]) -> Result<Page> {
    let encoding = encoding_for(path, bytes);
    let parsed = match encoding {
        PageEncoding::Json => Page::from_json(bytes),
        PageEncoding::Cbor => Page::from_cbor(bytes),
    };
    match parsed {
        Ok(page) => Ok(page),
        Err(error) => {
            let diagnostics = page_parse_diagnostics(bytes, encoding);
            let detail = if diagnostics.is_empty() {
                String::new()
            } else {
                format!("\n  {}", diagnostics.join("\n  "))
            };
            Err(anyhow::anyhow!(
                "{}: not a valid OMPage {} document: {error}{detail}",
                path.display(),
                encoding_label(encoding)
            ))
        }
    }
}

/// Name the offending block(s) when the reader rejects a raw document, so the error is a fix
/// instruction rather than a codec dump. Unknown block types are tolerated by the reader and are
/// reported later by [`page_issues`] on the decoded page.
fn page_parse_diagnostics(bytes: &[u8], encoding: PageEncoding) -> Vec<String> {
    let value = match encoding {
        PageEncoding::Json => serde_json::from_slice::<Value>(bytes).ok(),
        PageEncoding::Cbor => cbor_from_bytes::<Value>(bytes).ok(),
    };
    let Some(value) = value else {
        return Vec::new();
    };
    let mut diagnostics = Vec::new();
    if let Some(version) = value.get("v").and_then(Value::as_u64)
        && version != 1
    {
        diagnostics.push(format!(
            "document format v{version} is not supported (this app implements v1); refusing to guess"
        ));
        return diagnostics;
    }
    let Some(blocks) = value.get("blocks").and_then(Value::as_array) else {
        diagnostics.push("document has no blocks array".to_string());
        return diagnostics;
    };
    if blocks.len() > limits::MAX_BLOCKS_PER_PAGE {
        diagnostics.push(format!(
            "page has {} blocks, over the limit of {}",
            blocks.len(),
            limits::MAX_BLOCKS_PER_PAGE
        ));
    }
    for (index, block) in blocks.iter().enumerate() {
        let single = json!({ "v": 1, "blocks": [block] });
        let encoded = match encoding {
            PageEncoding::Json => serde_json::to_vec(&single).ok(),
            PageEncoding::Cbor => Some(cbor_bytes(&single)),
        };
        let Some(encoded) = encoded else {
            continue;
        };
        match Page::decode(&encoded, encoding) {
            Ok(page) => {
                let kind = page
                    .blocks
                    .first()
                    .map(block_type_name)
                    .or_else(|| block.get("type").and_then(Value::as_str))
                    .unwrap_or("unknown");
                for issue in page.blocks.first().map(block_issues).unwrap_or_default() {
                    diagnostics.push(format!("block {index} ({kind}): {issue}"));
                }
            }
            Err(error) => {
                let kind = block
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("unknown");
                diagnostics.push(format!(
                    "block {index} ({kind}): {error}; limits: {}",
                    limits_hint(kind)
                ));
            }
        }
    }
    diagnostics
}

fn limits_hint(kind: &str) -> &'static str {
    match kind {
        "heading" => "level 1–4, text ≤ 120 characters",
        "paragraph" => "text ≤ 1000 characters",
        "list" => "≤ 20 items, each ≤ 200 characters",
        "quote" => "text ≤ 1000 characters, attribution ≤ 80",
        "code" => "text ≤ 2000 characters, lang ≤ 16",
        "table" => "2–4 columns, 1–16 rows, each cell ≤ 120 characters",
        "image" => {
            "alt ≤ 160 characters; the block must be listed in site.json assets with an image/png, \
             image/jpeg, image/webp or image/avif MIME and fit this profile's cap"
        }
        "link" => "text ≤ 80 characters; target must be a same-site path or om:// address",
        "divider" => "no fields",
        "callout" => "title ≤ 80 characters, text ≤ 500",
        _ => "unknown block types cannot be packed; use a v1 block type",
    }
}

/// One page built from authoring JSON, with its canonical bytes and content address.
struct BuiltPage {
    path: String,
    title: String,
    source: PathBuf,
    bytes: Vec<u8>,
    block: BlockId,
}

fn build_site_from_descriptor(
    dir: &Path,
    identity: Option<&Identity>,
    site_override: Option<SiteKey>,
    max_block_bytes: usize,
) -> Result<BuiltSite> {
    let descriptor = load_site_descriptor(dir)?;
    let signing_identity = identity
        .cloned()
        .or_else(|| descriptor.test_key.as_ref().map(Identity::from_seed));
    // Validation does not need a key: a descriptor without one gets a placeholder site key and
    // no envelope, and the caller reports that the manifest cannot be signed/verified offline.
    // Production packing passes the bridge authoring key as `site_override` and asks the bridge
    // for the signature afterwards (the seed never reaches this process).
    let site = signing_identity
        .as_ref()
        .map(SiteKey::from_identity)
        .or(site_override)
        .unwrap_or_else(|| SiteKey::from_bytes([0u8; 32]));
    let index = PagePath::parse(&descriptor.index).with_context(|| {
        format!(
            "{}: invalid index page path",
            dir.join("site.json").display()
        )
    })?;

    if descriptor.pages.len() > limits::MAX_PAGES_PER_SITE {
        bail!(
            "{}: {} pages, over the limit of {} pages per site",
            dir.join("site.json").display(),
            descriptor.pages.len(),
            limits::MAX_PAGES_PER_SITE
        );
    }
    if descriptor.assets.len() > limits::MAX_ASSETS_PER_SITE {
        bail!(
            "{}: {} image assets, over the limit of {} assets per site",
            dir.join("site.json").display(),
            descriptor.assets.len(),
            limits::MAX_ASSETS_PER_SITE
        );
    }

    let mut assets = Vec::with_capacity(descriptor.assets.len());
    let mut asset_entries = Vec::with_capacity(descriptor.assets.len());
    for (index_in_list, descriptor_asset) in descriptor.assets.iter().enumerate() {
        if !is_image_asset_mime(&descriptor_asset.mime) {
            bail!(
                "{}: assets[{index_in_list}].mime '{}' is not a supported OMPage image type \
                 (image/png, image/jpeg, image/webp or image/avif)",
                dir.join("site.json").display(),
                descriptor_asset.mime
            );
        }
        let source = safe_join(dir, &descriptor_asset.file).with_context(|| {
            format!(
                "{}: assets[{index_in_list}].file must be a relative path inside the site directory",
                dir.join("site.json").display()
            )
        })?;
        let bytes = std::fs::read(&source)
            .with_context(|| format!("reading image asset {}", source.display()))?;
        verify_block(&bytes, &descriptor_asset.block).with_context(|| {
            format!(
                "{}: assets[{index_in_list}] declares block {}, but the file bytes hash to {}; \
                 update the descriptor block or replace the image",
                dir.join("site.json").display(),
                descriptor_asset.block.to_hex(),
                block_id(&bytes).to_hex()
            )
        })?;
        if bytes.len() > max_block_bytes {
            bail!(
                "{}: image asset '{}' is {} B, over the {} B transport cap for this profile; \
                 downscale or recompress the image, or pack for a faster profile",
                source.display(),
                descriptor_asset.mime,
                bytes.len(),
                max_block_bytes
            );
        }
        let size = u32::try_from(bytes.len()).with_context(|| {
            format!(
                "{}: image asset is larger than 4 GiB (impossible under the schema limits)",
                source.display()
            )
        })?;
        asset_entries.push(AssetEntry {
            block: descriptor_asset.block,
            mime: descriptor_asset.mime.clone(),
            size,
        });
        assets.push(BuiltAsset {
            block: descriptor_asset.block,
            mime: descriptor_asset.mime.clone(),
            source,
            bytes,
        });
    }

    let mut pages = Vec::with_capacity(descriptor.pages.len());
    let mut entries = Vec::with_capacity(descriptor.pages.len());
    for (index_in_list, descriptor_page) in descriptor.pages.iter().enumerate() {
        let page_path = PagePath::parse(&descriptor_page.path).with_context(|| {
            format!(
                "{}: pages[{index_in_list}] has an invalid path",
                dir.join("site.json").display()
            )
        })?;
        let source = safe_join(dir, &descriptor_page.file).with_context(|| {
            format!(
                "{}: pages[{index_in_list}].file must be a relative path inside the site directory",
                dir.join("site.json").display()
            )
        })?;
        let bytes = std::fs::read(&source)
            .with_context(|| format!("reading authoring page {}", source.display()))?;
        let document = parse_standalone_page(&source, &bytes)?;
        report_page_issues(&source, &document)?;
        let block_bytes = document
            .to_cbor()
            .with_context(|| format!("encoding page {} as canonical CBOR", source.display()))?;
        let block = block_id(&block_bytes);
        entries.push(PageEntry {
            path: page_path,
            title: descriptor_page.title.clone(),
            block,
            size: u32::try_from(block_bytes.len()).with_context(|| {
                format!(
                    "{}: page is larger than 4 GiB (impossible under the schema limits)",
                    source.display()
                )
            })?,
        });
        pages.push(BuiltPage {
            path: descriptor_page.path.clone(),
            title: descriptor_page.title.clone(),
            source,
            bytes: block_bytes,
            block,
        });
    }

    let mut manifest = ManifestBody::new(
        site,
        descriptor.version,
        descriptor.updated_ms,
        index,
        entries,
    );
    manifest.assets = asset_entries;
    if let Some(channel) = descriptor.channel {
        manifest.channel = Some(ChannelHint::from_bytes(channel));
    }
    manifest
        .validate()
        .with_context(|| format!("{}: invalid manifest", dir.join("site.json").display()))?;
    for page in &pages {
        let document = Page::from_cbor(&page.bytes)
            .with_context(|| format!("re-reading packed page {}", page.source.display()))?;
        validate_pack(&document, &manifest, max_block_bytes)
            .with_context(|| format!("{}: not packable as a v0.9 page", page.source.display()))?;
    }
    let envelope = match signing_identity {
        Some(identity) => Some(manifest.sign(&identity).with_context(|| {
            format!("signing the manifest with the site key {}", site.to_hex())
        })?),
        None => None,
    };
    Ok(BuiltSite {
        descriptor,
        pages,
        assets,
        manifest,
        envelope,
    })
}

fn load_site_descriptor(dir: &Path) -> Result<SiteDescriptor> {
    let path = dir.join("site.json");
    let text = std::fs::read(&path).with_context(|| {
        format!(
            "reading {} (a site directory needs a site.json authoring descriptor)",
            path.display()
        )
    })?;
    let value: Value = serde_json::from_slice(&text)
        .with_context(|| format!("{}: invalid JSON", path.display()))?;
    let object = value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("{}: expected a JSON object", path.display()))?;
    let version = descriptor_u64(object, "version", &path)?;
    let updated_ms = descriptor_u64(object, "updated_ms", &path)?;
    let index = descriptor_string(object, "index", &path)?;
    let assets_value = match object.get("assets") {
        None | Some(Value::Null) => Vec::new(),
        Some(Value::Array(assets)) => assets.clone(),
        Some(_) => bail!(
            "{}: assets must be an array of image asset objects",
            path.display()
        ),
    };
    let mut assets = Vec::with_capacity(assets_value.len());
    for (index_in_list, asset) in assets_value.iter().enumerate() {
        let asset = asset.as_object().ok_or_else(|| {
            anyhow::anyhow!(
                "{}: assets[{index_in_list}] must be a JSON object",
                path.display()
            )
        })?;
        let block_hex = descriptor_string(asset, "block", &path)?;
        let block = BlockId::from_hex(&block_hex).with_context(|| {
            format!(
                "{}: assets[{index_in_list}].block must be the 64-hex SHA-256 of the image file",
                path.display()
            )
        })?;
        assets.push(SiteAssetDescriptor {
            block,
            mime: descriptor_string(asset, "mime", &path)?,
            file: descriptor_string(asset, "file", &path)?,
        });
    }
    let pages_value = object
        .get("pages")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("{}: missing a pages array", path.display()))?;
    let mut pages = Vec::with_capacity(pages_value.len());
    for (index_in_list, page) in pages_value.iter().enumerate() {
        let page = page.as_object().ok_or_else(|| {
            anyhow::anyhow!(
                "{}: pages[{index_in_list}] must be a JSON object",
                path.display()
            )
        })?;
        pages.push(SitePageDescriptor {
            path: descriptor_string(page, "path", &path)?,
            title: descriptor_string(page, "title", &path)?,
            file: descriptor_string(page, "file", &path)?,
        });
    }

    let test_key = match object.get("test_key") {
        None | Some(Value::Null) => None,
        Some(Value::Object(test_key)) => {
            let seed_hex = test_key
                .get("seed_hex")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    anyhow::anyhow!("{}: test_key.seed_hex must be a hex string", path.display())
                })?;
            let seed = hex_decode(seed_hex).with_context(|| {
                format!("{}: test_key.seed_hex is not hexadecimal", path.display())
            })?;
            let seed: [u8; 32] = seed.try_into().map_err(|_| {
                anyhow::anyhow!(
                    "{}: test_key.seed_hex must be 32 bytes (64 hex characters)",
                    path.display()
                )
            })?;
            Some(seed)
        }
        Some(_) => {
            return Err(anyhow::anyhow!(
                "{}: test_key must be a JSON object with seed_hex",
                path.display()
            ));
        }
    };
    let test_key_warning = object
        .get("test_key")
        .and_then(Value::as_object)
        .and_then(|test_key| test_key.get("warning"))
        .and_then(Value::as_str)
        .map(str::to_owned);
    let channel = match object.get("channel") {
        None | Some(Value::Null) => None,
        Some(Value::String(hex)) => {
            let bytes = hex_decode(hex).with_context(|| {
                format!("{}: channel must be 16 hex characters", path.display())
            })?;
            Some(bytes.try_into().map_err(|_| {
                anyhow::anyhow!(
                    "{}: channel must be an 8-byte channel id (16 hex characters)",
                    path.display()
                )
            })?)
        }
        Some(_) => {
            return Err(anyhow::anyhow!(
                "{}: channel must be a 16-character hex string",
                path.display()
            ));
        }
    };
    Ok(SiteDescriptor {
        version,
        updated_ms,
        index,
        channel,
        test_key,
        test_key_warning,
        pages,
        assets,
    })
}

fn descriptor_u64(object: &serde_json::Map<String, Value>, key: &str, path: &Path) -> Result<u64> {
    object
        .get(key)
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow::anyhow!("{}: {key} must be a non-negative integer", path.display()))
}

fn descriptor_string(
    object: &serde_json::Map<String, Value>,
    key: &str,
    path: &Path,
) -> Result<String> {
    object
        .get(key)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| anyhow::anyhow!("{}: {key} must be a string", path.display()))
}

/// Resolve a descriptor-relative path, refusing absolute paths and `..` traversal.
fn safe_join(base: &Path, relative: &str) -> Result<PathBuf> {
    let candidate = Path::new(relative);
    if candidate.is_absolute()
        || candidate.components().any(|component| {
            matches!(
                component,
                std::path::Component::ParentDir
                    | std::path::Component::RootDir
                    | std::path::Component::Prefix(_)
            )
        })
    {
        bail!("path '{relative}' must stay inside the site directory");
    }
    Ok(base.join(candidate))
}

/// Fetch the bridge authoring site key for production `pages pack`.
///
/// Only the Ed25519 public key is requested. The bridge signs later; this process never sees or
/// reads the identity seed. A missing bridge is a clear, actionable failure (never a silent
/// fallback to an offline key format that does not exist in v0.8).
async fn fetch_authoring_site_key(cli: &Cli) -> Result<SiteKey> {
    let token = resolve_token(cli)?;
    let base = api_base(cli);
    let value = http_json("GET", &base, "/api/pages/authoring-key", &token, None)
        .await
        .with_context(|| {
            format!(
                "cannot sign this site: site.json has no TEST-ONLY test_key and the bridge \
                 authoring key at {base} is unavailable. Start the bridge \
                 (`openmesh-bridge --demo`) and retry, or pass --api/--token pointing at a \
                 running bridge. The bridge node identity is the authoring key; never put a \
                 production seed in site.json."
            )
        })?;
    let algorithm = value
        .get("algorithm")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if algorithm != "ed25519" {
        bail!(
            "bridge authoring key uses unsupported algorithm '{algorithm}' (expected ed25519); \
             upgrade the bridge or use the checked-in TEST-ONLY fixture key for offline tests"
        );
    }
    let key = value
        .get("site_key")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("bridge authoring key response has no site_key"))?;
    SiteKey::from_hex(key).context("bridge authoring key response is not a 64-hex site key")
}

/// Ask the bridge to sign the canonical manifest body and rebuild the envelope locally.
///
/// The response also carries `envelope`; it is parsed and verified against the bridge site key so
/// a misbehaving or stale bridge cannot make `pages pack` emit a bundle that `pages publish`
/// would later reject.
async fn sign_manifest_via_bridge(cli: &Cli, manifest: &ManifestBody) -> Result<ManifestEnvelope> {
    let token = resolve_token(cli)?;
    let base = api_base(cli);
    let body_bytes = manifest.canonical_bytes();
    let request = json!({
        "confirm": true,
        "manifest_body": base64_encode(&body_bytes),
    });
    let value = http_json("POST", &base, "/api/pages/sign", &token, Some(request))
        .await
        .with_context(|| {
            format!(
                "the bridge at {base} could not sign the page manifest (POST /api/pages/sign); \
                 check that the bridge is running with the same identity and that this CLI token \
                 is valid"
            )
        })?;
    let returned_key = value
        .get("site_key")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("bridge sign response has no site_key"))?;
    let returned_key = SiteKey::from_hex(returned_key)
        .context("bridge sign response site_key is not a 64-hex site key")?;
    if returned_key != manifest.site {
        bail!(
            "bridge sign response is for site {}, but the packed manifest is for {}; the bridge \
             identity changed while packing",
            returned_key.to_hex(),
            manifest.site.to_hex()
        );
    }
    let signature = value
        .get("signature")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("bridge sign response has no signature"))?;
    let signature = base64_decode(signature).context("bridge signature is not base64")?;
    if signature.len() != 64 {
        bail!("bridge signature is {} bytes, expected 64", signature.len());
    }
    let envelope = value
        .get("envelope")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("bridge sign response has no envelope"))?;
    let envelope_bytes = base64_decode(envelope).context("bridge envelope is not base64")?;
    let parsed = ManifestEnvelope::from_bytes(&envelope_bytes)
        .context("bridge envelope is not a canonical manifest envelope")?;
    if parsed.body != body_bytes {
        bail!("bridge envelope body differs from the canonical manifest body that was signed");
    }
    if parsed.sig[..] != signature[..] {
        bail!("bridge signature field does not match the returned manifest envelope");
    }
    let verified = verify_manifest(&envelope_bytes, &manifest.site)
        .context("bridge returned an invalid manifest signature")?;
    if verified.body.canonical_bytes() != body_bytes {
        bail!("bridge returned a manifest body that does not round-trip canonically");
    }
    Ok(parsed)
}

/// Sign the target manifest: the checked-in TEST-ONLY key path or the bridge authoring key.
///
/// Shared by `pages pack` and `pages pack --delta-from` so both produce the same signed v1
/// manifest (no new signing domain, pages-deltas.md §5).
async fn sign_target_manifest(
    cli: &Cli,
    site_dir: &Path,
    descriptor: &SiteDescriptor,
    mut manifest: ManifestBody,
    envelope: Option<ManifestEnvelope>,
) -> Result<(ManifestBody, ManifestEnvelope)> {
    let envelope = match envelope {
        Some(envelope) => {
            // Checked-in TEST-ONLY fixture path: deterministic and fully offline.
            if !descriptor
                .test_key_warning
                .as_deref()
                .unwrap_or("")
                .contains("TEST")
            {
                bail!(
                    "{}: test_key.warning must contain \"TEST\". Offline signing is limited to \
                     the documented TEST-ONLY fixture key; a production seed must never be \
                     smuggled in through site.json.",
                    site_dir.join("site.json").display()
                );
            }
            envelope
        }
        None => {
            // Production authoring: the bridge node identity is the authoring key (ADR-0013
            // §9 item 6). Ask the bridge for its public site key, then for a signature over the
            // canonical body. Nothing here reads identity files or a seed.
            let site = fetch_authoring_site_key(cli).await?;
            manifest.site = site;
            manifest.validate().with_context(|| {
                format!(
                    "{}: the bridge authoring key yields an invalid manifest",
                    site_dir.join("site.json").display()
                )
            })?;
            sign_manifest_via_bridge(cli, &manifest).await?
        }
    };
    Ok((manifest, envelope))
}

async fn pages_pack(
    cli: &Cli,
    site_dir: &Path,
    out: &Path,
    profile_name: &str,
    region_name: &str,
) -> Result<u8> {
    if !site_dir.is_dir() {
        bail!(
            "{}: site directory does not exist (expected site.json and its page files)",
            site_dir.display()
        );
    }
    let (profile, region) = page_profile(profile_name, region_name)?;
    let cap = util::max_attachment_bytes(profile, region);
    let BuiltSite {
        descriptor,
        pages,
        assets,
        manifest,
        envelope,
    } = build_site_from_descriptor(site_dir, None, None, cap)?;
    let (manifest, envelope) =
        sign_target_manifest(cli, site_dir, &descriptor, manifest, envelope).await?;

    for page in &pages {
        if page.bytes.len() > cap {
            bail!(
                "{}: page '{}' is {} B, over the {} B transport cap for profile {} in {}; \
                 trim the page, remove blocks, or pack for a faster profile",
                page.source.display(),
                page.path,
                page.bytes.len(),
                cap,
                profile.name,
                region.name
            );
        }
    }
    for asset in &assets {
        if asset.bytes.len() > cap {
            bail!(
                "{}: image asset ({}) is {} B, over the {} B transport cap for profile {} in {}; \
                 downscale or recompress the image, or pack for a faster profile",
                asset.source.display(),
                asset.mime,
                asset.bytes.len(),
                cap,
                profile.name,
                region.name
            );
        }
    }
    if envelope.size() > limits::MAX_MANIFEST_ENVELOPE_BYTES {
        bail!(
            "manifest envelope is {} B, over the hard limit of {} B; remove or shorten page \
             titles/paths",
            envelope.size(),
            limits::MAX_MANIFEST_ENVELOPE_BYTES
        );
    }

    let manifest_bytes = envelope.to_bytes();
    let mut seen = std::collections::HashSet::new();
    let mut block_values = Vec::with_capacity(pages.len() + assets.len());
    for page in &pages {
        if !seen.insert(page.block) {
            continue;
        }
        block_values.push(json!({
            "block": page.block.to_hex(),
            "mime": MIME_PAGE_CBOR,
            "size": page.bytes.len(),
            "bytes": hex_encode(&page.bytes),
        }));
    }
    for asset in &assets {
        if !seen.insert(asset.block) {
            continue;
        }
        block_values.push(json!({
            "block": asset.block.to_hex(),
            "mime": asset.mime,
            "size": asset.bytes.len(),
            "bytes": hex_encode(&asset.bytes),
        }));
    }
    let bundle = json!({
        "v": BUNDLE_FORMAT_VERSION,
        "kind": "openmesh-page-bundle",
        "site": manifest.site.to_hex(),
        "version": manifest.version,
        "profile": profile.name,
        "manifest": hex_encode(&manifest_bytes),
        "blocks": block_values,
    });
    let bundle_bytes = cbor_bytes(&bundle);
    std::fs::write(out, &bundle_bytes)
        .with_context(|| format!("writing bundle {}", out.display()))?;

    println!(
        "packed site {} v{} ({} page(s), {} image asset(s), index '{}') for {} / {}",
        manifest.site.to_hex(),
        manifest.version,
        manifest.pages.len(),
        manifest.assets.len(),
        manifest.index,
        profile.name,
        region.name
    );
    println!(
        "manifest body {} B, envelope {} B ({}), target ≤ {} B",
        manifest.canonical_bytes().len(),
        envelope.size(),
        envelope.envelope_id().to_hex(),
        limits::MANIFEST_TARGET_BYTES
    );
    for page in &pages {
        println!(
            "  {:<12} {:>6}  {}  {}",
            page.path,
            util::format_bytes(page.bytes.len()),
            page.block.to_hex(),
            page.title
        );
    }
    for asset in &assets {
        println!(
            "  image        {:>6}  {}  {} ({})",
            util::format_bytes(asset.bytes.len()),
            asset.block.to_hex(),
            asset.mime,
            asset.source.display()
        );
    }
    println!(
        "bundle {} ({}), id {} -> {}",
        util::format_bytes(bundle_bytes.len()),
        MIME_PAGE_BUNDLE_CBOR,
        block_id(&bundle_bytes).to_hex(),
        out.display()
    );
    if descriptor.test_key_warning.is_some() || descriptor.test_key.is_some() {
        eprintln!(
            "warning: this bundle was signed with the TEST-ONLY key from site.json; never use it \
             for a real site"
        );
    }
    Ok(0)
}

/// Pack a v0.9 page delta (`--delta-from`): the signed target manifest plus exactly the changed
/// page blocks, bound to the verified base version.
///
/// This is the authoring half of pages-deltas.md §8.4: it loads and verifies the base `.ompb`,
/// packs the target deterministically through the same signing path as [`pages_pack`], diffs the
/// two manifests with [`VersionManifest`], and writes canonical delta CBOR (`.ompd`,
/// [`MIME_PAGE_DELTA_CBOR`]). It refuses a non-newer target and any update that would need an
/// asset/image block; a delta has no signature of its own and adds no signing domain.
async fn pages_pack_delta(
    cli: &Cli,
    site_dir: &Path,
    out: &Path,
    base_path: &Path,
    profile_name: &str,
    region_name: &str,
) -> Result<u8> {
    if !site_dir.is_dir() {
        bail!(
            "{}: site directory does not exist (expected site.json and its page files)",
            site_dir.display()
        );
    }
    let (profile, region) = page_profile(profile_name, region_name)?;
    let cap = util::max_attachment_bytes(profile, region);
    let (base_bundle, base) = load_verified_base(base_path)?;
    let BuiltSite {
        descriptor,
        pages,
        manifest,
        envelope,
        ..
    } = build_site_from_descriptor(site_dir, None, None, cap)?;
    let (manifest, envelope) =
        sign_target_manifest(cli, site_dir, &descriptor, manifest, envelope).await?;

    for page in &pages {
        if page.bytes.len() > cap {
            bail!(
                "{}: page '{}' is {} B, over the {} B transport cap for profile {} in {}; \
                 trim the page, remove blocks, or pack for a faster profile",
                page.source.display(),
                page.path,
                page.bytes.len(),
                cap,
                profile.name,
                region.name
            );
        }
    }
    if envelope.size() > limits::MAX_MANIFEST_ENVELOPE_BYTES {
        bail!(
            "manifest envelope is {} B, over the hard limit of {} B; remove or shorten page \
             titles/paths",
            envelope.size(),
            limits::MAX_MANIFEST_ENVELOPE_BYTES
        );
    }

    let manifest_bytes = envelope.to_bytes();
    let target = verify_manifest(&manifest_bytes, &manifest.site)
        .context("the packed target manifest does not verify against its site key")?;
    if target.body.site != base.body.site {
        bail!(
            "the target site {} is not the base bundle's site {}; a delta cannot change the site \
             key",
            target.body.site.to_hex(),
            base.body.site.to_hex()
        );
    }
    if target.body.version <= base.body.version {
        bail!(
            "target site version {} is not newer than the base bundle version {}; a page delta \
             only moves a cached site forward (rollback refused). Bump site.json version and \
             pack again.",
            target.body.version,
            base.body.version
        );
    }
    if target.body.assets != base.body.assets {
        bail!(
            "the update from v{} to v{} changes the site's image asset list ({} -> {} assets). \
             v0.9 page deltas are page-level only and never carry asset/image blocks; publish \
             the full target site instead (a full `.ompb` bundle with the manifest and every \
             image block).",
            base.body.version,
            target.body.version,
            base.body.assets.len(),
            target.body.assets.len()
        );
    }

    let diff = VersionManifest::diff(&base.body, &target.body);
    let page_blocks: std::collections::HashSet<BlockId> =
        target.body.pages.iter().map(|entry| entry.block).collect();
    if let Some(block) = diff
        .carried_blocks
        .iter()
        .find(|block| !page_blocks.contains(block))
    {
        bail!(
            "the update from v{} to v{} would carry block {}, which the target manifest \
             references only as an asset/image block. v0.9 page deltas are page-level only; \
             send the full target manifest and the asset block instead.",
            base.body.version,
            target.body.version,
            block.to_hex()
        );
    }

    let mut carried = Vec::with_capacity(diff.carried_blocks.len());
    for block in &diff.carried_blocks {
        let page = pages.iter().find(|page| page.block == *block).ok_or_else(|| {
            anyhow::anyhow!(
                "the target manifest references block {} but the packed target has no page with \
                 those bytes; refusing to emit an incomplete delta",
                block.to_hex()
            )
        })?;
        carried.push(
            DeltaBlock::new(page.bytes.clone())
                .with_context(|| format!("page '{}' does not fit a page delta", page.path))?,
        );
    }
    let delta = PageDelta::from_manifests(&base, &target, carried).with_context(|| {
        format!(
            "cannot build a delta from v{} to v{} for site {}",
            base.body.version,
            target.body.version,
            target.body.site.to_hex()
        )
    })?;
    let delta_bytes = delta
        .canonical_bytes()
        .context("encoding the canonical page delta")?;
    if delta_bytes.len() > cap {
        bail!(
            "the delta envelope is {} B, over the {} B transport cap for profile {} in {}; send \
             the full target manifest and the changed blocks as ordinary resources, or pack for \
             a faster profile",
            delta_bytes.len(),
            cap,
            profile.name,
            region.name
        );
    }

    // Self-check exactly what a receiver will do: the delta must apply to this base bundle and
    // must carry no more and no less than the target's new page blocks.
    let cached_blocks: Vec<BlockId> = base_bundle.blocks.iter().map(|block| block.block).collect();
    let applied = delta
        .apply(&base.body.site, &base, &cached_blocks)
        .context("the packed delta does not apply to the base bundle it was built from")?;
    std::fs::write(out, &delta_bytes)
        .with_context(|| format!("writing page delta {}", out.display()))?;

    println!(
        "packed page delta site {} v{} -> v{} ({} updated, {} added, {} removed page(s))",
        target.body.site.to_hex(),
        base.body.version,
        target.body.version,
        applied.version.updated.len(),
        applied.version.added.len(),
        applied.version.removed.len()
    );
    println!(
        "base {}: v{}, manifest envelope {}, {} block(s), body {}",
        base_path.display(),
        base.body.version,
        util::format_bytes(base_bundle.manifest_bytes.len()),
        base_bundle.blocks.len(),
        base.body_hash.to_hex()
    );
    for block in &delta.blocks {
        match target
            .body
            .pages
            .iter()
            .find(|entry| entry.block == block.block)
        {
            Some(entry) => println!(
                "  carried {:>6}  {}  {}",
                util::format_bytes(block.bytes.len()),
                block.block.to_hex(),
                entry.path
            ),
            None => println!(
                "  carried {:>6}  {}",
                util::format_bytes(block.bytes.len()),
                block.block.to_hex()
            ),
        }
    }
    println!(
        "  reused  {} block(s) already in the base; {} stale block(s) after the swap",
        applied.version.reused_blocks.len(),
        applied.version.stale_blocks.len()
    );
    for block in applied.stale_blocks() {
        println!(
            "  stale           {}  (evictable after the swap)",
            block.to_hex()
        );
    }
    println!(
        "delta {} ({}), id {}, embedded target manifest {}",
        util::format_bytes(delta_bytes.len()),
        MIME_PAGE_DELTA_CBOR,
        delta.id()?.to_hex(),
        util::format_bytes(delta.manifest.len())
    );

    let carried_payload: usize = delta.blocks.iter().map(|block| block.bytes.len()).sum();
    let overhead = delta_bytes
        .len()
        .saturating_sub(carried_payload + delta.manifest.len());
    let full_transfer = delta.manifest.len()
        + target
            .body
            .pages
            .iter()
            .map(|entry| entry.size as usize)
            .sum::<usize>()
        + target
            .body
            .assets
            .iter()
            .map(|entry| entry.size as usize)
            .sum::<usize>();
    let saving = full_transfer.saturating_sub(delta_bytes.len());
    let percent = saving
        .saturating_mul(100)
        .checked_div(full_transfer)
        .unwrap_or(0);
    let in_band = (TYPICAL_DELTA_PAYLOAD_MIN_BYTES..=TYPICAL_DELTA_PAYLOAD_MAX_BYTES)
        .contains(&carried_payload);
    println!(
        "carried payload {} B vs envelope {} B: manifest {} B + carried {} B + overhead {} B",
        carried_payload,
        delta_bytes.len(),
        delta.manifest.len(),
        carried_payload,
        overhead
    );
    println!(
        "full v{} transfer {} ({} B) -> saving {} ({} B, ~{} %); carried payload {} the {}-{} B \
         typical band, whole envelope {} 1 KiB",
        target.body.version,
        util::format_bytes(full_transfer),
        full_transfer,
        util::format_bytes(saving),
        saving,
        percent,
        if in_band { "is within" } else { "is outside" },
        TYPICAL_DELTA_PAYLOAD_MIN_BYTES,
        TYPICAL_DELTA_PAYLOAD_MAX_BYTES,
        if delta_bytes.len() < 1024 {
            "is under"
        } else {
            "is over"
        }
    );
    println!(
        "delta envelope {} B, hard max {} B; profile cap {} B ({} / {})",
        delta_bytes.len(),
        delta_limits::MAX_DELTA_BYTES,
        cap,
        profile.name,
        region.name
    );
    if descriptor.test_key_warning.is_some() || descriptor.test_key.is_some() {
        eprintln!(
            "warning: this delta was signed with the TEST-ONLY key from site.json; never use it \
             for a real site"
        );
    }
    println!("delta -> {}", out.display());
    Ok(0)
}

/// Checked-in packed-site path for one image asset.
///
/// The fixture layout is `assets/<content-address>.<extension>` (extension from the signed MIME),
/// so a packed directory can be reviewed without trusting a human file name. A plain
/// `assets/<content-address>` file is also accepted for tooling that omits extensions.
fn asset_file_path(dir: &Path, block: &BlockId, mime: &str) -> PathBuf {
    let extension = match mime
        .split(';')
        .next()
        .unwrap_or(mime)
        .trim()
        .to_ascii_lowercase()
        .as_str()
    {
        "image/png" => "png",
        "image/jpeg" => "jpg",
        "image/webp" => "webp",
        "image/avif" => "avif",
        _ => "bin",
    };
    let with_extension = dir
        .join("assets")
        .join(format!("{}.{extension}", block.to_hex()));
    if with_extension.is_file() {
        return with_extension;
    }
    dir.join("assets").join(block.to_hex())
}

fn validate_packed_site(dir: &Path, cap: Option<usize>) -> Result<Vec<String>> {
    let envelope_path = dir.join("manifest-envelope.cbor");
    let envelope_bytes = std::fs::read(&envelope_path)
        .with_context(|| format!("reading {}", envelope_path.display()))?;
    let envelope = ManifestEnvelope::from_bytes(&envelope_bytes)
        .with_context(|| format!("{}: not a manifest envelope", envelope_path.display()))?;
    let body: ManifestBody = cbor_from_bytes(&envelope.body).with_context(|| {
        format!(
            "{}: manifest body is not valid CBOR",
            envelope_path.display()
        )
    })?;
    let verified = verify_manifest(&envelope_bytes, &body.site).with_context(|| {
        format!(
            "{}: manifest signature/body check failed",
            envelope_path.display()
        )
    })?;
    let expected_path = dir.join("expected.json");
    if expected_path.is_file() {
        let expected: Value = serde_json::from_slice(
            &std::fs::read(&expected_path)
                .with_context(|| format!("reading {}", expected_path.display()))?,
        )
        .with_context(|| format!("{}: invalid JSON", expected_path.display()))?;
        check_expected_manifest(
            &expected,
            &verified.body,
            &verified.body_bytes,
            &envelope_bytes,
            &expected_path,
        )?;
    }

    let mut lines = Vec::new();
    for page in &verified.body.pages {
        let block_path = dir.join("blocks").join(format!("{}.cbor", page.path));
        let block_bytes = std::fs::read(&block_path).with_context(|| {
            format!(
                "{}: manifest references page '{}' but its block file is missing",
                block_path.display(),
                page.path
            )
        })?;
        verify_block(&block_bytes, &page.block).with_context(|| {
            format!(
                "{}: bytes do not match the manifest block {} for page '{}'",
                block_path.display(),
                page.block.to_hex(),
                page.path
            )
        })?;
        if block_bytes.len() != page.size as usize {
            bail!(
                "{}: block is {} B but the manifest records {} B for page '{}'",
                block_path.display(),
                block_bytes.len(),
                page.size,
                page.path
            );
        }
        if let Some(cap) = cap
            && block_bytes.len() > cap
        {
            bail!(
                "{}: block is {} B, over the transport cap of {} B for this profile; trim the \
                 page or choose a faster profile",
                block_path.display(),
                block_bytes.len(),
                cap
            );
        }
        let document = Page::from_cbor(&block_bytes).with_context(|| {
            format!(
                "{}: not a canonical-CBOR OMPage document",
                block_path.display()
            )
        })?;
        let issues = page_issues(&document);
        if !issues.is_empty() {
            bail!(
                "{}: {} problem(s)\n  {}",
                block_path.display(),
                issues.len(),
                issues.join("\n  ")
            );
        }
        validate_pack(
            &document,
            &verified.body,
            cap.unwrap_or(limits::MAX_IMAGE_ASSET_BYTES),
        )
        .with_context(|| format!("{}: not a v0.9 page block", block_path.display()))?;
        lines.push(format!(
            "  {:<12} {:>6}  {}  {}",
            page.path,
            util::format_bytes(block_bytes.len()),
            page.block.to_hex(),
            page.title
        ));
    }
    for asset in &verified.body.assets {
        let asset_path = asset_file_path(dir, &asset.block, &asset.mime);
        let asset_bytes = std::fs::read(&asset_path).with_context(|| {
            format!(
                "{}: manifest references image asset {} but its file is missing",
                asset_path.display(),
                asset.block.to_hex()
            )
        })?;
        verify_block(&asset_bytes, &asset.block).with_context(|| {
            format!(
                "{}: bytes do not match the manifest image block {}",
                asset_path.display(),
                asset.block.to_hex()
            )
        })?;
        if asset_bytes.len() != asset.size as usize {
            bail!(
                "{}: image asset is {} B but the manifest records {} B",
                asset_path.display(),
                asset_bytes.len(),
                asset.size
            );
        }
        if let Some(cap) = cap
            && asset_bytes.len() > cap
        {
            bail!(
                "{}: image asset is {} B, over the transport cap of {} B for this profile; \
                 downscale or recompress it, or use a faster profile",
                asset_path.display(),
                asset_bytes.len(),
                cap
            );
        }
        lines.push(format!(
            "  image        {:>6}  {}  {}  {}",
            util::format_bytes(asset_bytes.len()),
            asset.block.to_hex(),
            asset.mime,
            asset_path.display()
        ));
    }
    lines.insert(
        0,
        format!(
            "packed site: site {} v{}, index '{}', {} page(s), {} image asset(s), manifest {} B",
            verified.body.site.to_hex(),
            verified.body.version,
            verified.body.index,
            verified.body.pages.len(),
            verified.body.assets.len(),
            envelope_bytes.len()
        ),
    );
    Ok(lines)
}

fn check_expected_manifest(
    expected: &Value,
    body: &ManifestBody,
    body_bytes: &[u8],
    envelope_bytes: &[u8],
    path: &Path,
) -> Result<()> {
    let expected_site = expected.get("site").and_then(Value::as_str);
    if let Some(site) = expected_site
        && site != body.site.to_hex()
    {
        bail!(
            "{}: site {} does not match the signed manifest site {}",
            path.display(),
            site,
            body.site.to_hex()
        );
    }
    if let Some(version) = expected.get("version").and_then(Value::as_u64)
        && version != body.version
    {
        bail!(
            "{}: version {} does not match the signed manifest version {}",
            path.display(),
            version,
            body.version
        );
    }
    if let Some(index) = expected.get("index").and_then(Value::as_str)
        && index != body.index.as_str()
    {
        bail!(
            "{}: index '{}' does not match the signed manifest index '{}'",
            path.display(),
            index,
            body.index
        );
    }
    if let Some(size) = expected
        .get("manifest_envelope_size")
        .and_then(Value::as_u64)
        && size as usize != envelope_bytes.len()
    {
        bail!(
            "{}: manifest_envelope_size {} does not match {} B",
            path.display(),
            size,
            envelope_bytes.len()
        );
    }
    if let Some(hash) = expected
        .get("manifest_envelope_sha256")
        .and_then(Value::as_str)
        && hash != block_id(envelope_bytes).to_hex()
    {
        bail!(
            "{}: manifest_envelope_sha256 {} does not match {}",
            path.display(),
            hash,
            block_id(envelope_bytes).to_hex()
        );
    }
    if let Some(hash) = expected.get("manifest_body_sha256").and_then(Value::as_str)
        && hash != block_id(body_bytes).to_hex()
    {
        bail!(
            "{}: manifest_body_sha256 {} does not match {}",
            path.display(),
            hash,
            block_id(body_bytes).to_hex()
        );
    }
    if let Some(expected_assets) = expected.get("assets").and_then(Value::as_array) {
        let actual = serde_json::to_value(&body.assets).context("asset entries serialize")?;
        if actual != Value::Array(expected_assets.clone()) {
            bail!(
                "{}: expected assets do not match the signed manifest asset list",
                path.display()
            );
        }
    }
    if let Some(expected_pages) = expected.get("pages").and_then(Value::as_array) {
        if expected_pages.len() != body.pages.len() {
            bail!(
                "{}: expected {} page(s), manifest has {}",
                path.display(),
                expected_pages.len(),
                body.pages.len()
            );
        }
        for (index, expected_page) in expected_pages.iter().enumerate() {
            let Some(entry) = body.pages.get(index) else {
                continue;
            };
            if let Some(expected_path) = expected_page.get("path").and_then(Value::as_str)
                && expected_path != entry.path.as_str()
            {
                bail!(
                    "{}: pages[{index}].path '{}' does not match manifest '{}'",
                    path.display(),
                    expected_path,
                    entry.path
                );
            }
            if let Some(expected_block) = expected_page.get("block").and_then(Value::as_str)
                && expected_block != entry.block.to_hex()
            {
                bail!(
                    "{}: pages[{index}].block '{}' does not match manifest '{}'",
                    path.display(),
                    expected_block,
                    entry.block.to_hex()
                );
            }
            if let Some(expected_size) = expected_page.get("size").and_then(Value::as_u64)
                && expected_size != entry.size as u64
            {
                bail!(
                    "{}: pages[{index}].size {} does not match manifest {}",
                    path.display(),
                    expected_size,
                    entry.size
                );
            }
        }
    }
    Ok(())
}

fn looks_like_bundle(value: &Value) -> bool {
    value.get("v").is_some()
        && value.get("manifest").and_then(Value::as_str).is_some()
        && value.get("blocks").and_then(Value::as_array).is_some()
}

fn try_parse_bundle_value(bytes: &[u8]) -> Option<Value> {
    let first = bytes.iter().find(|byte| !byte.is_ascii_whitespace())?;
    let value = if *first == b'{' {
        serde_json::from_slice::<Value>(bytes).ok()?
    } else {
        cbor_from_bytes::<Value>(bytes).ok()?
    };
    looks_like_bundle(&value).then_some(value)
}

fn validate_bundle_value(value: &Value, cap: Option<usize>) -> Result<LoadedBundle> {
    let object = value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("bundle must be a CBOR/JSON map"))?;
    let version = object
        .get("v")
        .and_then(Value::as_u64)
        .ok_or_else(|| anyhow::anyhow!("bundle is missing an integer v"))?;
    if version != BUNDLE_FORMAT_VERSION {
        bail!("unsupported bundle format v{version} (this CLI writes v{BUNDLE_FORMAT_VERSION})");
    }
    let manifest_hex = object
        .get("manifest")
        .and_then(Value::as_str)
        .ok_or_else(|| anyhow::anyhow!("bundle is missing a manifest hex string"))?;
    let manifest_bytes = hex_decode(manifest_hex).context("bundle manifest is not hex")?;
    let envelope = ManifestEnvelope::from_bytes(&manifest_bytes)
        .context("bundle manifest is not a valid manifest envelope")?;
    let body: ManifestBody =
        cbor_from_bytes(&envelope.body).context("bundle manifest body is not valid CBOR")?;
    let verified = verify_manifest(&manifest_bytes, &body.site)
        .context("bundle manifest signature/body check failed")?;
    if let Some(site) = object.get("site").and_then(Value::as_str)
        && site != verified.body.site.to_hex()
    {
        bail!(
            "bundle site '{site}' does not match the signed manifest site {}",
            verified.body.site.to_hex()
        );
    }
    if let Some(version) = object.get("version").and_then(Value::as_u64)
        && version != verified.body.version
    {
        bail!(
            "bundle version {version} does not match the signed manifest version {}",
            verified.body.version
        );
    }
    let profile = object
        .get("profile")
        .and_then(Value::as_str)
        .map(str::to_owned);

    let block_values = object
        .get("blocks")
        .and_then(Value::as_array)
        .ok_or_else(|| anyhow::anyhow!("bundle is missing a blocks array"))?;
    let mut blocks = Vec::with_capacity(block_values.len());
    let mut seen = std::collections::HashSet::new();
    for (index, block) in block_values.iter().enumerate() {
        let block = block
            .as_object()
            .ok_or_else(|| anyhow::anyhow!("bundle blocks[{index}] must be an object"))?;
        let block_hex = block
            .get("block")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("bundle blocks[{index}].block must be hex"))?;
        let expected = BlockId::from_hex(block_hex)
            .with_context(|| format!("bundle blocks[{index}].block is not a block id"))?;
        let mime = block
            .get("mime")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("bundle blocks[{index}].mime must be a string"))?
            .to_owned();
        let bytes_hex = block
            .get("bytes")
            .and_then(Value::as_str)
            .ok_or_else(|| anyhow::anyhow!("bundle blocks[{index}].bytes must be hex"))?;
        let bytes = hex_decode(bytes_hex)
            .with_context(|| format!("bundle blocks[{index}].bytes is not hex"))?;
        if !seen.insert(expected) {
            bail!(
                "bundle blocks[{index}] duplicates block {}; each content address must appear once",
                expected.to_hex()
            );
        }
        if block_id(&bytes) != expected {
            bail!(
                "bundle blocks[{index}]: bytes hash to {}, not {}",
                block_id(&bytes).to_hex(),
                expected.to_hex()
            );
        }
        if let Some(size) = block.get("size").and_then(Value::as_u64)
            && size != bytes.len() as u64
        {
            bail!(
                "bundle blocks[{index}]: size {size} does not match {} B",
                bytes.len()
            );
        }
        blocks.push(BundleBlock {
            block: expected,
            mime,
            bytes,
        });
    }

    let mut referenced = std::collections::HashSet::new();
    for page in &verified.body.pages {
        referenced.insert(page.block);
        let block = blocks
            .iter()
            .find(|block| block.block == page.block)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "manifest references page '{}' block {} but the bundle does not contain it",
                    page.path,
                    page.block.to_hex()
                )
            })?;
        if let Some(cap) = cap
            && block.bytes.len() > cap
        {
            bail!(
                "page '{}' block is {} B, over the transport cap of {} B for this profile",
                page.path,
                block.bytes.len(),
                cap
            );
        }
        let encoding = PageEncoding::from_mime(&block.mime).with_context(|| {
            format!(
                "page '{}' block has MIME '{}', expected {} or {}",
                page.path,
                block.mime,
                PageEncoding::Cbor.mime(),
                PageEncoding::Json.mime()
            )
        })?;
        let document = Page::decode(&block.bytes, encoding).with_context(|| {
            format!(
                "page '{}' block does not decode as {}",
                page.path,
                encoding_label(encoding)
            )
        })?;
        let issues = page_issues(&document);
        if !issues.is_empty() {
            bail!(
                "page '{}' has {} problem(s)\n  {}",
                page.path,
                issues.len(),
                issues.join("\n  ")
            );
        }
        validate_pack(
            &document,
            &verified.body,
            cap.unwrap_or(limits::MAX_IMAGE_ASSET_BYTES),
        )
        .with_context(|| format!("page '{}' is not a v0.9 page block", page.path))?;
    }
    for asset in &verified.body.assets {
        referenced.insert(asset.block);
        let block = blocks
            .iter()
            .find(|block| block.block == asset.block)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "manifest references asset block {} but the bundle does not contain it",
                    asset.block.to_hex()
                )
            })?;
        if block.mime != asset.mime {
            bail!(
                "asset block {} MIME '{}' does not match the manifest '{}'",
                asset.block.to_hex(),
                block.mime,
                asset.mime
            );
        }
        if block.bytes.len() != asset.size as usize {
            bail!(
                "asset block {} is {} B but the manifest declares {} B",
                asset.block.to_hex(),
                block.bytes.len(),
                asset.size
            );
        }
        if let Some(cap) = cap
            && block.bytes.len() > cap
        {
            bail!(
                "asset block {} is {} B, over the transport cap of {} B for this profile",
                asset.block.to_hex(),
                block.bytes.len(),
                cap
            );
        }
    }
    if let Some(extra) = blocks
        .iter()
        .find(|block| !referenced.contains(&block.block))
    {
        bail!(
            "bundle contains unreferenced block {}; a bundle carries only manifest-referenced \
             blocks",
            extra.block.to_hex()
        );
    }

    Ok(LoadedBundle {
        manifest_bytes,
        body: verified.body,
        blocks,
        profile,
    })
}

async fn pages_publish(cli: &Cli, bundle_path: &Path, yes: bool) -> Result<u8> {
    let bundle_bytes = std::fs::read(bundle_path)
        .with_context(|| format!("reading bundle {}", bundle_path.display()))?;
    match PageDelta::decode(&bundle_bytes) {
        Ok(delta) => {
            return pages_publish_delta(cli, bundle_path, &bundle_bytes, &delta, yes).await;
        }
        Err(error) if is_delta_path(bundle_path) => {
            bail!(
                "{}: not a valid page delta ({}): {error:#}",
                bundle_path.display(),
                MIME_PAGE_DELTA_CBOR
            )
        }
        Err(_) => {}
    }
    let value = try_parse_bundle_value(&bundle_bytes).ok_or_else(|| {
        anyhow::anyhow!(
            "{}: not an .ompb bundle written by `openmesh-cli pages pack` or a .ompd page delta",
            bundle_path.display()
        )
    })?;
    let bundle = validate_bundle_value(&value, None).with_context(|| {
        format!(
            "{}: refusing to publish an invalid bundle",
            bundle_path.display()
        )
    })?;
    let token = resolve_token(cli)?;
    if !yes {
        confirm_action(&format!(
            "Publish site {} v{} ({} page(s), {}) to {}?",
            bundle.body.site.to_hex(),
            bundle.body.version,
            bundle.body.pages.len(),
            util::format_bytes(bundle_bytes.len()),
            api_base(cli)
        ))?;
    }
    // The bridge's `POST /api/pages/publish` contract is JSON: base64 envelope plus a map of
    // block id -> base64 bytes, with an explicit confirm flag (docs/design/pages.md §10.1).
    let body = publish_request_body(&bundle);
    let encoded_body = serde_json::to_vec(&body).context("encoding the publish request")?;
    let headers = [("X-OpenMesh-Client", "cli")];
    let response = http_request(
        "POST",
        &api_base(cli),
        "/api/pages/publish",
        &token,
        Some("application/json"),
        &headers,
        &encoded_body,
    )
    .await?;
    if !(200..300).contains(&response.status) {
        return Err(publish_error(response.status, &response, &token));
    }
    let value = serde_json::from_slice::<Value>(&response.body).unwrap_or(Value::Null);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        let local_site = bundle.body.site.to_hex();
        let site = value
            .get("site")
            .and_then(Value::as_str)
            .unwrap_or(&local_site);
        let version = value
            .get("version")
            .and_then(Value::as_u64)
            .unwrap_or(bundle.body.version);
        let pages = value
            .get("pages")
            .and_then(Value::as_u64)
            .unwrap_or(bundle.body.pages.len() as u64);
        let blocks = value
            .get("blocks")
            .and_then(Value::as_u64)
            .unwrap_or(bundle.blocks.len() as u64);
        let payload_bytes = value
            .get("bytes")
            .and_then(Value::as_u64)
            .unwrap_or_else(|| {
                (bundle.manifest_bytes.len()
                    + bundle
                        .blocks
                        .iter()
                        .map(|block| block.bytes.len())
                        .sum::<usize>()) as u64
            });
        println!(
            "published site {site} v{version}: {pages} page(s), {blocks} block(s), {} payload, {} request, profile {}",
            util::format_bytes(payload_bytes as usize),
            util::format_bytes(encoded_body.len()),
            bundle.profile.as_deref().unwrap_or("not recorded")
        );
        if value.get("unchanged").and_then(Value::as_bool) == Some(true) {
            println!("bridge already had this exact version/body; nothing changed");
        }
        if let Some(evicted) = value.get("evicted").and_then(Value::as_u64)
            && evicted > 0
        {
            println!("evicted {evicted} older site(s) to make room");
        }
        if let Some(ignored) = value.get("ignored_blocks").and_then(Value::as_array)
            && !ignored.is_empty()
        {
            println!(
                "warning: the bridge ignored {} unreferenced block(s)",
                ignored.len()
            );
        }
        if let Some(array) = value.get("page_list").and_then(Value::as_array)
            && !array.is_empty()
        {
            for page in array {
                if let Some(path) = page.get("path").and_then(Value::as_str) {
                    println!("  {path}");
                }
            }
        }
    }
    Ok(0)
}

/// Publish a `.ompd` page delta to `POST /api/pages/delta` (pages-deltas.md §8.4).
///
/// The request is exactly `{confirm:true, delta:"<base64 canonical PageDelta>"}`; the bridge
/// applies it to its own cached base. The embedded target manifest is verified locally first
/// (public key only) so a corrupt file never reaches the bridge. No identity file is read.
async fn pages_publish_delta(
    cli: &Cli,
    path: &Path,
    bytes: &[u8],
    delta: &PageDelta,
    yes: bool,
) -> Result<u8> {
    let envelope = ManifestEnvelope::from_bytes(&delta.manifest)
        .context("page delta does not embed a canonical manifest envelope")?;
    let body: ManifestBody =
        cbor_from_bytes(&envelope.body).context("page delta embedded manifest body is invalid")?;
    let site = body.site;
    let target = delta.verify(&site).with_context(|| {
        format!(
            "{}: page delta target failed local verification",
            path.display()
        )
    })?;
    let token = resolve_token(cli)?;
    if !yes {
        confirm_action(&format!(
            "Publish page delta for site {} v{} -> v{} ({} carried block(s), {}) to {}?",
            site.to_hex(),
            delta.from_version,
            target.body.version,
            delta.blocks.len(),
            util::format_bytes(bytes.len()),
            api_base(cli)
        ))?;
    }
    let request = json!({
        "confirm": true,
        "delta": base64_encode(bytes),
    });
    let encoded_body =
        serde_json::to_vec(&request).context("encoding the delta publish request")?;
    let headers = [("X-OpenMesh-Client", "cli")];
    let response = http_request(
        "POST",
        &api_base(cli),
        "/api/pages/delta",
        &token,
        Some("application/json"),
        &headers,
        &encoded_body,
    )
    .await?;
    if !(200..300).contains(&response.status) {
        return Err(delta_publish_error(response.status, &response, &token));
    }
    let value = serde_json::from_slice::<Value>(&response.body).unwrap_or(Value::Null);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(0);
    }
    if value.get("ok").and_then(Value::as_bool) == Some(false) {
        let detail = redact_secret(&bridge_error_detail(&response), &token);
        if detail.is_empty() {
            bail!("the bridge did not apply the page delta");
        }
        bail!("the bridge did not apply the page delta: {detail}");
    }
    let applied = value.get("applied").cloned().unwrap_or(Value::Null);
    let local_site = site.to_hex();
    let site = value
        .get("site")
        .and_then(Value::as_str)
        .unwrap_or(&local_site);
    let version = value
        .get("version")
        .and_then(Value::as_u64)
        .unwrap_or(target.body.version);
    let index = value
        .get("index")
        .and_then(Value::as_str)
        .unwrap_or_else(|| target.body.index.as_str());
    let wire_bytes = value
        .get("bytes")
        .and_then(Value::as_u64)
        .unwrap_or(encoded_body.len() as u64);
    println!(
        "published page delta site {site} v{} -> v{version} (index '{index}', {} request, {} on \
         the wire)",
        delta.from_version,
        util::format_bytes(encoded_body.len()),
        util::format_bytes(wire_bytes as usize)
    );
    println!(
        "applied: {} updated, {} added, {} removed page(s); {} reused block(s), {} stale block(s)",
        applied_field_count(&applied, "updated"),
        applied_field_count(&applied, "added"),
        applied_field_count(&applied, "removed"),
        applied_field_count(&applied, "reused"),
        applied_field_count(&applied, "stale")
    );
    if let Some(updated) = applied.get("updated").and_then(Value::as_array) {
        for path in updated.iter().filter_map(Value::as_str) {
            println!("  updated {path}");
        }
    }
    if let Some(stale) = applied.get("stale").and_then(Value::as_array) {
        for block in stale.iter().filter_map(Value::as_str) {
            println!("  stale   {block}");
        }
    }
    Ok(0)
}

/// Count an `applied` field whether the bridge sends an integer or a list.
fn applied_field_count(applied: &Value, field: &str) -> u64 {
    match applied.get(field) {
        Some(Value::Number(number)) => number.as_u64().unwrap_or(0),
        Some(Value::Array(items)) => items.len() as u64,
        _ => 0,
    }
}

/// Translate a non-2xx delta publish response into an actionable error. Never echoes the token.
fn delta_publish_error(status: u16, response: &HttpResponse, token: &str) -> anyhow::Error {
    let detail = redact_secret(&bridge_error_detail(response), token);
    let hint = match status {
        400 => {
            "the bridge rejected the delta request as malformed (bad base64/CBOR, or the embedded \
             target manifest failed verification)"
        }
        401 => {
            "authentication failed; pass --token/--token-file or set OPENMESH_TOKEN \
                (the token is never printed)"
        }
        404 | 405 => {
            "this bridge has no /api/pages/delta endpoint (v0.9 delta ingest is missing; upgrade \
             the bridge)"
        }
        409 => {
            "the bridge could not apply the delta to its cached version (stale base, rollback or \
             same-version equivocation); repack the delta from the bridge's current version"
        }
        413 => {
            "the delta is larger than the bridge request/page-store limit; publish the full \
             target bundle or a smaller update"
        }
        422 => "the bridge failed verification of the delta's target manifest or carried blocks",
        _ => "the bridge returned an unexpected error",
    };
    if detail.is_empty() {
        anyhow::anyhow!("delta publish failed with HTTP {status}: {hint}")
    } else {
        anyhow::anyhow!("delta publish failed with HTTP {status}: {hint}\nbridge said: {detail}")
    }
}

/// Shape the documented JSON publish request: confirm plus base64 manifest/blocks.
///
/// `public` and `pinned` default to true on the bridge; sending them explicitly documents that a
/// CLI-published site is a public, locally authored site (eligible for flow-C serving).
fn publish_request_body(bundle: &LoadedBundle) -> Value {
    let blocks = bundle
        .blocks
        .iter()
        .map(|block| {
            (
                block.block.to_hex(),
                Value::String(base64_encode(&block.bytes)),
            )
        })
        .collect::<serde_json::Map<String, Value>>();
    json!({
        "confirm": true,
        "manifest": base64_encode(&bundle.manifest_bytes),
        "blocks": blocks,
        "public": true,
        "pinned": true,
    })
}

/// Translate a non-2xx publish response into an actionable error. The bearer token never appears
/// in the message: only the server's own error/message field is echoed.
fn publish_error(status: u16, response: &HttpResponse, token: &str) -> anyhow::Error {
    let detail = redact_secret(&bridge_error_detail(response), token);
    let hint = match status {
        400 => "the bridge rejected the bundle request as malformed",
        401 => {
            "authentication failed; pass --token/--token-file or set OPENMESH_TOKEN \
                (the token is never printed)"
        }
        404 | 405 => "this bridge has no pages publish endpoint (pages support is missing)",
        409 => {
            "the bridge has a newer or different manifest version for this site key; bump \
                site.json version, repack, and publish again"
        }
        413 => "the bundle is larger than the bridge page-store quota or request limit",
        422 => "the bundle failed the bridge's signature/block verification or page pack rules",
        _ => "the bridge returned an unexpected error",
    };
    if detail.is_empty() {
        anyhow::anyhow!("publish failed with HTTP {status}: {hint}")
    } else {
        anyhow::anyhow!("publish failed with HTTP {status}: {hint}\nbridge said: {detail}")
    }
}

fn bridge_error_detail(response: &HttpResponse) -> String {
    let Ok(value) = serde_json::from_slice::<Value>(&response.body) else {
        return String::from_utf8_lossy(&response.body).trim().to_string();
    };
    value
        .get("message")
        .and_then(Value::as_str)
        .or_else(|| value.get("error").and_then(Value::as_str))
        .unwrap_or("")
        .to_string()
}

/// Never echo a bearer token, even if a misbehaving bridge reflects it in an error body.
fn redact_secret(text: &str, secret: &str) -> String {
    if secret.is_empty() {
        text.to_string()
    } else {
        text.replace(secret, "[redacted]")
    }
}

/// How long `pages fetch` waits for the peer to answer (mirrors the bridge's 20 s
/// flow-C timeout plus margin for the block chain).
const PAGES_FETCH_WAIT: Duration = Duration::from_secs(25);
const PAGES_FETCH_POLL_INTERVAL: Duration = Duration::from_millis(200);

/// Trigger an explicit flow-C pull and poll until the bridge serves the cached copy.
///
/// `trigger_path` carries `?fetch=1&peer=<16hex>`; `poll_path` is the same resource
/// without `fetch`. Only `202` starts polling; an already-cached `200` returns at once.
async fn pages_fetch_wait(
    base: &str,
    token: &str,
    trigger_path: &str,
    poll_path: &str,
    what: &str,
) -> Result<HttpResponse> {
    let headers = [("X-OpenMesh-Client", "cli")];
    let response = http_request("GET", base, trigger_path, token, None, &headers, &[])
        .await
        .with_context(|| format!("cannot ask the bridge to fetch {what} at {base}"))?;
    match response.status {
        200..=299 => {
            if response.status != 202 {
                return Ok(response);
            }
        }
        401 => bail!(
            "authentication failed while fetching {what} (401); check --token/--token-file \
             or OPENMESH_TOKEN. The token is never printed."
        ),
        404 | 405 => bail!(
            "this bridge has no OpenWeb page fetch route for {what} (HTTP {}); update the \
             bridge to a version with flow-C pulls",
            response.status
        ),
        409 => {
            let detail = redact_secret(&bridge_error_detail(&response), token);
            bail!(
                "the bridge could not start the fetch for {what} because another radio \
                 request is in progress (HTTP 409): {detail}\nWait for it to finish, then \
                 retry; nothing was changed."
            );
        }
        429 => bail!(
            "too many outstanding page fetches; wait for the current request for {what} \
             to finish, then retry"
        ),
        503 => {
            let detail = redact_secret(&bridge_error_detail(&response), token);
            bail!(
                "the bridge engine is not running or the radio is unavailable while fetching \
                 {what} (HTTP 503): {detail}"
            );
        }
        400 => {
            let detail = redact_secret(&bridge_error_detail(&response), token);
            bail!("the bridge rejected the fetch request for {what}: {detail}");
        }
        status => {
            let detail = redact_secret(&bridge_error_detail(&response), token);
            bail!("bridge could not start the fetch for {what} (HTTP {status}): {detail}");
        }
    }

    let deadline = tokio::time::Instant::now() + PAGES_FETCH_WAIT;
    loop {
        let poll = http_request("GET", base, poll_path, token, None, &headers, &[]).await?;
        match poll.status {
            200 => return Ok(poll),
            202 | 404 => {}
            401 => bail!(
                "authentication failed while waiting for {what} (401); check the bridge token"
            ),
            status => {
                let detail = redact_secret(&bridge_error_detail(&poll), token);
                bail!(
                    "bridge returned HTTP {status} while waiting for {what}: {detail}\n\
                     The page was not fetched; try again or use another known peer."
                );
            }
        }
        if tokio::time::Instant::now() >= deadline {
            bail!(
                "timed out after {} seconds waiting for the peer to send {what}; check that \
                 the peer is online and has it, then retry. No page bytes were written.",
                PAGES_FETCH_WAIT.as_secs()
            );
        }
        tokio::time::sleep(PAGES_FETCH_POLL_INTERVAL).await;
    }
}

async fn pages_fetch(cli: &Cli, address: &str, peer: &str) -> Result<u8> {
    let address = PageAddress::parse(address).with_context(|| {
        format!(
            "'{address}' is not a canonical mesh address; use om://<64-hex-site-key>/<page-path>"
        )
    })?;
    let peer = openmesh_core::NodeId::from_hex(peer)
        .with_context(|| format!("'{peer}' is not a node id (16 hex characters)"))?;
    let peer_hex = peer.to_hex();
    let token = resolve_token(cli)?;
    let base = api_base(cli);
    let site_hex = address.site.to_hex();

    let page_path = match &address.path {
        Some(path) => path.clone(),
        None => {
            // Flow C for a site fetches the signed manifest; read its index for the page pull.
            let trigger = format!("/api/pages/sites/{site_hex}?fetch=1&peer={peer_hex}");
            let poll = format!("/api/pages/sites/{site_hex}");
            let response = pages_fetch_wait(
                &base,
                &token,
                &trigger,
                &poll,
                &format!("site {}", address.site.short_hex()),
            )
            .await?;
            let metadata: Value = serde_json::from_slice(&response.body)
                .context("bridge site response is not valid JSON")?;
            let site_object = metadata
                .get("site")
                .filter(|value| value.is_object())
                .unwrap_or(&metadata);
            let index = site_object
                .get("index")
                .and_then(Value::as_str)
                .unwrap_or("index");
            PagePath::parse(index)
                .with_context(|| format!("bridge reported an invalid index path '{index}'"))?
        }
    };

    let trigger = format!(
        "/api/pages/sites/{site_hex}/page?path={}&fetch=1&peer={peer_hex}",
        page_path.as_str()
    );
    let poll = format!(
        "/api/pages/sites/{site_hex}/page?path={}",
        page_path.as_str()
    );
    pages_fetch_wait(
        &base,
        &token,
        &trigger,
        &poll,
        &format!("page '{}'", page_path.as_str()),
    )
    .await?;

    pages_browse(cli, &address.to_canonical()).await
}

async fn pages_browse(cli: &Cli, address: &str) -> Result<u8> {
    let address = PageAddress::parse(address).with_context(|| {
        format!(
            "'{address}' is not a canonical mesh address; use om://<64-hex-site-key>/<page-path>"
        )
    })?;
    let token = resolve_token(cli)?;
    let base = api_base(cli);
    let site_path = format!("/api/pages/sites/{}", address.site.to_hex());
    let metadata_response = http_request("GET", &base, &site_path, &token, None, &[], &[]).await?;
    if !(200..300).contains(&metadata_response.status) {
        let detail = redact_secret(&bridge_error_detail(&metadata_response), &token);
        if metadata_response.status == 404 {
            bail!(
                "site {} is not cached on this bridge. Use `openmesh-cli pages fetch {} --peer <node-id>` \
                 to ask a known node for it, then browse it again. Bridge said: {detail}",
                address.site.short_hex(),
                address.to_canonical()
            );
        }
        if metadata_response.status == 401 {
            bail!(
                "authentication failed while reading the site (401); check --token/--token-file \
                 or OPENMESH_TOKEN. The token is never printed."
            );
        }
        bail!(
            "bridge could not describe site {} (HTTP {}): {detail}",
            address.site.short_hex(),
            metadata_response.status
        );
    }
    let metadata: Value = serde_json::from_slice(&metadata_response.body)
        .context("bridge site response is not valid JSON")?;
    // `SiteDetail` has a string `site` key; only unwrap a nested object wrapper.
    let site_object = metadata
        .get("site")
        .filter(|value| value.is_object())
        .unwrap_or(&metadata);
    let index = site_object
        .get("index")
        .and_then(Value::as_str)
        .unwrap_or("index");
    let page_path = match &address.path {
        Some(path) => path.clone(),
        None => PagePath::parse(index)
            .with_context(|| format!("bridge reported an invalid index path '{index}'"))?,
    };
    let page_label = page_path.as_str();
    let page_request = format!(
        "/api/pages/sites/{}/page?path={}",
        address.site.to_hex(),
        page_label
    );
    let response = http_request("GET", &base, &page_request, &token, None, &[], &[]).await?;
    if !(200..300).contains(&response.status) {
        let detail = redact_secret(&bridge_error_detail(&response), &token);
        bail!(
            "bridge could not serve page '{page_label}' for site {} (HTTP {}): {detail}\n\
             The page may not be cached; use `openmesh-cli pages fetch {} --peer <node-id>` \
             to ask a known node for it explicitly.",
            address.site.short_hex(),
            response.status,
            address.to_canonical()
        );
    }
    let page = decode_page_response(&response)
        .with_context(|| format!("decoding page '{page_label}' from the bridge"))?;
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&page)?);
        return Ok(0);
    }
    let version = site_object
        .get("version")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cached = site_object
        .get("cached")
        .and_then(Value::as_bool)
        .or_else(|| metadata.get("cached").and_then(Value::as_bool));
    let title = site_object
        .get("pages")
        .and_then(Value::as_array)
        .and_then(|pages| {
            pages.iter().find_map(|page| {
                (page.get("path").and_then(Value::as_str) == Some(page_label))
                    .then(|| page.get("title").and_then(Value::as_str))
                    .flatten()
            })
        });
    println!(
        "From site {} · verified by bridge{} · page '{page_label}'{}",
        address.site.short_hex(),
        if version > 0 {
            format!(" · v{version}")
        } else {
            String::new()
        },
        match cached {
            Some(true) => " · from cache (0 airtime)",
            Some(false) => " · fetched now",
            None => "",
        }
    );
    if let Some(title) = title {
        println!("{title}");
    }
    println!();
    print!("{}", render_page(&page, 80));
    Ok(0)
}

fn decode_page_response(response: &HttpResponse) -> Result<Page> {
    let content_type = response.content_type.to_ascii_lowercase();
    let first = response
        .body
        .iter()
        .find(|byte| !byte.is_ascii_whitespace())
        .copied();
    if content_type.contains("json") || first == Some(b'{') {
        let value: Value = serde_json::from_slice(&response.body)
            .context("bridge page response is not valid JSON")?;
        if let Some(error) = value.get("error") {
            bail!("bridge error: {error}");
        }
        let candidate = value.get("page").unwrap_or(&value);
        if candidate.get("v").is_some() && candidate.get("blocks").is_some() {
            return Page::from_json(
                &serde_json::to_vec(candidate).context("re-encoding page JSON")?,
            )
            .context("bridge page JSON is not an OMPage v1 document");
        }
        if candidate.get("blocks").is_some() {
            let wrapped = json!({ "v": 1, "blocks": candidate.get("blocks") });
            return Page::from_json(
                &serde_json::to_vec(&wrapped).context("re-encoding page JSON")?,
            )
            .context("bridge page JSON is not an OMPage v1 document");
        }
        for key in ["data", "bytes", "cbor"] {
            if let Some(encoded) = candidate.get(key) {
                if let Some(text) = encoded.as_str() {
                    let bytes = decode_base64_or_hex(text)
                        .with_context(|| format!("bridge page field '{key}' is not base64/hex"))?;
                    return page_from_encoded_bytes(&bytes);
                }
                if let Some(array) = encoded.as_array() {
                    let bytes = array
                        .iter()
                        .map(|value| {
                            value
                                .as_u64()
                                .and_then(|value| u8::try_from(value).ok())
                                .ok_or_else(|| {
                                    anyhow::anyhow!(
                                        "bridge page field '{key}' must be an array of bytes"
                                    )
                                })
                        })
                        .collect::<Result<Vec<u8>>>()?;
                    return page_from_encoded_bytes(&bytes);
                }
            }
        }
        bail!(
            "bridge page response has no v/blocks object, page wrapper or data/bytes field; \
             the pages REST response shape is not defined by the page contract"
        );
    }
    page_from_encoded_bytes(&response.body)
}

fn page_from_encoded_bytes(bytes: &[u8]) -> Result<Page> {
    let first = bytes.iter().find(|byte| !byte.is_ascii_whitespace());
    if first == Some(&b'{') {
        Page::from_json(bytes).context("encoded page is not valid OMPage JSON")
    } else {
        Page::from_cbor(bytes).context("encoded page is not valid canonical-CBOR OMPage")
    }
}

async fn pages_sites(cli: &Cli) -> Result<u8> {
    let token = resolve_token(cli)?;
    let value = http_json("GET", &api_base(cli), "/api/pages/sites", &token, None).await?;
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(0);
    }
    let sites = value
        .get("sites")
        .and_then(Value::as_array)
        .or_else(|| value.as_array())
        .cloned()
        .unwrap_or_default();
    if sites.is_empty() {
        println!("no sites in the bridge page store");
        println!(
            "Publish one with: openmesh-cli pages publish <bundle> --yes (after `pages pack`)"
        );
        return Ok(0);
    }
    println!(
        "{:<64}  {:>7}  {:>5}  {:>10}  updated_ms",
        "site key", "version", "pages", "bytes"
    );
    for site in sites {
        let key = site
            .get("site")
            .or_else(|| site.get("site_key"))
            .or_else(|| site.get("key"))
            .and_then(Value::as_str)
            .unwrap_or("?");
        let version = site.get("version").and_then(Value::as_u64).unwrap_or(0);
        let pages = site
            .get("pages")
            .and_then(Value::as_array)
            .map(|pages| pages.len() as u64)
            .or_else(|| site.get("page_count").and_then(Value::as_u64))
            .or_else(|| site.get("pages").and_then(Value::as_u64))
            .unwrap_or(0);
        let bytes = site
            .get("bytes")
            .or_else(|| site.get("total_bytes"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let updated = site
            .get("updated_ms")
            .and_then(Value::as_u64)
            .map(|ms| ms.to_string())
            .unwrap_or_else(|| "-".to_string());
        println!(
            "{key:<64}  {version:>7}  {pages:>5}  {:>10}  {updated}",
            util::format_bytes(bytes as usize)
        );
    }
    Ok(0)
}

async fn pages_cache_stats(cli: &Cli) -> Result<u8> {
    let token = resolve_token(cli)?;
    let value = http_json("GET", &api_base(cli), "/api/pages/cache", &token, None).await?;
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(0);
    }
    let cache = value.get("cache").unwrap_or(&value);
    let field = |key: &str| cache.get(key).and_then(Value::as_u64).unwrap_or(0);
    println!(
        "page cache: {} in {} site(s) and {} block(s), {} eviction(s)",
        util::format_bytes(field("bytes") as usize),
        field("sites"),
        field("blocks"),
        field("evictions")
    );
    if let Some(quota) = cache
        .get("max_bytes")
        .or_else(|| cache.get("quota_bytes"))
        .and_then(Value::as_u64)
    {
        println!("quota: {}", util::format_bytes(quota as usize));
        if let Some(per_site) = cache.get("per_site_bytes").and_then(Value::as_u64) {
            println!("per-site quota: {}", util::format_bytes(per_site as usize));
        }
    }
    if let Some(manifest_bytes) = cache.get("manifest_bytes").and_then(Value::as_u64) {
        println!(
            "manifest envelopes: {}",
            util::format_bytes(manifest_bytes as usize)
        );
    }
    if let Some(private) = cache.get("cache_private").and_then(Value::as_bool) {
        println!(
            "private pages: {}",
            if private {
                "cached (opt-in)"
            } else {
                "session-only (default)"
            }
        );
    }
    Ok(0)
}

async fn pages_cache_clear(cli: &Cli, yes: bool) -> Result<u8> {
    let token = resolve_token(cli)?;
    if !yes {
        confirm_action("Delete every cached page and manifest from the bridge page store?")?;
    }
    let response = http_request(
        "DELETE",
        &api_base(cli),
        "/api/pages/cache?confirm=true",
        &token,
        Some("application/json"),
        &[("X-OpenMesh-Confirm", "true"), ("X-OpenMesh-Client", "cli")],
        br#"{"confirm":true}"#,
    )
    .await?;
    if !(200..300).contains(&response.status) {
        let detail = redact_secret(&bridge_error_detail(&response), &token);
        bail!(
            "bridge refused to clear the page cache (HTTP {}): {detail}",
            response.status
        );
    }
    let value = serde_json::from_slice::<Value>(&response.body).unwrap_or(Value::Null);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        println!("page cache cleared");
        if let Some(sites) = value.get("sites_removed").and_then(Value::as_u64) {
            println!("removed {sites} site(s)");
        }
        if let Some(bytes) = value.get("bytes_removed").and_then(Value::as_u64) {
            println!("freed {}", util::format_bytes(bytes as usize));
        }
    }
    Ok(0)
}

// ---------------------------------------------------------------------------------------------
// v0.9 OpenWeb mirroring (bridge REST) — pages-mirroring.md §2, §6.1, §7.5.
//
// The CLI only reads/writes operator policy and metadata. It never prints page text, fetched
// HTML, source bodies, conditional-GET validators or the API token.
// ---------------------------------------------------------------------------------------------

/// Extract the display host from a canonical (already validated) `https` source URL.
fn mirror_source_host(source_url: &str) -> Option<String> {
    let rest = source_url.strip_prefix("https://")?;
    let authority = rest.split('/').next()?;
    let host = authority.strip_suffix(":443").unwrap_or(authority);
    if host.is_empty() || host.contains('@') {
        return None;
    }
    Some(host.to_ascii_lowercase())
}

fn mirror_status_error(
    action: &str,
    status: u16,
    response: &HttpResponse,
    token: &str,
) -> anyhow::Error {
    let detail = redact_secret(&bridge_error_detail(response), token);
    let detail = detail.trim();
    let hint = match status {
        400 => {
            "the bridge rejected the mirror configuration or request; nothing was changed. Check the entry id, page path, source URL and allowlist"
        }
        401 | 403 => {
            "authentication failed; pass --token/--token-file or set OPENMESH_TOKEN (the token is never printed)"
        }
        404 => {
            "this bridge has no mirror API or does not know that entry; run `openmesh-cli pages mirror status` and upgrade the bridge if the route is missing"
        }
        409 => {
            "the bridge refused because mirroring is disabled, the entry is unknown/disabled, or another refresh is in flight; reload with `pages mirror status` and retry. Nothing was overwritten"
        }
        413 => {
            "the request or mirror output exceeds a size limit; the bridge kept the previous version and nothing was changed"
        }
        429 => {
            "the manual-refresh limit was reached (one per entry per minute, ten per hour by default); scheduled refreshes continue on their own"
        }
        503 => {
            "the bridge engine or mirror worker is not running; start the full bridge (not --api-only) and retry. Nothing was fetched"
        }
        _ => "the bridge returned an unexpected answer; nothing was changed",
    };
    let message = if detail.is_empty() {
        format!("mirror {action} failed with HTTP {status}: {hint}")
    } else {
        format!("mirror {action} failed with HTTP {status}: {detail} — {hint}")
    };
    anyhow::anyhow!(message)
}

fn mirror_json(response: &HttpResponse) -> Value {
    serde_json::from_slice::<Value>(&response.body).unwrap_or(Value::Null)
}

fn mirror_state_entry<'a>(state: &'a Value, id: &str, path: &str) -> Option<&'a Value> {
    let entries = state.get("entries")?;
    if let Some(array) = entries.as_array() {
        return array.iter().find(|entry| {
            entry.get("id").and_then(Value::as_str) == Some(id)
                || (entry.get("id").is_none()
                    && entry.get("path").and_then(Value::as_str) == Some(path))
        });
    }
    let object = entries.as_object()?;
    object.get(id).or_else(|| {
        object.values().find(|entry| {
            entry.get("id").and_then(Value::as_str) == Some(id)
                || entry.get("path").and_then(Value::as_str) == Some(path)
        })
    })
}

fn format_age_ms(timestamp_ms: u64) -> String {
    if timestamp_ms == 0 {
        return "-".to_string();
    }
    let now = util::now_ms();
    let delta = now.saturating_sub(timestamp_ms);
    let minutes = delta / 60_000;
    if minutes < 1 {
        "just now".to_string()
    } else if minutes < 60 {
        format!("{minutes}m ago")
    } else if minutes < 60 * 24 {
        format!("{}h ago", minutes / 60)
    } else {
        format!("{}d ago", minutes / (60 * 24))
    }
}

/// Read config and per-entry state. The state endpoint is best-effort; the config response's
/// embedded `state` object is used when present (the bridge's `state_object` shape).
async fn mirror_read(token: &str, base: &str) -> Result<(Value, Option<Value>, Option<String>)> {
    let headers = [("X-OpenMesh-Client", "cli")];
    let config_response =
        http_request("GET", base, "/api/pages/mirror", token, None, &headers, &[]).await?;
    if !(200..300).contains(&config_response.status) {
        return Err(mirror_status_error(
            "status",
            config_response.status,
            &config_response,
            token,
        ));
    }
    let config = mirror_json(&config_response);
    let embedded_state = config.get("state").cloned().filter(Value::is_object);

    let state_response = http_request(
        "GET",
        base,
        "/api/pages/mirror/state",
        token,
        None,
        &headers,
        &[],
    )
    .await?;
    if (200..300).contains(&state_response.status) {
        let mut state = mirror_json(&state_response);
        if let Some(nested) = state.get("state").cloned().filter(Value::is_object) {
            state = nested;
        }
        Ok((config, Some(state), None))
    } else if let Some(state) = embedded_state {
        Ok((config, Some(state), None))
    } else {
        let detail = redact_secret(&bridge_error_detail(&state_response), token);
        let message = if detail.trim().is_empty() {
            format!(
                "entry state unavailable (HTTP {}); the config is still shown",
                state_response.status
            )
        } else {
            format!(
                "entry state unavailable (HTTP {}): {}; the config is still shown",
                state_response.status,
                detail.trim()
            )
        };
        Ok((config, None, Some(message)))
    }
}

async fn mirror_status(cli: &Cli) -> Result<u8> {
    let token = resolve_token(cli)?;
    let base = api_base(cli);
    let (payload, state, state_error) = mirror_read(&token, &base).await?;
    if cli.json {
        let mut output = payload.clone();
        if let (Some(object), Some(state)) = (output.as_object_mut(), state.as_ref()) {
            object.insert("state".to_string(), state.clone());
        }
        println!("{}", serde_json::to_string_pretty(&output)?);
        return Ok(0);
    }

    let config = payload.get("config").unwrap_or(&payload);
    let configured_enabled = config
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let enabled = payload
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(configured_enabled);
    let operator = payload
        .get("operator")
        .or_else(|| config.get("operator"))
        .and_then(Value::as_str)
        .unwrap_or("(bridge default)");
    let allow_hosts = config
        .get("allow_hosts")
        .and_then(Value::as_array)
        .map(|hosts| {
            hosts
                .iter()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let site_key = state
        .as_ref()
        .and_then(|state| state.get("mirror_site_key"))
        .or_else(|| payload.get("mirror_site_key"))
        .or_else(|| {
            payload
                .get("mirror")
                .and_then(|mirror| mirror.get("site_key"))
        })
        .and_then(Value::as_str)
        .filter(|key| !key.is_empty());
    let version_counter = payload
        .get("version_counter")
        .and_then(Value::as_u64)
        .or_else(|| {
            state
                .as_ref()
                .and_then(|state| state.get("version_counter"))
                .and_then(Value::as_u64)
        })
        .unwrap_or(0);

    println!(
        "mirroring: {}",
        if enabled {
            "on"
        } else if configured_enabled {
            "off (configured on, but the bridge cannot start it)"
        } else {
            "off (default)"
        }
    );
    println!("operator: {operator}");
    println!(
        "allowlist: {}",
        if allow_hosts.is_empty() {
            "(empty)"
        } else {
            &allow_hosts
        }
    );
    println!("mirror site key: {}", site_key.unwrap_or("not created yet"));
    println!("version counter: {version_counter}");
    if let Some(error) = payload
        .get("mirror")
        .and_then(|mirror| mirror.get("key_error"))
        .filter(|value| !value.is_null())
    {
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("key_error");
        let message = error.get("message").and_then(Value::as_str).unwrap_or("");
        println!(
            "mirror key error: {code}{}{}",
            if message.is_empty() { "" } else { " — " },
            message
        );
    }
    if let Some(error) = payload
        .get("mirror")
        .and_then(|mirror| mirror.get("load_error"))
        .filter(|value| !value.is_null())
    {
        let code = error
            .get("code")
            .and_then(Value::as_str)
            .unwrap_or("load_error");
        let message = error.get("message").and_then(Value::as_str).unwrap_or("");
        println!(
            "mirror config error: {code}{}{}",
            if message.is_empty() { "" } else { " — " },
            message
        );
    }
    if let Some(message) = state_error {
        println!("warning: {message}");
    }

    let entries = config
        .get("entries")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    if entries.is_empty() {
        println!("entries: none configured");
        println!(
            "Configure one with: openmesh-cli pages mirror add --id <id> --source-url <https-url> \
             --allow-host <host> --yes"
        );
        return Ok(0);
    }
    println!(
        "entries: {} configured · {} entry state record(s)",
        entries.len(),
        state
            .as_ref()
            .and_then(|state| state.get("entries"))
            .map(|entries| match entries {
                Value::Array(array) => array.len(),
                Value::Object(object) => object.len(),
                _ => 0,
            })
            .unwrap_or(0)
    );
    println!(
        "{:<24}  {:<18}  {:<7}  {:<16}  {:<12}  {:>7}  source host",
        "id", "path", "enabled", "state", "last check", "version"
    );
    for entry in entries {
        let id = entry.get("id").and_then(Value::as_str).unwrap_or("?");
        let path = entry.get("path").and_then(Value::as_str).unwrap_or("?");
        let entry_enabled = entry
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let state_entry = state
            .as_ref()
            .and_then(|state| mirror_state_entry(state, id, path));
        let last_checked = state_entry
            .and_then(|state| state.get("last_checked_ms"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let last_success = state_entry
            .and_then(|state| state.get("last_success_ms"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let last_error = state_entry
            .and_then(|state| state.get("last_error"))
            .and_then(Value::as_str)
            .unwrap_or("");
        let source_gone = state_entry
            .and_then(|state| state.get("source_gone"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let stale = state_entry
            .and_then(|state| state.get("stale"))
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let published_version = state_entry
            .and_then(|state| state.get("published_version"))
            .and_then(Value::as_u64)
            .unwrap_or(0);
        let status = if !enabled || !entry_enabled {
            "off".to_string()
        } else if state_entry.is_none() {
            "not checked".to_string()
        } else if source_gone {
            "source gone".to_string()
        } else if stale {
            "stale".to_string()
        } else if !last_error.is_empty() {
            format!("error ({last_error})")
        } else if last_success > 0 {
            "ok".to_string()
        } else {
            "pending".to_string()
        };
        let host = entry
            .get("source_url")
            .and_then(Value::as_str)
            .and_then(mirror_source_host)
            .unwrap_or_else(|| "?".to_string());
        println!(
            "{id:<24}  {path:<18}  {:<7}  {status:<16}  {:<12}  {:>7}  {host}",
            if entry_enabled { "yes" } else { "no" },
            format_age_ms(last_checked),
            if published_version > 0 {
                format!("v{published_version}")
            } else {
                "-".to_string()
            }
        );
    }
    if !enabled {
        println!(
            "Mirroring is off: no fetch happens. Enable it in the bridge mirror config when the allowlist is ready."
        );
    }
    Ok(0)
}

struct MirrorAddOptions<'a> {
    id: &'a str,
    source_url: &'a str,
    path: &'a str,
    refresh_s: Option<u64>,
    allow_hosts: &'a [String],
    operator: Option<&'a str>,
    disabled: bool,
    enable: bool,
    yes: bool,
}

async fn mirror_add(cli: &Cli, options: MirrorAddOptions<'_>) -> Result<u8> {
    let MirrorAddOptions {
        id,
        source_url,
        path,
        refresh_s,
        allow_hosts,
        operator,
        disabled,
        enable,
        yes,
    } = options;
    if disabled && enable {
        bail!("--disabled and --enable cannot be combined");
    }
    if id.is_empty()
        || id.len() > 40
        || !id
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
        || !id.bytes().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'-')
        })
    {
        bail!("mirror entry id '{id}' must match [a-z0-9][a-z0-9_-]{{0,39}}");
    }
    PagePath::parse(path).with_context(|| format!("'{path}' is not a valid OMPage page path"))?;
    validate_mirror_source_url(source_url).with_context(|| {
        format!(
            "'{source_url}' is not a canonical mirror source URL (https, port 443, no userinfo/query/fragment, host lowercase)"
        )
    })?;
    let Some(host) = mirror_source_host(source_url) else {
        bail!("cannot read the source host from '{source_url}'");
    };

    let token = resolve_token(cli)?;
    let base = api_base(cli);
    let headers = [("X-OpenMesh-Client", "cli")];
    let response = http_request(
        "GET",
        &base,
        "/api/pages/mirror",
        &token,
        None,
        &headers,
        &[],
    )
    .await?;
    if !(200..300).contains(&response.status) {
        return Err(mirror_status_error(
            "read",
            response.status,
            &response,
            &token,
        ));
    }
    let mut config = mirror_json(&response);
    if let Some(wrapped) = config.get("config").cloned() {
        config = wrapped;
    }
    let Some(object) = config.as_object_mut() else {
        bail!("the bridge returned an unreadable mirror config; nothing was changed");
    };
    object.remove("state");
    object
        .entry("version".to_string())
        .or_insert_with(|| json!(1));
    let currently_enabled = object
        .get("enabled")
        .and_then(Value::as_bool)
        .unwrap_or(false);

    let mut entry = serde_json::Map::new();
    entry.insert("id".to_string(), json!(id));
    entry.insert("path".to_string(), json!(path));
    entry.insert("source_url".to_string(), json!(source_url));
    entry.insert("enabled".to_string(), json!(!disabled));
    if let Some(refresh_s) = refresh_s {
        entry.insert("refresh_s".to_string(), json!(refresh_s));
    }

    {
        let entries = object
            .entry("entries".to_string())
            .or_insert_with(|| json!([]));
        let Some(entries) = entries.as_array_mut() else {
            bail!(
                "the bridge returned a mirror config whose entries are not a list; nothing was changed"
            );
        };
        if entries.iter().any(|entry| {
            entry.get("id").and_then(Value::as_str) == Some(id)
                || entry.get("path").and_then(Value::as_str) == Some(path)
        }) {
            bail!(
                "the mirror config already has an entry with id '{id}' or page path '/{path}'; \
                 remove or change it first"
            );
        }
        entries.push(Value::Object(entry));
    }

    {
        let allowlist = object
            .entry("allow_hosts".to_string())
            .or_insert_with(|| json!([]));
        let Some(allowlist) = allowlist.as_array_mut() else {
            bail!(
                "the bridge returned a mirror config whose allow_hosts are not a list; nothing was changed"
            );
        };
        for requested in allow_hosts {
            if requested.is_empty()
                || requested.contains('*')
                || requested.contains('/')
                || requested.contains(':')
                || requested != &requested.to_ascii_lowercase()
            {
                bail!(
                    "--allow-host '{requested}' must be one exact lowercase hostname (no scheme, port, path or wildcard)"
                );
            }
            if !allowlist
                .iter()
                .any(|value| value.as_str() == Some(requested))
            {
                allowlist.push(json!(requested));
            }
        }
        if !allowlist
            .iter()
            .any(|value| value.as_str() == Some(host.as_str()))
        {
            bail!(
                "the source host '{host}' is not in the mirror allowlist; add it explicitly with \
                 --allow-host {host} (one exact hostname per source)"
            );
        }
    }

    if let Some(operator) = operator {
        object.insert("operator".to_string(), json!(operator));
    }
    object.insert(
        "enabled".to_string(),
        json!(if enable { true } else { currently_enabled }),
    );

    if !yes {
        confirm_action(&format!(
            "Add mirror entry {id} (/{} from {host}) and replace the bridge mirror config? {} Nothing is fetched unless mirroring is on.",
            path,
            if enable {
                "This also enables mirroring."
            } else {
                "Mirroring stays as it is."
            }
        ))?;
    }

    object.insert("confirm".to_string(), json!(true));
    let body = serde_json::to_vec(&config).context("encoding the mirror config")?;
    let response = http_request(
        "PUT",
        &base,
        "/api/pages/mirror",
        &token,
        Some("application/json"),
        &[("X-OpenMesh-Client", "cli"), ("X-OpenMesh-Confirm", "true")],
        &body,
    )
    .await?;
    if !(200..300).contains(&response.status) {
        return Err(mirror_status_error(
            "add",
            response.status,
            &response,
            &token,
        ));
    }
    let value = mirror_json(&response);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        println!("mirror entry {id} added for /{path} from {host}");
        let now_enabled = value
            .get("enabled")
            .and_then(Value::as_bool)
            .unwrap_or(enable);
        if now_enabled {
            println!(
                "mirroring is on; the bridge will schedule the first fetch according to its policy"
            );
        } else {
            println!("mirroring is off; no fetch will happen until an operator enables it");
        }
        if let Some(key) = value.get("mirror_site_key").and_then(Value::as_str) {
            println!("mirror site key: {key}");
        }
    }
    Ok(0)
}

async fn mirror_remove(cli: &Cli, id: &str, purge: bool, yes: bool) -> Result<u8> {
    let token = resolve_token(cli)?;
    let base = api_base(cli);
    if !yes {
        confirm_action(&format!(
            "Remove mirror entry {id}{}? {}",
            if purge {
                " and purge its mirrored site now"
            } else {
                ""
            },
            if purge {
                "This skips any courtesy version. Copies already cached by peers are not deleted."
            } else {
                "The bridge may publish a staged takedown version; copies already cached by peers are not deleted."
            }
        ))?;
    }
    let path = if purge {
        format!("/api/pages/mirror/entries/{id}?purge=true&confirm=true")
    } else {
        format!("/api/pages/mirror/entries/{id}?confirm=true")
    };
    let body = br#"{"confirm":true}"#;
    let response = http_request(
        "DELETE",
        &base,
        &path,
        &token,
        Some("application/json"),
        &[("X-OpenMesh-Client", "cli"), ("X-OpenMesh-Confirm", "true")],
        body,
    )
    .await?;
    if !(200..300).contains(&response.status) {
        return Err(mirror_status_error(
            "remove",
            response.status,
            &response,
            &token,
        ));
    }
    let value = mirror_json(&response);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        println!(
            "mirror entry {id} removed{}",
            if purge { " and site purged" } else { "" }
        );
        if value.get("takedown").and_then(Value::as_bool) == Some(true) {
            println!(
                "a staged takedown version is pending; the bridge will purge it after the configured grace period"
            );
        }
    }
    Ok(0)
}

async fn mirror_refresh(cli: &Cli, id: Option<&str>, yes: bool) -> Result<u8> {
    let token = resolve_token(cli)?;
    let base = api_base(cli);
    if !yes {
        let prompt = match id {
            Some(id) => format!(
                "Refresh mirror entry {id} now? The bridge will make one HTTPS request to its source within the manual-refresh limits."
            ),
            None => "Refresh all due mirror entries now? The bridge will make one HTTPS request per due source within the manual-refresh limits.".to_string(),
        };
        confirm_action(&prompt)?;
    }
    let body = match id {
        Some(id) => json!({ "confirm": true, "entry": id }),
        None => json!({ "confirm": true }),
    };
    let encoded = serde_json::to_vec(&body).context("encoding the mirror refresh request")?;
    let response = http_request(
        "POST",
        &base,
        "/api/pages/mirror/refresh",
        &token,
        Some("application/json"),
        &[("X-OpenMesh-Client", "cli"), ("X-OpenMesh-Confirm", "true")],
        &encoded,
    )
    .await?;
    if !(200..300).contains(&response.status) {
        return Err(mirror_status_error(
            "refresh",
            response.status,
            &response,
            &token,
        ));
    }
    let value = mirror_json(&response);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&value)?);
    } else {
        match id {
            Some(id) => println!("mirror refresh requested for entry {id}"),
            None => println!("mirror refresh requested for due entries"),
        }
        if let Some(queued) = value.get("queued").and_then(Value::as_u64) {
            println!("queued: {queued}");
        }
        if let Some(changed) = value.get("changed").and_then(Value::as_u64) {
            println!("changed: {changed}");
        }
        if let Some(unchanged) = value.get("unchanged").and_then(Value::as_u64) {
            println!("unchanged: {unchanged}");
        }
        println!(
            "The bridge fetched only within its limits; a saved page on this device is unchanged until you open an update."
        );
    }
    Ok(0)
}

async fn pages_mirror(cli: &Cli, command: &PagesMirrorCommand) -> Result<u8> {
    match command {
        PagesMirrorCommand::Status => mirror_status(cli).await,
        PagesMirrorCommand::Add {
            id,
            source_url,
            path,
            refresh_s,
            allow_host,
            operator,
            disabled,
            enable,
            yes,
        } => {
            mirror_add(
                cli,
                MirrorAddOptions {
                    id,
                    source_url,
                    path,
                    refresh_s: *refresh_s,
                    allow_hosts: allow_host,
                    operator: operator.as_deref(),
                    disabled: *disabled,
                    enable: *enable,
                    yes: *yes,
                },
            )
            .await
        }
        PagesMirrorCommand::Remove { id, purge, yes } => mirror_remove(cli, id, *purge, *yes).await,
        PagesMirrorCommand::Refresh { id, yes } => mirror_refresh(cli, id.as_deref(), *yes).await,
    }
}

// ---------------------------------------------------------------------------------------------
// v0.9 site catalog hints (bridge REST) — pages-catalog.md §10.1/§10.2.
//
// A catalog is an unsigned hint list. The bridge GET returns entries (not a CatalogDocument), so
// export rebuilds one from the fields a catalog document carries. Nothing here treats a hint as
// authority; opening a site still verifies its signed manifest.
// ---------------------------------------------------------------------------------------------

/// Read the bridge catalog. `fresh` adds the endpoint's `fresh=1` filter; `limit=50` is the
/// documented bounded listing.
async fn catalog_get(cli: &Cli, fresh: bool) -> Result<HttpResponse> {
    let token = resolve_token(cli)?;
    let base = api_base(cli);
    let path = if fresh {
        "/api/pages/catalog?fresh=1&limit=50"
    } else {
        "/api/pages/catalog?limit=50"
    };
    let headers = [("X-OpenMesh-Client", "cli")];
    let response = http_request("GET", &base, path, &token, None, &headers, &[])
        .await
        .with_context(|| {
            format!(
                "cannot read the bridge catalog at {base}; is the bridge running? The bridge is \
                 only read and nothing there is changed"
            )
        })?;
    catalog_status_ok("read", &response, &token)?;
    Ok(response)
}

/// Map a non-2xx catalog REST response to an actionable, token-free error.
fn catalog_status_error(action: &str, response: &HttpResponse, token: &str) -> anyhow::Error {
    let detail = redact_secret(&bridge_error_detail(response), token);
    let hint = match response.status {
        400 => "the bridge rejected the catalog request as malformed",
        401 => {
            "authentication failed; pass --token/--token-file or set OPENMESH_TOKEN (the token \
             is never printed)"
        }
        404 | 405 => {
            "this bridge has no v0.9 catalog REST endpoint; upgrade the bridge. Nothing was \
             changed"
        }
        409 => {
            "the bridge tracks a higher or conflicting version for one of the sites; bump the \
             site version and rebuild the catalog"
        }
        413 => "the catalog is larger than the bridge's catalog or request limit",
        429 => {
            "the bridge's per-site announce rate limit is active; wait a few minutes before \
             announcing this catalog again"
        }
        503 => "the bridge engine is not running; start the bridge (not --api-only) to announce",
        _ => "the bridge returned an unexpected error",
    };
    if detail.is_empty() {
        anyhow::anyhow!(
            "catalog {action} failed with HTTP {}: {hint}",
            response.status
        )
    } else {
        anyhow::anyhow!(
            "catalog {action} failed with HTTP {}: {hint}\nbridge said: {detail}",
            response.status
        )
    }
}

fn catalog_status_ok(action: &str, response: &HttpResponse, token: &str) -> Result<()> {
    if (200..300).contains(&response.status) {
        Ok(())
    } else {
        Err(catalog_status_error(action, response, token))
    }
}

/// The `entries` array from a catalog GET body, with a clear message when the shape is missing.
fn catalog_entries(value: &Value) -> Result<Vec<Value>> {
    value
        .get("entries")
        .and_then(Value::as_array)
        .or_else(|| value.as_array())
        .cloned()
        .ok_or_else(|| {
            anyhow::anyhow!(
                "the bridge catalog response has no entries array; the v0.9 catalog endpoint \
                 may not be deployed — nothing was changed"
            )
        })
}

/// Replace terminal control characters and bound a hint title before printing it.
///
/// Catalog text is untrusted publisher input. The core rejects control/bidi characters in a
/// canonical document, but a bridge response is still treated as untrusted at the terminal edge.
fn safe_terminal_text(text: &str, max_chars: usize) -> String {
    let mut out = String::new();
    for (index, character) in text.chars().enumerate() {
        if index >= max_chars {
            out.push('…');
            break;
        }
        if character.is_control() {
            out.push('?');
        } else {
            out.push(character);
        }
    }
    out
}

fn render_catalog_list(entries: &[Value]) -> Result<String> {
    if entries.is_empty() {
        return Ok(
            "no public site hints in the bridge catalog\n\
             \x20 Publish an unsigned hint list with: openmesh-cli pages catalog import \
             <catalog.cbor> --yes\n\
             \x20 You can still open a site with: openmesh-cli pages browse om://<site-key>/<page>\n"
                .to_string(),
        );
    }
    let mut out = String::new();
    out.push_str(&format!(
        "{:<10}  {:>7}  {:<40}  {:>5}  {:>10}  {:<5}  {}\n",
        "site key", "version", "title", "pages", "bytes", "fresh", "source"
    ));
    for (index, entry) in entries.iter().enumerate() {
        let site = entry
            .get("site_key")
            .or_else(|| entry.get("site"))
            .and_then(Value::as_str)
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "catalog entry {index} has no site_key string in the bridge response"
                )
            })?;
        let site = SiteKey::from_hex(site)
            .with_context(|| format!("catalog entry {index} is not a 64-hex site key"))?;
        let version = entry.get("version").and_then(Value::as_u64).unwrap_or(0);
        let title = entry
            .get("title")
            .and_then(Value::as_str)
            .map(|title| safe_terminal_text(title, 40))
            .unwrap_or_else(|| "-".to_string());
        let pages = entry.get("pages").and_then(Value::as_u64).unwrap_or(0);
        let bytes = entry.get("bytes").and_then(Value::as_u64).unwrap_or(0);
        let fresh = match entry.get("fresh").and_then(Value::as_bool) {
            Some(true) => "yes",
            Some(false) => "no",
            None => "-",
        };
        let source = entry
            .get("source")
            .and_then(Value::as_str)
            .map(|source| safe_terminal_text(source, 12))
            .unwrap_or_else(|| "-".to_string());
        out.push_str(&format!(
            "{:<10}  {version:>7}  {title:<40}  {pages:>5}  {:>10}  {fresh:<5}  {source}\n",
            site.short_hex(),
            util::format_bytes(bytes as usize)
        ));
    }
    out.push_str(&format!(
        "\n{} unverified hint(s); a catalog is not a signature — open a site to verify its \
         manifest\n",
        entries.len()
    ));
    Ok(out)
}

/// The catalog GET body exactly as the bridge sent it, for `--json`.
fn catalog_json_text(response: &HttpResponse) -> String {
    String::from_utf8_lossy(&response.body).into_owned()
}

async fn pages_catalog_list(cli: &Cli, fresh: bool) -> Result<u8> {
    let response = catalog_get(cli, fresh).await?;
    if cli.json {
        // The endpoint body is emitted unchanged (only a trailing newline is added for shells).
        let body = catalog_json_text(&response);
        print!("{body}");
        if !body.ends_with('\n') {
            println!();
        }
        return Ok(0);
    }
    let value: Value = serde_json::from_slice(&response.body)
        .context("the bridge catalog response is not valid JSON")?;
    let entries = catalog_entries(&value)?;
    print!("{}", render_catalog_list(&entries)?);
    Ok(0)
}

/// Read one bridge entry as a catalog-document entry, ignoring bridge-only fields
/// (`source`, `first_seen_ms`, `last_seen_ms`, `fresh`).
fn catalog_entry_from_value(value: &Value, index: usize) -> Result<CatalogEntry> {
    let object = value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("catalog entry {index} is not a JSON object"))?;
    let string = |key: &str| -> Result<String> {
        object
            .get(key)
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| anyhow::anyhow!("catalog entry {index} has no {key} string"))
    };
    let number = |key: &str| -> Result<u64> {
        object
            .get(key)
            .and_then(Value::as_u64)
            .ok_or_else(|| anyhow::anyhow!("catalog entry {index} has no {key} integer"))
    };
    let site = SiteKey::from_hex(&string("site_key")?)
        .with_context(|| format!("catalog entry {index} site_key is not a 64-hex site key"))?;
    let pages = u32::try_from(number("pages")?)
        .with_context(|| format!("catalog entry {index} pages does not fit in 32 bits"))?;
    let bytes = u32::try_from(number("bytes")?)
        .with_context(|| format!("catalog entry {index} bytes does not fit in 32 bits"))?;
    let channel = match object.get("channel").and_then(Value::as_str) {
        Some(hex) => {
            let raw = hex_decode(hex)
                .with_context(|| format!("catalog entry {index} channel is not hexadecimal"))?;
            let raw: [u8; 8] = raw.try_into().map_err(|_| {
                anyhow::anyhow!("catalog entry {index} channel must be 8 bytes (16 hex characters)")
            })?;
            Some(ChannelHint::from_bytes(raw))
        }
        None => None,
    };
    Ok(CatalogEntry {
        site,
        version: number("version")?,
        title: string("title")?,
        pages,
        bytes,
        updated_ms: number("updated_ms")?,
        expires_ms: match object.get("expires_ms") {
            None | Some(Value::Null) => None,
            Some(value) => Some(value.as_u64().ok_or_else(|| {
                anyhow::anyhow!("catalog entry {index} expires_ms must be a non-negative integer")
            })?),
        },
        channel,
        description: match object.get("description") {
            None | Some(Value::Null) => None,
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| {
                        anyhow::anyhow!("catalog entry {index} description must be a string")
                    })?
                    .to_owned(),
            ),
        },
    })
}

async fn pages_catalog_export(cli: &Cli, out: &Path) -> Result<u8> {
    if out.exists() {
        bail!(
            "{}: refusing to overwrite an existing file; choose a new path (export never \
             replaces a file it did not create)",
            out.display()
        );
    }
    let response = catalog_get(cli, true).await?;
    let value: Value = serde_json::from_slice(&response.body)
        .context("the bridge catalog response is not valid JSON")?;
    let entries = catalog_entries(&value)?;
    if entries.is_empty() {
        bail!(
            "the bridge catalog has no fresh hints to export; `pages catalog list` shows the \
             current hints (including stale ones), and an empty export is not an error"
        );
    }
    if entries.len() > catalog_limits::MAX_CATALOG_ENTRIES {
        bail!(
            "the bridge tracks {} fresh hints but one v1 catalog document carries at most {}; \
             export cannot represent them all and does not truncate silently",
            entries.len(),
            catalog_limits::MAX_CATALOG_ENTRIES
        );
    }
    let mut document_entries = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        document_entries.push(catalog_entry_from_value(entry, index)?);
    }
    let document = CatalogDocument::new(document_entries).with_context(|| {
        "the bridge catalog cannot be represented as a valid v1 catalog document (entries, text \
         safety or limits); nothing was written"
    })?;
    let bytes = document.canonical_bytes()?;
    let id = document.id()?;
    std::fs::write(out, &bytes)
        .with_context(|| format!("writing canonical catalog CBOR to {}", out.display()))?;
    if cli.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({
                "out": out.display().to_string(),
                "format": "canonical-cbor page-catalog v1",
                "mime": MIME_PAGE_CATALOG_CBOR,
                "entries": document.entries.len(),
                "bytes": bytes.len(),
                "id": id.to_hex(),
                "unsigned": true,
            }))?
        );
    } else {
        println!(
            "# wrote {}: v1 catalog document, {} fresh hint(s), {}, id {}",
            out.display(),
            document.entries.len(),
            util::format_bytes(bytes.len()),
            id.to_hex()
        );
        println!(
            "# format: canonical CBOR ({MIME_PAGE_CATALOG_CBOR}); rebuilt from the bridge's \
             fresh hint listing."
        );
        println!(
            "# This file is UNSIGNED hint metadata: it contains no signature and proves nothing \
             about a site."
        );
        println!(
            "# Opening a site verifies its signed manifest; hints are never authority. Announce \
             with: pages catalog import {} --yes",
            out.display()
        );
    }
    Ok(0)
}

async fn pages_catalog_import(cli: &Cli, path: &Path, yes: bool) -> Result<u8> {
    let bytes =
        std::fs::read(path).with_context(|| format!("reading catalog {}", path.display()))?;
    let document = CatalogDocument::decode(&bytes).with_context(|| {
        format!(
            "{}: not a valid v1 canonical-CBOR catalog (max {} B, {} entries, unique sorted site \
             keys, safe text); nothing was announced",
            path.display(),
            catalog_limits::MAX_CATALOG_BYTES,
            catalog_limits::MAX_CATALOG_ENTRIES
        )
    })?;
    let canonical = document.canonical_bytes()?;
    let id = document.id()?;
    let now = now_ms();
    let total = document.entries.len();
    let fresh = document
        .fresh_entries(now, catalog_limits::DEFAULT_MAX_AGE_MS)
        .len();
    let expired = document
        .entries
        .iter()
        .filter(|entry| entry.is_expired(now))
        .count();
    if !cli.json {
        println!(
            "catalog: {} (v1, {total} hint(s), {}, id {})",
            path.display(),
            util::format_bytes(bytes.len()),
            id.to_hex()
        );
        println!(
            "freshness: {fresh}/{total} within the {}-day window, {expired} expired at the \
             receiving clock (expiry/freshness are display hints, never authority)",
            catalog_limits::DEFAULT_MAX_AGE_MS / (24 * 60 * 60 * 1_000)
        );
        if canonical != bytes {
            println!(
                "note: the file is valid but not canonical; announcing its {} B canonical form",
                canonical.len()
            );
        }
        if fresh == 0 {
            println!(
                "warning: no hint is within the freshness window; recipients may filter the \
                 whole announce"
            );
        }
    }
    if !yes {
        confirm_action(&format!(
            "Announce {total} unverified site hint(s) from {} on the Public Mesh? This publishes \
             the hint list, not the sites.",
            path.display()
        ))?;
    }
    let token = resolve_token(cli)?;
    let base = api_base(cli);
    let request = json!({
        "confirm": true,
        "catalog": base64_encode(&canonical),
    });
    let encoded = serde_json::to_vec(&request).context("encoding the catalog announce request")?;
    let headers = [("X-OpenMesh-Client", "cli"), ("X-OpenMesh-Confirm", "true")];
    let response = http_request(
        "POST",
        &base,
        "/api/pages/catalog/announce",
        &token,
        Some("application/json"),
        &headers,
        &encoded,
    )
    .await
    .with_context(|| {
        format!(
            "cannot reach the bridge catalog announce endpoint at {base}; nothing was published"
        )
    })?;
    if !(200..300).contains(&response.status) {
        return Err(catalog_status_error("announce", &response, &token));
    }
    let value = serde_json::from_slice::<Value>(&response.body).unwrap_or(Value::Null);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(0);
    }
    let local_id = id.to_hex();
    let announced_id = value.get("id").and_then(Value::as_str).unwrap_or(&local_id);
    let announced_entries = value
        .get("entries")
        .and_then(Value::as_u64)
        .unwrap_or(total as u64);
    println!("announced catalog {announced_id}: {announced_entries} entries");
    match value.get("published").and_then(Value::as_bool) {
        Some(true) => println!(
            "published: true (unsigned Public Mesh hints; each site still verifies its signed \
             manifest)"
        ),
        Some(false) => println!("published: false (the bridge did not publish the catalog)"),
        None => println!("published: the bridge response did not report it"),
    }
    Ok(0)
}

async fn pages_catalog_clear(cli: &Cli, yes: bool) -> Result<u8> {
    let token = resolve_token(cli)?;
    if !yes {
        confirm_action(
            "Delete every catalog hint tracked by the bridge? Sites and cached pages are not \
             affected.",
        )?;
    }
    let response = http_request(
        "DELETE",
        &api_base(cli),
        "/api/pages/catalog?confirm=true",
        &token,
        Some("application/json"),
        &[("X-OpenMesh-Client", "cli"), ("X-OpenMesh-Confirm", "true")],
        br#"{"confirm":true}"#,
    )
    .await
    .with_context(|| {
        format!(
            "cannot reach the bridge catalog endpoint at {}; nothing was cleared",
            api_base(cli)
        )
    })?;
    if !(200..300).contains(&response.status) {
        return Err(catalog_status_error("clear", &response, &token));
    }
    let value = serde_json::from_slice::<Value>(&response.body).unwrap_or(Value::Null);
    if cli.json {
        println!("{}", serde_json::to_string_pretty(&value)?);
        return Ok(0);
    }
    match value.get("cleared").and_then(Value::as_u64) {
        Some(cleared) => {
            println!("cleared {cleared} catalog hint(s); sites and cached pages were not touched")
        }
        None => println!(
            "catalog cleared; the bridge response did not report a count (sites and cached pages \
             were not touched)"
        ),
    }
    Ok(0)
}

// ---------------------------------------------------------------------------------------------
// Authoring preview server (`pages serve`) — local, loopback-only, unsigned.
//
// The preview is built entirely from the local authoring directory: `site.json` plus the page
// JSON files, packed into canonical page CBOR exactly like `pages pack` but with no signing key.
// It never contacts a bridge, never serves a seed, and never writes anything. HTML escapes every
// page/descriptor string, renders links as text unless they are same-site, and the response CSP
// forbids scripts, stylesheets, images and every remote fetch.
// ---------------------------------------------------------------------------------------------

struct PreviewPage {
    path: String,
    title: String,
    block: BlockId,
    size: usize,
    html: String,
    json: Vec<u8>,
}

struct PreviewSite {
    pages: Vec<PreviewPage>,
    page_map: BTreeMap<String, usize>,
    index_html: String,
    site_json: Vec<u8>,
    manifest_json: Vec<u8>,
    profile: String,
    region: String,
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(character),
        }
    }
    out
}

fn preview_styles() -> &'static str {
    "<style>\
     :root{color-scheme:light dark}\
     body{font:16px/1.55 system-ui,-apple-system,sans-serif;max-width:44rem;margin:2rem auto;\
     padding:0 1rem}\
     header{display:flex;flex-wrap:wrap;gap:.75rem;justify-content:space-between;\
     border-bottom:1px solid #8884;padding-bottom:.5rem;margin-bottom:1.25rem}\
     header .note{color:#777}\
     h1,h2,h3,h4{line-height:1.2}\
     .path,.size,.target{color:#777;font-size:.9em}\
     ul.pages{padding-left:1.2rem}\
     li{margin:.35rem 0}\
     blockquote{border-left:3px solid #8886;margin:1rem 0;padding:.1rem 1rem;color:#555}\
     blockquote footer{font-size:.9em}\
     pre{background:#8881;padding:.75rem;overflow-x:auto;border-radius:6px}\
     code{font-family:ui-monospace,SFMono-Regular,monospace}\
     table{border-collapse:collapse;margin:1rem 0}\
     th,td{border:1px solid #8886;padding:.35rem .6rem;text-align:left}\
     .callout{border:1px solid #8886;border-left:4px solid #888;border-radius:6px;\
     padding:.5rem .9rem;margin:1rem 0}\
     .callout.warning{border-left-color:#b26b00}\
     .callout.tip{border-left-color:#2e7d32}\
     .image{font-style:italic;color:#666}\
     hr{border:0;border-top:1px solid #8886;margin:1.5rem 0}\
     </style>"
}

fn render_block_html(block: &Block) -> String {
    match block {
        Block::Heading { level, text } => {
            let level = (*level).clamp(1, 6);
            format!("<h{level}>{}</h{level}>\n", escape_html(text))
        }
        Block::Paragraph { text } => format!("<p>{}</p>\n", escape_html(text)),
        Block::List { variant, items } => {
            let tag = match variant {
                openmesh_core::pages::ListVariant::Bullet => "ul",
                openmesh_core::pages::ListVariant::Number => "ol",
            };
            let mut out = format!("<{tag}>\n");
            for item in items {
                out.push_str(&format!("<li>{}</li>\n", escape_html(item)));
            }
            out.push_str(&format!("</{tag}>\n"));
            out
        }
        Block::Quote { text, attribution } => {
            let mut out = format!("<blockquote><p>{}</p>", escape_html(text));
            if let Some(attribution) = attribution {
                out.push_str(&format!("<footer>— {}</footer>", escape_html(attribution)));
            }
            out.push_str("</blockquote>\n");
            out
        }
        Block::Code { text, lang } => {
            let class = lang
                .as_deref()
                .map(|lang| format!(" class=\"language-{}\"", escape_html(lang)))
                .unwrap_or_default();
            format!("<pre><code{class}>{}</code></pre>\n", escape_html(text))
        }
        Block::Table { columns, rows } => {
            let mut out = String::from("<table>\n<thead><tr>");
            for column in columns {
                out.push_str(&format!("<th>{}</th>", escape_html(column)));
            }
            out.push_str("</tr></thead>\n<tbody>\n");
            for row in rows {
                out.push_str("<tr>");
                for cell in row {
                    out.push_str(&format!("<td>{}</td>", escape_html(cell)));
                }
                out.push_str("</tr>\n");
            }
            out.push_str("</tbody>\n</table>\n");
            out
        }
        Block::Image {
            block,
            alt,
            caption,
        } => {
            let short_id = &block.to_hex()[..8];
            let mut out = format!(
                "<figure class=\"image\"><p>[image: {}] <code>{short_id}…</code></p>",
                escape_html(alt)
            );
            if let Some(caption) = caption {
                out.push_str(&format!(
                    "<figcaption>{}</figcaption>",
                    escape_html(caption)
                ));
            }
            out.push_str("</figure>\n");
            out
        }
        Block::Link { text, to } => {
            let label = escape_html(text);
            match parse_link_target(to) {
                Ok(LinkTarget::Page(path)) => {
                    format!(
                        "<p><a href=\"/{}\">{label}</a></p>\n",
                        escape_html(path.as_str())
                    )
                }
                Ok(LinkTarget::Site(address)) => format!(
                    "<p>{label} <span class=\"target\">{}</span></p>\n",
                    escape_html(&address.to_canonical())
                ),
                Err(_) => format!("<p>{label}</p>\n"),
            }
        }
        Block::Divider => "<hr>\n".to_string(),
        Block::Callout {
            variant,
            title,
            text,
        } => {
            let class = match variant {
                openmesh_core::pages::CalloutVariant::Info => "info",
                openmesh_core::pages::CalloutVariant::Tip => "tip",
                openmesh_core::pages::CalloutVariant::Warning => "warning",
            };
            let mut out = format!("<aside class=\"callout {class}\">");
            if let Some(title) = title {
                out.push_str(&format!("<h3>{}</h3>", escape_html(title)));
            }
            out.push_str(&format!("<p>{}</p></aside>\n", escape_html(text)));
            out
        }
        Block::Unsupported => String::new(),
    }
}

#[allow(clippy::too_many_arguments)]
fn render_preview_page(
    page: &Page,
    page_title: &str,
    site_title: &str,
    index: &str,
    site_key: Option<&SiteKey>,
    version: u64,
    page_count: usize,
) -> String {
    let mut content = String::new();
    for block in &page.blocks {
        content.push_str(&render_block_html(block));
    }
    let key_line = match site_key {
        Some(key) => format!("site <code>{}</code>", escape_html(&key.to_hex())),
        None => "no site key configured (preview only)".to_string(),
    };
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{title} — {site}</title>\n{styles}\n</head>\n<body>\n\
         <header><a href=\"/\">← All pages</a><span class=\"note\">authoring preview — unsigned, \
         loopback only</span></header>\n\
         <main>\n<article>\n<h1>{title}</h1>\n{content}</article>\n</main>\n\
         <footer><p class=\"note\">v{version} · {key_line} · index '{index}' · {page_count} \
         page(s) · no scripts or remote assets</p></footer>\n</body>\n</html>\n",
        title = escape_html(page_title),
        site = escape_html(site_title),
        styles = preview_styles(),
        index = escape_html(index),
        version = version,
        page_count = page_count,
    )
}

fn render_preview_index(
    site_title: &str,
    site_key: Option<&SiteKey>,
    version: u64,
    pages: &[PreviewPage],
) -> String {
    let key_line = match site_key {
        Some(key) => format!("site <code>{}</code>", escape_html(&key.to_hex())),
        None => "no site key configured (preview only)".to_string(),
    };
    let mut list = String::from("<ul class=\"pages\">\n");
    for page in pages {
        list.push_str(&format!(
            "<li><a href=\"/{}\">{}</a> <span class=\"path\">/{}</span> \
             <span class=\"size\">{}</span></li>\n",
            escape_html(&page.path),
            escape_html(&page.title),
            escape_html(&page.path),
            util::format_bytes(page.size)
        ));
    }
    list.push_str("</ul>\n");
    format!(
        "<!doctype html>\n<html lang=\"en\">\n<head>\n<meta charset=\"utf-8\">\n\
         <meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
         <title>{site} — authoring preview</title>\n{styles}\n</head>\n<body>\n\
         <header><strong>Authoring preview</strong><span class=\"note\">unsigned, loopback \
         only</span></header>\n\
         <main>\n<h1>{site}</h1>\n<p>v{version} · {key_line} · {} page(s)</p>\n{list}</main>\n\
         <footer><p class=\"note\">Local preview only: no bridge, no signing and no scripts or \
         remote assets.</p></footer>\n</body>\n</html>\n",
        pages.len(),
        site = escape_html(site_title),
        styles = preview_styles(),
        version = version,
    )
}

fn load_preview_site(dir: &Path, profile: &str, region: &str) -> Result<PreviewSite> {
    let (profile_ref, region_ref) = page_profile(profile, region)?;
    let cap = util::max_attachment_bytes(profile_ref, region_ref);
    let built = build_site_from_descriptor(dir, None, None, cap)
        .with_context(|| format!("{}: cannot build the authoring preview", dir.display()))?;
    if built.pages.is_empty() {
        bail!("{}: site.json lists no pages to preview", dir.display());
    }
    let site_title = built
        .pages
        .iter()
        .find(|page| page.path == built.descriptor.index)
        .map(|page| page.title.clone())
        .or_else(|| {
            dir.file_name()
                .and_then(|name| name.to_str())
                .map(str::to_owned)
        })
        .unwrap_or_else(|| "OpenWeb site".to_string());
    let (site_key, key_kind) = if built.descriptor.test_key.is_some() {
        (Some(built.manifest.site), "test-only")
    } else {
        (None, "not-configured")
    };

    let mut pages = Vec::with_capacity(built.pages.len());
    let mut page_map = BTreeMap::new();
    for (index, page) in built.pages.iter().enumerate() {
        let document = Page::from_cbor(&page.bytes).with_context(|| {
            format!(
                "{}: packed page '{}' is not canonical-CBOR OMPage",
                page.source.display(),
                page.path
            )
        })?;
        let html = render_preview_page(
            &document,
            &page.title,
            &site_title,
            &built.descriptor.index,
            site_key.as_ref(),
            built.manifest.version,
            built.pages.len(),
        );
        let json = serde_json::to_vec_pretty(&document)
            .with_context(|| format!("rendering page '{}' as JSON", page.path))?;
        page_map.insert(page.path.clone(), index);
        pages.push(PreviewPage {
            path: page.path.clone(),
            title: page.title.clone(),
            block: page.block,
            size: page.bytes.len(),
            html,
            json,
        });
    }

    let page_entries = pages
        .iter()
        .map(|page| {
            json!({
                "path": page.path,
                "title": page.title,
                "block": page.block.to_hex(),
                "bytes": page.size,
            })
        })
        .collect::<Vec<_>>();
    let asset_entries = built
        .assets
        .iter()
        .map(|asset| {
            json!({
                "block": asset.block.to_hex(),
                "mime": asset.mime,
                "bytes": asset.bytes.len(),
            })
        })
        .collect::<Vec<_>>();
    let site_json = serde_json::to_vec_pretty(&json!({
        "format": "openmesh-cli authoring preview v1",
        "preview": true,
        "unsigned": true,
        "note": "Local authoring preview. No signing key, seed or signature is included; a \
                 published site is still verified through its signed manifest.",
        "site": {
            "key": site_key.map(|key| key.to_hex()),
            "key_kind": key_kind,
            "version": built.manifest.version,
            "updated_ms": built.manifest.updated_ms,
            "index": &built.descriptor.index,
            "channel": built.descriptor.channel.map(|bytes| hex_encode(&bytes)),
        },
        "pages": page_entries,
        "assets": asset_entries,
    }))
    .context("rendering the preview descriptor JSON")?;
    let manifest_json = serde_json::to_vec_pretty(&json!({
        "preview": true,
        "note": "Unsigned authoring manifest body. This preview does not publish or sign; \
                 `pages pack`/`pages publish` use the bridge authoring key.",
        "manifest": &built.manifest,
    }))
    .context("rendering the preview manifest JSON")?;
    let index_html = render_preview_index(
        &site_title,
        site_key.as_ref(),
        built.manifest.version,
        &pages,
    );

    Ok(PreviewSite {
        pages,
        page_map,
        index_html,
        site_json,
        manifest_json,
        profile: profile.to_string(),
        region: region.to_string(),
    })
}

struct PreviewResponse {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
    allow: Option<&'static str>,
}

impl PreviewResponse {
    fn html(status: u16, body: String) -> Self {
        Self {
            status,
            content_type: "text/html; charset=utf-8",
            body: body.into_bytes(),
            allow: None,
        }
    }

    fn json(status: u16, body: Vec<u8>) -> Self {
        Self {
            status,
            content_type: "application/json; charset=utf-8",
            body,
            allow: None,
        }
    }

    fn text(status: u16, body: &'static str) -> Self {
        Self {
            status,
            content_type: "text/plain; charset=utf-8",
            body: body.as_bytes().to_vec(),
            allow: None,
        }
    }

    fn method_not_allowed() -> Self {
        Self {
            allow: Some("GET, HEAD"),
            ..Self::text(
                405,
                "method not allowed; this preview serves GET and HEAD only\n",
            )
        }
    }
}

fn preview_lookup(site: &PreviewSite, target: &str) -> PreviewResponse {
    if !target.starts_with('/') {
        return PreviewResponse::text(400, "bad request: the request target must start with /\n");
    }
    // Percent-decoding is deliberately unsupported: routes are exact page paths, so an encoded
    // traversal attempt can only fail closed instead of being decoded into something else.
    if target.contains('%') {
        return PreviewResponse::text(404, "not found\n");
    }
    match target {
        "/" => return PreviewResponse::html(200, site.index_html.clone()),
        "/site.json" => return PreviewResponse::json(200, site.site_json.clone()),
        "/manifest.json" => return PreviewResponse::json(200, site.manifest_json.clone()),
        _ => {}
    }
    let path = &target[1..];
    if let Some(index) = site.page_map.get(path) {
        return PreviewResponse::html(200, site.pages[*index].html.clone());
    }
    if let Some(stem) = path.strip_suffix(".json")
        && let Some(index) = site.page_map.get(stem)
    {
        return PreviewResponse::json(200, site.pages[*index].json.clone());
    }
    PreviewResponse::text(404, "not found: no such preview page\n")
}

async fn read_preview_request(socket: &mut TcpStream) -> Result<Vec<u8>> {
    let mut buffer = Vec::with_capacity(1_024);
    let mut chunk = [0u8; 4_096];
    loop {
        let read = tokio::time::timeout(Duration::from_secs(5), socket.read(&mut chunk))
            .await
            .map_err(|_| anyhow::anyhow!("timed out reading the preview request"))??;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.len() > 16 * 1_024 {
            bail!("preview request head is too large");
        }
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    Ok(buffer)
}

async fn write_preview_response(
    socket: &mut TcpStream,
    response: &PreviewResponse,
    head_only: bool,
) -> Result<()> {
    let reason = match response.status {
        200 => "OK",
        400 => "Bad Request",
        404 => "Not Found",
        405 => "Method Not Allowed",
        _ => "Error",
    };
    let mut head = format!(
        "HTTP/1.1 {} {reason}\r\nContent-Type: {}\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nX-Content-Type-Options: nosniff\r\n\
         Referrer-Policy: no-referrer\r\nConnection: close\r\n\
         Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; base-uri 'none'; \
         form-action 'none'\r\n",
        response.status,
        response.content_type,
        response.body.len()
    );
    if let Some(allow) = response.allow {
        head.push_str(&format!("Allow: {allow}\r\n"));
    }
    head.push_str("\r\n");
    socket.write_all(head.as_bytes()).await?;
    if !head_only {
        socket.write_all(&response.body).await?;
    }
    socket.flush().await?;
    let _ = socket.shutdown().await;
    Ok(())
}

async fn handle_preview_connection(mut socket: TcpStream, site: Arc<PreviewSite>) {
    let request = match read_preview_request(&mut socket).await {
        Ok(request) => request,
        Err(_) => {
            let _ = write_preview_response(
                &mut socket,
                &PreviewResponse::text(400, "bad request\n"),
                false,
            )
            .await;
            return;
        }
    };
    let head = String::from_utf8_lossy(&request);
    let Some(request_line) = head.lines().next() else {
        let _ = write_preview_response(
            &mut socket,
            &PreviewResponse::text(400, "bad request\n"),
            false,
        )
        .await;
        return;
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default();
    let target = parts.next().unwrap_or_default();
    let head_only = method == "HEAD";
    let response = if !matches!(method, "GET" | "HEAD") {
        PreviewResponse::method_not_allowed()
    } else {
        let target = target.split(['?', '#']).next().unwrap_or_default();
        preview_lookup(&site, target)
    };
    let _ = write_preview_response(&mut socket, &response, head_only).await;
}

async fn serve_preview(listener: TcpListener, site: Arc<PreviewSite>) -> Result<()> {
    loop {
        let (socket, _) = listener
            .accept()
            .await
            .context("accepting a preview connection")?;
        let site = Arc::clone(&site);
        tokio::spawn(async move {
            handle_preview_connection(socket, site).await;
        });
    }
}

async fn pages_serve(site_dir: &Path, port: u16, profile: &str, region: &str) -> Result<u8> {
    let site = Arc::new(load_preview_site(site_dir, profile, region)?);
    let listener = TcpListener::bind(("127.0.0.1", port))
        .await
        .with_context(|| {
            format!(
                "cannot bind the authoring preview to 127.0.0.1:{port}; is another process using \
                 that port? This server is loopback-only by design"
            )
        })?;
    let address = listener
        .local_addr()
        .context("reading the preview listener address")?;
    println!(
        "authoring preview: http://{address}/ ({} page(s), profile {}/{}, loopback only)",
        site.pages.len(),
        site.profile,
        site.region
    );
    println!(
        "unsigned local preview: no bridge, no signing, no scripts or remote assets; Ctrl-C to \
         stop"
    );
    tokio::select! {
        served = serve_preview(listener, Arc::clone(&site)) => served?,
        signal = tokio::signal::ctrl_c() => {
            signal.context("waiting for Ctrl-C")?;
            println!("\nauthoring preview stopped");
        }
    }
    Ok(0)
}

fn confirm_action(prompt: &str) -> Result<()> {
    if !std::io::stdin().is_terminal() {
        bail!(
            "{prompt}\nRefusing without confirmation because stdin is not a terminal; \
             pass --yes for a non-interactive run"
        );
    }
    print!("{prompt} [y/N] ");
    std::io::stdout().flush().context("flushing the prompt")?;
    let mut answer = String::new();
    std::io::stdin()
        .read_line(&mut answer)
        .context("reading the confirmation")?;
    if !matches!(answer.trim(), "y" | "Y" | "yes" | "YES") {
        bail!("aborted: no confirmation");
    }
    Ok(())
}

struct HttpResponse {
    status: u16,
    content_type: String,
    body: Vec<u8>,
}

async fn http_request(
    method: &str,
    base: &str,
    path: &str,
    token: &str,
    content_type: Option<&str>,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Result<HttpResponse> {
    if base.starts_with("https://") || base.starts_with("wss://") {
        bail!(
            "the REST API helper does not support TLS ({base}); use a loopback http:// bridge, \
             or reach a remote bridge through an SSH tunnel/VPN"
        );
    }
    let rest = base.strip_prefix("http://").unwrap_or(base);
    let (authority, prefix) = rest.split_once('/').unwrap_or((rest, ""));
    let mut stream = TcpStream::connect(authority)
        .await
        .with_context(|| format!("connecting to bridge API at {base}"))?;
    let mut request = format!(
        "{method} {prefix}{path} HTTP/1.1\r\nHost: {authority}\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n"
    );
    if let Some(content_type) = content_type {
        request.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    for (name, value) in headers {
        request.push_str(&format!("{name}: {value}\r\n"));
    }
    request.push_str(&format!("Content-Length: {}\r\n\r\n", body.len()));
    let mut bytes = request.into_bytes();
    bytes.extend_from_slice(body);
    stream.write_all(&bytes).await?;
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await?;
    let split = response
        .windows(4)
        .position(|window| window == b"\r\n\r\n")
        .ok_or_else(|| anyhow::anyhow!("bridge returned a malformed HTTP response"))?;
    let head = String::from_utf8_lossy(&response[..split]);
    let status = head
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().nth(1))
        .and_then(|code| code.parse().ok())
        .unwrap_or(0);
    let content_type = head
        .lines()
        .skip(1)
        .find_map(|line| {
            let (name, value) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-type")
                .then(|| value.trim().to_string())
        })
        .unwrap_or_default();
    Ok(HttpResponse {
        status,
        content_type,
        body: response[split + 4..].to_vec(),
    })
}

fn render_page(page: &Page, width: usize) -> String {
    let width = width.max(32);
    let mut out = String::new();
    for block in &page.blocks {
        match block {
            Block::Heading { level, text } => {
                let hashes = "#".repeat((*level as usize).clamp(1, 4));
                out.push_str(&format!("{hashes} {text}\n\n"));
            }
            Block::Paragraph { text } => {
                for line in wrap_text(text, width) {
                    out.push_str(&line);
                    out.push('\n');
                }
                out.push('\n');
            }
            Block::List { variant, items } => {
                for (index, item) in items.iter().enumerate() {
                    let marker = match variant {
                        openmesh_core::pages::ListVariant::Bullet => "-".to_string(),
                        openmesh_core::pages::ListVariant::Number => format!("{}.", index + 1),
                    };
                    let indent = marker.len() + 1;
                    let wrapped = wrap_text(item, width.saturating_sub(indent));
                    for (line_index, line) in wrapped.iter().enumerate() {
                        if line_index == 0 {
                            out.push_str(&format!("{marker} {line}\n"));
                        } else {
                            out.push_str(&format!("{}  {line}\n", " ".repeat(marker.len())));
                        }
                    }
                }
                out.push('\n');
            }
            Block::Quote { text, attribution } => {
                for line in wrap_text(text, width.saturating_sub(2)) {
                    out.push_str(&format!("> {line}\n"));
                }
                if let Some(attribution) = attribution {
                    out.push_str(&format!("> — {attribution}\n"));
                }
                out.push('\n');
            }
            Block::Code { text, lang } => {
                if let Some(lang) = lang {
                    out.push_str(&format!("[{lang}]\n"));
                }
                for line in text.lines() {
                    out.push_str(&format!("    {line}\n"));
                }
                out.push('\n');
            }
            Block::Table { columns, rows } => {
                render_table(&mut out, columns, rows);
                out.push('\n');
            }
            Block::Image {
                block,
                alt,
                caption,
            } => {
                out.push_str(&format!(
                    "[image: {alt}] (block {}…)\n",
                    &block.to_hex()[..8]
                ));
                if let Some(caption) = caption {
                    out.push_str(&format!("  {caption}\n"));
                }
                out.push('\n');
            }
            Block::Link { text, to } => {
                if parse_link_target(to).is_err() {
                    // pages.md §4.6: a hostile/broken site may carry a blocked target; show the
                    // text with an explicit note and never navigate.
                    out.push_str(&format!("{text} (blocked external link: {to})\n\n"));
                } else {
                    out.push_str(&format!("{text} -> {to}\n\n"));
                }
            }
            Block::Divider => out.push_str("---\n\n"),
            Block::Callout {
                variant,
                title,
                text,
            } => {
                let label = match variant {
                    openmesh_core::pages::CalloutVariant::Info => "INFO",
                    openmesh_core::pages::CalloutVariant::Tip => "TIP",
                    openmesh_core::pages::CalloutVariant::Warning => "WARNING",
                };
                match title {
                    Some(title) => out.push_str(&format!("[{label}] {title}\n")),
                    None => out.push_str(&format!("[{label}]\n")),
                }
                for line in wrap_text(text, width.saturating_sub(2)) {
                    out.push_str(&format!("  {line}\n"));
                }
                out.push('\n');
            }
            Block::Unsupported => {
                out.push_str("[block not supported by this app — update OpenMesh]\n\n");
            }
        }
    }
    if page.unsupported_blocks() > 0 {
        out.push_str(&format!(
            "({} block(s) skipped because this app does not support them)\n",
            page.unsupported_blocks()
        ));
    }
    out
}

fn render_table(out: &mut String, columns: &[String], rows: &[Vec<String>]) {
    let mut widths = columns
        .iter()
        .map(|cell| cell.chars().count())
        .collect::<Vec<_>>();
    for row in rows {
        for (index, cell) in row.iter().enumerate() {
            if let Some(width) = widths.get_mut(index) {
                *width = (*width).max(cell.chars().count());
            }
        }
    }
    let separator = widths
        .iter()
        .map(|width| "-".repeat(*width + 2))
        .collect::<Vec<_>>()
        .join("+");
    out.push('+');
    out.push_str(&separator);
    out.push_str("+\n");
    out.push('|');
    for (index, column) in columns.iter().enumerate() {
        out.push_str(&format!(" {:<width$} |", column, width = widths[index]));
    }
    out.push('\n');
    out.push('+');
    out.push_str(&separator);
    out.push_str("+\n");
    for row in rows {
        out.push('|');
        for (index, cell) in row.iter().enumerate() {
            out.push_str(&format!(
                " {:<width$} |",
                cell,
                width = widths.get(index).copied().unwrap_or(0)
            ));
        }
        out.push('\n');
    }
    out.push('+');
    out.push_str(&separator);
    out.push_str("+\n");
}

fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let width = width.max(8);
    let mut lines = Vec::new();
    for raw in text.split('\n') {
        let mut line = String::new();
        for word in raw.split_whitespace() {
            if line.is_empty() {
                line.push_str(word);
            } else if line.chars().count() + 1 + word.chars().count() <= width {
                line.push(' ');
                line.push_str(word);
            } else {
                lines.push(std::mem::take(&mut line));
                line.push_str(word);
            }
        }
        lines.push(line);
    }
    lines
}

fn hex_encode(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(DIGITS[(byte >> 4) as usize] as char);
        out.push(DIGITS[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(input: &str) -> Result<Vec<u8>> {
    let trimmed = input.trim();
    if trimmed.len() % 2 != 0 {
        bail!("hex string has an odd number of characters");
    }
    let mut out = Vec::with_capacity(trimmed.len() / 2);
    let bytes = trimmed.as_bytes();
    for pair in bytes.chunks_exact(2) {
        let high = hex_value(pair[0]).ok_or_else(|| anyhow::anyhow!("not a hex character"))?;
        let low = hex_value(pair[1]).ok_or_else(|| anyhow::anyhow!("not a hex character"))?;
        out.push((high << 4) | low);
    }
    Ok(out)
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_base64_or_hex(input: &str) -> Result<Vec<u8>> {
    if input.len() % 2 == 0 && input.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return hex_decode(input);
    }
    base64_decode(input)
}

fn base64_decode(input: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut buffer = 0u32;
    let mut bits = 0u8;
    let mut padding = 0usize;
    for byte in input.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        if byte == b'=' {
            padding += 1;
            continue;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => bail!("not a base64 character"),
        };
        buffer = (buffer << 6) | value as u32;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buffer >> bits) as u8);
            buffer &= (1 << bits) - 1;
        }
    }
    if padding > 2 || bits >= 6 {
        bail!("invalid base64 padding");
    }
    Ok(out)
}

fn base64_encode(bytes: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let first = chunk[0] as u32;
        let second = chunk.get(1).copied().unwrap_or(0) as u32;
        let third = chunk.get(2).copied().unwrap_or(0) as u32;
        let packed = (first << 16) | (second << 8) | third;
        out.push(TABLE[((packed >> 18) & 63) as usize] as char);
        out.push(TABLE[((packed >> 12) & 63) as usize] as char);
        out.push(if chunk.len() > 1 {
            TABLE[((packed >> 6) & 63) as usize] as char
        } else {
            '='
        });
        out.push(if chunk.len() > 2 {
            TABLE[(packed & 63) as usize] as char
        } else {
            '='
        });
    }
    out
}

fn print_backbone_info(info: &Value, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(info)?);
        return Ok(());
    }
    let mode = info
        .get("mode")
        .and_then(|v| v.as_str())
        .unwrap_or("disabled");
    if info.get("enabled").and_then(|v| v.as_bool()) == Some(false) && mode == "disabled" {
        println!("Backbone mode is disabled on this bridge.");
        println!(
            "Enable it with: openmesh-cli backbone connect '<openmesh://backbone?...>' or from the web panel."
        );
        return Ok(());
    }
    println!(
        "backbone     mode={} enabled={} running={} bind={}:{} auth={} token_set={}",
        mode,
        info.get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        info.get("running")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
        info.get("bind").and_then(|v| v.as_str()).unwrap_or(""),
        info.get("port").and_then(|v| v.as_u64()).unwrap_or(0),
        info.get("auth").and_then(|v| v.as_str()).unwrap_or(""),
        info.get("token_set")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    );
    println!(
        "name         {}   public_host={}   max_peers={}   store_forward={}",
        info.get("name").and_then(|v| v.as_str()).unwrap_or(""),
        info.get("public_host")
            .and_then(|v| v.as_str())
            .unwrap_or("(auto)"),
        info.get("max_peers").and_then(|v| v.as_u64()).unwrap_or(0),
        info.get("store_forward")
            .and_then(|v| v.as_bool())
            .unwrap_or(false),
    );
    if let Some(allowlist) = info.get("allowlist").and_then(|v| v.as_array()) {
        println!(
            "allowlist    {}",
            if allowlist.is_empty() {
                "(empty: token only)".to_string()
            } else {
                allowlist
                    .iter()
                    .filter_map(|v| v.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        );
    }
    if let Some(totals) = info.get("totals") {
        println!(
            "peers        {}   frames in/out {}/{}   bytes in/out {}/{}   auth_failures={}",
            info.get("peers").and_then(|v| v.as_u64()).unwrap_or(0),
            totals
                .get("frames_in")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            totals
                .get("frames_out")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            totals.get("bytes_in").and_then(|v| v.as_u64()).unwrap_or(0),
            totals
                .get("bytes_out")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            totals
                .get("auth_failures")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
        );
    }
    if let Some(links) = info.get("links").and_then(|v| v.as_array()) {
        if links.is_empty() {
            println!("links        (none)");
        } else {
            let summary = links
                .iter()
                .map(|link| {
                    format!(
                        "{}({})",
                        link.get("name").and_then(|v| v.as_str()).unwrap_or("?"),
                        if link
                            .get("connected")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false)
                        {
                            "connected"
                        } else if link
                            .get("enabled")
                            .and_then(|v| v.as_bool())
                            .unwrap_or(false)
                        {
                            "connecting"
                        } else {
                            "disabled"
                        }
                    )
                })
                .collect::<Vec<_>>()
                .join(" ");
            println!("links        {summary}");
        }
    }
    Ok(())
}

async fn backbone_command(cli: &Cli, command: Option<&BackboneCommand>) -> Result<u8> {
    let base = api_base(cli);
    let token = resolve_token(cli)?;
    match command {
        None | Some(BackboneCommand::Info) => {
            let info = http_json("GET", &base, "/api/backbone", &token, None).await?;
            print_backbone_info(&info, cli.json)?;
        }
        Some(BackboneCommand::Peers) => {
            let value = http_json("GET", &base, "/api/backbone/peers", &token, None).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else if value.get("enabled").and_then(|v| v.as_bool()) == Some(false) {
                println!("Backbone mode is disabled on this bridge.");
            } else {
                let peers = value.as_array().cloned().unwrap_or_default();
                if peers.is_empty() {
                    println!("(no backbone peers)");
                } else {
                    println!(
                        "{:<18} {:<14} {:<9} {:<21} {:>7} {:>7} {:>6} auth",
                        "node id", "name", "direction", "remote", "frames", "bytes", "rtt"
                    );
                    for peer in peers {
                        println!(
                            "{:<18} {:<14} {:<9} {:<21} {:>7} {:>7} {:>6} {}",
                            peer.get("node_id").and_then(|v| v.as_str()).unwrap_or(""),
                            peer.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                            peer.get("direction").and_then(|v| v.as_str()).unwrap_or(""),
                            peer.get("remote_addr")
                                .and_then(|v| v.as_str())
                                .unwrap_or(""),
                            peer.get("frames_in").and_then(|v| v.as_u64()).unwrap_or(0)
                                + peer.get("frames_out").and_then(|v| v.as_u64()).unwrap_or(0),
                            peer.get("bytes_in").and_then(|v| v.as_u64()).unwrap_or(0)
                                + peer.get("bytes_out").and_then(|v| v.as_u64()).unwrap_or(0),
                            peer.get("rtt_ms")
                                .and_then(|v| v.as_u64())
                                .map(|rtt| format!("{rtt}ms"))
                                .unwrap_or_else(|| "-".to_string()),
                            peer.get("auth").and_then(|v| v.as_str()).unwrap_or(""),
                        );
                    }
                }
            }
        }
        Some(BackboneCommand::Kick { node_id }) => {
            let value = http_json(
                "DELETE",
                &base,
                &format!("/api/backbone/peers/{node_id}"),
                &token,
                None,
            )
            .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!(
                    "peer {node_id}: disconnected={}",
                    value
                        .get("disconnected")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                );
            }
        }
        Some(BackboneCommand::RotateToken) => {
            let value = http_json(
                "POST",
                &base,
                "/api/backbone/token/rotate",
                &token,
                Some(json!({})),
            )
            .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else if let Some(new_token) = value.get("token").and_then(|v| v.as_str()) {
                println!(
                    "New backbone token (shown once, old token is now invalid for new handshakes):"
                );
                println!("{new_token}");
                println!(
                    "Update any `openmesh-bridge join` gateways; connected peers stay up until they reconnect or are kicked."
                );
            } else {
                println!("Backbone mode is disabled on this bridge.");
            }
        }
        Some(BackboneCommand::Connect { url }) => {
            let value = http_json(
                "POST",
                &base,
                "/api/backbone/config",
                &token,
                Some(json!({ "join_url": url })),
            )
            .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!("Outbound backbone link requested; it reconnects with backoff.");
                if let Some(mode) = value.get("mode").and_then(|v| v.as_str()) {
                    println!("  mode        {mode}");
                }
                println!("  inspect     openmesh-cli backbone peers");
            }
        }
        Some(BackboneCommand::Disconnect { node_id }) => {
            let value = http_json(
                "DELETE",
                &base,
                &format!("/api/backbone/peers/{node_id}"),
                &token,
                None,
            )
            .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!(
                    "backbone link {node_id}: disconnected={}",
                    value
                        .get("disconnected")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                );
            }
        }
        Some(BackboneCommand::Links { command }) => {
            return links_command(cli, &base, &token, command.as_ref()).await;
        }
    }
    Ok(0)
}

// ---------------------------------------------------------------------------------------------
// Multiple outbound backbone links (remote-operations.md §3)
// ---------------------------------------------------------------------------------------------

async fn links_command(
    cli: &Cli,
    base: &str,
    token: &str,
    command: Option<&LinksCommand>,
) -> Result<u8> {
    match command {
        None | Some(LinksCommand::List) => {
            let value = http_json("GET", base, "/api/backbone/links", token, None).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                let links = value.as_array().cloned().unwrap_or_default();
                if links.is_empty() {
                    println!("(no outbound backbone links)");
                    println!(
                        "Add one with: openmesh-cli backbone links add --url                          '<openmesh://backbone?host=...&port=9443&token=...>' [--name oslo]"
                    );
                } else {
                    println!(
                        "{:<14} {:<8} {:<10} {:<19} {:<13} url",
                        "name", "enabled", "connected", "frames in/out", "last_error"
                    );
                    for link in links {
                        let stats = link.get("stats").cloned().unwrap_or(Value::Null);
                        let frames = format!(
                            "{}/{}",
                            stats.get("frames_in").and_then(|v| v.as_u64()).unwrap_or(0),
                            stats
                                .get("frames_out")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0)
                        );
                        println!(
                            "{:<14} {:<8} {:<10} {:<19} {:<13} {}",
                            link.get("name").and_then(|v| v.as_str()).unwrap_or(""),
                            link.get("enabled")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                            link.get("connected")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                            frames,
                            short_text(
                                link.get("last_error")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("-"),
                                13
                            ),
                            link.get("url").and_then(|v| v.as_str()).unwrap_or(""),
                        );
                    }
                }
            }
        }
        Some(LinksCommand::Add {
            url,
            name,
            disabled,
        }) => {
            let name = name.clone().unwrap_or_else(|| derive_link_name(url));
            let value = http_json(
                "PUT",
                base,
                &format!("/api/backbone/links/{name}"),
                token,
                Some(json!({ "url": url, "enabled": !disabled })),
            )
            .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!(
                    "link {name}: enabled={} connected={}",
                    value
                        .get("enabled")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(true),
                    value
                        .get("connected")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                );
                println!("  inspect     openmesh-cli backbone links list");
                println!("  peers       openmesh-cli backbone peers");
            }
        }
        Some(LinksCommand::Remove { name }) => {
            let value = http_json(
                "DELETE",
                base,
                &format!("/api/backbone/links/{name}"),
                token,
                None,
            )
            .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!(
                    "link {name}: deleted={}",
                    value
                        .get("deleted")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                );
            }
        }
    }
    Ok(0)
}

/// Derive a link name from a connection string: `name=` query value, else `host-port`.
fn derive_link_name(url: &str) -> String {
    let mut name = None;
    let mut host = None;
    let mut port = "9443";
    if let Some((_, query)) = url.split_once('?') {
        for pair in query.split('&') {
            let (key, value) = pair.split_once('=').unwrap_or((pair, ""));
            match key {
                "name" => name = Some(value.to_string()),
                "host" => host = Some(value.to_string()),
                "port" => port = value,
                _ => {}
            }
        }
    }
    let raw = name
        .filter(|value| !value.is_empty())
        .or_else(|| host.map(|host| format!("{host}-{port}")))
        .unwrap_or_else(|| "link".to_string());
    let sanitised: String = raw
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_lowercase()
            } else {
                '-'
            }
        })
        .collect();
    let trimmed = sanitised.trim_matches('-');
    let truncated: String = trimmed.chars().take(32).collect();
    if truncated.is_empty() {
        "link".to_string()
    } else {
        truncated
    }
}

fn short_text(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_string();
    }
    text.chars().take(max.saturating_sub(1)).collect::<String>() + "…"
}

/// Display-safe URL: keep scheme/host/path, drop query and fragment (they may carry keys).
fn redact_webhook_url(url: &str) -> String {
    redact_url_credentials(url)
}

// ---------------------------------------------------------------------------------------------
// Gateways (authenticated webhooks, remote-operations.md §2)
// ---------------------------------------------------------------------------------------------

async fn gateways_command(cli: &Cli, command: &GatewaysCommand) -> Result<u8> {
    let base = api_base(cli);
    let token = resolve_token(cli)?;
    match command {
        GatewaysCommand::List => {
            let value = http_json("GET", &base, "/api/gateways", &token, None).await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                let connectors = value
                    .get("connectors")
                    .and_then(|v| v.as_array())
                    .cloned()
                    .unwrap_or_default();
                if connectors.is_empty() {
                    println!("(no gateway connectors)");
                    println!(
                        "Add one with: openmesh-cli gateways set sms-ops --url                          https://adapter.example/hook --secret-env OUT=OPENMESH_SMS_OUT_SECRET                          --secret-env IN=OPENMESH_SMS_IN_SECRET --inbound --inbound-channel <id>"
                    );
                } else {
                    println!(
                        "{:<16} {:<8} {:<9} {:<10} {:<10} url / inbound",
                        "id", "enabled", "deliver", "failures", "inbound"
                    );
                    for connector in connectors {
                        let status = connector.get("status").cloned().unwrap_or(Value::Null);
                        let outbound = connector.get("outbound");
                        let inbound = connector.get("inbound");
                        let url = outbound
                            .and_then(|outbound| outbound.get("url"))
                            .and_then(|v| v.as_str())
                            .map(redact_webhook_url)
                            .unwrap_or_else(|| "-".to_string());
                        let inbound_path = inbound
                            .and_then(|inbound| inbound.get("inbound_path"))
                            .and_then(|v| v.as_str())
                            .unwrap_or("-");
                        println!(
                            "{:<16} {:<8} {:<9} {:<10} {:<10} {} {}",
                            connector.get("id").and_then(|v| v.as_str()).unwrap_or(""),
                            connector
                                .get("enabled")
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                            status
                                .get("deliveries")
                                .and_then(|v| v.as_u64())
                                .unwrap_or(0),
                            status.get("failures").and_then(|v| v.as_u64()).unwrap_or(0),
                            inbound
                                .and_then(|inbound| inbound.get("enabled"))
                                .and_then(|v| v.as_bool())
                                .unwrap_or(false),
                            url,
                            if inbound_path == "-" {
                                String::new()
                            } else {
                                format!("inbound={inbound_path}")
                            }
                        );
                    }
                }
            }
        }
        GatewaysCommand::Show { id } => {
            let gateway = fetch_gateway(&base, &token, id).await?;
            print_gateway(&gateway, cli.json)?;
        }
        GatewaysCommand::Set {
            id,
            from_file,
            url,
            secret_env,
            channel,
            include_direct,
            include_attachments,
            timeout_ms,
            max_retries,
            inbound,
            inbound_channel,
            inbound_secret_env,
            max_chars,
            disable,
        } => {
            let mut body = if let Some(path) = from_file {
                let bytes = tokio::fs::read(path)
                    .await
                    .with_context(|| format!("reading gateway config {}", path.display()))?;
                serde_json::from_slice::<Value>(&bytes)
                    .with_context(|| format!("parsing gateway config {}", path.display()))?
            } else {
                // Patch the existing connector when it exists, else start a fresh one.
                fetch_gateway(&base, &token, id)
                    .await
                    .unwrap_or_else(|_| json!({ "id": id, "kind": "webhook", "enabled": true }))
            };
            if !body.is_object() {
                bail!("gateway config must be a JSON object");
            }
            body["id"] = json!(id);
            for spec in secret_env {
                apply_secret_env(&mut body, spec)?;
            }
            if let Some(url) = url {
                gateway_section(&mut body, "outbound", true)?.insert("url".into(), json!(url));
            }
            if !channel.is_empty() {
                gateway_section(&mut body, "outbound", true)?
                    .insert("channel_ids".into(), json!(channel));
            }
            if *include_direct {
                gateway_section(&mut body, "outbound", true)?
                    .insert("include_direct".into(), json!(true));
            }
            if *include_attachments {
                gateway_section(&mut body, "outbound", true)?
                    .insert("include_attachments".into(), json!(true));
            }
            if let Some(timeout) = timeout_ms {
                gateway_section(&mut body, "outbound", true)?
                    .insert("timeout_ms".into(), json!(timeout));
            }
            if let Some(retries) = max_retries {
                gateway_section(&mut body, "outbound", true)?
                    .insert("max_retries".into(), json!(retries));
            }
            if *inbound {
                let section = gateway_section(&mut body, "inbound", true)?;
                section.insert("enabled".into(), json!(true));
                if let Some(channel_id) = inbound_channel {
                    section.insert("channel_id".into(), json!(channel_id));
                }
                if let Some(env) = inbound_secret_env {
                    section.insert("secret_env".into(), json!(strip_env_direction(env)));
                }
                section
                    .entry("max_chars".to_string())
                    .or_insert_with(|| json!(400));
                if !section.contains_key("secret_env") {
                    bail!("--inbound requires --inbound-secret-env IN=NAME");
                }
                if !section.contains_key("channel_id") {
                    bail!("--inbound requires --inbound-channel <CHANNEL_ID>");
                }
            } else {
                if inbound_secret_env.is_some() || inbound_channel.is_some() || max_chars.is_some()
                {
                    let section = gateway_section(&mut body, "inbound", true)?;
                    if let Some(env) = inbound_secret_env {
                        section.insert("secret_env".into(), json!(strip_env_direction(env)));
                    }
                    if let Some(channel_id) = inbound_channel {
                        section.insert("channel_id".into(), json!(channel_id));
                    }
                    if let Some(max) = max_chars {
                        section.insert("max_chars".into(), json!(max));
                    }
                }
            }
            if *disable {
                body["enabled"] = json!(false);
            } else if body.get("enabled").is_none() {
                body["enabled"] = json!(true);
            }
            let value = http_json(
                "PUT",
                &base,
                &format!("/api/gateways/{id}"),
                &token,
                Some(body),
            )
            .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!("gateway {id} saved.");
                print_gateway(&value, false)?;
            }
        }
        GatewaysCommand::Remove { id } => {
            let value = http_json(
                "DELETE",
                &base,
                &format!("/api/gateways/{id}"),
                &token,
                None,
            )
            .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!(
                    "gateway {id}: deleted={}",
                    value
                        .get("deleted")
                        .and_then(|v| v.as_bool())
                        .unwrap_or(false)
                );
            }
        }
        GatewaysCommand::Test { id } => {
            let value = http_json(
                "POST",
                &base,
                &format!("/api/gateways/{id}/test"),
                &token,
                Some(json!({})),
            )
            .await?;
            if cli.json {
                println!("{}", serde_json::to_string_pretty(&value)?);
            } else {
                println!(
                    "test {id}: ok={} status={} attempts={}",
                    value.get("ok").and_then(|v| v.as_bool()).unwrap_or(false),
                    value
                        .get("status")
                        .and_then(|v| v.as_u64())
                        .map(|status| status.to_string())
                        .unwrap_or_else(|| "-".to_string()),
                    value.get("attempts").and_then(|v| v.as_u64()).unwrap_or(0),
                );
                if let Some(error) = value.get("error").and_then(|v| v.as_str()) {
                    println!("  error       {error}");
                }
            }
        }
    }
    Ok(0)
}

fn strip_env_direction(value: &str) -> String {
    let value = value.trim();
    value
        .split_once('=')
        .filter(|(direction, _)| {
            matches!(
                direction.trim().to_ascii_uppercase().as_str(),
                "OUT" | "OUTBOUND" | "IN" | "INBOUND"
            )
        })
        .map(|(_, name)| name.to_string())
        .unwrap_or_else(|| value.to_string())
}

fn apply_secret_env(body: &mut Value, spec: &str) -> Result<()> {
    let Some((direction, name)) = spec.split_once('=') else {
        bail!("--secret-env expects OUT=NAME or IN=NAME");
    };
    let name = name.trim();
    if name.is_empty() {
        bail!("--secret-env: the environment variable name must not be empty");
    }
    match direction.trim().to_ascii_uppercase().as_str() {
        "OUT" | "OUTBOUND" => {
            gateway_section(body, "outbound", true)?.insert("secret_env".into(), json!(name));
        }
        "IN" | "INBOUND" => {
            gateway_section(body, "inbound", true)?.insert("secret_env".into(), json!(name));
        }
        other => bail!("--secret-env direction must be OUT or IN (got {other})"),
    }
    Ok(())
}

fn gateway_section<'a>(
    body: &'a mut Value,
    key: &str,
    create: bool,
) -> Result<&'a mut serde_json::Map<String, Value>> {
    let object = body
        .as_object_mut()
        .ok_or_else(|| anyhow::anyhow!("gateway config must be a JSON object"))?;
    if create && !object.contains_key(key) {
        object.insert(key.to_string(), json!({}));
    }
    object
        .get_mut(key)
        .and_then(|value| value.as_object_mut())
        .ok_or_else(|| anyhow::anyhow!("gateway {key} section must be a JSON object"))
}

async fn fetch_gateway(base: &str, token: &str, id: &str) -> Result<Value> {
    let list = http_json("GET", base, "/api/gateways", token, None).await?;
    list.get("connectors")
        .and_then(|v| v.as_array())
        .and_then(|connectors| {
            connectors
                .iter()
                .find(|connector| connector.get("id").and_then(|v| v.as_str()) == Some(id))
        })
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("gateway '{id}' not found"))
}

fn print_gateway(gateway: &Value, json: bool) -> Result<()> {
    if json {
        println!("{}", serde_json::to_string_pretty(gateway)?);
        return Ok(());
    }
    println!(
        "id           {}   kind={} enabled={}",
        gateway.get("id").and_then(|v| v.as_str()).unwrap_or(""),
        gateway
            .get("kind")
            .and_then(|v| v.as_str())
            .unwrap_or("webhook"),
        gateway
            .get("enabled")
            .and_then(|v| v.as_bool())
            .unwrap_or(false)
    );
    if let Some(outbound) = gateway
        .get("outbound")
        .filter(|outbound| !outbound.is_null())
    {
        println!(
            "outbound     {}  secret_env={} set={}",
            redact_webhook_url(outbound.get("url").and_then(|v| v.as_str()).unwrap_or("")),
            outbound
                .get("secret_env")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
            outbound
                .get("secret_set")
                .and_then(|v| v.as_bool())
                .unwrap_or(false)
        );
        println!(
            "             channels={} include_direct={} include_attachments={} timeout_ms={} max_retries={}",
            outbound
                .get("channel_ids")
                .and_then(|v| v.as_array())
                .map(|ids| {
                    if ids.is_empty() {
                        "all".to_string()
                    } else {
                        ids.iter()
                            .filter_map(|id| id.as_str())
                            .collect::<Vec<_>>()
                            .join(",")
                    }
                })
                .unwrap_or_else(|| "all".to_string()),
            outbound
                .get("include_direct")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            outbound
                .get("include_attachments")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            outbound
                .get("timeout_ms")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            outbound
                .get("max_retries")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
        );
    } else {
        println!("outbound     (not configured)");
    }
    if let Some(inbound) = gateway.get("inbound").filter(|inbound| !inbound.is_null()) {
        println!(
            "inbound      enabled={} secret_env={} set={} channel={} max_chars={}",
            inbound
                .get("enabled")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            inbound
                .get("secret_env")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
            inbound
                .get("secret_set")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            inbound
                .get("channel_id")
                .and_then(|v| v.as_str())
                .unwrap_or(""),
            inbound
                .get("max_chars")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
        );
        if let Some(path) = inbound.get("inbound_path").and_then(|v| v.as_str()) {
            println!(
                "inbound url  POST {}  (X-OpenMesh-Signature: sha256=<hex HMAC-SHA256>)",
                path
            );
        }
    } else {
        println!("inbound      (not configured)");
    }
    if let Some(status) = gateway.get("status") {
        println!(
            "status       deliveries={} failures={} retries={} last_status={} last_error={}",
            status
                .get("deliveries")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            status.get("failures").and_then(|v| v.as_u64()).unwrap_or(0),
            status.get("retries").and_then(|v| v.as_u64()).unwrap_or(0),
            status
                .get("last_status")
                .and_then(|v| v.as_u64())
                .map(|status| status.to_string())
                .unwrap_or_else(|| "-".to_string()),
            status
                .get("last_error")
                .and_then(|v| v.as_str())
                .unwrap_or("-"),
        );
        println!(
            "inbound      accepted={} rejected={}",
            status
                .get("inbound_accepted")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
            status
                .get("inbound_rejected")
                .and_then(|v| v.as_u64())
                .unwrap_or(0),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_names_derive_from_connection_strings() {
        assert_eq!(
            derive_link_name(
                "openmesh://backbone?host=mesh.example.org&port=9443&token=abc&name=oslo"
            ),
            "oslo"
        );
        assert_eq!(
            derive_link_name("openmesh://backbone?host=mesh.example.org&port=9443&token=abc"),
            "mesh-example-org-9443"
        );
        assert_eq!(
            derive_link_name("openmesh://backbone?host=10.0.0.5&port=9555"),
            "10-0-0-5-9555"
        );
        assert!(!derive_link_name("garbage").is_empty());
    }

    #[test]
    fn gateway_display_urls_are_redacted() {
        assert_eq!(
            redact_webhook_url("https://hooks.example/services/T000/B000/secret?token=abc"),
            "https://hooks.example/services/T000/B000/secret"
        );
        assert_eq!(
            redact_webhook_url("https://gateway.example/openmesh"),
            "https://gateway.example/openmesh"
        );
        assert!(
            !redact_webhook_url("https://user:pass@gateway.example/hook?api_key=super-secret")
                .contains("super-secret")
        );
    }

    #[test]
    fn gateway_secret_env_specs_target_outbound_and_inbound() {
        let mut body = json!({ "id": "sms-ops" });
        apply_secret_env(&mut body, "OUT=OPENMESH_SMS_OUT_SECRET").unwrap();
        apply_secret_env(&mut body, "IN=OPENMESH_SMS_IN_SECRET").unwrap();
        assert_eq!(body["outbound"]["secret_env"], "OPENMESH_SMS_OUT_SECRET");
        assert_eq!(body["inbound"]["secret_env"], "OPENMESH_SMS_IN_SECRET");
        assert!(apply_secret_env(&mut body, "OPENMESH_BARE").is_err());
        assert!(apply_secret_env(&mut body, "SIDEWAYS=NAME").is_err());
        assert_eq!(
            strip_env_direction("IN=OPENMESH_SMS_IN_SECRET"),
            "OPENMESH_SMS_IN_SECRET"
        );
        assert_eq!(
            strip_env_direction("OPENMESH_SMS_IN_SECRET"),
            "OPENMESH_SMS_IN_SECRET"
        );
    }

    #[test]
    fn authority_parsing() {
        assert_eq!(
            ws_authority("ws://127.0.0.1:8787/api/ws").unwrap(),
            "127.0.0.1:8787"
        );
        assert_eq!(
            ws_authority("ws://bridge.local/api/ws").unwrap(),
            "bridge.local:80"
        );
        assert!(ws_authority("garbage").is_ok());
    }

    #[test]
    fn clock_formatting() {
        assert_eq!(clock(0), "00:00:00");
        assert_eq!(clock(3_661_000), "01:01:01");
    }

    #[test]
    fn mime_guessing() {
        assert_eq!(mime_for_path(std::path::Path::new("a.jpg")), "image/jpeg");
        assert_eq!(
            mime_for_path(std::path::Path::new("a.bin")),
            "application/octet-stream"
        );
    }

    #[test]
    fn airtime_runs() {
        assert_eq!(airtime("MEDIUM_FAST", 5120, "EU868", None).unwrap(), 0);
        assert_eq!(airtime("MEDIUM_FAST", 5120, "EU868", Some(50)).unwrap(), 0);
        assert!(airtime("NOPE", 1, "EU868", None).is_err());
        assert!(airtime("MEDIUM_FAST", 1, "NOPE", None).is_err());
        // SHORT_TURBO (500 kHz) is not legal in EU868 (250 kHz) but is in US915 (500 kHz).
        assert!(airtime("SHORT_TURBO", 5120, "EU868", None).is_err());
        assert_eq!(airtime("SHORT_TURBO", 5120, "US915", None).unwrap(), 0);
    }

    #[test]
    fn regulatory_gating_rules() {
        let region = region_legal("EU868").expect("EU868");
        // Exceeding values need the acknowledgement flag.
        assert!(override_requires_risk(true, true));
        // Safe reductions do not.
        assert!(!override_requires_risk(true, false));
        // Disabling needs nothing.
        assert!(!override_requires_risk(false, true));
        let legal_duty = region.duty_cycle_pct.unwrap();
        assert!(override_values_exceed_legal(
            "EU868",
            Some(legal_duty + 1),
            None,
            None
        ));
        assert!(!override_values_exceed_legal(
            "EU868",
            Some(legal_duty),
            None,
            None
        ));
        assert!(override_values_exceed_legal(
            "EU868",
            None,
            Some(region.max_power_dbm + 1),
            None
        ));
        assert!(!override_values_exceed_legal(
            "EU868",
            None,
            Some(region.max_power_dbm),
            None
        ));
        assert!(override_values_exceed_legal(
            "EU868",
            None,
            None,
            Some(region.freq_khz + 1)
        ));
        assert!(!override_values_exceed_legal(
            "EU868",
            None,
            None,
            Some(region.freq_khz)
        ));
        // Unknown regions are conservative.
        assert!(override_values_exceed_legal("MARS", Some(1), None, None));
    }

    #[test]
    fn mcp_http_config_uses_url_and_header_placeholder() {
        let config = mcp_http_client_config("http://127.0.0.1:8787/mcp");
        let server = &config["mcpServers"]["openmesh"];
        assert_eq!(server["type"], "http");
        assert_eq!(server["url"], "http://127.0.0.1:8787/mcp");
        assert_eq!(
            server["headers"]["Authorization"],
            "Bearer ${OPENMESH_TOKEN}"
        );
        // No real token material is embedded in the generated config.
        let text = config.to_string();
        assert!(!text.contains("OPENMESH_TOKEN_FILE"));
        assert!(text.contains("${OPENMESH_TOKEN}"));
    }

    #[test]
    fn config_show_renders_legal_and_override() {
        let config = serde_json::json!({
            "node": {"name": "test", "class": "client", "announce_interval_s": 1800},
            "radio": {"profile": "MEDIUM_FAST", "region": "EU868", "tx_power_dbm": 27,
                       "frequency_mhz": 869.525, "interface": "udp"},
            "legal": {"region": "EU868", "max_power_dbm": 27, "duty_cycle_pct": 10,
                       "max_bw_khz": 250, "source": "CEPT"},
            "features": {"auto_announce": true, "store_forward": false, "position_sharing": false},
            "channels": [{"channel_id": "11223344aabbccdd", "name": "family", "psk_set": true}],
            "regulatory_override": {"enabled": true, "acknowledged": true, "duty_cycle_pct": 50,
                                     "max_power_dbm": null, "frequency_khz": null, "reason": "test"},
            "override_active": true,
            "override_warning": "Regulatory override active"
        });
        let rendered = format_config_show(&config);
        assert!(rendered.contains("legal         region=EU868"));
        assert!(rendered.contains("max_power=27 dBm"));
        assert!(rendered.contains("duty=10%"));
        assert!(rendered.contains("WARNING"));
        assert!(rendered.contains("Regulatory override active"));
    }

    #[tokio::test]
    async fn tls_api_urls_fail_closed_before_writing_credentials() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind listener");
        let addr = listener.local_addr().expect("listener addr");

        let error = http_json(
            "GET",
            &format!("https://{addr}"),
            "/api/health",
            "MARKER_TOKEN",
            None,
        )
        .await
        .expect_err("https base must be rejected");
        assert!(
            error.to_string().contains("does not support TLS"),
            "unexpected error: {error}"
        );
        // Nothing may have connected: no Authorization header can have left the process.
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept())
                .await
                .is_err(),
            "a TLS URL must not open a plaintext connection"
        );

        // Deriving REST from `--ws wss://` keeps the secure scheme (no silent downgrade).
        let cli = Cli::parse_from([
            "openmesh-cli",
            "--ws",
            &format!("wss://{addr}/api/ws"),
            "nodes",
        ]);
        assert_eq!(api_base(&cli), format!("https://{addr}"));
        assert!(ws_authority(&format!("wss://{addr}/api/ws")).is_err());
        // Plain loopback HTTP remains accepted.
        assert_eq!(
            api_base(&Cli::parse_from(["openmesh-cli", "nodes"])),
            "http://127.0.0.1:8787"
        );
    }

    #[test]
    fn attachment_send_waits_for_payload_completion() {
        let msg_id = 42u64;
        // Interim events while the resource is still transferring.
        for data in [
            json!({"msg_id": msg_id, "kind": "resource_window", "res_id": 7}),
            json!({"msg_id": msg_id, "kind": "delivered"}),
            json!({"msg_id": msg_id, "delivered": true, "attachment": {"progress": 0.5}}),
            json!({"msg_id": msg_id, "delivered": true, "attachment": null}),
            json!({"msg_id": msg_id, "delivered": false, "attachment": {"progress": 1.0}}),
        ] {
            assert_eq!(
                classify_send_event("ack", &data, msg_id, true),
                SendCompletion::Interim,
                "must not finish on interim event {data}"
            );
        }
        assert_eq!(
            classify_send_event(
                "message_update",
                &json!({"msg_id": msg_id, "delivered": true, "attachment": {"progress": 0.5}}),
                msg_id,
                true
            ),
            SendCompletion::Interim
        );

        // Terminal events: resource_complete ack, or delivered with progress 1.0.
        assert_eq!(
            classify_send_event(
                "ack",
                &json!({"msg_id": msg_id, "kind": "resource_complete", "res_id": 7}),
                msg_id,
                true
            ),
            SendCompletion::Complete
        );
        assert_eq!(
            classify_send_event(
                "message_update",
                &json!({"msg_id": msg_id, "delivered": true, "attachment": {"progress": 1.0}}),
                msg_id,
                true
            ),
            SendCompletion::Complete
        );
        assert_eq!(
            classify_send_event(
                "message_update",
                &json!({"msg_id": msg_id, "cancelled": true, "delivered": false}),
                msg_id,
                true
            ),
            SendCompletion::Cancelled
        );
        // Unrelated ids never terminate the wait.
        assert_eq!(
            classify_send_event(
                "ack",
                &json!({"msg_id": 7, "kind": "delivered"}),
                msg_id,
                true
            ),
            SendCompletion::Interim
        );
    }

    #[test]
    fn text_send_completes_on_delivery_ack() {
        assert_eq!(
            classify_send_event("ack", &json!({"msg_id": 5, "kind": "delivered"}), 5, false),
            SendCompletion::Complete
        );
        assert_eq!(
            classify_send_event("ack", &json!({"msg_id": 5, "kind": "read"}), 5, false),
            SendCompletion::Complete
        );
        assert_eq!(
            classify_send_event(
                "ack",
                &json!({"msg_id": 5, "kind": "resource_window"}),
                5,
                false
            ),
            SendCompletion::Interim
        );
        assert_eq!(
            classify_send_event(
                "message_update",
                &json!({"msg_id": 5, "delivered": true}),
                5,
                false
            ),
            SendCompletion::Complete
        );
        assert_eq!(
            classify_send_event("ack", &json!({"msg_id": 5, "kind": "delivered"}), 5, true),
            SendCompletion::Interim,
            "an attachment must not finish on the announcement delivery ack"
        );
    }

    #[test]
    fn display_urls_never_include_query_credentials() {
        assert_eq!(
            redact_url_credentials("ws://127.0.0.1:8787/api/ws?token=secret"),
            "ws://127.0.0.1:8787/api/ws"
        );
        assert_eq!(
            redact_url_credentials("openmesh://backbone?host=x&token=secret#frag"),
            "openmesh://backbone"
        );
        assert_eq!(
            redact_webhook_url("https://gateway.example/hook?api_key=secret"),
            "https://gateway.example/hook"
        );
    }

    #[tokio::test]
    async fn failed_ws_connect_never_discloses_the_bridge_token() {
        // Appended token (the normal `--token` path).
        let cli = Cli::parse_from([
            "openmesh-cli",
            "--ws",
            "ws://127.0.0.1:1/api/ws",
            "--token",
            "MARKER_APPENDED_TOKEN",
            "nodes",
        ]);
        let error = match WsClient::connect(&cli).await {
            Ok(_) => panic!("connecting to port 1 must fail"),
            Err(error) => error,
        };
        let chain = format!("{error:#}");
        assert!(
            !chain.contains("MARKER_APPENDED_TOKEN"),
            "error chain disclosed the token: {chain}"
        );

        // Token supplied directly in `--ws` (must be redacted even though we do not append it).
        let cli = Cli::parse_from([
            "openmesh-cli",
            "--ws",
            "ws://127.0.0.1:1/api/ws?token=MARKER_INLINE_TOKEN",
            "--token",
            "OTHER_TOKEN",
            "nodes",
        ]);
        let error = match WsClient::connect(&cli).await {
            Ok(_) => panic!("connecting to port 1 must fail"),
            Err(error) => error,
        };
        let chain = format!("{error:#}");
        assert!(
            !chain.contains("MARKER_INLINE_TOKEN"),
            "error chain disclosed the inline token: {chain}"
        );
    }

    // --- OpenWeb pages ---------------------------------------------------------------------

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(label: &str) -> Self {
            static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
            let path = std::env::temp_dir().join(format!(
                "openmesh-cli-pages-{}-{}-{label}",
                std::process::id(),
                COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
            ));
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn join(&self, path: &str) -> PathBuf {
            self.0.join(path)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn repo_root() -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    fn fixture_site() -> PathBuf {
        repo_root().join("content/pages/fixtures/text-site")
    }

    fn fixture_delta_site() -> PathBuf {
        repo_root().join("content/pages/fixtures/delta-site")
    }

    fn fixture_image_site() -> PathBuf {
        repo_root().join("content/pages/fixtures/image-site")
    }

    fn fixture_delta() -> PathBuf {
        fixture_delta_site().join("delta.cbor")
    }

    fn fixture_site_key() -> String {
        "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220".to_string()
    }

    fn page_json(blocks: Value) -> Vec<u8> {
        serde_json::to_vec(&json!({ "v": 1, "blocks": blocks })).expect("page json")
    }

    #[test]
    fn pages_addresses_and_paths_parse_and_normalize() {
        let key = fixture_site_key();
        let address = PageAddress::parse(&format!("  om://{}/about  ", key.to_uppercase()))
            .expect("uppercase key normalizes");
        assert_eq!(address.site.to_hex(), key);
        assert_eq!(address.path.as_ref().map(PagePath::as_str), Some("about"));
        assert_eq!(address.to_canonical(), format!("om://{key}/about"));

        for bare in [format!("om://{key}"), format!("om://{key}/")] {
            let address = PageAddress::parse(&bare).expect("bare address");
            assert_eq!(address.path, None);
            assert_eq!(
                address
                    .resolve(&PagePath::parse("index").expect("index"))
                    .as_str(),
                "index"
            );
            assert_eq!(address.to_canonical(), format!("om://{key}"));
        }

        for rejected in [
            format!("https://{key}/about"),
            format!("om://{key}//about"),
            format!("om://{key}/about/"),
            format!("om://{key}/../etc"),
            format!("om://{key}/UPPER"),
            format!("om://0x{key}/about"),
            format!("om://{}/about", &key[..32]),
        ] {
            assert!(
                PageAddress::parse(&rejected).is_err(),
                "{rejected:?} must be rejected"
            );
        }

        for valid in ["index", "about", "notes/2026", "a-b_c.d/e"] {
            assert!(PagePath::parse(valid).is_ok(), "{valid}");
        }
        for invalid in [
            "", "/index", "index/", "a//b", "../etc", ".hidden", "UPPER", "a b",
        ] {
            assert!(PagePath::parse(invalid).is_err(), "{invalid:?}");
        }
    }

    #[test]
    fn pages_validation_reports_path_block_index_and_limit() {
        let dir = TempDir::new("bad-page");
        let path = dir.join("bad.json");
        let blocks = json!([
            { "type": "paragraph", "text": "x".repeat(1_001) },
            { "type": "link", "text": "web", "to": "https://example.com" }
        ]);
        std::fs::write(&path, page_json(blocks)).expect("write bad page");
        let error = pages_validate(&path, None, "EU868", None).expect_err("must reject");
        let text = format!("{error:#}");
        assert!(text.contains("bad.json"), "{text}");
        assert!(text.contains("block 0 (paragraph)"), "{text}");
        assert!(text.contains("1000"), "{text}");
        assert!(text.contains("block 1 (link)"), "{text}");
        assert!(text.contains("not allowed"), "{text}");

        // The checked-in fixture page is valid.
        let fixture_page = fixture_site().join("pages/index.json");
        assert!(pages_validate(&fixture_page, None, "EU868", None).is_ok());

        let missing = dir.join("nope.json");
        let error = pages_validate(&missing, None, "EU868", None).expect_err("missing path");
        assert!(format!("{error:#}").contains("no such file"));
    }

    #[tokio::test]
    async fn pages_pack_enforces_the_profile_cap_including_long_slow() {
        let dir = TempDir::new("cap-site");
        std::fs::create_dir_all(dir.join("pages")).expect("create pages dir");
        std::fs::write(
            dir.join("site.json"),
            serde_json::to_vec(&json!({
                "version": 1,
                "updated_ms": 1_767_225_600_000u64,
                "index": "index",
                "test_key": { "seed_hex": "54".repeat(32), "warning": "TEST ONLY" },
                "pages": [{ "path": "index", "title": "Too big", "file": "pages/index.json" }]
            }))
            .expect("site json"),
        )
        .expect("write site.json");
        let blocks = json!([
            { "type": "paragraph", "text": "a".repeat(600) },
            { "type": "paragraph", "text": "b".repeat(600) }
        ]);
        std::fs::write(dir.join("pages/index.json"), page_json(blocks)).expect("write page");
        let out = dir.join("site.ompb");
        let cli = Cli::parse_from(["openmesh-cli", "pages", "sites"]);
        let error = pages_pack(&cli, &dir.0, &out, "LONG_SLOW", "EU868")
            .await
            .expect_err("cap");
        let text = format!("{error:#}");
        assert!(text.contains("transport cap"), "{text}");
        assert!(text.contains("1080"), "{text}");
        assert!(!out.exists(), "a rejected pack must not write a bundle");

        // A page file is rejected by `validate --profile` too.
        let error = pages_validate(
            &dir.join("pages/index.json"),
            Some("LONG_SLOW"),
            "EU868",
            None,
        )
        .expect_err("cap");
        assert!(format!("{error:#}").contains("transport cap"));
    }

    #[tokio::test]
    async fn pages_pack_matches_the_text_site_fixture_and_is_deterministic() {
        let site = fixture_site();
        let dir = TempDir::new("pack");
        let first = dir.join("first.ompb");
        let second = dir.join("second.ompb");
        let cli = Cli::parse_from(["openmesh-cli", "pages", "sites"]);
        pages_pack(&cli, &site, &first, "MEDIUM_FAST", "EU868")
            .await
            .expect("pack");
        pages_pack(&cli, &site, &second, "MEDIUM_FAST", "EU868")
            .await
            .expect("pack again");
        let first_bytes = std::fs::read(&first).expect("read first");
        let second_bytes = std::fs::read(&second).expect("read second");
        assert_eq!(
            first_bytes, second_bytes,
            "pack output must be deterministic"
        );

        let value = try_parse_bundle_value(&first_bytes).expect("bundle value");
        let bundle = validate_bundle_value(&value, None).expect("valid bundle");
        assert_eq!(bundle.body.site.to_hex(), fixture_site_key());
        assert_eq!(bundle.body.version, 7);
        assert_eq!(bundle.body.index.as_str(), "index");
        assert_eq!(bundle.profile.as_deref(), Some("MEDIUM_FAST"));
        assert_eq!(
            bundle.manifest_bytes,
            std::fs::read(site.join("manifest-envelope.cbor")).expect("manifest")
        );

        let expected: Value =
            serde_json::from_slice(&std::fs::read(site.join("expected.json")).expect("expected"))
                .expect("expected json");
        let expected_pages = expected["pages"].as_array().expect("pages");
        assert_eq!(bundle.body.pages.len(), expected_pages.len());
        for (entry, expected_page) in bundle.body.pages.iter().zip(expected_pages) {
            assert_eq!(entry.path.as_str(), expected_page["path"].as_str().unwrap());
            assert_eq!(
                entry.block.to_hex(),
                expected_page["block"].as_str().unwrap()
            );
            assert_eq!(entry.size as u64, expected_page["size"].as_u64().unwrap());
            let fixture_block = std::fs::read(
                site.join("blocks")
                    .join(format!("{}.cbor", entry.path.as_str())),
            )
            .expect("fixture block");
            let bundle_block = bundle
                .blocks
                .iter()
                .find(|block| block.block == entry.block)
                .expect("bundle block");
            assert_eq!(bundle_block.bytes, fixture_block);
            assert_eq!(bundle_block.mime, MIME_PAGE_CBOR);
        }
    }

    #[tokio::test]
    async fn pages_pack_matches_the_image_site_fixture_and_is_deterministic() {
        let site = fixture_image_site();
        let dir = TempDir::new("image-pack");
        let first = dir.join("first.ompb");
        let second = dir.join("second.ompb");
        let cli = Cli::parse_from(["openmesh-cli", "pages", "sites"]);
        pages_pack(&cli, &site, &first, "MEDIUM_FAST", "EU868")
            .await
            .expect("pack the image site");
        pages_pack(&cli, &site, &second, "MEDIUM_FAST", "EU868")
            .await
            .expect("pack the image site again");
        assert_eq!(
            std::fs::read(&first).expect("first bundle"),
            std::fs::read(&second).expect("second bundle"),
            "image bundle output must be deterministic"
        );

        let value =
            try_parse_bundle_value(&std::fs::read(&first).expect("bundle")).expect("bundle value");
        let bundle = validate_bundle_value(&value, None).expect("valid image bundle");
        let expected: Value = serde_json::from_slice(
            &std::fs::read(site.join("expected.json")).expect("expected image metadata"),
        )
        .expect("expected json");
        assert_eq!(
            bundle.manifest_bytes,
            std::fs::read(site.join("manifest-envelope.cbor")).expect("manifest envelope"),
            "the CLI must reproduce the checked-in image-site manifest"
        );
        assert_eq!(bundle.body.assets.len(), 1);
        let asset = &bundle.body.assets[0];
        assert_eq!(asset.block.to_hex(), expected["assets"][0]["block"]);
        assert_eq!(asset.mime, "image/png");
        assert_eq!(
            asset.size as u64,
            expected["asset_files"][0]["size"].as_u64().unwrap()
        );
        let image = std::fs::read(site.join(expected["asset_files"][0]["file"].as_str().unwrap()))
            .expect("fixture image");
        assert_eq!(
            std::fs::read(site.join("blocks/index.cbor")).expect("page block"),
            bundle
                .blocks
                .iter()
                .find(|block| block.block == bundle.body.pages[0].block)
                .expect("page block in bundle")
                .bytes
        );
        assert!(
            bundle
                .blocks
                .iter()
                .any(|block| block.block == asset.block && block.bytes == image),
            "the bundle must carry the exact image bytes"
        );

        // A directory check reports the page and the image tier without touching the network.
        assert_eq!(
            pages_validate(&site, Some("MEDIUM_FAST"), "EU868", None).unwrap(),
            0
        );
        assert_eq!(
            pages_validate(&site, Some("LONG_SLOW"), "EU868", None).unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn pages_delta_pack_matches_the_checked_in_fixture_and_is_deterministic() {
        let dir = TempDir::new("delta-pack");
        let base = dir.join("base.ompb");
        let first = dir.join("first.ompd");
        let second = dir.join("second.ompd");
        let cli = Cli::parse_from(["openmesh-cli", "pages", "sites"]);
        pages_pack(&cli, &fixture_site(), &base, "MEDIUM_FAST", "EU868")
            .await
            .expect("pack the v7 base");
        pages_pack_delta(
            &cli,
            &fixture_delta_site(),
            &first,
            &base,
            "MEDIUM_FAST",
            "EU868",
        )
        .await
        .expect("pack the v7 -> v8 delta");
        pages_pack_delta(
            &cli,
            &fixture_delta_site(),
            &second,
            &base,
            "MEDIUM_FAST",
            "EU868",
        )
        .await
        .expect("pack the delta again");

        let first_bytes = std::fs::read(&first).expect("read first delta");
        let second_bytes = std::fs::read(&second).expect("read second delta");
        assert_eq!(
            first_bytes, second_bytes,
            "delta pack output must be deterministic"
        );
        assert_eq!(
            first_bytes,
            std::fs::read(fixture_delta()).expect("checked-in delta fixture"),
            "delta pack must reproduce content/pages/fixtures/delta-site/delta.cbor byte-for-byte"
        );

        let delta = PageDelta::decode(&first_bytes).expect("canonical delta");
        assert_eq!(delta.from_version, 7);
        assert_eq!(
            delta.manifest,
            std::fs::read(fixture_delta_site().join("manifest-envelope.cbor"))
                .expect("fixture target envelope"),
            "the delta embeds the exact signed target manifest"
        );
        assert_eq!(delta.blocks.len(), 1, "only the changed page is carried");
        assert_eq!(
            delta.blocks[0].bytes,
            std::fs::read(fixture_delta_site().join("blocks/index.cbor"))
                .expect("fixture carried block")
        );
        assert_eq!(delta.size().unwrap(), 1003);
        assert_eq!(delta.blocks[0].bytes.len(), 291);

        // The same file validates against the packed base with or without the profile cap.
        assert!(
            pages_validate(&first, None, "EU868", Some(&base)).is_ok(),
            "delta must validate against its base"
        );
        assert!(
            pages_validate(&first, Some("MEDIUM_FAST"), "EU868", Some(&base)).is_ok(),
            "delta must fit the MEDIUM_FAST cap"
        );
    }

    #[tokio::test]
    async fn pages_delta_pack_refuses_rollbacks_and_asset_or_image_changes() {
        let dir = TempDir::new("delta-refuse");
        let cli = Cli::parse_from(["openmesh-cli", "pages", "sites"]);

        // A v8 base cannot receive a v7 target delta: version numbers only move forward.
        let newer_base = dir.join("newer-base.ompb");
        pages_pack(
            &cli,
            &fixture_delta_site(),
            &newer_base,
            "MEDIUM_FAST",
            "EU868",
        )
        .await
        .expect("pack the v8 base");
        let rollback_out = dir.join("rollback.ompd");
        let error = pages_pack_delta(
            &cli,
            &fixture_site(),
            &rollback_out,
            &newer_base,
            "MEDIUM_FAST",
            "EU868",
        )
        .await
        .expect_err("rollback must be refused");
        let text = format!("{error:#}");
        assert!(text.contains("not newer"), "{text}");
        assert!(text.contains("rollback refused"), "{text}");
        assert!(
            !rollback_out.exists(),
            "a refused delta must not be written"
        );

        let base = dir.join("base.ompb");
        pages_pack(&cli, &fixture_site(), &base, "MEDIUM_FAST", "EU868")
            .await
            .expect("pack the v7 base");

        // A valid v0.9 image site packs, but a delta cannot carry its new asset block.
        let image_site = dir.join("image-site");
        std::fs::create_dir_all(image_site.join("pages")).expect("create pages dir");
        std::fs::create_dir_all(image_site.join("images")).expect("create images dir");
        let image_bytes = b"deterministic cli test image bytes";
        let image_block = block_id(image_bytes);
        std::fs::write(image_site.join("images/map.png"), image_bytes).expect("write image");
        std::fs::write(
            image_site.join("site.json"),
            serde_json::to_vec(&json!({
                "version": 9,
                "updated_ms": 1_767_312_000_000u64,
                "index": "index",
                "test_key": { "seed_hex": "54".repeat(32), "warning": "TEST ONLY" },
                "assets": [{
                    "block": image_block.to_hex(),
                    "mime": "image/png",
                    "file": "images/map.png"
                }],
                "pages": [{ "path": "index", "title": "With image", "file": "pages/index.json" }]
            }))
            .expect("site json"),
        )
        .expect("write image site.json");
        std::fs::write(
            image_site.join("pages/index.json"),
            page_json(json!([
                { "type": "paragraph", "text": "image follows" },
                { "type": "image", "block": image_block.to_hex(), "alt": "map" }
            ])),
        )
        .expect("write image page");

        // The same descriptor packs to a bundle whose blocks include the image bytes.
        let image_bundle = dir.join("image.ompb");
        pages_pack(&cli, &image_site, &image_bundle, "MEDIUM_FAST", "EU868")
            .await
            .expect("pack the image site");
        let image_value = try_parse_bundle_value(&std::fs::read(&image_bundle).expect("bundle"))
            .expect("bundle value");
        let image_bundle =
            validate_bundle_value(&image_value, Some(12 * 1024)).expect("valid image bundle");
        assert_eq!(image_bundle.body.assets.len(), 1);
        assert_eq!(image_bundle.body.assets[0].block, image_block);
        assert_eq!(image_bundle.body.assets[0].size as usize, image_bytes.len());
        assert_eq!(image_bundle.body.assets[0].mime, "image/png");
        assert!(
            image_bundle
                .blocks
                .iter()
                .any(|block| block.block == image_block && block.bytes == image_bytes)
        );

        let image_out = dir.join("image.ompd");
        let error = pages_pack_delta(&cli, &image_site, &image_out, &base, "MEDIUM_FAST", "EU868")
            .await
            .expect_err("asset changes must be refused by a page delta");
        let text = format!("{error:#}");
        assert!(text.contains("asset list"), "{text}");
        assert!(text.contains("page-level only"), "{text}");
        assert!(!image_out.exists());

        // An image block whose asset is missing from the signed list is not packable.
        std::fs::write(
            image_site.join("site.json"),
            serde_json::to_vec(&json!({
                "version": 9,
                "updated_ms": 1_767_312_000_000u64,
                "index": "index",
                "test_key": { "seed_hex": "54".repeat(32), "warning": "TEST ONLY" },
                "pages": [{ "path": "index", "title": "With image", "file": "pages/index.json" }]
            }))
            .expect("site json"),
        )
        .expect("write unlisted image site.json");
        let unlisted = dir.join("unlisted.ompb");
        let error = pages_pack(&cli, &image_site, &unlisted, "MEDIUM_FAST", "EU868")
            .await
            .expect_err("an unlisted image block must be rejected");
        assert!(
            format!("{error:#}").contains("not listed in the manifest assets"),
            "{error:#}"
        );
        assert!(!unlisted.exists());
    }

    #[tokio::test]
    async fn pages_validate_delta_requires_and_checks_its_base() {
        let dir = TempDir::new("delta-validate");
        let base = dir.join("base.ompb");
        let cli = Cli::parse_from(["openmesh-cli", "pages", "sites"]);
        pages_pack(&cli, &fixture_site(), &base, "MEDIUM_FAST", "EU868")
            .await
            .expect("pack the v7 base");
        let delta = fixture_delta();

        let error = pages_validate(&delta, None, "EU868", None)
            .expect_err("a delta needs its base to be validated");
        let text = format!("{error:#}");
        assert!(text.contains("page delta"), "{text}");
        assert!(text.contains("--base"), "{text}");
        assert!(text.contains("base.ompb"), "{text}");

        // A non-delta file with --base is a user error, not silently ignored.
        let error = pages_validate(
            &fixture_site().join("pages/index.json"),
            None,
            "EU868",
            Some(&base),
        )
        .expect_err("--base only applies to deltas");
        assert!(
            format!("{error:#}").contains("not a page delta"),
            "{error:#}"
        );
        assert!(
            pages_validate(
                &fixture_site().join("pages/index.json"),
                None,
                "EU868",
                None
            )
            .is_ok(),
            "existing validate inputs keep working"
        );

        // The same bytes against a newer base are a base-binding failure, not a panic.
        let wrong_base = dir.join("wrong-base.ompb");
        pages_pack(
            &cli,
            &fixture_delta_site(),
            &wrong_base,
            "MEDIUM_FAST",
            "EU868",
        )
        .await
        .expect("pack the v8 base");
        let error = pages_validate(&delta, None, "EU868", Some(&wrong_base))
            .expect_err("a v7 -> v8 delta cannot apply to a v8 cache");
        assert!(format!("{error:#}").contains("does not apply"), "{error:#}");

        // The LONG_SLOW cap admits the 1003 B fixture delta but a profile cap is applied.
        assert!(pages_validate(&delta, Some("LONG_SLOW"), "EU868", Some(&base)).is_ok());
    }

    #[test]
    fn pages_delta_publish_errors_are_actionable_and_never_include_the_token() {
        let response = HttpResponse {
            status: 409,
            content_type: "application/json".into(),
            body: br#"{"error":"conflict","message":"base version mismatch"}"#.to_vec(),
        };
        for (status, needle) in [
            (400, "malformed"),
            (401, "authentication failed"),
            (404, "/api/pages/delta"),
            (409, "cached version"),
            (413, "limit"),
            (422, "verification"),
        ] {
            let error = format!(
                "{:#}",
                delta_publish_error(status, &response, "MARKER_TOKEN")
            );
            assert!(error.contains(needle), "HTTP {status}: {error}");
            assert!(!error.contains("MARKER_TOKEN"), "{error}");
        }
    }

    #[tokio::test]
    async fn pages_publish_delta_shapes_the_bridge_request_against_a_local_server() {
        let dir = TempDir::new("delta-publish");
        let delta_path = dir.join("site.ompd");
        std::fs::copy(fixture_delta(), &delta_path).expect("copy fixture delta");
        let delta_bytes = std::fs::read(&delta_path).expect("delta bytes");

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let request = read_http_request(&mut socket).await;
            let body = json!({
                "ok": true,
                "site": "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220",
                "version": 8,
                "index": "index",
                "applied": {"updated": 1, "added": 0, "removed": 0, "reused": 4, "stale": 1},
                "bytes": 1003
            })
            .to_string();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write response");
            sender.send(request).expect("send request");
        });

        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "publish",
            delta_path.to_str().expect("delta path"),
            "--yes",
        ]);
        assert_eq!(
            pages_publish(&cli, &delta_path, true)
                .await
                .expect("publish delta"),
            0
        );
        let request = receiver.await.expect("request bytes");
        server.await.expect("server");

        let head_end = request
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("head end");
        let head = String::from_utf8_lossy(&request[..head_end]);
        let body = &request[head_end + 4..];
        assert!(
            head.starts_with("POST /api/pages/delta HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(
            head.contains("Authorization: Bearer MARKER_TOKEN"),
            "{head}"
        );
        assert!(head.contains("Content-Type: application/json"), "{head}");
        assert!(head.contains("X-OpenMesh-Client: cli"), "{head}");
        assert!(!body.windows(12).any(|window| window == b"MARKER_TOKEN"));

        let request_body: Value = serde_json::from_slice(body).expect("delta publish JSON");
        let object = request_body.as_object().expect("request object");
        assert_eq!(
            object.len(),
            2,
            "the delta request is exactly confirm + delta: {request_body}"
        );
        assert_eq!(request_body["confirm"], json!(true));
        assert!(
            request_body.get("manifest").is_none() && request_body.get("blocks").is_none(),
            "a delta is not a bundle publish request"
        );
        let delta = request_body["delta"].as_str().expect("delta base64");
        assert_eq!(
            base64_decode(delta).expect("delta bytes"),
            delta_bytes,
            "the bridge receives the canonical delta bytes"
        );
    }

    #[tokio::test]
    async fn pages_pack_reports_an_unreachable_production_signing_bridge() {
        let dir = TempDir::new("no-key");
        std::fs::create_dir_all(dir.join("pages")).expect("create pages dir");
        std::fs::write(
            dir.join("site.json"),
            serde_json::to_vec(&json!({
                "version": 1,
                "updated_ms": 1u64,
                "index": "index",
                "pages": [{ "path": "index", "title": "No key", "file": "pages/index.json" }]
            }))
            .expect("site json"),
        )
        .expect("write site.json");
        std::fs::write(
            dir.join("pages/index.json"),
            page_json(json!([{ "type": "paragraph", "text": "hello" }])),
        )
        .expect("write page");
        // Reserve and drop a loopback port so the bridge lookup fails fast and deterministically.
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        drop(listener);
        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "sites",
        ]);
        let error = pages_pack(&cli, &dir.0, &dir.join("out.ompb"), "MEDIUM_FAST", "EU868")
            .await
            .expect_err("no key");
        let text = format!("{error:#}");
        assert!(text.contains("cannot sign this site"), "{text}");
        assert!(text.contains("authoring key"), "{text}");
        assert!(text.contains("Start the bridge"), "{text}");
        assert!(!text.contains("contract gap"), "{text}");
        assert!(!text.contains("MARKER_TOKEN"), "{text}");
    }

    #[tokio::test]
    async fn pages_bundle_validation_rejects_hash_tamper_duplicates_and_missing_blocks() {
        let dir = TempDir::new("tamper");
        let out = dir.join("site.ompb");
        let cli = Cli::parse_from(["openmesh-cli", "pages", "sites"]);
        pages_pack(&cli, &fixture_site(), &out, "MEDIUM_FAST", "EU868")
            .await
            .expect("pack");
        let bytes = std::fs::read(&out).expect("bundle");
        let value = try_parse_bundle_value(&bytes).expect("bundle value");

        let mut tampered = value.clone();
        let original = tampered["blocks"][0]["bytes"]
            .as_str()
            .expect("hex")
            .to_string();
        let flipped = format!(
            "{}{}",
            if original.starts_with("00") {
                "01"
            } else {
                "00"
            },
            &original[2..]
        );
        tampered["blocks"][0]["bytes"] = Value::String(flipped);
        let error = validate_bundle_value(&tampered, None).expect_err("hash tamper");
        assert!(format!("{error:#}").contains("bytes hash"), "{error:#}");

        let mut duplicate = value.clone();
        let first = duplicate["blocks"][0].clone();
        duplicate["blocks"].as_array_mut().unwrap().push(first);
        let error = validate_bundle_value(&duplicate, None).expect_err("duplicate");
        assert!(format!("{error:#}").contains("duplicates"), "{error:#}");

        let mut missing = value.clone();
        missing["blocks"].as_array_mut().unwrap().remove(0);
        let error = validate_bundle_value(&missing, None).expect_err("missing block");
        assert!(
            format!("{error:#}").contains("does not contain it"),
            "{error:#}"
        );
    }

    fn sample_render_page() -> Page {
        let json = page_json(json!([
            { "type": "heading", "level": 2, "text": "Trail notes" },
            { "type": "paragraph", "text": "Water is available at the hut until 20:00." },
            { "type": "list", "variant": "bullet", "items": ["hut", "spring"] },
            { "type": "list", "variant": "number", "items": ["first", "second"] },
            { "type": "quote", "text": "Stay dry.", "attribution": "Ranger" },
            { "type": "code", "text": "let x = 1;", "lang": "rust" },
            { "type": "table", "columns": ["A", "B"], "rows": [["1", "2"]] },
            {
                "type": "image",
                "block": "11".repeat(32),
                "alt": "ridge map",
                "caption": "The ridge"
            },
            { "type": "link", "text": "About", "to": "about" },
            { "type": "link", "text": "Web", "to": "https://example.com" },
            { "type": "divider" },
            {
                "type": "callout",
                "variant": "warning",
                "title": "Careful",
                "text": "The pass closes at dusk."
            },
            { "type": "future-widget" }
        ]));
        Page::from_json(&json).expect("sample page")
    }

    #[test]
    fn pages_terminal_renderer_covers_every_v1_block_type() {
        let page = sample_render_page();
        let rendered = render_page(&page, 80);
        for needle in [
            "## Trail notes",
            "Water is available",
            "- hut",
            "1. first",
            "> Stay dry.",
            "> — Ranger",
            "[rust]",
            "let x = 1;",
            "+---+---+",
            "| A | B |",
            "[image: ridge map]",
            "The ridge",
            "About -> about",
            "Web (blocked external link: https://example.com)",
            "---",
            "[WARNING] Careful",
            "block not supported by this app",
            "1 block(s) skipped",
        ] {
            assert!(
                rendered.contains(needle),
                "missing {needle:?} in:\n{rendered}"
            );
        }
    }

    #[test]
    fn pages_browse_decodes_json_wrappers_data_fields_and_raw_cbor() {
        let page = Page::new(vec![Block::Paragraph {
            text: "from the bridge".into(),
        }]);
        let page_value: Value =
            serde_json::from_slice(&page.to_json().expect("json")).expect("value");

        let direct = HttpResponse {
            status: 200,
            content_type: "application/json".into(),
            body: serde_json::to_vec(&page_value).unwrap(),
        };
        assert_eq!(
            decode_page_response(&direct).expect("direct").blocks,
            page.blocks
        );

        let wrapped = HttpResponse {
            status: 200,
            content_type: "application/json".into(),
            body: serde_json::to_vec(&json!({ "page": page_value })).unwrap(),
        };
        assert_eq!(
            decode_page_response(&wrapped).expect("wrapped").blocks,
            page.blocks
        );

        let blocks_only = HttpResponse {
            status: 200,
            content_type: "application/json".into(),
            body: serde_json::to_vec(&json!({ "blocks": page_value["blocks"] })).unwrap(),
        };
        assert_eq!(
            decode_page_response(&blocks_only)
                .expect("blocks only")
                .blocks,
            page.blocks
        );

        let cbor = page.to_cbor().expect("cbor");
        let data = HttpResponse {
            status: 200,
            content_type: "application/json".into(),
            body: serde_json::to_vec(&json!({ "data": base64_encode(&cbor) })).unwrap(),
        };
        assert_eq!(
            decode_page_response(&data).expect("data field").blocks,
            page.blocks
        );

        let raw = HttpResponse {
            status: 200,
            content_type: "application/openmesh-page+cbor".into(),
            body: cbor,
        };
        assert_eq!(
            decode_page_response(&raw).expect("raw cbor").blocks,
            page.blocks
        );
    }

    #[test]
    fn pages_publish_errors_are_actionable_and_never_include_the_token() {
        let response = HttpResponse {
            status: 401,
            content_type: "application/json".into(),
            body: br#"{"error":"unauthorized","message":"bad bearer token"}"#.to_vec(),
        };
        let error = format!("{:#}", publish_error(401, &response, "MARKER_TOKEN"));
        assert!(error.contains("authentication failed"), "{error}");
        assert!(error.contains("bad bearer token"), "{error}");
        for (status, needle) in [
            (400, "malformed"),
            (401, "authentication failed"),
            (404, "no pages publish endpoint"),
            (409, "newer or different manifest version"),
            (413, "page-store quota"),
            (422, "signature/block verification"),
        ] {
            let error = format!("{:#}", publish_error(status, &response, "MARKER_TOKEN"));
            assert!(error.contains(needle), "HTTP {status}: {error}");
            assert!(!error.contains("MARKER_TOKEN"), "{error}");
        }
    }

    async fn read_http_request(socket: &mut tokio::net::TcpStream) -> Vec<u8> {
        let mut buffer = Vec::new();
        let mut chunk = [0u8; 8_192];
        loop {
            let read = socket.read(&mut chunk).await.expect("read request");
            if read == 0 {
                break;
            }
            buffer.extend_from_slice(&chunk[..read]);
            if let Some(head_end) = buffer.windows(4).position(|window| window == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&buffer[..head_end]);
                let length = head
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("content-length")
                            .then(|| value.trim().parse::<usize>().ok())
                            .flatten()
                    })
                    .unwrap_or(0);
                if buffer.len() >= head_end + 4 + length {
                    break;
                }
            }
        }
        buffer
    }

    #[tokio::test]
    async fn pages_publish_shapes_the_bridge_request_against_a_local_server() {
        let dir = TempDir::new("publish");
        let bundle_path = dir.join("site.ompb");
        let pack_cli = Cli::parse_from(["openmesh-cli", "pages", "sites"]);
        pages_pack(
            &pack_cli,
            &fixture_site(),
            &bundle_path,
            "MEDIUM_FAST",
            "EU868",
        )
        .await
        .expect("pack");
        let bundle_bytes = std::fs::read(&bundle_path).expect("bundle");
        let bundle = validate_bundle_value(
            &try_parse_bundle_value(&bundle_bytes).expect("bundle value"),
            None,
        )
        .expect("valid bundle");
        let expected_manifest = bundle.manifest_bytes.clone();
        let expected_blocks = bundle.blocks.clone();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let request = read_http_request(&mut socket).await;
            let body = format!(
                r#"{{"site":"{}","version":7,"pages":5}}"#,
                "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220"
            );
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write response");
            sender.send(request).expect("send request");
        });

        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "publish",
            bundle_path.to_str().expect("bundle path"),
            "--yes",
        ]);
        assert_eq!(
            pages_publish(&cli, &bundle_path, true)
                .await
                .expect("publish"),
            0
        );
        let request = receiver.await.expect("request bytes");
        server.await.expect("server");

        let head_end = request
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("head end");
        let head = String::from_utf8_lossy(&request[..head_end]);
        let body = &request[head_end + 4..];
        assert!(
            head.starts_with("POST /api/pages/publish HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(
            head.contains("Authorization: Bearer MARKER_TOKEN"),
            "{head}"
        );
        assert!(head.contains("Content-Type: application/json"), "{head}");
        assert!(head.contains("X-OpenMesh-Client: cli"), "{head}");
        assert!(!body.windows(12).any(|window| window == b"MARKER_TOKEN"));

        let request_body: Value = serde_json::from_slice(body).expect("publish JSON");
        assert_eq!(request_body["confirm"], json!(true));
        assert_eq!(request_body["public"], json!(true));
        assert_eq!(request_body["pinned"], json!(true));
        let manifest = request_body["manifest"].as_str().expect("manifest base64");
        assert_eq!(
            base64_decode(manifest).expect("manifest bytes"),
            expected_manifest
        );
        let blocks = request_body["blocks"].as_object().expect("blocks object");
        assert_eq!(blocks.len(), expected_blocks.len());
        for block in &expected_blocks {
            let encoded = blocks
                .get(&block.block.to_hex())
                .and_then(Value::as_str)
                .expect("block base64");
            assert_eq!(base64_decode(encoded).expect("block bytes"), block.bytes);
        }
    }

    #[tokio::test]
    async fn pages_pack_signs_with_the_bridge_authoring_key_and_is_deterministic() {
        let dir = TempDir::new("bridge-sign");
        std::fs::create_dir_all(dir.join("pages")).expect("create pages dir");
        std::fs::write(
            dir.join("site.json"),
            serde_json::to_vec(&json!({
                "version": 3,
                "updated_ms": 1_767_225_600_000u64,
                "index": "index",
                "pages": [{ "path": "index", "title": "Signed by bridge", "file": "pages/index.json" }]
            }))
            .expect("site json"),
        )
        .expect("write site.json");
        std::fs::write(
            dir.join("pages/index.json"),
            page_json(json!([{ "type": "paragraph", "text": "authoring key flow" }])),
        )
        .expect("write page");

        let identity = Identity::from_seed(&[0x6d; 32]);
        let site_key = SiteKey::from_identity(&identity);
        let expected_site = site_key.to_hex();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let server_identity = identity.clone();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for _ in 0..4 {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let request = read_http_request(&mut socket).await;
                let head_end = request
                    .windows(4)
                    .position(|window| window == b"\r\n\r\n")
                    .expect("head end");
                let head = String::from_utf8_lossy(&request[..head_end]).into_owned();
                let request_body = &request[head_end + 4..];
                let body = if head.starts_with("GET /api/pages/authoring-key ") {
                    serde_json::to_vec(&json!({
                        "site_key": expected_site,
                        "algorithm": "ed25519",
                    }))
                    .expect("authoring key json")
                } else {
                    assert!(head.starts_with("POST /api/pages/sign "), "{head}");
                    let request: Value =
                        serde_json::from_slice(request_body).expect("sign request json");
                    assert_eq!(request["confirm"], json!(true));
                    let body_bytes =
                        base64_decode(request["manifest_body"].as_str().expect("manifest body"))
                            .expect("manifest body base64");
                    let manifest: ManifestBody =
                        cbor_from_bytes(&body_bytes).expect("manifest body cbor");
                    assert_eq!(manifest.site, site_key, "pack must use the bridge site key");
                    let signature = server_identity.sign(
                        &openmesh_core::pages::manifest_signature_payload(&body_bytes),
                    );
                    let envelope = ManifestEnvelope {
                        body: body_bytes.clone(),
                        sig: signature,
                    };
                    serde_json::to_vec(&json!({
                        "site_key": expected_site,
                        "signature": base64_encode(&signature),
                        "envelope": base64_encode(&envelope.to_bytes()),
                    }))
                    .expect("sign json")
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket
                    .write_all(response.as_bytes())
                    .await
                    .expect("response head");
                socket.write_all(&body).await.expect("response body");
                requests.push(request);
            }
            sender.send(requests).expect("send requests");
        });

        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "sites",
        ]);
        let first = dir.join("first.ompb");
        let second = dir.join("second.ompb");
        pages_pack(&cli, &dir.0, &first, "MEDIUM_FAST", "EU868")
            .await
            .expect("pack with bridge signature");
        pages_pack(&cli, &dir.0, &second, "MEDIUM_FAST", "EU868")
            .await
            .expect("pack again with bridge signature");
        let requests = receiver.await.expect("requests");
        server.await.expect("server");

        let first_bytes = std::fs::read(&first).expect("first bundle");
        let second_bytes = std::fs::read(&second).expect("second bundle");
        assert_eq!(
            first_bytes, second_bytes,
            "bridge signing must be deterministic"
        );
        let bundle =
            validate_bundle_value(&try_parse_bundle_value(&first_bytes).expect("value"), None)
                .expect("valid bundle");
        assert_eq!(bundle.body.site, site_key);
        verify_manifest(&bundle.manifest_bytes, &site_key).expect("signed envelope");
        assert_eq!(
            requests.len(),
            4,
            "two packs must ask for the key and signature each"
        );
        assert!(requests.iter().all(|request| {
            !String::from_utf8_lossy(request).contains(&hex_encode(&identity.seed()))
        }));
    }

    #[tokio::test]
    async fn pages_browse_resolves_the_index_and_requests_one_page() {
        let key = fixture_site_key();
        let page = Page::new(vec![Block::Heading {
            level: 1,
            text: "Trail notes".into(),
        }]);
        let cbor = page.to_cbor().expect("cbor");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let server_key = key.clone();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for index in 0..2 {
                let (mut socket, _) = listener.accept().await.expect("accept");
                requests.push(read_http_request(&mut socket).await);
                if index == 0 {
                    let body = serde_json::to_vec(&json!({
                        "site": server_key,
                        "version": 7,
                        "index": "index",
                        "pages": [{ "path": "index", "title": "Trail notes" }]
                    }))
                    .expect("metadata json");
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    socket.write_all(head.as_bytes()).await.expect("head");
                    socket.write_all(&body).await.expect("body");
                } else {
                    let head = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/openmesh-page+cbor\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        cbor.len()
                    );
                    socket.write_all(head.as_bytes()).await.expect("head");
                    socket.write_all(&cbor).await.expect("page cbor");
                }
            }
            sender.send(requests).expect("send requests");
        });

        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "browse",
            &format!("om://{key}"),
        ]);
        assert_eq!(
            pages_browse(&cli, &format!("om://{key}"))
                .await
                .expect("browse"),
            0
        );
        let requests = receiver.await.expect("requests");
        server.await.expect("server");
        let first = String::from_utf8_lossy(&requests[0]);
        let second = String::from_utf8_lossy(&requests[1]);
        assert!(
            first.starts_with(&format!("GET /api/pages/sites/{key} HTTP/1.1")),
            "{first}"
        );
        assert!(
            second.starts_with(&format!(
                "GET /api/pages/sites/{key}/page?path=index HTTP/1.1"
            )),
            "{second}"
        );
    }
    #[tokio::test]
    async fn pages_fetch_triggers_flow_c_for_site_and_page_then_browses() {
        let key = fixture_site_key();
        let peer = "a16d63142854cef4";
        let page = Page::new(vec![Block::Heading {
            level: 1,
            text: "Trail notes".into(),
        }]);
        let cbor = page.to_cbor().expect("cbor");
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let server_key = key.clone();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            let metadata = serde_json::to_vec(&json!({
                "site": server_key,
                "version": 7,
                "index": "home",
                "pages": [
                    { "path": "home", "title": "Trail notes" },
                    { "path": "about", "title": "About" }
                ]
            }))
            .expect("metadata json");
            let queued = serde_json::to_vec(&json!({
                "requested": true,
                "cached": false,
                "site": server_key,
                "peer": peer,
                "kind": "manifest",
                "block": null,
                "path": null
            }))
            .expect("queued json");
            for index in 0..6 {
                let (mut socket, _) = listener.accept().await.expect("accept");
                requests.push(read_http_request(&mut socket).await);
                let (content_type, body): (&str, &[u8]) = match index {
                    0 | 2 => ("application/json", queued.as_slice()),
                    1 | 4 => ("application/json", metadata.as_slice()),
                    _ => ("application/openmesh-page+cbor", cbor.as_slice()),
                };
                let status = if index == 0 || index == 2 {
                    "202 Accepted"
                } else {
                    "200 OK"
                };
                let head = format!(
                    "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket.write_all(head.as_bytes()).await.expect("head");
                socket.write_all(body).await.expect("body");
            }
            sender.send(requests).expect("send requests");
        });

        let canonical = format!("om://{key}");
        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "fetch",
            &canonical,
            "--peer",
            peer,
        ]);
        assert_eq!(pages_fetch(&cli, &canonical, peer).await.expect("fetch"), 0);
        let requests = receiver.await.expect("requests");
        server.await.expect("server");
        let first = String::from_utf8_lossy(&requests[0]);
        let third = String::from_utf8_lossy(&requests[2]);
        assert!(
            first.starts_with(&format!(
                "GET /api/pages/sites/{key}?fetch=1&peer={peer} HTTP/1.1"
            )),
            "{first}"
        );
        assert!(
            third.starts_with(&format!(
                "GET /api/pages/sites/{key}/page?path=home&fetch=1&peer={peer} HTTP/1.1"
            )),
            "{third}"
        );
        assert!(
            String::from_utf8_lossy(&requests[1])
                .starts_with(&format!("GET /api/pages/sites/{key} HTTP/1.1")),
            "the poll must not repeat fetch=1"
        );
        let fourth = String::from_utf8_lossy(&requests[3]);
        assert!(
            fourth.starts_with(&format!(
                "GET /api/pages/sites/{key}/page?path=home HTTP/1.1"
            )),
            "the page poll must not repeat fetch=1: {fourth}"
        );

        // A malformed peer id is rejected before any request.
        let err = pages_fetch(&cli, &canonical, "not-a-node")
            .await
            .expect_err("bad peer");
        assert!(err.to_string().contains("node id"), "{err}");
    }

    // --- v0.9 site catalog and authoring preview --------------------------------------------

    fn fixture_catalog() -> PathBuf {
        repo_root().join("content/pages/fixtures/catalog/catalog.cbor")
    }

    fn fixture_catalog_expected() -> Value {
        serde_json::from_slice(
            &std::fs::read(repo_root().join("content/pages/fixtures/catalog/expected.json"))
                .expect("catalog expected.json"),
        )
        .expect("catalog expected JSON")
    }

    /// The bridge's catalog GET shape, built from the checked-in fixture entries.
    fn bridge_catalog_body() -> String {
        let expected = fixture_catalog_expected();
        let entries = expected["catalog"]["entries"]
            .as_array()
            .expect("catalog entries")
            .iter()
            .map(|entry| {
                let mut object = entry.as_object().expect("entry object").clone();
                object.insert("site_key".into(), object["site"].clone());
                object.insert("source".into(), json!("announce"));
                object.insert("first_seen_ms".into(), json!(1_767_500_000_000u64));
                object.insert("last_seen_ms".into(), json!(1_767_500_000_000u64));
                object.insert("fresh".into(), json!(true));
                Value::Object(object)
            })
            .collect::<Vec<_>>();
        json!({
            "updated_ms": 1_767_500_000_000u64,
            "entries": entries,
        })
        .to_string()
    }

    async fn spawn_once_http(
        status: u16,
        body: String,
    ) -> (std::net::SocketAddr, tokio::task::JoinHandle<Vec<u8>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let request = read_http_request(&mut socket).await;
            let response = format!(
                "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            socket
                .write_all(response.as_bytes())
                .await
                .expect("write response");
            request
        });
        (address, handle)
    }

    fn request_head(request: &[u8]) -> String {
        let head_end = request
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("head end");
        String::from_utf8_lossy(&request[..head_end]).into_owned()
    }

    fn request_body(request: &[u8]) -> Vec<u8> {
        let head_end = request
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("head end");
        request[head_end + 4..].to_vec()
    }

    #[test]
    fn catalog_list_renders_hints_and_escapes_untrusted_titles() {
        let entries = json!([
            {
                "site_key": fixture_site_key(),
                "version": 7,
                "title": "Trail notes <script>alert(1)</script>\u{1b}[31m",
                "pages": 5,
                "bytes": 1794,
                "updated_ms": 1_767_225_600_000u64,
                "fresh": true,
                "source": "announce"
            },
            {
                "site_key": "afed2b961a7b8b71e121eb2bff3dcdb02e18638324911000104b6106defaaa64",
                "version": 3,
                "title": "Ridge weather",
                "pages": 3,
                "bytes": 902,
                "fresh": false,
                "source": "manual"
            }
        ]);
        let rendered = render_catalog_list(entries.as_array().expect("entries")).expect("render");
        assert!(rendered.contains("9f49439e…"), "{rendered}");
        assert!(rendered.contains("Trail notes"), "{rendered}");
        assert!(rendered.contains("afed2b96…"), "{rendered}");
        assert!(rendered.contains("1.8 KiB"), "{rendered}");
        assert!(rendered.contains("unverified hint(s)"), "{rendered}");
        assert!(
            !rendered.contains('\u{1b}'),
            "terminal escape leaked: {rendered:?}"
        );
        let empty = render_catalog_list(&[]).expect("empty render");
        assert!(empty.contains("no public site hints"), "{empty}");
        assert!(empty.contains("pages browse"), "{empty}");
    }

    #[test]
    fn catalog_errors_are_actionable_and_never_echo_the_token() {
        let response = |status: u16, body: &str| HttpResponse {
            status,
            content_type: "application/json".to_string(),
            body: body.as_bytes().to_vec(),
        };
        let unauthorized = catalog_status_error(
            "read",
            &response(401, r#"{"message":"bearer MARKER_TOKEN rejected"}"#),
            "MARKER_TOKEN",
        );
        let unauthorized = format!("{unauthorized:#}");
        assert!(
            unauthorized.contains("authentication failed"),
            "{unauthorized}"
        );
        assert!(!unauthorized.contains("MARKER_TOKEN"), "{unauthorized}");

        let missing = catalog_status_error("announce", &response(404, "{}"), "MARKER_TOKEN");
        assert!(
            format!("{missing:#}").contains("no v0.9 catalog REST endpoint"),
            "{missing:#}"
        );
        let limited = catalog_status_error("announce", &response(429, "{}"), "MARKER_TOKEN");
        assert!(format!("{limited:#}").contains("rate limit"), "{limited:#}");
        assert!(catalog_status_ok("read", &response(200, "{}"), "x").is_ok());
    }

    #[test]
    fn catalog_json_mode_keeps_the_endpoint_body_unchanged() {
        let body = br#"{ "entries" : [], "updated_ms" : 0 }"#;
        let response = HttpResponse {
            status: 200,
            content_type: "application/json".to_string(),
            body: body.to_vec(),
        };
        assert_eq!(catalog_json_text(&response), String::from_utf8_lossy(body));
    }

    #[tokio::test]
    async fn catalog_list_reads_with_auth_and_never_changes_anything() {
        let body = bridge_catalog_body();
        let (address, server) = spawn_once_http(200, body.clone()).await;
        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "catalog",
            "list",
        ]);
        assert_eq!(pages_catalog_list(&cli, false).await.expect("list"), 0);
        let request = server.await.expect("server");
        let head = request_head(&request);
        assert!(
            head.starts_with("GET /api/pages/catalog?limit=50 HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(
            head.contains("Authorization: Bearer MARKER_TOKEN"),
            "{head}"
        );
        assert!(head.contains("X-OpenMesh-Client: cli"), "{head}");
        assert!(request_body(&request).is_empty());

        // The `--fresh` filter uses the documented query and still only reads.
        let (address, server) = spawn_once_http(200, body).await;
        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "catalog",
            "list",
            "--fresh",
        ]);
        assert_eq!(pages_catalog_list(&cli, true).await.expect("fresh list"), 0);
        let request = server.await.expect("server");
        assert!(
            request_head(&request).starts_with("GET /api/pages/catalog?fresh=1&limit=50 HTTP/1.1"),
            "{}",
            request_head(&request)
        );
    }

    #[tokio::test]
    async fn catalog_export_rebuilds_the_fixture_canonical_cbor() {
        let dir = TempDir::new("catalog-export");
        let out = dir.join("export.cbor");
        let (address, server) = spawn_once_http(200, bridge_catalog_body()).await;
        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "catalog",
            "export",
            "--out",
            out.to_str().expect("out path"),
        ]);
        assert_eq!(pages_catalog_export(&cli, &out).await.expect("export"), 0);
        let request = server.await.expect("server");
        assert!(
            request_head(&request).starts_with("GET /api/pages/catalog?fresh=1&limit=50 HTTP/1.1"),
            "{}",
            request_head(&request)
        );
        let expected = std::fs::read(fixture_catalog()).expect("fixture catalog");
        let written = std::fs::read(&out).expect("exported catalog");
        assert_eq!(
            written, expected,
            "export must reproduce canonical fixture bytes"
        );
        let document = CatalogDocument::decode(&written).expect("export decodes");
        assert_eq!(document.entries.len(), 3);
        assert_eq!(document.size().expect("size"), expected.len());

        // Export never overwrites an existing file.
        let error = pages_catalog_export(&cli, &out)
            .await
            .expect_err("must refuse overwrite");
        assert!(
            format!("{error:#}").contains("refusing to overwrite"),
            "{error:#}"
        );
    }

    #[tokio::test]
    async fn catalog_import_validates_and_announces_canonical_bytes() {
        let (address, server) = spawn_once_http(
            202,
            json!({
                "id": "4b577ad6fa3aed883e7a75337d7c68f746ce4f0eabdf5456d2ddcb15a916035d",
                "entries": 3,
                "published": true,
            })
            .to_string(),
        )
        .await;
        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "catalog",
            "import",
            fixture_catalog().to_str().expect("catalog path"),
            "--yes",
        ]);
        assert_eq!(
            pages_catalog_import(&cli, &fixture_catalog(), true)
                .await
                .expect("import"),
            0
        );
        let request = server.await.expect("server");
        let head = request_head(&request);
        assert!(
            head.starts_with("POST /api/pages/catalog/announce HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(
            head.contains("Authorization: Bearer MARKER_TOKEN"),
            "{head}"
        );
        assert!(head.contains("X-OpenMesh-Confirm: true"), "{head}");
        assert!(head.contains("X-OpenMesh-Client: cli"), "{head}");
        assert!(head.contains("Content-Type: application/json"), "{head}");
        let body: Value = serde_json::from_slice(&request_body(&request)).expect("announce JSON");
        assert_eq!(body["confirm"], json!(true));
        let encoded = body["catalog"].as_str().expect("catalog base64");
        assert_eq!(
            base64_decode(encoded).expect("catalog bytes"),
            std::fs::read(fixture_catalog()).expect("fixture")
        );
        assert!(
            !request_body(&request)
                .windows(12)
                .any(|w| w == b"MARKER_TOKEN")
        );
    }

    #[tokio::test]
    async fn catalog_import_refuses_invalid_cbor_before_any_network_call() {
        let dir = TempDir::new("catalog-invalid");
        let path = dir.join("bad.cbor");
        std::fs::write(&path, b"not a catalog").expect("write bad catalog");
        let cli = Cli::parse_from([
            "openmesh-cli",
            "pages",
            "catalog",
            "import",
            path.to_str().expect("bad catalog path"),
            "--yes",
        ]);
        let error = pages_catalog_import(&cli, &path, true)
            .await
            .expect_err("invalid catalog must fail");
        let error = format!("{error:#}");
        assert!(
            error.contains("not a valid v1 canonical-CBOR catalog"),
            "{error}"
        );
        assert!(error.contains("nothing was announced"), "{error}");
    }

    #[tokio::test]
    async fn catalog_clear_deletes_with_confirm_and_reports_the_count() {
        let (address, server) = spawn_once_http(200, json!({"cleared": 2}).to_string()).await;
        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "catalog",
            "clear",
            "--yes",
        ]);
        assert_eq!(pages_catalog_clear(&cli, true).await.expect("clear"), 0);
        let request = server.await.expect("server");
        let head = request_head(&request);
        assert!(
            head.starts_with("DELETE /api/pages/catalog?confirm=true HTTP/1.1\r\n"),
            "{head}"
        );
        assert!(
            head.contains("Authorization: Bearer MARKER_TOKEN"),
            "{head}"
        );
        assert!(head.contains("X-OpenMesh-Confirm: true"), "{head}");
        assert!(head.contains("X-OpenMesh-Client: cli"), "{head}");
        let body: Value = serde_json::from_slice(&request_body(&request)).expect("clear JSON");
        assert_eq!(body["confirm"], json!(true));
    }

    #[test]
    fn catalog_cross_check_reports_stale_and_expired_hints_as_hints_only() {
        let catalog = fixture_catalog();
        let bytes = std::fs::read(&catalog).expect("catalog");
        let document = CatalogDocument::decode(&bytes).expect("catalog decode");
        let check = load_site_check(&fixture_site()).expect("site check");
        assert_eq!(check.site.to_hex(), fixture_site_key());
        assert_eq!(check.version, 7);
        assert_eq!(check.pages, 5);
        assert_eq!(check.bytes, 1794);

        // Eight days after the author timestamp the checked-in hint is outside the 7-day window.
        let warnings = catalog_hint_warnings(&document, &check, 1_767_225_600_000 + 8 * 86_400_000)
            .expect("warnings");
        assert!(
            warnings
                .iter()
                .any(|warning| warning.contains("freshness window")),
            "{warnings:?}"
        );

        // A lower hint version is reported as stale, never accepted as authority.
        let mut stale = document.clone();
        stale.entries.retain(|entry| entry.site == check.site);
        stale.entries[0].version = 6;
        let warnings = catalog_hint_warnings(&stale, &check, 1_767_225_600_000).expect("warnings");
        assert!(
            warnings.iter().any(|warning| warning.contains("stale")),
            "{warnings:?}"
        );

        // The full `pages validate --catalog` path succeeds: stale/expired hints are warnings.
        assert_eq!(
            pages_validate_with_catalog(&fixture_site(), None, "EU868", None, Some(&catalog))
                .expect("validate with catalog"),
            0
        );
    }

    #[tokio::test]
    async fn catalog_cross_check_accepts_a_packed_bundle_and_refuses_a_delta() {
        let dir = TempDir::new("catalog-bundle");
        let bundle = dir.join("site.ompb");
        let cli = Cli::parse_from(["openmesh-cli", "pages", "sites"]);
        pages_pack(&cli, &fixture_site(), &bundle, "MEDIUM_FAST", "EU868")
            .await
            .expect("pack fixture");
        let check = load_site_check(&bundle).expect("bundle site check");
        assert_eq!(check.site.to_hex(), fixture_site_key());
        assert_eq!(check.version, 7);
        assert_eq!(
            pages_validate_with_catalog(&bundle, None, "EU868", None, Some(&fixture_catalog()))
                .expect("bundle catalog cross-check"),
            0
        );

        // A page delta has no independent site identity, so --catalog refuses it clearly.
        let error = load_site_check(&fixture_delta()).expect_err("delta must be refused");
        assert!(
            format!("{error:#}").contains("not a page delta"),
            "{error:#}"
        );
    }

    #[test]
    fn catalog_cross_check_rejects_a_site_the_hint_does_not_name() {
        let entry = CatalogEntry {
            site: SiteKey::from_hex(
                "afed2b961a7b8b71e121eb2bff3dcdb02e18638324911000104b6106defaaa64",
            )
            .expect("site two"),
            version: 3,
            title: "Ridge weather (TEST)".to_string(),
            pages: 3,
            bytes: 902,
            updated_ms: 1_767_312_000_000,
            expires_ms: None,
            channel: None,
            description: None,
        };
        let document = CatalogDocument::new(vec![entry]).expect("catalog");
        let dir = TempDir::new("catalog-missing-site");
        let path = dir.join("other.cbor");
        std::fs::write(&path, document.canonical_bytes().expect("bytes")).expect("write catalog");
        let error = pages_validate_with_catalog(&fixture_site(), None, "EU868", None, Some(&path))
            .expect_err("missing hint must fail");
        let error = format!("{error:#}");
        assert!(error.contains("no hint for site"), "{error}");
        assert!(error.contains(&fixture_site_key()), "{error}");
    }

    async fn preview_request(
        address: std::net::SocketAddr,
        method: &str,
        target: &str,
    ) -> (String, String) {
        let mut stream = TcpStream::connect(address).await.expect("connect preview");
        let request =
            format!("{method} {target} HTTP/1.1\r\nHost: {address}\r\nConnection: close\r\n\r\n");
        stream
            .write_all(request.as_bytes())
            .await
            .expect("write request");
        let mut response = Vec::new();
        stream
            .read_to_end(&mut response)
            .await
            .expect("read response");
        let split = response
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("response head");
        (
            String::from_utf8_lossy(&response[..split]).into_owned(),
            String::from_utf8_lossy(&response[split + 4..]).into_owned(),
        )
    }

    fn preview_status(head: &str) -> u16 {
        head.lines()
            .next()
            .and_then(|line| line.split_whitespace().nth(1))
            .and_then(|code| code.parse().ok())
            .expect("status code")
    }

    fn write_preview_fixture(dir: &TempDir) {
        std::fs::create_dir_all(dir.join("pages")).expect("pages dir");
        std::fs::write(
            dir.join("site.json"),
            serde_json::to_vec(&json!({
                "test_key": {
                    "seed_hex": "5454545454545454545454545454545454545454545454545454545454545454",
                    "warning": "TEST ONLY: never use for a real site."
                },
                "version": 7,
                "updated_ms": 1_767_225_600_000u64,
                "index": "index",
                "pages": [
                    { "path": "index", "title": "Index <script>alert(1)</script>", "file": "pages/index.json" },
                    { "path": "evil", "title": "Evil & <b>demo</b>", "file": "pages/evil.json" }
                ]
            }))
            .expect("site json"),
        )
        .expect("write site.json");
        let index = page_json(json!([
            { "type": "heading", "level": 2, "text": "Index <script>alert(1)</script>" },
            { "type": "paragraph", "text": "Hello <script>alert(\"x\")</script> & \"quoted\" 'single'" },
            { "type": "list", "variant": "bullet", "items": ["one <b>", "two & three"] },
            { "type": "quote", "text": "quote <script>", "attribution": "someone <x>" },
            { "type": "code", "text": "</code></style><script>alert(1)</script>", "lang": "rust" },
            { "type": "table", "columns": ["a", "b"], "rows": [["1", "<2>"]] },
            { "type": "link", "text": "next page", "to": "evil" },
            { "type": "link", "text": "another site", "to": format!("om://{}/about", fixture_site_key()) },
            { "type": "divider" },
            { "type": "callout", "variant": "warning", "title": "Careful <now>", "text": "callout <script>" }
        ]));
        std::fs::write(dir.join("pages/index.json"), index).expect("index page");
        std::fs::write(
            dir.join("pages/evil.json"),
            page_json(json!([{
                "type": "paragraph",
                "text": "<script>alert(\"boom\")</script> & <img src=\"https://evil.example/x\">"
            }])),
        )
        .expect("evil page");
    }

    #[tokio::test]
    async fn pages_serve_previews_pages_without_scripts_or_remote_references() {
        let dir = TempDir::new("serve");
        write_preview_fixture(&dir);
        let site =
            Arc::new(load_preview_site(&dir.0, "MEDIUM_FAST", "EU868").expect("preview site"));
        assert_eq!(site.pages.len(), 2);
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind preview");
        let address = listener.local_addr().expect("preview addr");
        let server = tokio::spawn(serve_preview(listener, Arc::clone(&site)));

        let (head, body) = preview_request(address, "GET", "/").await;
        assert_eq!(preview_status(&head), 200, "{head}");
        assert!(
            head.contains("Content-Type: text/html; charset=utf-8"),
            "{head}"
        );
        assert!(
            head.contains("Content-Security-Policy: default-src 'none'"),
            "{head}"
        );
        assert!(body.contains("2 page(s)"), "{body}");
        assert!(body.contains("href=\"/evil\""), "{body}");
        assert!(
            body.contains("Index &lt;script&gt;alert(1)&lt;/script&gt;"),
            "{body}"
        );
        assert!(!body.contains("<script"), "{body}");
        assert!(!body.contains("http://"), "{body}");
        assert!(!body.contains("https://"), "{body}");

        let (head, body) = preview_request(address, "GET", "/index").await;
        assert_eq!(preview_status(&head), 200, "{head}");
        assert!(
            body.contains("&lt;script&gt;alert(&quot;x&quot;)&lt;/script&gt;"),
            "{body}"
        );
        assert!(
            body.contains("&amp; &quot;quoted&quot; &#39;single&#39;"),
            "{body}"
        );
        assert!(
            body.contains("&lt;/code&gt;&lt;/style&gt;&lt;script&gt;"),
            "{body}"
        );
        assert!(body.contains("href=\"/evil\""), "{body}");
        assert!(!body.contains("<script"), "raw script leaked: {body}");
        assert!(!body.contains("href=\"http"), "remote href leaked: {body}");
        assert!(!body.contains("src="), "remote asset leaked: {body}");
        assert!(!body.contains("<img"), "remote asset leaked: {body}");
        assert!(
            body.contains("om://"),
            "site link target should be visible as text: {body}"
        );

        let (head, body) = preview_request(address, "GET", "/evil").await;
        assert_eq!(preview_status(&head), 200, "{head}");
        assert!(
            body.contains("&lt;script&gt;alert(&quot;boom&quot;)&lt;/script&gt;"),
            "{body}"
        );
        assert!(
            body.contains("&lt;img src=&quot;https://evil.example/x&quot;&gt;"),
            "{body}"
        );
        assert!(!body.contains("<script"), "{body}");
        assert!(!body.contains("<img"), "{body}");

        let (head, body) = preview_request(address, "GET", "/index.json").await;
        assert_eq!(preview_status(&head), 200, "{head}");
        assert!(head.contains("Content-Type: application/json"), "{head}");
        let value: Value = serde_json::from_str(&body).expect("page JSON");
        assert_eq!(value["v"], json!(1));
        assert!(value["blocks"].as_array().expect("blocks").len() >= 8);

        let (head, body) = preview_request(address, "GET", "/site.json").await;
        assert_eq!(preview_status(&head), 200, "{head}");
        let value: Value = serde_json::from_str(&body).expect("site JSON");
        assert_eq!(value["unsigned"], json!(true));
        assert_eq!(value["site"]["key_kind"], json!("test-only"));
        assert_eq!(value["site"]["key"], json!(fixture_site_key()));
        assert_eq!(value["pages"].as_array().expect("pages").len(), 2);
        assert!(!body.contains("seed_hex"), "{body}");
        assert!(!body.contains("545454545454"), "{body}");

        let (head, body) = preview_request(address, "GET", "/manifest.json").await;
        assert_eq!(preview_status(&head), 200, "{head}");
        let value: Value = serde_json::from_str(&body).expect("manifest JSON");
        assert_eq!(value["preview"], json!(true));
        assert_eq!(value["manifest"]["version"], json!(7));

        let (head, _) = preview_request(address, "GET", "/missing").await;
        assert_eq!(preview_status(&head), 404, "{head}");
        let (head, _) = preview_request(address, "GET", "/../etc/passwd").await;
        assert_eq!(preview_status(&head), 404, "{head}");
        let (head, _) = preview_request(address, "GET", "/%2e%2e%2fetc%2fpasswd").await;
        assert_eq!(preview_status(&head), 404, "{head}");

        let (head, _) = preview_request(address, "POST", "/").await;
        assert_eq!(preview_status(&head), 405, "{head}");
        assert!(head.contains("Allow: GET, HEAD"), "{head}");

        let (head, body) = preview_request(address, "HEAD", "/").await;
        assert_eq!(preview_status(&head), 200, "{head}");
        assert!(body.is_empty(), "HEAD must not return a body: {body}");

        server.abort();
        let _ = server.await;
    }

    // --- v0.9 OpenWeb mirroring CLI ---------------------------------------------------------

    #[test]
    fn mirror_source_host_extracts_the_display_host_only() {
        assert_eq!(
            mirror_source_host("https://example.org/trails/notes").as_deref(),
            Some("example.org")
        );
        assert_eq!(
            mirror_source_host("https://example.org:443/index").as_deref(),
            Some("example.org")
        );
        assert_eq!(mirror_source_host("http://example.org"), None);
        assert_eq!(mirror_source_host("https://user@example.org/x"), None);
        assert_eq!(mirror_source_host("https:///path"), None);
    }

    #[test]
    fn mirror_status_errors_are_actionable_and_never_leak_the_token() {
        let response = HttpResponse {
            status: 429,
            content_type: "application/json".into(),
            body: br#"{"code":"rate_limited","message":"manual refresh budget reached"}"#.to_vec(),
        };
        for (status, needle) in [
            (400, "rejected"),
            (401, "authentication failed"),
            (404, "no mirror API"),
            (409, "disabled"),
            (413, "size limit"),
            (429, "manual-refresh limit"),
            (503, "not running"),
        ] {
            let error = format!(
                "{:#}",
                mirror_status_error("refresh", status, &response, "MARKER_TOKEN")
            );
            assert!(error.contains(needle), "HTTP {status}: {error}");
            assert!(!error.contains("MARKER_TOKEN"), "{error}");
        }
    }

    fn mirror_config_fixture() -> Value {
        json!({
            "enabled": false,
            "mirror_site_key": "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220",
            "version_counter": 2,
            "operator": "bridge",
            "config": {
                "version": 1,
                "enabled": false,
                "operator": "bridge",
                "contact": "",
                "allow_hosts": ["example.org"],
                "entries": [{
                    "id": "about",
                    "path": "about",
                    "source_url": "https://example.org/about",
                    "enabled": true,
                    "refresh_s": 86_400
                }],
                "limits": {"max_pages": 4, "max_output_bytes": 4096, "max_versions": 2}
            },
            "mirror": {
                "site_key": "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220",
                "address": "om://9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220",
                "sanitizer": "omp-mirror-html/1",
                "key_error": null,
                "load_error": null
            },
            "summary": {
                "entries": 1,
                "enabled_entries": 1,
                "stale_entries": 0
            }
        })
    }

    fn mirror_state_fixture() -> Value {
        json!({
            "mirror_site_key": "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220",
            "version_counter": 2,
            "entries": [{
                "id": "about",
                "path": "about",
                "source_url": "https://example.org/about",
                "enabled": true,
                "refresh_s": 86_400,
                "last_checked_ms": 1_767_225_900_000u64,
                "last_success_ms": 1_767_225_800_000u64,
                "next_check_ms": 1_767_312_300_000u64,
                "version": 2,
                "published_version": 2,
                "consecutive_failures": 0,
                "stale": false,
                "source_gone": false,
                "source_bytes": 4096,
                "output_bytes": 2140,
                "etag_present": true,
                "last_modified_present": false
            }]
        })
    }

    #[tokio::test]
    async fn pages_mirror_status_reads_config_and_state_without_printing_secrets() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for index in 0..2 {
                let (mut socket, _) = listener.accept().await.expect("accept");
                requests.push(read_http_request(&mut socket).await);
                let body = if index == 0 {
                    serde_json::to_vec(&mirror_config_fixture()).expect("config json")
                } else {
                    serde_json::to_vec(&mirror_state_fixture()).expect("state json")
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket.write_all(head.as_bytes()).await.expect("head");
                socket.write_all(&body).await.expect("body");
            }
            sender.send(requests).expect("send requests");
        });

        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "mirror",
            "status",
        ]);
        assert_eq!(mirror_status(&cli).await.expect("status"), 0);
        let requests = receiver.await.expect("requests");
        server.await.expect("server");
        assert_eq!(requests.len(), 2);
        let config = String::from_utf8_lossy(&requests[0]);
        let state = String::from_utf8_lossy(&requests[1]);
        assert!(
            config.starts_with("GET /api/pages/mirror HTTP/1.1"),
            "{config}"
        );
        assert!(
            config.contains("Authorization: Bearer MARKER_TOKEN"),
            "{config}"
        );
        assert!(config.contains("X-OpenMesh-Client: cli"), "{config}");
        assert!(
            state.starts_with("GET /api/pages/mirror/state HTTP/1.1"),
            "{state}"
        );
    }

    #[tokio::test]
    async fn pages_mirror_add_puts_the_full_config_with_one_confirmed_entry() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let mut requests = Vec::new();
            for index in 0..2 {
                let (mut socket, _) = listener.accept().await.expect("accept");
                requests.push(read_http_request(&mut socket).await);
                let body = if index == 0 {
                    serde_json::to_vec(&mirror_config_fixture()).expect("config json")
                } else {
                    serde_json::to_vec(&json!({
                        "enabled": false,
                        "mirror_site_key": "9f49439e9db095bc4111ed25d35795d831bc55a047f4b1d7f6aee3777bb41220"
                    }))
                    .expect("put json")
                };
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                socket.write_all(head.as_bytes()).await.expect("head");
                socket.write_all(&body).await.expect("body");
            }
            sender.send(requests).expect("send requests");
        });

        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "mirror",
            "add",
            "--id",
            "trail-notes",
            "--source-url",
            "https://example.org/trails/notes",
            "--path",
            "index",
            "--allow-host",
            "example.org",
            "--refresh-s",
            "3600",
            "--yes",
        ]);
        assert_eq!(
            mirror_add(
                &cli,
                MirrorAddOptions {
                    id: "trail-notes",
                    source_url: "https://example.org/trails/notes",
                    path: "index",
                    refresh_s: Some(3600),
                    allow_hosts: &["example.org".to_string()],
                    operator: None,
                    disabled: false,
                    enable: false,
                    yes: true,
                },
            )
            .await
            .expect("add"),
            0
        );
        let requests = receiver.await.expect("requests");
        server.await.expect("server");
        let head_end = requests[1]
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("head end");
        let head = String::from_utf8_lossy(&requests[1][..head_end]);
        let body: Value = serde_json::from_slice(&requests[1][head_end + 4..]).expect("put json");
        assert!(head.starts_with("PUT /api/pages/mirror HTTP/1.1"), "{head}");
        assert!(head.contains("X-OpenMesh-Confirm: true"), "{head}");
        assert_eq!(body["confirm"], json!(true));
        assert_eq!(body["enabled"], json!(false));
        assert!(body.get("state").is_none(), "state is not config: {body}");
        assert_eq!(body["entries"].as_array().expect("entries").len(), 2);
        let added = body["entries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == json!("trail-notes"))
            .expect("added entry");
        assert_eq!(added["path"], json!("index"));
        assert_eq!(
            added["source_url"],
            json!("https://example.org/trails/notes")
        );
        assert_eq!(added["refresh_s"], json!(3600));
        assert_eq!(added["enabled"], json!(true));
        assert_eq!(body["allow_hosts"], json!(["example.org"]));
        assert!(!body.to_string().contains("MARKER_TOKEN"));
        assert!(!body.to_string().contains("source_sha256"));
        assert!(!body.to_string().contains("body_hex"));
    }

    #[tokio::test]
    async fn pages_mirror_add_refuses_an_implicit_allowlist_widening() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let _ = read_http_request(&mut socket).await;
            let body = serde_json::to_vec(&mirror_config_fixture()).expect("config json");
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.expect("head");
            socket.write_all(&body).await.expect("body");
        });
        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "mirror",
            "status",
        ]);
        let error = mirror_add(
            &cli,
            MirrorAddOptions {
                id: "trail-notes",
                source_url: "https://other.example/trails",
                path: "index",
                refresh_s: None,
                allow_hosts: &[],
                operator: None,
                disabled: false,
                enable: false,
                yes: true,
            },
        )
        .await
        .expect_err("host not allowlisted");
        let _ = tokio::time::timeout(Duration::from_secs(5), server).await;
        let text = format!("{error:#}");
        assert!(text.contains("not in the mirror allowlist"), "{text}");
        assert!(text.contains("--allow-host other.example"), "{text}");
    }

    #[tokio::test]
    async fn pages_mirror_remove_and_refresh_use_the_documented_routes() {
        // remove --purge
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let request = read_http_request(&mut socket).await;
            let body = br#"{"ok":true,"removed":"trail-notes"}"#.to_vec();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.expect("head");
            socket.write_all(&body).await.expect("body");
            sender.send(request).expect("send request");
        });
        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "mirror",
            "remove",
            "trail-notes",
            "--purge",
            "--yes",
        ]);
        mirror_remove(&cli, "trail-notes", true, true)
            .await
            .expect("remove");
        let request = receiver.await.expect("request");
        server.await.expect("server");
        let head_end = request
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("head end");
        let head = String::from_utf8_lossy(&request[..head_end]);
        assert!(
            head.starts_with(
                "DELETE /api/pages/mirror/entries/trail-notes?purge=true&confirm=true HTTP/1.1"
            ),
            "{head}"
        );
        assert!(head.contains("X-OpenMesh-Confirm: true"), "{head}");
        let body: Value = serde_json::from_slice(&request[head_end + 4..]).expect("delete json");
        assert_eq!(body["confirm"], json!(true));

        // refresh one entry
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("addr");
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.expect("accept");
            let request = read_http_request(&mut socket).await;
            let body = br#"{"ok":true,"queued":1}"#.to_vec();
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            socket.write_all(head.as_bytes()).await.expect("head");
            socket.write_all(&body).await.expect("body");
            sender.send(request).expect("send request");
        });
        let cli = Cli::parse_from([
            "openmesh-cli",
            "--api",
            &format!("http://{address}"),
            "--token",
            "MARKER_TOKEN",
            "pages",
            "mirror",
            "refresh",
            "trail-notes",
            "--yes",
        ]);
        mirror_refresh(&cli, Some("trail-notes"), true)
            .await
            .expect("refresh");
        let request = receiver.await.expect("request");
        server.await.expect("server");
        let head_end = request
            .windows(4)
            .position(|window| window == b"\r\n\r\n")
            .expect("head end");
        let head = String::from_utf8_lossy(&request[..head_end]);
        let body: Value = serde_json::from_slice(&request[head_end + 4..]).expect("refresh json");
        assert!(
            head.starts_with("POST /api/pages/mirror/refresh HTTP/1.1"),
            "{head}"
        );
        assert!(head.contains("X-OpenMesh-Confirm: true"), "{head}");
        assert_eq!(body, json!({"confirm": true, "entry": "trail-notes"}));
    }
}
