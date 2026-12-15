//! # openmesh-core
//!
//! The OpenMesh protocol core: wire format, cryptography, managed flooding, resource transfer,
//! store-and-forward and the application message schemas. Everything here is deterministic and
//! IO-free so the same code powers the desktop/mobile bridge, the CLI, and the mesh simulator.
//!
//! The C++ firmware in `firmware/` implements the same wire format; `protocol/vectors/` holds
//! golden vectors that both implementations must pass.
//!
//! ```no_run
//! use openmesh_core::{Engine, EngineConfig, Identity, Target, util};
//!
//! let me = Identity::from_seed(&[42u8; 32]);
//! let mut engine = Engine::new(me, EngineConfig::client("my-node"));
//! let now = util::now_ms();
//! let _ = engine.announce(now).unwrap();
//! let _ = engine.send_text(Target::Direct(openmesh_core::NodeId([1; 8])), "hello", now).unwrap();
//! ```

#![warn(missing_docs)]
#![warn(rust_2018_idioms)]
#![forbid(unsafe_code)]

pub mod companion;
pub mod crypto;
pub mod engine;
pub mod error;
pub mod fragment;
pub mod pages;
pub mod pages_catalog;
pub mod pages_delta;
pub mod public_channel;
pub mod regulatory;
pub mod resource;
pub mod routing;
pub mod services;
pub mod store;
pub mod util;
pub mod vectors;
pub mod wire;

pub use crypto::{ChannelKey, Identity, PublicIdentity};
pub use engine::{
    Engine, EngineConfig, Event, LinkId, LinkInfo, NodeInfo, Outbound, Processed,
    ReceivedGroupMessage, ReceivedMessage, RelayConfig, Role, SendMode, StateSnapshot, Stats,
    Target, engine_from_seed,
};
pub use error::{Error, Result};
pub use pages::{
    AssetEntry, Block, BlockId, CachedManifestVersion, ManifestBody, ManifestEnvelope,
    ManifestVersionState, Page, PageAddress, PageEntry, PagePath, SiteKey, VerifiedManifest,
    verify_manifest,
};
pub use pages_catalog::{
    AnnounceLimiter, CATALOG_FORMAT_VERSION, CatalogDocument, CatalogEntry, MIME_PAGE_CATALOG_CBOR,
    MergeReport, catalog_limits,
};
pub use pages_delta::{
    AppliedDelta, DELTA_FORMAT_VERSION, DeltaBlock, MIME_PAGE_DELTA_CBOR, PageDelta,
    VersionManifest, delta_limits,
};
pub use public_channel::{
    PUBLIC_CHANNEL, PUBLIC_CHANNEL_ID_HEX, PUBLIC_CHANNEL_INVITE_ID_HEX, PUBLIC_CHANNEL_JOIN_URL,
    PUBLIC_CHANNEL_NAME, PUBLIC_CHANNEL_PSK, PUBLIC_CHANNEL_PSK_BASE64URL, PublicChannel,
    public_channel, public_channel_id,
};
pub use regulatory::{OVERRIDE_WARNING, RegulatoryOverride, RegulatoryOverrideError};
pub use resource::fresh_random_resource_id;
pub use services::{
    Ack, AckKind, Announce, AppMessage, AttachmentRef, MessageKind, NodeClass, Position,
    ResourceKind, ResourceManifest, Telemetry,
};
pub use wire::{
    BROADCAST, Flags, Frame, FrameType, HEADER_LEN, MAX_BODY, MTU, NodeId, PROTO_VERSION,
};

/// Protocol version string used in announces, companion handshakes and the API.
pub const VERSION_STR: &str = concat!("omp/", "1");
/// Human-readable crate version.
pub const CRATE_VERSION: &str = env!("CARGO_PKG_VERSION");
