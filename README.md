<div align="center">

# OpenMesh

**Private LoRa mesh for text, images, tiny voice and AI operators.**
No accounts. No cell towers. No cloud. Just radios, repeaters and your people.

[![CI](https://github.com/martintondel02/openmesh/actions/workflows/ci.yml/badge.svg)](https://github.com/martintondel02/openmesh/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/martintondel02/openmesh?label=release)](https://github.com/martintondel02/openmesh/releases)
[![License: AGPL-3.0](https://img.shields.io/badge/license-AGPL--3.0-blue.svg)](LICENSE)
[![Protocol: OMP/1](https://img.shields.io/badge/protocol-OMP%2F1-success.svg)](docs/architecture/PROTOCOL.md)
[![Rust 1.85+](https://img.shields.io/badge/rust-1.85%2B-orange.svg)](rust-toolchain.toml)
[![Status: engineering-complete](https://img.shields.io/badge/status-engineering--complete%20%C2%B7%20owner%20QA%20pending-blue.svg)](docs/FEATURES.md)

![OpenMesh web client — encrypted group chat over LoRa](docs/assets/screenshots/chats.jpg)

> **Status:** shipped through **v1.1.1** — engineering-complete and checked on a real bench
> (two boards and one phone), with **owner field QA, a signed Android release and an external
> security review still pending**. Not yet "recommended for real use". **v1.1.1** fixes the nRF52
> board reset on every BLE disconnect and long-text and page transfers between a phone and a
> bridge, verified on real hardware ([QA report](docs/research/hw-test-2026-12-16.md)). The
> previous release added opt-in OpenWeb mirroring, explicit page fetching in the web/CLI, message
> links and the Android mesh page pipeline. Roadmap and owner gates: [docs/ROADMAP.md](docs/ROADMAP.md).
>
> **Start here:** [What it can do](docs/FEATURES.md) · [User guide](docs/guides/user-guide.md) ·
> [Quick start](docs/QUICKSTART.md) · [Install](docs/INSTALL.md) ·
> [Flash a radio](docs/guides/flashing.md) · [Pages](docs/guides/pages.md) ·
> [AI agents](docs/agents/mcp.md) · [Help corpus](content/help/index.json)

</div>

---

## What is OpenMesh?

OpenMesh is a from-scratch, self-hosted alternative to Meshtastic, built around two things the LoRa
mesh ecosystem does badly: **sending pictures and voice notes** over links that carry a few hundred
bytes per second, and **clients people actually enjoy using**.

It is a complete stack: an encrypted mesh protocol (**OMP/1**), firmware for four off-the-shelf LoRa
boards, repeaters that extend range and hold messages for people who are offline, a local bridge
daemon, and web/desktop/Android clients with chat, channels, a live map, media, signed mesh pages and
an AI-native control plane. Relays and backbones only ever see ciphertext and routing metadata.

**What you get today (v1.1.1):**

- 🔐 **Encrypted text and channels** over a 240-byte-frame protocol, with ACKs, retries,
  store-and-forward repeaters and byte-identical golden vectors between Rust and C++ firmware.
- 🌐 **Public Mesh** — a built-in, clearly-labelled public channel for first contact, plus a
  confirmed factory reset that wipes identity and stored messages.
- 🖼️ **Media that fits the channel** — Tiny/Medium/High/Original images (AVIF preferred, WebP
  fallback) and **Codec2 tiny voice** (8 s ≈ 1.4 KiB), with measured size and estimated airtime shown
  before sending, cancel/retry and duty-aware pacing.
- 📡 **Your own infrastructure** — authenticated `OBB/1` backbone relays, multiple backbone links
  per node, and guidance for Openflare/WireGuard/Tailscale exposure.
- 📱 **Web/PWA and Android clients** — a browser client, an installable PWA, a Tauri 2 desktop
  shell in the source tree, and a native Android app with an on-device Rust engine, BLE/USB radios,
  QR invites and offline help.
- 📖 **Mesh pages (v0.9)** — signed OMPage sites at `om://` addresses, a catalog, deltas, image
  blocks, bridge/device/repeater caches, and CLI validate/pack/publish/serve/catalog.
- 🤖 **AI-native operations** — a 33-tool MCP server over stdio or opt-in HTTP, signed webhook
  gateways, an activity log attributing every write, and OpenAPI 3.1 for everything else.

**New in v1.1.1:** the fixes from a [real-hardware QA round](docs/research/hw-test-2026-12-16.md)
— nRF52 boards no longer reset when a phone disconnects over BLE or a bridge connects, long texts
and pages now transfer correctly between a phone and a bridge in both directions, a new sender's
first message is delivered, the firmware recovers a radio chip that stops answering, and the
Android app keeps to the radio it last used and shows radio faults on screen.

**New in v1.1.0:** opt-in OpenWeb URL mirroring, **Fetch
over radio** in the web reader, `openmesh-cli pages fetch`, message `om://` links in the web
client, the pages catalog/mirror MCP tools, and the Android mesh page pipeline (explicit flow-C
fetch, on-device cache, Public Mesh catalog hints, Rust-core verification).

### What it looks like

| Map | Nodes |
| --- | --- |
| ![Mesh map with node positions, roles and relay links](docs/assets/screenshots/map.jpg) | ![Node list with roles, capabilities, hops, signal and battery](docs/assets/screenshots/nodes.jpg) |

| Backbone control panel | Media tiers with measured airtime |
| --- | --- |
| ![Backbone with peers, traffic and store-forward](docs/assets/screenshots/backbone.jpg) | ![Image tiers with measured size and cost](docs/assets/screenshots/media-tiers.jpg) |

Every screenshot is the real client in demo mode (`?demo=1`) — no mockups.
`pnpm --dir apps/web dev` then visit `http://localhost:5173/?demo=1`.

---

## What OpenMesh does not do yet

Read this before relying on it. Each item is deliberate or owner-gated, not a hidden setting.
The full list with evidence is in [FEATURES.md](docs/FEATURES.md#what-openmesh-does-not-have-yet).

> **Not there yet:** no external security audit · no cross-session forward secrecy · no dated
> real-radio field report · no signed-release APK until the owner configures the Android keystore ·
> OBB/2 is opt-in and off by default pending external review · OpenWeb mirroring is off by default
> and gated on external review ·
> Android still lacks a bridge REST client, page image fetching, passive page serving and device
> QA · no WASM apps, feeds, forms or declarative actions · no iOS app yet
> ([planned for v1.2](docs/ROADMAP.md#v12--ios-client-swiftui--uniffi--ble) ·
> [ADR 0021](docs/adr/0021-ios-client.md)) · no Play Store/F-Droid listing · no regular-web
> browsing over LoRa.

Airtime and first-paint figures are **computed estimates** unless explicitly labelled measured.
There is no account recovery and no cloud backup; your identity seed is the identity.

**Planned next:** the native iOS client (v1.2 — SwiftUI + UniFFI + BLE, owner-gated and not built
yet) — [roadmap](docs/ROADMAP.md#v12--ios-client-swiftui--uniffi--ble) ·
[ADR 0021](docs/adr/0021-ios-client.md).

---

## Quick start

### Try demo mode (no hardware)

```sh
openmesh-bridge --demo          # installed release
# or from a checkout: cargo run -p openmesh-bridge -- --demo
# open http://127.0.0.1:8787
```

Demo mode is a seeded virtual mesh: chats, channels, map, nodes, pages and the Help Center, with no
radio and no access to your hardware. It is safe to click around; nothing it creates is permanent.
For a pure web demo without a backend:

```sh
pnpm --dir apps/web install
pnpm --dir apps/web dev        # http://localhost:5173/?demo=1
```

### Install a release

```sh
curl -fsSL https://github.com/martintondel02/openmesh/releases/latest/download/install.sh | sh
openmesh-bridge --version      # expect v1.1.1
```

Linux x86_64 and macOS Apple Silicon are supported by the installer; Windows uses the
`windows-x86_64` release archive. The installer verifies checksums before writing and never
overwrites your data. Services, ports, upgrades and Docker:
[install guide](docs/INSTALL.md).

### Run from source (5 minutes)

```sh
git clone https://github.com/martintondel02/openmesh.git
cd openmesh

cargo test -p openmesh-core              # protocol tests
cargo run -p openmesh-sim                # 5-node relay/loss/store-forward simulator
cargo run -p openmesh-bridge -- --demo   # API + demo UI at http://127.0.0.1:8787
pnpm --dir apps/web install && pnpm --dir apps/web dev
```

Tiny Codec2 voice in a web dev build needs `./scripts/build-voice-wasm.sh` once; without it the UI
disables those tiers and keeps Opus. Build environment note: the repo is developed on a Fedora host
without a system C compiler, where `./scripts/dev-env.sh` wires in `zig cc`; it is a no-op on a
normal gcc/clang machine. Rust 1.85+, Node 22+ and pnpm are required; Android needs the SDK/NDK
(see [apps/android/README.md](apps/android/README.md)).

### Flash a radio

The current release carries ready-to-flash images for the four reference boards — no build required. The
full walkthrough (bootloader entry per board, browser vs CLI, first boot, recovery and integrity)
is the **[flashing guide](docs/guides/flashing.md)**.

> **Update from v1.1.0:** the earlier nRF52 board images (RAK4631 solar, T1000-E, Solar Node P1)
> reset every time a phone disconnects over BLE or a bridge starts talking to the board. This is
> fixed in the images of this release (8 KiB stack for the firmware's main loop,
> [CHANGELOG](CHANGELOG.md)); flash again to update.

```sh
# browser flasher (Chromium/Edge for WebSerial on the ESP32 board)
cd apps/flasher && python3 -m http.server 8000     # http://localhost:8000

# Linux CLI: resolves the latest release, verifies SHA-256, flashes every board
tools/flash/openmesh-flash --list
tools/flash/openmesh-flash --board t1000e
tools/flash/openmesh-flash --board heltec_tracker --port /dev/ttyACM0
```

Connect the antenna **before** transmitting, use a USB **data** cable, and do not unplug during a
UF2 write. Board details: [hardware reference](docs/hardware/boards.md).

---

## Feature status (v1.1.1)

| Area | Status | Where the detail lives |
| --- | --- | --- |
| **Install & flashing** | ✅ v1.1.1 — installer, four board images (nRF52 images with the BLE-disconnect fix), browser + Linux CLI flashers | [Install](docs/INSTALL.md) · [Flashing](docs/guides/flashing.md) · [FEATURES §1](docs/FEATURES.md#1-install-and-flashing) |
| **Messaging & channels** | ✅ direct + group messages, ACKs/retries, Public Mesh, invites, composite keys; ✅ v1.1.1: long texts and pages between phone and bridge verified on real hardware | [User guide §5](docs/guides/user-guide.md#5-messaging-and-channels) · [help](content/help/messaging.md) · [QA report](docs/research/hw-test-2026-12-16.md) |
| **Media & tiny voice** | ✅ image tiers, Codec2 1.3/3.2 kbps + Opus, airtime preview, cancel/retry | [Media tiers](docs/design/media-tiers.md) · [FEATURES §3](docs/FEATURES.md#3-media-and-tiny-voice) |
| **Position & map** | ✅ sharing, live node map, telemetry, offline basemap fallback | [Map help](content/help/map-and-position.md) · [FEATURES §4](docs/FEATURES.md#4-position-and-map) |
| **Store-and-forward** | ✅ repeaters hold encrypted envelopes (72 h default), bounded queue | [Messaging help](content/help/messaging.md) · [PROTOCOL](docs/architecture/PROTOCOL.md) |
| **Backbone** | ✅ OBB/1 + multiple links; 🟡 OBB/2 opt-in, default `v1`, unreviewed | [Backbone guide](docs/operations/backbone-deployment.md) · [FEATURES §6](docs/FEATURES.md#6-backbone-obb1-and-opt-in-obb2) |
| **OpenWeb pages** | ✅ pages/catalog/deltas/image blocks/repeater cache; ✅ in v1.1.0: web/CLI flow-C, message links, catalog MCP; 🟡 mirroring off by default | [Pages guide](docs/guides/pages.md) · [FEATURES §7](docs/FEATURES.md#7-openweb-pages-catalog-deltas-and-images) |
| **AI & MCP** | ✅ 33 tools over stdio (17 read + 16 write); 🟡 HTTP transport and gateways opt-in, read-only default | [MCP reference](docs/agents/mcp.md) · [FEATURES §8](docs/FEATURES.md#8-ai-agents-and-mcp) |
| **Android** | ✅ standalone debug/unsigned APK; ✅ v1.1.1: keeps to the last-used radio, paced sends, radio fault card; 🟡 in v1.1.0: mesh page pipeline (fetch/cache/catalog, with gaps); 🔒 verified signed release owner-gated | [apps/android/README.md](apps/android/README.md) · [FEATURES §9](docs/FEATURES.md#9-android) |
| **Desktop & PWA** | ✅ web/PWA bundle; Tauri 2 shell source-only (needs WebView deps) | [FEATURES §10](docs/FEATURES.md#10-desktop-and-pwa) |
| **Identity & backup** | ✅ OMBK1 export/restore; 🧪 format/crypto not externally reviewed | [Backup contract](docs/design/identity-backup.md) · [FEATURES §11](docs/FEATURES.md#11-identity-and-backup) |
| **Security & regulatory** | ✅ encryption + legal maxima; 🧪 no audit, no forward secrecy; 🔒 field QA/review | [Security model](docs/architecture/ARCHITECTURE.md#6-security-model) · [FEATURES §12](docs/FEATURES.md#12-security-privacy-and-regulatory-limits) |

**Verified at this tag:** 713 Rust tests · 626 web tests · 335 Android JVM test methods · 82 firmware host cases (7,257 assertions) · 20 help topics · 33 MCP tools · `check_docs`/`check_help`/`check_versions`/`check_openapi` green · CI, Android, Firmware, CodeQL and Release workflows green. No protocol/wire change since v0.5.

**Android (sideload):** install the debug APK from the release with
`adb install openmesh-v1.1.1-android-debug.apk`, then complete onboarding and pair a BLE/USB radio.
The app includes the mesh page pipeline (explicit flow-C fetch,
on-device cache, Public Mesh catalog hints, Rust-core verification). v1.1.1 makes the app prefer
the radio it last used over the strongest nearby signal, space the frames it hands to the radio,
and show a persistent "Radio problem" card while the radio reports a fault. The app still
lacks a bridge REST client, page image fetching, passive page serving and device QA. A signed release APK is
owner-gated on the Android keystore. Details: [apps/android/README.md](apps/android/README.md) ·
[FEATURES §9](docs/FEATURES.md#9-android).

---

## Hardware

| Board | Radio | GPS | Best role |
| --- | --- | --- | --- |
| Seeed SenseCAP T1000-E | LR1110 | ✅ | pocket tracker / client |
| RAK WisBlock solar node (RAK4631) | SX1262 | — | solar repeater |
| Seeed SenseCAP Solar Node P1 | SX1262 | ✅ | solar repeater / gateway |
| Heltec Wireless Tracker | SX1262 | ✅ | tracker / screen node / Wi-Fi gateway |

Pin maps, power budgets and board caveats: [docs/hardware/boards.md](docs/hardware/boards.md).
Step-by-step flashing: [flashing guide](docs/guides/flashing.md). Hardware field validation is the
gate for calling a release "recommended for real use" — see the
[field QA plan](docs/operations/field-qa.md) and [roadmap](docs/ROADMAP.md).

---

## How the pieces fit

```mermaid
flowchart LR
  subgraph Clients
    Web["Web / PWA / Tauri"]
    Android["Android"]
    CLI["CLI"]
  end
  Bridge["openmesh-bridge<br/>WS/REST · store · MCP · gateways"]
  Web --> Bridge
  Android --> Bridge
  CLI --> Bridge
  Bridge --> Radio["LoRa radios<br/>serial / BLE / USB"]
  Radio --> Mesh[("mesh peers · repeaters · room servers")]
  Bridge <--> Backbone["OBB/1 backbone relay"]
  Backbone <--> Other[("other meshes")]
  Bridge --> Adapters["signed webhook adapters<br/>Matrix · SMS · email · satellite"]
  Agents["MCP clients / AI agents"] -->|stdio or opt-in HTTP| Bridge
```

- **`openmesh-core`** — deterministic, IO-free OMP/1 engine: one implementation drives the bridge,
  simulator, tests and (via UniFFI) the phone.
- **`openmesh-bridge`** — local daemon: transports (sim, UDP LAN, TCP, serial), redb storage,
  WebSocket/REST API, attachments, MCP, help/setup APIs, backbone and gateways.
- **Transports are interchangeable.** The same OMP frames flow over LoRa, UDP/LAN, serial/BLE/USB
  and authenticated `OBB/1` TCP, with dedup and TTLs making multi-path safe.
- **Relays are dumb and untrusted.** Repeaters and backbones forward/store ciphertext and routing
  metadata only; they never hold message keys.
- **Clients are the product.** Web/PWA, desktop shell and Android share the protocol, presets, help
  corpus and design language.

---

## Documentation

| Start here | Deep dives |
| --- | --- |
| [What OpenMesh can do](docs/FEATURES.md) · [User guide](docs/guides/user-guide.md) | [Architecture](docs/architecture/ARCHITECTURE.md) · [OMP/1 protocol](docs/architecture/PROTOCOL.md) |
| [Quick start (10 min)](docs/QUICKSTART.md) · [Install](docs/INSTALL.md) | [WebSocket + REST API](docs/architecture/WEBSOCKET-API.md) · [OpenAPI 3.1](docs/api/openapi.json) |
| [Help corpus](content/help/index.json) · [FAQ](docs/guides/faq.md) · [Troubleshooting](docs/guides/troubleshooting.md) · [Glossary](docs/glossary.md) | [Backbone (OBB/1)](docs/architecture/BACKBONE.md) · [deployment](docs/operations/backbone-deployment.md) |
| [Firmware flashing](docs/guides/flashing.md) · [Hardware](docs/hardware/boards.md) · [Indicators](docs/design/indicators.md) | [Pages guide](docs/guides/pages.md) · [mirroring contract](docs/design/pages-mirroring.md) · [media tiers](docs/design/media-tiers.md) · [remote operations](docs/guides/remote-operations.md) |
| [AI agents (MCP)](docs/agents/mcp.md) · [agent prompts](docs/agents/prompts.md) | [ADRs](docs/adr/) · [research](docs/research/) · [roadmap](docs/ROADMAP.md) · [changelog](CHANGELOG.md) |
| [AGENTS.md](AGENTS.md) · [llms.txt](llms.txt) | [Field QA plan](docs/operations/field-qa.md) · [security review packet](docs/operations/security-review-packet.md) · [release runbook](docs/operations/release.md) |

---

## Security and privacy

OpenMesh is **engineering-complete at v1.1.1 and has not been externally audited**. The protocol
provides end-to-end encryption for messages and attachments and signature authentication for group
messages, but v1 has **no cross-session forward secrecy and no traffic-analysis resistance**. Do not
use it as your only lifeline. The full limitations are in [FEATURES §12](docs/FEATURES.md#12-security-privacy-and-regulatory-limits).

- Relays and backbones see **ciphertext and routing metadata**, never message keys. Message bodies,
  tokens, PSKs and identity seeds are never logged.
- **Webhook gateways break end-to-end encryption for the bridged leg** — the adapter/operator sees
  plaintext there. Remote MCP is loopback/tunnel-only, read-only by default, and every write is
  audited.
- Radio defaults are legal maxima, not permission: **verify your local rules** (no blanket "wartime"
  waiver exists), and hardware PA caps remain absolute.
- Threat model: [ARCHITECTURE.md §Security](docs/architecture/ARCHITECTURE.md#6-security-model) ·
  reporting vulnerabilities: [SECURITY.md](SECURITY.md) · review scope:
  [security review packet](docs/operations/security-review-packet.md).

## How this project is built

OpenMesh is **AI-assisted and human-directed**. AI tools help draft protocol code, firmware,
clients, tests and documentation; humans define the contracts, review every change, run the test and
QA gates (including real-device Android testing and firmware host-vector conformance), and own the
releases. AI output is treated as untrusted until reviewed and tested — no part of this project is
claimed to be "fully AI-generated". Process and honest limits:
[AI development workflow](docs/research/ai-development-workflow.md); rules:
[AI-POLICY.md](AI-POLICY.md).

**Contributions are closed for now.** OpenMesh is developed only by the repository owner and their
designated AI assistant; external PRs are auto-closed and issues/discussions are disabled until
contributions open. When they do, [CONTRIBUTING.md](CONTRIBUTING.md) and the strict AI policy apply:
human authors are accountable, AI involvement must be disclosed, and every change must pass the full
gate set.

---

## Repository layout

```text
crates/openmesh-core       OMP/1 engine: wire, crypto, resources, store-forward
crates/openmesh-bridge     Local daemon: transports, redb store, WS/REST, MCP, gateways, backbone
crates/openmesh-cli        Terminal client, diagnostics, agent helpers
crates/openmesh-sim        Deterministic mesh simulator (scenarios, loss/latency models)
crates/openmesh-ffi        UniFFI surface for native mobile clients
crates/openmesh-voice      Codec2 tiny/medium voice (pure Rust)
crates/openmesh-voice-wasm WASM wrapper for browser Codec2 encode/decode
firmware/                  PlatformIO C++17 firmware for four reference boards
apps/web                   React 19 + MapLibre client (PWA + Tauri 2 desktop shell)
apps/flasher               Browser flasher (esp-web-tools + UF2)
apps/android               Native Android app (Compose, BLE/USB companion)
tools/flash                Linux/Fedora flasher CLI
protocol/vectors           Golden vectors shared by Rust and firmware
content/help               Help corpus (web, Android, API, MCP — one source)
content/presets            Shared setup/media presets
docs/                      Architecture, protocol, ADRs, design contracts, research, hardware
```

## Acknowledgements

OpenMesh stands on the shoulders of [Reticulum](https://reticulum.network/) by Mark Qvist,
[Ratspeak](https://ratspeak.org/), [Meshtastic](https://meshtastic.org/),
[MeshCore](https://meshcore.io/), and the LoRa/Semtech community. No code from restricted
licences (including LXST/rsLXST) is used. Third-party notices: [NOTICE](NOTICE).

## Licence

[AGPL-3.0-or-later](LICENSE). If you run a modified OpenMesh node or service over a network, you
must publish your changes — the mesh stays open.
