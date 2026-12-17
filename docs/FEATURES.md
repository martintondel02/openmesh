# What OpenMesh can do — capability matrix (v1.1.0)

**Status:** current tagged release **v1.1.0** · last updated **2026-12-15**
**Audience:** anyone deciding whether OpenMesh fits their situation, and reviewers checking an
honest claim. Plain-language walkthroughs live in the [user guide](guides/user-guide.md); the
in-app versions are the [help topics](../content/help/index.json).

OpenMesh is **engineering-complete at v1.1.0** but **not yet "recommended for real use"**: the
real-radio field report, the signed Android release and the external security review are owner
gates that are still open. **v1.1.0** adds opt-in OpenWeb mirroring,
explicit page fetching in the web client and CLI, message links and the Android mesh page
pipeline. This page separates what is shipped from what is opt-in,
experimental, owner-gated or simply not built. If a claim here is not backed by the repository,
treat it as a bug in this page, not as a promise.

## How to read the status column

| Status | Meaning |
| --- | --- |
| **✅ Shipped in v1.1.0** | In the tagged release, exercised by CI/tests, usable today. |
| **🟡 Opt-in / off by default** | Code is present, but an operator must enable it and understand the trade-off. |
| **🧪 Experimental / unreviewed** | Implemented and tested by CI, but the crypto/protocol or hardware path has not had external review or field validation. Do not rely on it for safety-critical use. |
| **🔒 Owner-gated** | The engineering exists; the honest claim is blocked on hardware, a keystore, a review or a signed report. |
| **🗺️ Not implemented** | Roadmap intent only. No command, flag, endpoint or UI exists today. |

Everything marked ✅ or 🟡 here is in the v1.1.0 tag; the repository `main` carries the same code.

The four reference boards, the bridge, the web client and the Android client are the supported
surface. A feature that is not listed here should not be assumed.

## At a glance

| Area | Status | Detail |
| --- | --- | --- |
| Install & flashing | ✅ shipped in v1.1.0 | [§1](#1-install-and-flashing) |
| Messaging & channels | ✅ shipped in v1.1.0 | [§2](#2-messaging-and-channels) |
| Media & tiny voice | ✅ shipped in v1.1.0 | [§3](#3-media-and-tiny-voice) |
| Position & map | ✅ shipped in v1.1.0 | [§4](#4-position-and-map) |
| Store-and-forward | ✅ shipped in v1.1.0 (repeaters) | [§5](#5-store-and-forward) |
| Backbone | ✅ OBB/1; 🟡 OBB/2 opt-in, off by default, unreviewed | [§6](#6-backbone-obb1-and-opt-in-obb2) |
| OpenWeb pages | ✅ page stack; ✅ in v1.1.0: web/CLI flow-C, message links, catalog MCP; 🟡 mirroring in v1.1.0, off by default | [§7](#7-openweb-pages-catalog-deltas-and-images) |
| AI & MCP | ✅ 33 tools (17 read + 16 write); 🟡 HTTP/gateways opt-in, read-only default | [§8](#8-ai-agents-and-mcp) |
| Android | ✅ debug/unsigned APK; 🟡 in v1.1.0: mesh page pipeline (with listed gaps); 🔒 verified signed release | [§9](#9-android) |
| iOS | 🗺️ Not implemented — planned as v1.2; owner-gated | [ROADMAP §4.4 v1.2](ROADMAP.md#v12--ios-client-swiftui--uniffi--ble) · [ADR 0021](adr/0021-ios-client.md) |
| Desktop & PWA | ✅ web/PWA; 🟡 Tauri shell source-only | [§10](#10-desktop-and-pwa) |
| Identity & backup | ✅ OMBK1; 🧪 not externally reviewed; 🟡 at-rest key needed | [§11](#11-identity-and-backup) |
| Security & regulatory | ✅ encryption/legal defaults; 🧪 no audit; 🔒 field/review gates | [§12](#12-security-privacy-and-regulatory-limits) |

## The short version

**Works today, without a cloud account:** encrypted direct messages and group channels, ACKs and
retries, store-and-forward through a repeater, tiny images and Codec2/Opus voice notes, position
sharing and a live map, signed mesh pages with an offline cache, an authenticated TCP backbone, a
32-tool MCP surface for AI agents (33 tools in v1.1.0), an Android client and a web/PWA client.

**Works only if you enable it:** the HTTP MCP transport, webhook gateways, multiple backbone
links, OBB/2 authenticated backbone sessions, the repeater page cache, private-page persistence,
the regulatory override, and (in v1.1.0) OpenWeb mirroring.

**Does not exist yet:** external audit, cross-session forward secrecy, a real-radio field report,
a signed-release APK until the owner configures the keystore, OBB/2 by default, mirroring by
default (implemented opt-in in v1.1.0, off pending external review), an Android bridge REST
client / page image fetching / passive page serving, WASM apps/feeds/forms, a native iOS app
(planned as v1.2 — no app in the tree), and Play Store/F-Droid listings.

---

## 1. Install and flashing

**Status: ✅ shipped in v1.1.0.**

**What it does**

* One-line installer for Linux x86_64 and macOS Apple Silicon; a Windows x86_64 `.tar.gz` for
  manual install (no native installer; run it from PowerShell or Git Bash). The installer
  resolves the latest release (or a pinned version), verifies `SHA256SUMS.txt` before writing
  anything, installs into user paths, and never overwrites an existing data directory or identity.
* The v1.1.0 release carries the bridge/CLI binaries, the web bundle, an Android APK and per-board
  firmware images. It is specifically the patch that fixed firmware packaging after v1.0.1 shipped
  without firmware assets, and it added the flashing guide.
* Four reference boards share one firmware codebase; the role (client, tracker, repeater,
  gateway) is chosen in the companion app, not by a different image.
* Browser flasher (WebSerial for the ESP32-S3 Heltec board, UF2 download for nRF52) and a Linux
  Python CLI flasher that can pin a release, verify a hash, flash a local file and erase before
  flashing.

**Limitations**

* No prebuilt Linux aarch64 or macOS Intel desktop artifact — build those from source.
* Windows has no native `.exe` installer path; use the release archive and run it from a
  terminal.
* The browser flasher needs a Chromium browser for WebSerial; Firefox/Safari can download UF2 but
  cannot flash the ESP32-S3 in-browser.
* Flashing is a hardware action: use a USB data cable, connect the antenna **before** transmitting,
  and do not unplug during a UF2 write. Hardware field QA is still open.

**Where the how-to lives:** [install guide](INSTALL.md) · [flashing guide](guides/flashing.md) ·
[hardware reference](hardware/boards.md) · [user guide §1–3](guides/user-guide.md#1-install) ·
[help: install](../content/help/install.md).

## 2. Messaging and channels

**Status: ✅ shipped in v1.1.0.**

**What it does**

* Direct messages sealed to the recipient's X25519 key; group **channels** use a shared 32-byte
  PSK from which the channel id and message keys are derived, and each channel message is signed
  by the sender's Ed25519 identity.
* Delivery ticks, retries, ACKs, queued messages while a link is down, and a deliberately public
  **Public Mesh** channel for first contact and local coordination.
* Channel invites and contact invites as `openmesh://` links or QR codes; contact fingerprints can
  be compared out of band (TOFU until you do).
* Composite `(sender, msg_id)` storage keys (schema v2) keep two senders' messages from
  overwriting each other; the bridge migrates older stores on startup.
* On `main` (in v1.1.0), a valid `om://` address inside a direct or channel message renders
  in the **web client** as an explicit open-in-Pages button with the existing confirmation modal;
  it never opens or fetches automatically.

**Limitations**

* No cross-session forward secrecy in OMP/1. A recovered identity seed or a compromised static
  key can decrypt captured direct messages. Channels are only as private as the shared PSK.
* Relays and radio observers see routing metadata: node ids, sizes, timing and approximate
  topology.
* There is no account recovery and no multi-device identity sync. Your node is your identity.
* A channel cannot be re-keyed in place; create a new channel when membership changes and you need
  a clean break.
* Message-link buttons are web-only in v1.1.0; the Android and CLI clients still require copying
  the `om://` address into the Pages screen or `pages` command.

**Where the how-to lives:** [user guide §5](guides/user-guide.md#5-messaging-and-channels) ·
[help: messages](../content/help/messaging.md) · [help: channels](../content/help/channels.md) ·
[PROTOCOL.md](architecture/PROTOCOL.md).

## 3. Media and tiny voice

**Status: ✅ shipped in v1.1.0.**

**What it does**

* Image tiers **Tiny / Medium / High / Original** at 256/512/1024 px (Original untouched). The
  client encodes AVIF and WebP candidates where available, sends the strictly smaller one, and
  labels the real MIME; JPEG is the fallback when WebP cannot be produced.
* Voice notes: **Codec2 1.3 kbps** (tiny) and **3.2 kbps** (medium), plus **Opus 12 kbps** for
  high. Codec2 is pure Rust, so browser, Android and Rust tests share one implementation.
* Before sending, the app shows the actual bytes, estimated airtime and share of the hourly duty
  budget; it suggests a smaller tier that fits the active profile. Sends can be cancelled and
  retried, and pacing respects the duty budget.
* On the web, tiny/medium voice needs the small WASM module built once with
  `./scripts/build-voice-wasm.sh`; without it the UI disables those tiers and keeps Opus.

**Limitations**

* Radio is not a file transport. Small attachments ride the same resource path, but large files are
  impractical and video/streaming are not supported.
* `Original` is confirmation-gated and blocked by default on `LONG_*` profiles; an oversized
  attachment is refused rather than silently cut.
* Airtime figures are estimates from the protocol model, not field measurements; retries and
  relays add more.
* Android records high-tier voice as AAC/MP4 on platforms without OGG/Opus support; both clients
  can play it, but the file format differs from web/desktop Opus.
* Images cost minutes on slow profiles, and relays may hold them behind other traffic.

**Where the how-to lives:** [user guide §6](guides/user-guide.md#6-media-and-tiny-voice) ·
[help: images and voice notes](../content/help/media.md) ·
[media-tier contract](design/media-tiers.md) · [PROTOCOL §9.4](architecture/PROTOCOL.md).

## 4. Position and map

**Status: ✅ shipped in v1.1.0.**

**What it does**

* Share a position with a contact or a channel, with an explicit privacy choice; position sharing
  is off by default in the secure setup preset.
* A live map of nodes that have a position, with role, hops, signal and battery in the node list;
  map history is available in the web client.
* The web map falls back to a bundled offline basemap when online tiles are unavailable; Android
  uses osmdroid with cached tiles.
* Telemetry (battery, solar/voltage where the board supports it) appears in the node view.

**Limitations**

* No turn-by-turn navigation, no address search, no live traffic.
* Online map tiles are optional and may be unavailable or blocked; the offline basemap is
  deliberately coarse.
* Position accuracy depends on the radio board's GNSS and the sky view; a shared position is a
  point in time, not a tracker you can rely on for safety.
* Sharing a position reveals it to everyone in that channel; metadata still leaks that a position
  frame was sent.

**Where the how-to lives:** [user guide §7](guides/user-guide.md#7-position-and-map) ·
[help: map and location sharing](../content/help/map-and-position.md) ·
[help: nodes and telemetry](../content/help/nodes-telemetry.md).

## 5. Store-and-forward

**Status: ✅ shipped in v1.1.0 (repeater role).**

**What it does**

* A repeater or gateway with the `STORE` capability keeps encrypted envelopes for absent
  addressees, offers them when the addressee is heard again, and drops them after the default
  72-hour store TTL or when the queue is full (oldest first).
* The bridge and clients show queued/held states instead of pretending a message was delivered.
* Store-and-forward is enabled by default on repeaters and gateways (mains/solar power), not on
  ordinary client nodes.

**Limitations**

* The queue is small and bounded; a busy mesh or a long absence can lose held messages.
* A relay can drop, delay or replay envelopes. It cannot read them, but it can deny service.
* It is not a mailbox: there is no cloud retention, no search over held mail and no guarantee a
  message survives a repeater reflash or factory reset.
* Store-and-forward is unicast-oriented; channel history for late joiners is a room-server feature,
  not this mechanism.

**Where the how-to lives:** [user guide §5](guides/user-guide.md#5-messaging-and-channels) ·
[help: messages and offline mail](../content/help/messaging.md) ·
[PROTOCOL §10](architecture/PROTOCOL.md) · [help: nodes and roles](../content/help/nodes-telemetry.md).

## 6. Backbone (OBB/1 and opt-in OBB/2)

**Status: ✅ OBB/1 shipped in v1.1.0 · 🟡 OBB/2 opt-in, off by default · 🧪 unreviewed.**

**What it does**

* OBB/1: an always-on authenticated TCP relay. A bridge runs `openmesh-bridge backbone`, peers
  join with `openmesh-bridge join 'openmesh://backbone?…'`, and the control panel shows peers,
  traffic, store-forward counters and token rotation. A bridge can hold several backbone links at
  once, each with its own status and backoff.
* OBB/2 (opt-in `protocol: "v2"` or `"auto"`, default `v1`): mutual Ed25519 identity proof,
  ephemeral X25519 session keys and XChaCha20-Poly1305 sealed records with replay/reorder checks.
  It is implemented and wired behind the flag, but it is **not externally reviewed** and must not
  be enabled by default.
* Exposure guidance covers Openflare (outbound-only tunnel), WireGuard/Tailscale and Caddy TLS.
  The API/panel itself stays loopback-only.

**Limitations**

* OBB/1 is authenticated transport, not end-to-end transport encryption: a token holder can claim
  an allowlisted node id, and frames are plaintext on the TCP leg. Use a VPN/TLS wrapper on hostile
  networks.
* OBB/2 has no TLS/Web PKI interop, no rekey/ratchet, no separate backbone identity and no record
  padding. `auto` is a migration mode, not a security upgrade — an active attacker can force a
  downgrade to OBB/1.
* A backbone relays ciphertext and metadata only; it can still drop or delay traffic.
* Opening port 9443 without a token/allowlist or VPN is a mistake; the panel is not a public
  service.

**Where the how-to lives:** [user guide §11](guides/user-guide.md#11-backbone-and-remote-operations) ·
[backbone deployment](operations/backbone-deployment.md) ·
[exposure guide](guides/backbone-exposure.md) · [BACKBONE.md](architecture/BACKBONE.md) ·
[ADR 0016](adr/0016-obb-2-trust-model.md) · [help: backbone](../content/help/backbone.md).

## 7. OpenWeb pages, catalog, deltas and images

**Status: ✅ shipped in v1.1.0 for the page stack · ✅ in v1.1.0: web/CLI flow-C,
message links, catalog MCP and the Android mesh page pipeline · 🟡 mirroring in v1.1.0, off by
default · 🧪 mirroring and OBB/2 not externally reviewed.**

**What it does**

* Signed **OMPage v1** sites at `om://<64-hex-site-key>/<page>`: headings, paragraphs, lists,
  quotes, tables, code, links, dividers, callouts and image references. No CSS, scripts, iframes,
  forms or remote fonts.
* Bridge page store with quotas (64 MiB global / 1 MiB per site / 1,024 sites by default), LRU
  eviction, pinned author sites, private sites session-only unless `pages.cache_private` is
  enabled, and explicit cache clearing. The web client keeps a smaller device cache for offline
  reads.
* Page-level block **deltas** and version manifests; a fixture update carries 291 B of changed page
  bytes in a 1,003 B signed envelope (measured against the checked-in fixture, not a field
  measurement). Asset/image changes still require a full republish.
* **Catalog/discovery** hints announced on the public mesh, shown as unverified hints in the web
  Discover tab and managed by `openmesh-cli pages catalog`; a hint never makes a site "checked".
* Image blocks in bundles (v0.9), loaded only after an explicit tap; the page stays readable when
  an image is absent.
* The **repeater page cache** is opt-in (`pages.cache=1`), with per-board ceilings of 16–64 KiB and
  LRU/quota eviction.
* **Flow-C in the clients (in v1.1.0):** the web reader shows **Fetch over radio** for
  an uncached site/page with a known-peer selector and `page_fetch_progress` handling; the CLI
  adds `openmesh-cli pages fetch <om://...> --peer <node-id>`, which triggers the bridge flow-C
  pull and polls for the verified result. Neither prefetches, crawls or follows links. The MCP
  `openmesh_pages_catalog` read tool exposes unverified catalog hints; `openmesh_pages_mirror` is
  read-only and `openmesh_pages_mirror_refresh` is confirm-gated.
* **Message links (in v1.1.0):** a valid `om://` address in a web direct or channel
  message becomes an explicit open-in-Pages button with the existing confirmation modal. Nothing
  is fetched automatically.
* **Android page pipeline (in v1.1.0):** the Pages screen opens `om://` addresses,
  checks an on-device cache (64 MiB global / 1 MiB per site / 1,024 sites, LRU, private/session
  only), explicitly fetches the manifest and one page block over flow C (`OM/page/1 root|block`
  control requests, 20 s timeout, 1 req/s and 60/min pacing, peer chosen among engine-known
  nodes), verifies manifest/block/page through the Rust core, shows mirror provenance from the
  signed manifest and public-mesh catalog hints with an **UNVERIFIED HINT** badge plus an explicit
  **Open** action, and can clear the page cache and catalog hints. Failure states are typed. No
  bridge REST client is involved.
* **Mirroring (ADR-0019)** is accepted and implemented in v1.1.0: an operator
  lists explicit public HTTPS URLs (CLI `pages mirror status|add|remove|refresh` or the bridge
  REST routes), the bridge fetches and sanitizes them into a separate, labelled text-only OMPage
  site signed with a dedicated mirror key. It is **off by default** (`enabled=false`), capped at
  one mirror site and four pages, and cannot be switched on for production until the external
  security review signs off. It is **in v1.1.0**.

**Limitations**

* **Android page-pipeline gaps (in v1.1.0):** no bridge REST client, so no bridge-connected
  catalog, mirror status or settings; no image-tier fetch/render UI (the asset cache API exists);
  no passive page-block ingest (only explicit fetch plus catalog); no serving of cached pages to
  other peers; peer discovery limited to engine-known nodes; no device/instrumentation QA yet.
* Message links are web-only; Android and CLI still copy/paste the `om://` address.
* Deliberately no JavaScript, WASM, forms, feeds or declarative actions. Those are v1.3 roadmap
  items.
* Image/asset deltas are not supported; a changed image means republishing the full site.
* `pages serve` is an authoring preview over loopback, not a public web server.
* Mirroring does not make a source official, current or safe: the signed provenance proves which
  mirror copied what, not that the source authored the OMPage copy. No images, no JavaScript sites,
  no crawling, no public mirror directory and no remote takedown.
* Page first paint is a **computed** budget (≤ 2 KiB index, ≤ 3.5 KiB first paint, ≤ 15 s channel
  airtime at `MEDIUM_FAST`), not a field measurement.

**Where the how-to lives:** [user guide §8](guides/user-guide.md#8-openweb-pages-and-catalog) ·
[pages guide](guides/pages.md) · [help: pages and sites](../content/help/pages.md) ·
[OMPage design](design/pages.md) · [catalog](design/pages-catalog.md) ·
[deltas](design/pages-deltas.md) · [repeater cache](design/pages-repeater-cache.md) ·
[mirroring contract](design/pages-mirroring.md) · [ADR 0019](adr/0019-openweb-mirroring.md).

## 8. AI agents and MCP

**Status: ✅ shipped in v1.1.0 (32 tools) · ✅ 33 tools in v1.1.0 · 🟡 HTTP transport
and gateways opt-in · 🧪 remote write access is a privileged operator choice.**

**What it does**

* `openmesh-bridge mcp` runs a 33-tool MCP server over stdio for Claude Desktop/Code, Cursor, DSH
  and other MCP clients. `openmesh-cli agent config` prints a paste-ready JSON config.
* Read tools (17) cover health, status, nodes, messages, channels, contacts, backbone, setup,
  activity, help, pages and mirror; write tools (16) include send message/channel message, share
  position, create/join/retry/mark-read, config changes, confirm-gated page publish and
  confirm-gated mirror refresh.
* Page and mirror reads are `openmesh_pages_get` (cached pages), `openmesh_pages_catalog`
  (unverified hints, never authority), `openmesh_pages_cache` (quota/eviction metadata) and
  `openmesh_pages_mirror` (policy/state metadata, no page text or source bodies).
* Remote MCP over HTTP is opt-in through `<data-dir>/mcp-http.json` (`enabled:false` by default,
  `/mcp` returns 404). It is token-authenticated, **read-only by default**, rate-limited and
  audited.
* Signed webhook **gateways** work in both directions: outbound HMAC-SHA256 POSTs with channel
  filters/retries, and an inbound endpoint that injects text into a configured channel. Adapter
  recipes cover Matrix, SMS, email and satellite messengers. Secrets are environment-variable names
  only.
* The **activity log** attributes every write to `user`, `web`, `cli`, `agent:<name>` or
  `gateway:<id>`; the OpenAPI 3.1 document covers every REST route and is checked in CI.

**Limitations**

* Remote MCP is loopback/tunnel-only. Do not expose `/mcp` on the public internet.
* A gateway deliberately **breaks end-to-end encryption for the bridged leg** — the adapter and its
  operator see plaintext there.
* An agent with write scope has control of your node. Keep read-only mode unless you need writes;
  review the activity log.
* There is no built-in agent, model or prompt execution in OpenMesh: you bring an MCP client.
* MCP resources/prompts are not a substitute for the docs; the tool catalog is owned by
  [`docs/agents/mcp.md`](agents/mcp.md). The catalog and mirror tools added in v1.1.0 are not in
  the v1.1.0 tag.

**Where the how-to lives:** [user guide §10](guides/user-guide.md#10-ai-agents-and-mcp) ·
[MCP reference](agents/mcp.md) · [prompt pack](agents/prompts.md) ·
[remote operations guide](guides/remote-operations.md) ·
[help: agents](../content/help/agents.md) · [AI-NATIVE.md](architecture/AI-NATIVE.md).

## 9. Android

**Status: ✅ shipped standalone client (debug APK, plus an unsigned release APK unless the
keystore is configured) · ✅ in v1.1.0: mesh page pipeline (with listed gaps) ·
🔒 verified signed release APK owner-gated.**

**What it does**

* A **standalone client**: the Rust OMP/1 engine runs on the phone through UniFFI; the LoRa radio
  is a dumb authenticated companion pipe over BLE or USB. No bridge or server on the phone.
* Foreground service keeps the mesh alive, with reconnect/backoff and a persistent notification.
* Chats, channels, media (gallery/camera images, voice notes), QR invites, map (osmdroid), node
  list, radio screen, onboarding, help corpus, beginner/advanced modes, notifications and identity
  backup warnings.
* The Pages screen renders the bundled example site and, **in v1.1.0**, the real mesh
  page pipeline: an address bar for `om://` sites, the on-device cache (64 MiB / 1 MiB per site /
  1,024 sites, LRU, private/session only), explicit flow-C fetch over the mesh (manifest then one
  page block; 20 s timeout; 1 req/s and 60/min pacing; peer among engine-known nodes), Rust-core
  verification of manifest, block and page, mirror provenance from the signed manifest, Public
  Mesh catalog hints with an **UNVERIFIED HINT** badge and explicit **Open**, cache/catalog clear
  and typed failure states.

**Limitations**

* **Android page-pipeline gaps** (in v1.1.0): no bridge REST client, so no
  bridge-connected catalog, mirror status or settings; no image-tier fetch/render UI (the asset
  cache API exists); no passive page-block ingest (only explicit fetch plus catalog); no serving
  of cached pages to other peers; peer discovery limited to engine-known nodes; no
  device/instrumentation QA yet.
* Message `om://` links are web-only; Android still copies/pastes the address.
* CI produces a debug APK and, unless the owner configures the Android keystore secrets, an unsigned
  release APK. A **verified signed** release APK is an owner gate.
* No Play Store or F-Droid listing; sideload only.
* High-tier voice uses AAC/MP4 on platforms without OGG/Opus support.
* JVM tests run in CI; device/emulator instrumentation and hardware QA are still owner gates.
* The Android page pipeline is in v1.1.0 and has no device QA yet.

**Where the how-to lives:** [user guide §12](guides/user-guide.md#12-android) ·
[Android README](../apps/android/README.md) · [COMPANION-API.md](architecture/COMPANION-API.md) ·
[help: getting started](../content/help/getting-started.md).

## 10. Desktop and PWA

**Status: ✅ web/PWA shipped in v1.1.0 · 🟡 Tauri desktop shell source-only.**

**What it does**

* A React 19 + TypeScript client with MapLibre map, chat, channels, media, pages, help center,
  backbone panel, agents panel and demo mode. It is installable as a PWA (web app manifest) and
  works in a normal browser against the local bridge.
* The bridge can serve the built UI at `http://127.0.0.1:8787`.
* A Tauri 2 shell lives in `apps/web/src-tauri` for a desktop build.

**Limitations**

* Tauri needs the platform WebView and build dependencies; the releases ship the web bundle, not
  a packaged desktop installer. There is no auto-update channel.
* The web client talks to a local bridge; it is not a hosted service and cannot reach your mesh
  without one (demo mode excepted).
* Offline behaviour is limited to cached pages/help and the bundled map basemap; live mesh data
  needs the bridge.
* On iOS, the web PWA runs in Safari where a bridge is reachable, but Safari has no Web Bluetooth
  and no background mesh; a native iOS client is planned as v1.2 and is not built yet
  ([ROADMAP v1.2](ROADMAP.md#v12--ios-client-swiftui--uniffi--ble) · [ADR 0021](adr/0021-ios-client.md)).

**Where the how-to lives:** [user guide §1–2](guides/user-guide.md#1-install) ·
[quick start](QUICKSTART.md) · [web README](../apps/web/README.md).

## 11. Identity and backup

**Status: ✅ OMBK1 shipped in v1.1.0 · 🧪 format/crypto not externally reviewed · 🟡 at-rest
encryption needs an operator key.**

**What it does**

* One 32-byte identity seed derives the Ed25519 signing key, X25519 static key and node id. Losing
  it loses the identity; there is no account recovery.
* **OMBK1** portable backup: Argon2id-derived key, XChaCha20-Poly1305 over the seed, canonical-CBOR
  header bound as AAD. Export/restore are authenticated, confirm-gated REST routes
  (`POST /api/identity/backup`, `POST /api/identity/restore`) and a Settings → **Identity backup**
  card.
* Restore writes the seed atomically and returns `restart_required: true`; the running engine keeps
  the old identity until the bridge restarts. It is **not** a live rotation.
* The bridge can seal its seed at rest with `OPENMESH_IDENTITY_KEY_FILE` (XChaCha20-Poly1305 v2
  envelope). Without a key it keeps the legacy plaintext fallback and warns; that fallback is
  deprecated.

**Limitations**

* A backup contains **only the identity** — not messages, contacts, channels, page caches or the API
  token. Back up the data directory separately if history matters.
* Losing both the backup and the passphrase is unrecoverable.
* A weak passphrase can be guessed offline; Argon2id raises the cost, it does not fix a guessable
  phrase.
* The backup format and crypto have not had external review; the restore path is rate-limited but
  the format is still experimental.
* At-rest encryption does not protect against root/admin on a live host, a compromised bridge
  process or memory scraping.

**Where the how-to lives:** [user guide §9](guides/user-guide.md#9-identity-backup-and-restore) ·
[identity backup contract](design/identity-backup.md) ·
[restore runbook](operations/identity-restore.md) ·
[help: security and privacy](../content/help/security.md) ·
[ADR 0014](adr/0014-identity-seed-encryption-at-rest.md).

## 12. Security, privacy and regulatory limits

**Status: ✅ encryption and legal defaults shipped · 🧪 no external audit · 🔒 field report and
review owner-gated.**

**What it does**

* End-to-end encryption for message bodies and resources (XChaCha20-Poly1305), Ed25519 signatures
  for announces and channel messages, X25519 for direct-message keys, HKDF-SHA256 for key
  derivation, and a strict "no secrets in logs" rule.
* Relays/backbones see ciphertext and routing metadata only; message bodies, tokens, PSKs and
  identity seeds are never logged.
* Region profiles default to the **legal maxima** for the selected region (EU868, EU433, US915,
  AU915, IN865, KR920, AS923), wider profiles are rejected with a visible fallback, and a
  warning-gated emergency override exists in advanced mode only (typed confirmation, persistent
  banner, activity-log entry, one-tap disable, hardware PA caps still apply).
* A confirmed factory reset wipes identity and stored messages; the Public Mesh channel is
  explicitly marked public.

**Limitations (read these before trusting the mesh)**

* **No external audit.** No third-party security review of the protocol, OBB/2, the identity
  backup or the mirroring sanitizer has been completed.
* **No cross-session forward secrecy.** OMP/1 uses static ECDH plus per-message keys; a recovered
  seed can decrypt captured direct messages. Ratchets are OMP/2 work.
* **No traffic-analysis resistance.** Header metadata, sizes and timing are visible.
* The threat model does not cover a compromised host, malware, a hostile radio environment or a
  coerced operator.
* Region values are ceilings, not permission, and antenna gain changes effective radiated power.
  **Not legal advice** — verify with your regulator.
* The regulatory override can violate local law; it is not a war-time waiver and does not raise
  hardware limits.
* The mirroring fetch client/sanitizer is a new security boundary and is unreviewed until the
  external review in [the review packet](operations/security-review-packet.md) is complete.

**Where the how-to lives:** [user guide §4 and §13](guides/user-guide.md#4-first-secure-setup) ·
[help: security](../content/help/security.md) ·
[help: legal limits](../content/help/regulatory-and-emergency.md) ·
[threat model](architecture/ARCHITECTURE.md#6-security-model) ·
[regulatory guide](guides/regulatory-and-emergency.md) · [SECURITY.md](../SECURITY.md).

---

## What OpenMesh does NOT have yet

This is the honest list. Each item is either deliberately deferred or blocked on an owner gate; it
is not a hidden toggle.

| Missing | What that means | When/where it is tracked |
| --- | --- | --- |
| **External security audit** | No independent review of OMP/1, OBB/2, OMBK1, the update path or the mirroring sanitizer. Do not treat "encrypted" as "audited". | [security review packet](operations/security-review-packet.md) · [ROADMAP §4.4](ROADMAP.md) |
| **Cross-session forward secrecy** | Static ECDH direct messages and shared channel keys do not ratchet. A recovered seed can decrypt old captures. | OMP/2 in [ROADMAP §5](ROADMAP.md); [ADR 0003](adr/0003-static-ecdh-then-ratchet.md) |
| **Real-radio field report** | No dated measured range/profile/duty, media round-trip or power report from physical boards. All airtime numbers are model estimates. The 2026-12-16/17 [bench report](research/hw-test-2026-12-16.md) covers one phone and two boards only. | [field QA plan](operations/field-qa.md) · [ROADMAP §4.4](ROADMAP.md) |
| **Signed release APK** | Releases carry a debug APK (and an unsigned release APK unless the keystore is configured); a verified signed release APK requires the owner's keystore secrets. | [ROADMAP §4.4](ROADMAP.md) · [apps/android/README.md](../apps/android/README.md) |
| **OBB/2 by default** | OBB/2 is implemented behind `protocol: "v2"` or `"auto"`, but the default is `v1` until external review. | [ADR 0016](adr/0016-obb-2-trust-model.md) · [BACKBONE.md](architecture/BACKBONE.md) |
| **Android bridge REST client, page images and page serving** | The Android page pipeline in v1.1.0 can fetch over flow C, cache, list Public Mesh catalog hints and verify. It still has no bridge REST client (no bridge-connected catalog/mirror/settings), no page image fetch/render UI, no passive page-block ingest, no serving of cached pages to peers, and peer discovery only among engine-known nodes. | [ROADMAP §4.4 v1.1](ROADMAP.md) · [pages guide](guides/pages.md) · [Android README](../apps/android/README.md) |
| **OpenWeb mirroring by default** | Mirroring is implemented in v1.1.0, opt-in and `enabled=false`, and needs the external review before activation or a default change. It ships in v1.1.0, off by default.  | [ADR 0019](adr/0019-openweb-mirroring.md) · [mirroring contract](design/pages-mirroring.md) |
| **Mirrored images, JS sites, crawling** | Mirroring is text-only, one mirror site, up to four explicit HTTPS pages, no link following, no public mirror directory, no remote takedown. It ships in v1.1.0, off by default.  | [ADR 0019](adr/0019-openweb-mirroring.md) |
| **WASM apps, feeds, forms, declarative actions** | Pages are static declarative documents. No executable app bundles, no forms, no feed subscriptions. | v1.3 in [ROADMAP §4.4](ROADMAP.md); ADR-0020 planned |
| **iOS client** | No iOS app, no TestFlight/App Store build and no shared Swift package in the tree. A native SwiftUI + UniFFI + BLE companion client is planned for v1.2 and owner-gated (Phase 0 spike, Xcode.xip licence/Apple gates, AGPL/App Store legal decision, real iPhone + radio QA). | [ROADMAP v1.2](ROADMAP.md#v12--ios-client-swiftui--uniffi--ble) · [ADR 0021](adr/0021-ios-client.md) |
| **Play Store / F-Droid** | Android is sideload-only; no store listing or F-Droid metadata. | [ROADMAP §4.4](ROADMAP.md) |
| **Hosted service, accounts, cloud backup** | OpenMesh is local-first by design; there is no account, recovery service or cloud sync. | [ARCHITECTURE.md](architecture/ARCHITECTURE.md) |
| **Regular-web browsing over LoRa** | The mesh does not proxy the web; pages are small signed documents. | [ROADMAP §3](ROADMAP.md) |
| **Room-server channel history** | The `room_server` class exists, but channel history for late joiners is not a shipped feature. | [PROTOCOL.md §10](architecture/PROTOCOL.md) |
| **Simultaneous long messages** | Two long messages (or pages) started within a fraction of a second of each other can defeat each other's retries; one of them then fails after its retries. Short messages are unaffected. | [bench report §21.11](research/hw-test-2026-12-16.md) · [ROADMAP §7](ROADMAP.md) |
| **Radio self-recovery, exercised** | The firmware's recovery for a radio chip that stops answering is built and flashed, but no lock-up has been provoked on the fixed firmware, so the recovery path has not run for real. | [bench report §21.5, §21.11](research/hw-test-2026-12-16.md) |

## Where the numbers come from

* **691 Rust tests · 626 web tests · 301 Android JVM test methods · 75 firmware host cases
  (4,463 assertions) · 20 help topics · 33 MCP tools** are the counts recorded for the v1.1.0 tag
  and repeated in the [README](../README.md). The v1.0.2 tag had **683 Rust · 607 web · 274
  Android · 75 firmware · 20 help topics · 32 MCP tools**. They are test-count
  bookkeeping, not coverage or quality scores.
* Airtime, first-paint and media sizes are **computed estimates** from the protocol/airtime model
  unless a line says "measured". The only measured numbers on this page are the checked-in delta
  fixture (291 B changed page bytes / 1,003 B envelope) and the media-tier encoder samples in
  [media-tiers.md](design/media-tiers.md); neither is a field measurement.
* No claim on this page is a promise of range, throughput or battery life on real hardware. Those
  need the [field QA report](operations/field-qa.md).

## Keeping this page honest

If you change a user-facing capability, update this page, the [user guide](guides/user-guide.md),
the affected help topic and `content/help/index.json` in the same change. Run:

```bash
python3 scripts/check_docs.py
python3 scripts/check_help.py
python3 scripts/check_versions.py
```

The release owner updates the status line, counts and owner-gate wording at tag time.
