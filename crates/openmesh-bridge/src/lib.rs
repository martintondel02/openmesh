//! # openmesh-bridge
//!
//! Local desktop/mobile bridge daemon: owns the radio transports, the protocol engine, the
//! persistent message store and the WebSocket + REST API documented in
//! `docs/architecture/WEBSOCKET-API.md`.
//!
//! The binary is a thin wrapper around [`Bridge::start`]; the library API exists so integration
//! tests can run a full daemon (including demo virtual nodes) on an ephemeral port.
//!
//! ```no_run
//! # async fn run() -> anyhow::Result<()> {
//! use openmesh_bridge::{Bridge, BridgeOptions};
//! let bridge = Bridge::start(BridgeOptions { demo: true, ..Default::default() }).await?;
//! println!("API on http://{}", bridge.addr);
//! bridge.shutdown().await;
//! # Ok(()) }
//! ```

pub mod activity;
pub mod attachments;
pub mod catalog;
pub mod demo;
mod fsutil;
pub mod gateway;
pub mod help;
pub mod http;
pub mod identity_backup;
pub mod json;
pub mod mcp;
pub mod mirror;
pub mod pages;
pub mod runtime;
pub mod setup;
pub mod store;
pub mod token;
pub mod transport;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;

use anyhow::{Context, Result};
use tokio::sync::{RwLock, broadcast, mpsc, watch};

use openmesh_core::{Engine, Identity, util};

use attachments::AttachmentStore;
use catalog::{CatalogStore, CatalogStoreConfig};
use http::HttpState;
use json::{NodeSelfJson, RadioJson, StoreCountsJson};
use mirror::MirrorManager;
use pages::{PageRequestLimiter, PageStore};
use runtime::{CoreRuntime, EngineInput, RuntimeConfig, Shared, Snapshot};
use store::Store;
use transport::TransportHandle;
use transport::backbone::{BackboneManager, BackboneStartup, ConfigOverrides, JoinTarget};
use transport::sim::MeshConfig;

/// Options for [`Bridge::start`]. Use the CLI for the usual daemon entry point.
#[derive(Clone)]
pub struct BridgeOptions {
    pub listen: SocketAddr,
    /// Explicit token (tests); otherwise the token file is loaded or created.
    pub token: Option<String>,
    pub token_file: PathBuf,
    pub db_path: PathBuf,
    pub data_dir: PathBuf,
    pub identity_seed_path: PathBuf,
    pub name: Option<String>,
    pub class: Option<String>,
    pub profile: Option<String>,
    pub region: Option<String>,
    /// Run a virtual mesh radio instead of (or alongside) real transports.
    pub sim: bool,
    /// Demo: sim mesh + seeded virtual peers, messages and a group channel.
    pub demo: bool,
    pub sim_config: MeshConfig,
    /// Virtual-mesh hub to join. Defaults to the process-global hub so several bridge
    /// instances (and demo peers) in one process can talk to each other; tests pass an isolated
    /// hub to avoid cross-test interference.
    pub mesh_hub: Option<Arc<transport::sim::MeshHub>>,
    /// Enable the UDP LAN transport on this port; `None` disables it.
    pub udp_port: Option<u16>,
    pub tcp_listen: Option<SocketAddr>,
    /// Serial port path; only honoured when built with `--features real-serial`.
    pub serial_port: Option<String>,
    /// Bench diagnostic override of the serial radio's OMP frame gap in milliseconds
    /// (`transport::serial::TX_MIN_GAP` when `None`; `0` = unpaced, like an old companion
    /// app build). Only honoured together with `serial_port`.
    pub serial_tx_min_gap_ms: Option<u64>,
    /// Directory containing the built web client (served at `/`).
    pub serve_web: Option<PathBuf>,
    /// Diagnostics mode: serve the API without running the protocol engine.
    pub api_only: bool,
    /// Start a backbone listener for this run (`openmesh-bridge backbone`).
    pub backbone_enabled: bool,
    /// CLI overrides applied on top of `<data-dir>/backbone.json`.
    pub backbone_overrides: ConfigOverrides,
    /// Outbound link to dial (`openmesh-bridge join <url>`).
    pub backbone_join: Option<JoinTarget>,
    /// Optional injected mirror source fetcher (tests; defaults to the real rustls client).
    pub mirror_fetcher: Option<Arc<dyn mirror::fetch::MirrorFetcher>>,
    /// Operator key file used to seal/open the dedicated mirror key (tests; defaults to
    /// `OPENMESH_IDENTITY_KEY_FILE`).
    pub mirror_operator_key_path: Option<PathBuf>,
}

impl Default for BridgeOptions {
    fn default() -> Self {
        let data_dir = token::default_data_dir();
        Self {
            listen: SocketAddr::from(([127, 0, 0, 1], 8787)),
            token: None,
            token_file: token::default_token_path(),
            db_path: data_dir.join("openmesh.redb"),
            identity_seed_path: data_dir.join("identity.key"),
            data_dir,
            name: None,
            class: None,
            profile: None,
            region: None,
            sim: false,
            demo: false,
            sim_config: MeshConfig::default(),
            mesh_hub: None,
            udp_port: None,
            tcp_listen: None,
            serial_port: None,
            serial_tx_min_gap_ms: None,
            serve_web: None,
            api_only: false,
            backbone_enabled: false,
            backbone_overrides: ConfigOverrides::default(),
            backbone_join: None,
            mirror_fetcher: None,
            mirror_operator_key_path: None,
        }
    }
}

/// A running bridge daemon.
pub struct Bridge {
    pub addr: SocketAddr,
    pub token: String,
    pub node_id: String,
    pub snapshot: Arc<RwLock<Snapshot>>,
    pub events: broadcast::Sender<Arc<str>>,
    pub shared: Arc<Shared>,
    /// Backbone mode control surface.
    pub backbone: Arc<BackboneManager>,
    /// Authenticated webhook gateways (outbound worker + inbound auth).
    pub gateways: Arc<gateway::GatewayManager>,
    shutdown: watch::Sender<bool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl Bridge {
    /// Load persisted state, start transports, spawn the engine task and bind the API server.
    pub async fn start(options: BridgeOptions) -> Result<Self> {
        // Shared onboarding presets are data: validate the embedded copy before serving anything.
        crate::setup::validate_embedded_presets().map_err(anyhow::Error::msg)?;
        let started_at_ms = util::now_ms();

        // 1. Local state: token, identity seed, database, attachment store.
        std::fs::create_dir_all(&options.data_dir)
            .with_context(|| format!("creating data dir {}", options.data_dir.display()))?;
        if let Some(parent) = options.db_path.parent() {
            std::fs::create_dir_all(parent).ok();
        }
        let token = match options.token.clone() {
            Some(token) => token,
            None => token::load_or_create(&options.token_file)?,
        };
        let store = Arc::new(Store::open(&options.db_path)?);
        let attachments = Arc::new(AttachmentStore::open(&options.data_dir, store.clone())?);
        let seed = token::load_or_create_seed(&options.identity_seed_path)?;
        let identity = Identity::from_seed(&seed);
        // The REST authoring routes sign page manifests through a capability that only exposes
        // the public site key and detached signatures; the engine keeps its own identity copy.
        let authoring = Arc::new(runtime::PageAuthoring::new(identity.clone()));
        // OBB/2 needs the bridge identity for mutual authentication and session key agreement.
        // Share a narrow capability (public identity + detached signatures only, never the seed)
        // before the engine takes ownership, exactly like the page-authoring capability above.
        let backbone_identity = transport::backbone::BackboneSigner::new(identity.clone());

        // 2. Runtime configuration: persisted, overridable from the command line.
        let mut config: RuntimeConfig = store.get_meta_json("config")?.unwrap_or_default();
        if let Some(name) = options.name.clone() {
            config.name = name;
        }
        if let Some(class) = options.class.clone() {
            config.class = class;
        }
        if let Some(profile) = options.profile.clone() {
            config.profile = profile;
        }
        if let Some(region) = options.region.clone() {
            config.region = region;
        }

        // 3. Protocol engine with persisted contacts and channels.
        let mut engine = Engine::new(identity, config.engine_config());
        runtime::restore_engine_state(&mut engine, &store)?;
        // Built-in Public Mesh channel: always present, even on a fresh store.
        runtime::ensure_public_channel(&mut engine, &store)?;
        let node_id = engine.node_id();
        let bridge_ident = engine.public_identity();

        // 4. Channels + task plumbing.
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let (commands_tx, commands_rx) = mpsc::channel::<EngineInput>(1024);
        let (inbound_tx, inbound_rx) = mpsc::channel::<transport::Inbound>(1024);
        let (events, _) = broadcast::channel::<Arc<str>>(1024);
        let pages = Arc::new(PageStore::open(
            &options.data_dir,
            config.page_store_config(),
            Some(events.clone()),
        )?);
        let catalog = Arc::new(CatalogStore::open(
            &options.data_dir,
            CatalogStoreConfig::default(),
            Some(events.clone()),
        )?);
        let snapshot = Arc::new(RwLock::new(Snapshot::default()));
        // Bind the local API early so the backbone setup payload reports the real port even when
        // `--listen 127.0.0.1:0` was requested.
        let api_listener = tokio::net::TcpListener::bind(options.listen)
            .await
            .with_context(|| format!("binding API listener on {}", options.listen))?;
        let addr = api_listener.local_addr()?;
        let backbone_envelopes = Arc::new(AtomicUsize::new(0));
        let backbone = BackboneManager::new(
            options.data_dir.clone(),
            node_id,
            backbone_identity,
            addr,
            std::env::current_exe().unwrap_or_else(|_| std::path::PathBuf::from("openmesh-bridge")),
            options.serve_web.clone(),
            Some(options.token_file.clone()),
            events.clone(),
            commands_tx.clone(),
            shutdown_rx.clone(),
            backbone_envelopes.clone(),
        );

        // 5. Transports.
        let mut transports: Vec<TransportHandle> = Vec::new();
        let mut link_id: u16 = 1;
        let mut task_handles: Vec<tokio::task::JoinHandle<()>> = Vec::new();

        // Adapter: transport inbound frames -> engine task input.
        {
            let commands_tx = commands_tx.clone();
            task_handles.push(tokio::spawn(async move {
                let mut inbound_rx = inbound_rx;
                while let Some(inbound) = inbound_rx.recv().await {
                    if commands_tx
                        .send(EngineInput::Inbound(inbound))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            }));
        }

        let mesh_hub = options
            .mesh_hub
            .clone()
            .unwrap_or_else(transport::sim::MeshHub::global);
        if options.sim || options.demo {
            let hub = mesh_hub.clone();
            hub.configure(options.sim_config);
            transports.push(transport::sim::spawn(
                hub.clone(),
                node_id,
                link_id,
                inbound_tx.clone(),
                shutdown_rx.clone(),
            ));
            link_id += 1;
        }
        if let Some(port) = options.udp_port {
            match transport::udp::spawn(
                transport::udp::UdpConfig { port },
                node_id,
                link_id,
                inbound_tx.clone(),
                shutdown_rx.clone(),
            ) {
                Ok(handle) => {
                    transports.push(handle);
                    link_id += 1;
                }
                Err(e) => tracing::warn!(error = %e, "UDP transport disabled"),
            }
        }
        if let Some(listen) = options.tcp_listen {
            match transport::tcp::spawn(listen, link_id, inbound_tx.clone(), shutdown_rx.clone()) {
                Ok(handle) => {
                    transports.push(handle);
                    link_id += 1;
                }
                Err(e) => tracing::warn!(error = %e, "TCP transport disabled"),
            }
        }
        if let Some(port) = options.serial_port.clone() {
            #[cfg(feature = "real-serial")]
            {
                let tx_min_gap = options
                    .serial_tx_min_gap_ms
                    .map(std::time::Duration::from_millis)
                    .unwrap_or(transport::serial::TX_MIN_GAP);
                match transport::serial::spawn(
                    transport::serial::SerialConfig {
                        port,
                        baud: 115_200,
                        region: config.region.clone(),
                        profile: config.profile.clone(),
                        tx_min_gap,
                    },
                    link_id,
                    inbound_tx.clone(),
                    shutdown_rx.clone(),
                ) {
                    Ok(handle) => {
                        transports.push(handle);
                        link_id += 1;
                    }
                    Err(e) => tracing::warn!(error = %e, "serial transport disabled"),
                }
            }
            #[cfg(not(feature = "real-serial"))]
            {
                anyhow::bail!(
                    "--serial {port} requires building openmesh-bridge with --features real-serial"
                );
            }
        }
        transports.push(backbone.transport_handle(link_id));
        link_id = link_id.wrapping_add(1);
        let _ = link_id;
        if transports.is_empty() && !options.api_only {
            tracing::warn!("no transports configured: the bridge will only serve its local API");
        }
        if !transports.is_empty() {
            config.interface = transports
                .iter()
                .map(|t| t.kind)
                .collect::<Vec<_>>()
                .join("+");
        }
        if let Err(e) = store.set_meta_json("config", &config) {
            tracing::warn!(error = %e, "failed to persist runtime config");
        }

        // 6. Demo seeding (needs the engine and store before the engine task takes ownership).
        if options.demo {
            if let Err(e) = demo::seed_demo(&store, &mut engine, &bridge_ident, started_at_ms) {
                tracing::warn!(error = %e, "demo seeding failed");
            }
        }

        // 7. Backbone mode: load config, start listener/client before the engine task takes
        // ownership (the manager only queues engine inputs and broadcasts events).
        let startup = BackboneStartup {
            enabled: options.backbone_enabled,
            overrides: options.backbone_overrides.clone(),
            join: options.backbone_join.clone(),
            token_from_file: None,
            explicit: options.backbone_enabled || options.backbone_join.is_some(),
        };
        backbone
            .startup(&startup)
            .await
            .map_err(anyhow::Error::msg)?;

        // 8. API snapshot + engine task. Seed the snapshot synchronously so the first HTTP/WS
        // request already sees persisted state instead of racing the engine task.
        {
            let initial = runtime::build_snapshot(runtime::SnapshotInput {
                engine: &engine,
                store: &store,
                attachments: &attachments,
                transports: &transports,
                config: &config,
                started_at_ms,
                last_rssi: None,
                last_snr: None,
                backbone_configured: backbone.is_configured(),
                backbone_running: backbone.is_running(),
            });
            *snapshot.write().await = initial;
        }

        // Gateway manager (webhooks) shares the activity log with the HTTP control surface.
        let activity = Arc::new(crate::activity::ActivityLog::new());
        let gateways = gateway::GatewayManager::new(options.data_dir.clone(), activity.clone());

        // OpenWeb mirroring is opt-in and off by default. It has its own key/state and never
        // reuses the node identity seed (ADR-0019 §2.4).
        let operator_key_path = options.mirror_operator_key_path.clone().or_else(|| {
            std::env::var_os(mirror::state::OPERATOR_KEY_FILE_ENV)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
        });
        let mirror_fetcher = options
            .mirror_fetcher
            .clone()
            .unwrap_or_else(|| Arc::new(mirror::fetch::ReqwestFetcher::new()));
        let mirror = MirrorManager::load(
            options.data_dir.clone(),
            pages.clone(),
            activity.clone(),
            events.clone(),
            mirror_fetcher,
            config.name.clone(),
            operator_key_path,
        );

        let shared = Arc::new(Shared {
            snapshot: snapshot.clone(),
            store: store.clone(),
            attachments: attachments.clone(),
            pages: pages.clone(),
            catalog: catalog.clone(),
            authoring: authoring.clone(),
            events: events.clone(),
            commands: commands_tx.clone(),
            started_at_ms,
            backbone: backbone.clone(),
            backbone_envelopes: backbone_envelopes.clone(),
            gateways: gateways.clone(),
            mirror: mirror.clone(),
        });

        if options.api_only {
            drop(engine);
            tracing::warn!("api-only mode: protocol engine is not running");
        } else {
            let engine_task = core_task(
                engine,
                store.clone(),
                attachments.clone(),
                pages.clone(),
                catalog.clone(),
                snapshot.clone(),
                events.clone(),
                config.clone(),
                transports.clone(),
                started_at_ms,
                commands_rx,
                shutdown_rx.clone(),
                backbone.clone(),
                backbone_envelopes.clone(),
                gateways.clone(),
                mirror.clone(),
                options.identity_seed_path.clone(),
            );
            task_handles.push(tokio::spawn(engine_task));

            // 1 Hz tick drives announces, retries, status events and snapshot refresh.
            let commands_tx = commands_tx.clone();
            let mut tick_shutdown = shutdown_rx.clone();
            task_handles.push(tokio::spawn(async move {
                let mut ticker = tokio::time::interval(std::time::Duration::from_secs(1));
                ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
                loop {
                    tokio::select! {
                        _ = tick_shutdown.changed() => break,
                        _ = ticker.tick() => {
                            if commands_tx.send(EngineInput::Tick).await.is_err() {
                                break;
                            }
                        }
                    }
                }
            }));
        }

        // 9. HTTP/WS API server (listener bound early above).
        let mcp_http = Arc::new(http::mcp::McpHttp::load(&options.data_dir));
        let web_root = http::resolve_web_root(options.serve_web.clone());
        if let Some(root) = &web_root {
            tracing::info!(path = %root.display(), "serving web client");
        }
        let http_state = Arc::new(HttpState {
            token: Arc::new(token.clone()),
            shared: shared.clone(),
            backbone: backbone.clone(),
            activity: activity.clone(),
            mcp_http: mcp_http.clone(),
            local_addr: addr,
            gateways: gateways.clone(),
            web_root,
            shutdown: shutdown_rx.clone(),
        });
        task_handles.push(tokio::spawn(async move {
            if let Err(e) = http::serve(api_listener, http_state).await {
                tracing::error!(error = %e, "HTTP server stopped unexpectedly");
            }
        }));

        // 10. Demo virtual peers join the sim mesh after the bridge transport exists.
        if options.demo {
            let peers = demo::spawn_peers(&mesh_hub, &bridge_ident, shutdown_rx.clone());
            tracing::info!(peers = peers.len(), "demo virtual peers running");
            task_handles.extend(peers);
        }

        Ok(Bridge {
            addr,
            token,
            node_id: node_id.to_hex(),
            snapshot,
            events,
            shared,
            backbone,
            gateways,
            shutdown: shutdown_tx,
            tasks: task_handles,
        })
    }

    /// The bridge version reported by `/api/health` and `hello`.
    pub fn version(&self) -> &'static str {
        openmesh_core::CRATE_VERSION
    }

    /// A summary of the node identity advertised in `hello`.
    pub fn node(&self) -> NodeSelfJson {
        NodeSelfJson {
            node_id: self.node_id.clone(),
            name: String::new(),
            class: "client".to_string(),
            caps: 0,
            // Lightweight summary on the handle; the live snapshot fills the real identity.
            public_key: None,
        }
    }

    /// Store counts as shown in `hello.store`.
    pub async fn store_counts(&self) -> StoreCountsJson {
        let snapshot = self.snapshot.read().await;
        snapshot.store.clone()
    }

    /// Radios as shown in `hello.radios`.
    pub async fn radios(&self) -> Vec<RadioJson> {
        self.snapshot.read().await.radios.clone()
    }

    /// Stop all bridge tasks and release the listeners.
    pub async fn shutdown(self) {
        let _ = self.shutdown.send(true);
        self.backbone.shutdown().await;
        self.gateways.shutdown().await;
        self.shared.mirror.shutdown().await;
        let tasks = self.tasks;
        let join_all = futures_util::future::join_all(tasks);
        if tokio::time::timeout(std::time::Duration::from_secs(3), join_all)
            .await
            .is_err()
        {
            tracing::warn!("some bridge tasks did not stop in time");
        }
    }
}

/// The engine task: owns [`Engine`] and serializes all protocol state access.
#[allow(clippy::too_many_arguments)]
async fn core_task(
    engine: Engine,
    store: Arc<Store>,
    attachments: Arc<AttachmentStore>,
    pages: Arc<PageStore>,
    catalog: Arc<CatalogStore>,
    snapshot: Arc<RwLock<Snapshot>>,
    events: broadcast::Sender<Arc<str>>,
    config: RuntimeConfig,
    transports: Vec<TransportHandle>,
    started_at_ms: u64,
    mut commands: mpsc::Receiver<EngineInput>,
    mut shutdown: watch::Receiver<bool>,
    backbone: Arc<BackboneManager>,
    backbone_envelopes: Arc<AtomicUsize>,
    gateways: Arc<gateway::GatewayManager>,
    mirror: Arc<MirrorManager>,
    identity_seed_path: std::path::PathBuf,
) {
    let mut runtime = CoreRuntime {
        engine,
        store,
        attachments,
        pages,
        catalog,
        snapshot,
        events,
        config,
        transports,
        started_at_ms,
        last_announce_ms: 0,
        last_rssi: None,
        last_snr: None,
        outgoing_resources: std::collections::HashMap::new(),
        incoming_resources: std::collections::HashMap::new(),
        pending_resources: std::collections::HashMap::new(),
        backbone,
        backbone_envelopes,
        gateways,
        mirror,
        gateway_echo: std::collections::HashSet::new(),
        page_pending: std::collections::HashMap::new(),
        page_request_limiter: PageRequestLimiter::new(),
        identity_seed_path,
        shutdown: shutdown.clone(),
    };
    // Pace resource chunk offers to the radio's legal airtime (duty-aware hint from profile/region).
    runtime.apply_resource_pace();
    // Persist the frame sequence counter across restarts. Peers deduplicate by `(src, seq)` for 30
    // minutes, so a restarted bridge reusing small seq numbers would have all new frames dropped by
    // a still-running phone app (clean firmware counters, silent media stall).
    let seq_store = runtime.store.clone();
    let mut persisted_seq = runtime.engine.last_seq();
    if let Err(error) = seq_store.set_meta_json("last_seq", &persisted_seq) {
        tracing::warn!(%error, "cannot persist frame sequence floor");
    }
    // Introduce ourselves immediately so nearby nodes learn the identity.
    let now = util::now_ms();
    if let Ok(processed) = runtime.engine.announce(now) {
        runtime.process(processed, now).await;
        runtime.last_announce_ms = now;
    }
    runtime.refresh_snapshot().await;
    loop {
        tokio::select! {
            _ = shutdown.changed() => break,
            input = commands.recv() => {
                let Some(input) = input else { break };
                let now = util::now_ms();
                match input {
                    EngineInput::Inbound(inbound) => {
                        tracing::debug!(
                            bytes = inbound.bytes.len(),
                            radio = inbound.link.as_ref().map(|link| link.link),
                            rssi = inbound.link.as_ref().and_then(|link| link.rssi),
                            "radio frame received"
                        );
                        let exclude = inbound.link.as_ref().and_then(|link| link.peer);
                        if let Some(link) = &inbound.link {
                            if link.rssi.is_some() {
                                runtime.last_rssi = link.rssi;
                            }
                            if link.snr.is_some() {
                                runtime.last_snr = link.snr;
                            }
                        }
                        let processed = runtime.engine.ingest(&inbound.bytes, inbound.link, now);
                        runtime.process_from(processed, now, exclude).await;
                        runtime.refresh_snapshot().await;
                    }
                    EngineInput::SetStoreForward(enabled) => {
                        runtime.set_store_forward(enabled).await;
                    }
                    EngineInput::Command { cmd, reply } => {
                        runtime.handle_command(cmd, reply, now).await;
                        runtime.refresh_snapshot().await;
                    }
                    EngineInput::Tick => runtime.tick(now).await,
                }
                // Cheap: only write when a frame was originated since the last persist.
                let seq = runtime.engine.last_seq();
                if seq != persisted_seq {
                    match seq_store.set_meta_json("last_seq", &seq) {
                        Ok(()) => persisted_seq = seq,
                        Err(error) => tracing::warn!(%error, "cannot persist frame sequence floor"),
                    }
                }
            }
        }
    }
    if let Err(error) = seq_store.set_meta_json("last_seq", &runtime.engine.last_seq()) {
        tracing::warn!(%error, "cannot persist frame sequence floor on shutdown");
    }
    tracing::debug!("engine task stopped");
}
