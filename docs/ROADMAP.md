# OpenMesh roadmap

**Status:** living document · current release **v1.1.1** · last updated **2026-12-17**
**How to read it:** shipped releases are facts; future releases are intent with measurable exit
criteria. Dates are deliberately relative — a solo maintainer working with an AI agent team (DeepSeek
Harness) ships in focused increments, not calendar promises.

![OpenMesh roadmap](assets/roadmap.svg)

**Principles:** airtime is the product constraint · text → media → interop · one protocol proven by
two implementations · ship small honest increments · no fabricated benchmarks. Full detail:
[guiding principles](#1-guiding-principles) · [quality gates](#6-quality-gates) ·
[known risks](#7-risks-and-open-decisions).

---

## 1. Guiding principles

1. **Airtime is the product constraint.** Every feature is judged in seconds of channel time and
   has a UX for "too expensive" (see [capacity analysis](research/lora-capacity-and-media.md)).
2. **Text first, then media, then pages, then interop.** Do not build a browser before the mesh
   carries text reliably in the field.
3. **One protocol, proven by two implementations.** Rust core and C++ firmware replay the same
   golden vectors; wire changes require a spec edit + regenerated vectors + a migration note.
4. **Secure defaults, honest limits.** Read-only MCP unless opted in, legal-maximum radio settings,
   gateway legs clearly marked as no longer end-to-end encrypted.
5. **Ship small, test everything, disclose the AI.** AI-assisted, human-directed: AI drafts code and
   docs; humans set contracts, review every change, run gates and hardware QA, and own releases.
6. **No fabricated numbers.** Every number in docs is either measured (simulator/field, dated) or
   labelled a computed estimate.

---

## 2. Where we are — shipped

| Release | Date (UTC) | Headline | Highlights |
| --- | --- | --- | --- |
| [v0.1.0](https://github.com/martintondel02/openmesh/releases/tag/v0.1.0) | 2026-11-25 | **OMP/1 + platform** | Rust core (wire, crypto, flooding, resources, store-forward), bridge WS/REST, web PWA + demo, 4-board firmware, flashers, simulator, docs, CI |
| [v0.2.0](https://github.com/martintondel02/openmesh/releases/tag/v0.2.0) | 2026-11-25 | **Backbone mode** | OBB/1 authenticated TCP relay, control panel, join mode, installer + ops guide |
| [v0.3.0](https://github.com/martintondel02/openmesh/releases/tag/v0.3.0) | 2026-11-25 | **Beginner + AI-native** | Guided setup, beginner/advanced modes, 17-topic help corpus, stdio MCP server, OpenAPI, activity log |
| [v0.4.0](https://github.com/martintondel02/openmesh/releases/tag/v0.4.0) | 2026-11-25 | **Android GA** | On-device UniFFI engine, BLE/USB, foreground service, media/QR/notifications, public-exposure guidance |
| [v0.5.0](https://github.com/martintondel02/openmesh/releases/tag/v0.5.0) | 2026-11-26 | **Legal maxima** | Per-region legal defaults (EU868/EU433 first), warning-gated duty/power/frequency override across core, firmware, bridge, web, Android |
| [v0.5.1](https://github.com/martintondel02/openmesh/releases/tag/v0.5.1) | 2026-11-26 | **Security patch** | Dependency and map-stack security updates; open alerts 8 → 0 |
| [v0.6.0](https://github.com/martintondel02/openmesh/releases/tag/v0.6.0) | 2026-11-26 | **Media tiers + tiny voice** | Tiny/Medium/High/Original images, Codec2 1.3/3.2 kbps + Opus voice, shared tier table, WASM/Android/desktop codec, measured airtime previews, device QA |
| [v0.7.0](https://github.com/martintondel02/openmesh/releases/tag/v0.7.0) | 2026-11-26 | **Remote operations** | Opt-in MCP over HTTP (read-only default), signed webhook gateways both ways, multiple backbone links |
| [v0.7.1](https://github.com/martintondel02/openmesh/releases/tag/v0.7.1) | 2026-11-26 | **Dependency maintenance** | Tailwind 4, `@types/node` 26, Dependabot policy; zero open dependency PRs |
| [v0.7.2](https://github.com/martintondel02/openmesh/releases/tag/v0.7.2) | 2026-12-13 | **Security hardening + Public Mesh release** | Post-audit hardening fixes, identity seed encrypted at rest, Public Mesh channel + confirmed factory reset, AVIF/WebP images and smaller tiers, media cancel/pacing reliability |
| [v0.8.0](https://github.com/martintondel02/openmesh/releases/tag/v0.8.0) | 2026-12-14 | **OpenWeb Pages MVP + device indicators** | Signed OMPage v1 sites over existing resources, bridge page store + REST/WS API + flow-C pull, CLI `pages` tools, web `om://` reader/browser/cache, MCP pages tools, configurable light/sound/button indicators, four-board firmware CI |
| [v0.9.0](https://github.com/martintondel02/openmesh/releases/tag/v0.9.0) | 2026-12-15 | **Pages at speed** | Block-level deltas + version manifests, image tiers in bundles, public-mesh site catalog with bridge/CLI/web discovery, opt-in repeater page cache, Android renderer parity with Rust-core-verified provenance, `pages serve`, Playwright e2e |
| [v1.0.0](https://github.com/martintondel02/openmesh/releases/tag/v1.0.0) | 2026-12-15 | **v1.0 engineering gates (owner QA/review pending)** | Composite `(sender,msg_id)` keys end to end, opt-in OBB/2 mutual-auth backbone flag, Android + firmware data-safety hardening, identity backup/restore, Playwright e2e in CI, Vite 8, release automation |
| [v1.0.1](https://github.com/martintondel02/openmesh/releases/tag/v1.0.1) | 2026-12-15 | **Flash-artifact patch (incomplete release)** | Intended to publish per-board flash images; the CI packaging step failed before producing them, so v1.0.1 has no firmware assets — use v1.0.2 |
| [v1.0.2](https://github.com/martintondel02/openmesh/releases/tag/v1.0.2) | 2026-12-15 | **Working flash artifacts + flashing guide** | Fixes the packaging step; publishes `openmesh-<board>.uf2`, the merged Heltec image, DFU zips and `.sha256` sidecars; web flasher/CLI follow the latest release; adds the end-to-end flashing guide |
| [v1.1.0](https://github.com/martintondel02/openmesh/releases/tag/v1.1.0) | 2026-12-15 | **OpenWeb completion + docs overhaul** | Opt-in off-by-default OpenWeb mirroring (ADR-0019), Android mesh page pipeline (flow-C fetch, verified cache, catalog hints), web/CLI flow-C, message→`om://` links, catalog MCP tool (33 tools), FEATURES overview + user guide + field-QA plan + security-review packet |
| [v1.1.1](https://github.com/martintondel02/openmesh/releases/tag/v1.1.1) | 2026-12-17 | **Hardware-QA hardening** | Fixes verified on a RAK4631 + T1000-E + Android bench: nRF52 boards no longer reset on BLE disconnect or bridge start (8 KiB loop stack), long texts and pages transfer between phone and bridge in both directions (relay hold, back-to-back relay copies, app TX pacing), first-contact messages delivered, bridge peer-identity and probe-retry fixes, radio self-recovery with paced radio errors, Android last-used-radio preference and "Radio problem" card |

**Today:** v1.1.1 is the current tagged release, shipped from `main`. It is a hardware-QA
hardening release: the fixes from the 2026-12-16/17 bench sessions ([report](research/hw-test-2026-12-16.md))
with no wire change — nRF52 boards no longer reset on a BLE disconnect or a bridge start, long
texts and pages transfer correctly between a phone and a bridge in both directions, a new sender's
first message is delivered, the firmware recovers a radio chip that stops answering, and the Android
app keeps to its own radio and shows radio faults. It builds on top of the v1.1.0 release, which
completed the
OpenWeb arc on top of the **v1.0 engineering-complete** release (composite `(sender, msg_id)` keys
end to end, opt-in OBB/2 behind a default-off flag, Android/firmware ADR-0017 data safety,
passphrase-encrypted identity backup/restore, Vite 8, release automation) and the v0.8–v0.9 Pages
stack: **OpenWeb mirroring** (ADR-0019 accepted 2026-12-15; opt-in, off by default until external
review), the **Android mesh page pipeline** (flow-C fetch, verified on-device cache, catalog hints),
web/CLI-initiated flow-C pulls, message → `om://` links, the catalog MCP tool (33 tools total), and
a user-facing documentation overhaul: [FEATURES](FEATURES.md),
[user guide](guides/user-guide.md), [flashing guide](guides/flashing.md),
[field-QA plan](operations/field-qa.md) and
[security-review packet](operations/security-review-packet.md). The tree carries **713 Rust tests**, **626 web tests**, **335 Android JVM test methods** and **82 firmware host cases (7,257 assertions)**; golden vectors are byte-identical since v0.5 and OMP/1 has no wire change.
**Hardware QA on the bench (2026-12-16/17, not a field report):** RAK4631 solar + Seeed T1000-E +
one Android phone — short and long text both ways, OpenWeb page fetch, BLE disconnect/reconnect
cycles, bridge restarts and a 30-minute soak are verified on the v1.1.1 firmware and APK
([report](research/hw-test-2026-12-16.md) §17–§21). Still open from it: the radio self-recovery has not met a real lock-up, two long
messages started at the same instant can defeat each other's retries, the phone app has no "forget
radio" action, phone↔phone and a long soak with the phone are untested.

**Owner-gated, not claimed complete:** real-radio field QA (range, repeater store-and-forward,
Solar P1/Heltec, power budget — the bench report above covers none of these), signed-APK keystore
secrets, external crypto/security review of OBB/2, the identity-backup format and the mirroring
fetch/sanitizer,
ADR-0017 device/hardware QA, and mirroring activation (off by default). Owner decisions recorded
2026-12-15: ADR-0019 and ADR-0015 accepted, ADR-0016 design accepted with OBB/2 still default-off,
delta metric settled as 100–800 B changed content inside a ≈1 KiB signed envelope.

**Next milestone (planned, not shipped):** [v1.2 — iOS client](#v12--ios-client-swiftui--uniffi--ble)
— SwiftUI + UniFFI + BLE, [ADR 0021](adr/0021-ios-client.md) **Proposed** with a Phase 0
feasibility spike; [Apps & interop](#v13--apps--interop) moves to v1.3. No iOS code exists in the
tree; the web/PWA in Safari (with a reachable bridge) remains the interim path.

---

## 3. North star and non-goals

**North star:** a private, self-hosted mesh you can actually live with — text, images, tiny voice,
location, pages and AI agents — connected by store-and-forward repeaters and an internet backbone,
without a cloud account in the middle.

**In scope**
- Reliable text mesh with store-and-forward, legal region defaults and honest airtime costs.
- Media that fits the channel (Codec2 voice, tiered images) instead of pretending bandwidth exists.
- Human UX and AI-native operations (MCP, gateways, activity audit) as first-class features.
- Interop where it is concrete and licensed-compatible (NomadNet/Reticulum later, not by breaking OMP/1).

**Deliberately not doing**
- Browsing the regular web over LoRa or running arbitrary remote JavaScript by default.
- A cloud service, proprietary clients, or silent telemetry.
- Vendor SDK lock-in for gateways (signed webhooks + adapters instead).
- Restricted licences (LXST/rsLXST are explicitly avoided — see [NOTICE](../NOTICE)).

---

## 4. Next: OpenWeb, clients and apps (v0.8 → v1.3)

The product arc since v0.8 is **mesh-native pages and small web apps**: NomadNet-style publishing,
but better looking, faster after first load, and capable of more than text. The milestones in §4.4
also carry the work after that arc: the native iOS client (v1.2, planned) and apps & interop (v1.3,
planned).

### 4.1 The idea in one paragraph

Don't stream HTML/CSS/JS per page over a 240-byte, duty-cycled channel. Ship a **tiny declarative
page document (OMPage)** that a **local renderer** turns into a beautiful native/React view; ship the
site once as a **signed, content-addressed bundle** that clients and repeaters **cache**; then sync
only **small data deltas and actions**. Presentation ships with the client (design system, fonts,
icons); payload is mesh data. That is how "pretty" and "fast" coexist with LoRa airtime.

### 4.2 Architecture

| Layer | What is added |
| --- | --- |
| `openmesh-core` | `pages` service schema (CBOR) on top of existing resources/ARQ; **no frame/wire change**, vectors untouched |
| Bridge | Bundle store, publish/serve/cache API, version manifests, WS/REST events, site-mirror gateway (backbone → mesh) |
| Web / Android / TUI | OMPage renderer, local site cache, address bar + catalog; shared design tokens; renderer parity tests; iOS SwiftUI renderer planned for v1.2 |
| CLI | `pages validate`, `pack`, `publish`, `browse`, `sites`, `cache` are in v0.8; `serve` remains deferred; an authoring SDK can emit OMPage |
| Repeaters / room servers | Opt-in page cache (LRU + flash quota), store-forward reads, nearest-cache answers (v0.9) |
| Backbone | Fetch/prime bundles over internet, mirror mode, TTL/version tracking (TLS with OBB/2, v1.0) |
| MCP / AI | v0.8 has `openmesh_pages_get`, `openmesh_pages_cache`, confirm-gated `openmesh_pages_publish`; `pages_mirror` is deferred to v0.9 |
| Docs | `docs/design/pages.md` spec + [ADR-0013](adr/0013-openweb-pages.md) (accepted 2026-12-14), help topic "Pages and sites", [operator/author guide](guides/pages.md) |

### 4.3 Targets (measured, not promised)

| Metric | Target |
| --- | --- |
| First page | ≤ 2 KiB index document; first paint ≤ 3.5 KiB and ≤ 15 s channel airtime at `MEDIUM_FAST` (computed estimate; the cached bundle prefetches in the background) |
| Small site bundle | ≤ 8–16 KiB, fetched once and cached |
| Cached navigation | instant (0 airtime) |
| Typical update (status, post, sensor) | 100–800 B of changed content; ≈ 1 KiB signed delta envelope (vs 2.3 KiB full re-send) |
| Renderer parity | web + Android render the same schema (golden page fixtures); iOS (v1.2, planned) is held to the same fixtures |
| Safety | no remote code by default; signed manifests; explicit actions only |

### 4.4 Milestones

#### v0.8 — Pages MVP *(shipped in v0.8.0, 2026-12-14)*

- Contract first: `docs/design/pages.md` + ADR-0013; OMPage JSON/CBOR schema; versioned, signed
  manifests; content-addressed block IDs. **Landed.**
- Web renderer (design-system components), site browser (`om://<site-key>/<page>`), device cache,
  publish/pack/cache in bridge + CLI, explicit flow C, help topic + [operator/author
  guide](guides/pages.md). **Landed.** `pages serve` is not implemented; it stays deferred.
- Exit criteria:
  - [x] publish a 3–5 page site from the CLI (the five-page fixture packs; production
    authoring-key/sign, publish, sites, browse and cache clear were exercised end to end against a
    temporary demo bridge. A packaged-release smoke test remains part of the cut).
  - [ ] read it on web over `MEDIUM_FAST` in <10 s first load. **Superseded at release:** the owner
    approved the honest first-paint budget in [ADR-0013 §9](adr/0013-openweb-pages.md) — first paint
    ≤ 3.5 KiB and ≤ 15 s *channel airtime* (computed estimate, not field-measured). The original
    <10 s wording is retired; a field measurement remains a v1.0 gate.
  - [x] instant cached navigation (0 airtime).
  - [x] signed manifest verified (signature, site key, block hashes, rollback/equivocation).
  - [x] golden page fixtures render in the web reference renderer tests; Android parity is v0.9.
  - [x] no OMP/1 wire change and `protocol/vectors/` byte-identical.

#### v0.9 — Pages at speed *(shipped in v0.9.0, 2026-12-15)*

- Block-level deltas and version manifests; repeater/room-server page cache with quotas and LRU;
  backbone site mirror (URL → sanitized OMPage, clearly labelled; [ADR-0019](adr/0019-openweb-mirroring.md),
  [contract](design/pages-mirroring.md)); Android Compose renderer parity; site catalog/announce
  ([contract](design/pages-catalog.md)); image tiers in bundles; profile-aware "load images"
  affordances.
- Exit criteria:
  - [x] typical update under 1 KiB: the five-page fixture update carries **291 B** of changed page
    bytes in a **1,003 B** signed delta envelope (57 % smaller than a 2,338 B full transfer). The
    "100–800 B" wording measures changed content; the whole signed delta envelope is ≈ 1 KiB. Owner
    confirmed this payload+envelope phrasing on 2026-12-15 ([pages-deltas.md §9.4](design/pages-deltas.md)).
  - [x] a cached page survives the site going offline (bridge + device caches, session-private
    rules preserved).
  - [x] two clients render the same site: web reference renderer and Android both replay the same
    golden fixtures, and Android now verifies manifests/block hashes through the Rust core.
  - [x] cache quotas enforced on a flash-constrained board (opt-in firmware cache, 16–64 KiB
    ceilings, LRU/quota host tests and four board builds).
  - [x] mirroring is opt-in and audited: [ADR-0019](adr/0019-openweb-mirroring.md) accepted
    2026-12-15 (all recommended defaults) and implemented as an off-by-default bridge feature with
    REST/CLI/web/MCP surfaces, signed provenance and activity metadata. The default stays off
    until the external security review; v0.9.0 shipped before this item landed.

#### v1.0 — Field-ready *(engineering shipped in v1.0.x, 2026-12-15; owner QA/review outstanding)*

- Real-radio field validation: range/profile/duty, text + ack, media round-trip, store-forward via
  repeater, backbone + Openflare, power budget — the honest gate before "recommended for real use".
- OBB/2: per-peer Ed25519/X25519 mutual auth over OMP primitives
  ([ADR-0016](adr/0016-obb-2-trust-model.md)) — handshake/session module, `protocol` config flag,
  CLI override and live listener/link wiring landed behind a default-off flag; activation waits on
  external crypto/protocol review.
- Composite storage keys `(src, msg_id)` and schema migration
  ([ADR-0015](adr/0015-composite-storage-keys.md)) — bridge step 1 landed (schema v2, resumable
  migration, sender-qualified API/WS) and engine step 2 (sender-aware pending/attachment lookups
  with a compatibility layer for old FFI callers).
- Data-safety work ([ADR-0017](adr/0017-android-firmware-data-safety.md)) — firmware (sequence
  slots, fail-closed RNG, atomic store) and Android (sender-scoped keys, log redaction, PSK at
  rest, atomic attachments, serialized lifecycle, lossless events) land with host/JVM tests;
  device and hardware QA remain.
- Identity backup/export UX — passphrase-encrypted `OMBK1` export/restore through authenticated,
  confirm-gated bridge routes and a Settings card; restore requires a restart and is not a live
  rotation. Format/crypto await owner and external review.
- Signed Android release APK (keystore secrets), F-Droid/Play readiness, and external security
  review. Release automation landed: `scripts/check_versions.py` fails CI on version drift,
  `scripts/release.py` is a dry-run-first bump tool (never runs git) and
  [`docs/operations/release.md`](operations/release.md) is the owner runbook.
- Engineering status in v1.0.x:
  - [x] composite `(sender, msg_id)` storage keys and migrations (bridge schema v2 + engine/FFI
    step 2, compatibility layer for old FFI callers).
  - [x] OBB/2 handshake/session module, `protocol` config + CLI flag and live listener/link wiring,
    default **off**, refusing to downgrade; activation deliberately waits on external review.
  - [x] Android and firmware data-safety work with host/JVM test coverage (device/hardware QA
    pending).
  - [x] Playwright e2e in CI; identity backup/export UX; release automation, version checker and
    runbook; Vite 8.
  - [ ] real-radio field report with measured numbers and dated limitations — **owner/hardware**
    (first step done: the 2026-12-16/17 [bench report](research/hw-test-2026-12-16.md) with one
    phone and two boards; range, repeater store-and-forward, Solar P1/Heltec and the power budget
    are not covered).
  - [ ] reproducible **signed** release APK — **owner keystore/secrets**.
  - [ ] external crypto/security review findings triaged and fixed — **owner/external review**;
    this also gates flipping OBB/2's default and the ADR-0015/0016/0019 acceptances.

#### v1.1 — OpenWeb completion *(shipped in v1.1.0, 2026-12-15)*

- **OpenWeb completion (agent-doable):** OpenWeb mirroring is accepted
  ([ADR-0019](adr/0019-openweb-mirroring.md), all recommended defaults confirmed 2026-12-15) and is
  implemented as an opt-in, off-by-default bridge feature: HTTPS fetch with SSRF/allowlist limits,
  the deterministic `omp-mirror-html/1` sanitizer, a dedicated mirror key, signed provenance,
  refresh/versioning/takedown, REST + CLI + web labels, and an MCP read tool. Android gets the real
  page pipeline over the mesh (flow-C client, page-resource ingest, verified on-device cache,
  catalog parity) so pages work beyond the bundled fixture. shipped in v1.1.0: mirroring
  (off by default), Android mesh fetch/cache/catalog, web/CLI flow-C, message → `om://` links,
  `openmesh_pages_catalog` (33 tools). Still open: image/asset deltas, Android bridge REST client,
  page images on Android, passive page serving, and external review of mirroring.
- Exit criteria (shipped items checked; open gaps explicit):
  - [x] mirroring is opt-in, off by default, signed-provenance and labelled (implemented behind
    `enabled=false`, with REST/CLI/web/MCP surfaces).
  - [x] Android mesh page pipeline (shipped in v1.1.0): explicit flow-C fetch, verified on-device cache and
    catalog hints; web/CLI flow-C, message → `om://` links, catalog MCP tool (33 tools).
  - [x] no OMP/1 wire change and `protocol/vectors/` byte-identical.
  - [ ] external security review of mirroring — **owner/external**; the default stays off until
    it signs off.
  - [ ] image/asset deltas, Android bridge REST client, page images on Android and passive page
    serving — explicitly still open and not claimed shipped.

#### v1.2 — iOS client (SwiftUI + UniFFI + BLE)

**Planned — not started; owner-gated.** No iOS app, TestFlight build or App Store listing exists in
the tree. Phase 0 is a go/no-go spike and the effort numbers below are planning estimates, not
commitments. Decision record: [ADR 0021](adr/0021-ios-client.md) (**Proposed**).

**Why v1.2, and why ahead of Apps & interop.** The OpenWeb milestone is complete. The next client-shaped
deliverable is a native iPhone app: iOS has no app in the tree today, and the only Apple path is
the web/PWA client in Safari where a bridge is reachable — no Web Bluetooth, no background mesh
and no notification path without a push service OpenMesh does not run. Android is the working
reference: a standalone client with the Rust OMP/1 engine on the phone through UniFFI and a
BLE/USB companion link (301 JVM test methods in 36 test
files, 5,519 lines; 88 app Kotlin files, 20,690 lines; counted 2026-12-15). The firmware has the
same BLE NUS companion compiled into all four boards; a host BLE NUS session is verified on the
T1000-E and BLE advertising/coexistence on the RAK4631, while the other two boards still need
hardware bring-up. The owner has no Mac, so this plan is built around a Mac-less loop: **xtool on
Linux** for the local build → install → BLE-test loop (conditional on the Xcode.xip licence gate
below) and a **GitHub Actions macOS runner** for simulator tests and TestFlight. Apps & interop
keeps its scope and exit criteria unchanged and moves to **v1.3** — it was sketched as v1.2 in the
dependency diagram before this plan, does not depend on iOS, and its WASM sandbox needs the planned
ADR 0020 first. The SVG roadmap band is redrawn to v1.2 iOS → v1.3 Apps & interop → later
interop/OMP/2.

**Goal and target experience.** A standalone iPhone client: the OMP/1 engine runs on the phone
through `openmesh-ffi`; the LoRa radio is a BLE companion. No bridge, server or account is
required. The first release aims at the core live-mesh experience Android already has plus the
v1.1 page pipeline and iOS-native behaviour:

- **Onboarding:** role → country/name → secure setup, reusing `content/presets/setup.json` and the
  same beginner/advanced split as web and Android.
- **Live mesh:** direct messages and channels (including Public Mesh), delivery/read ticks,
  retries, known nodes with role/hops/signal/battery, and a radio screen with
  firmware/region/profile and counters.
- **iOS-native:** local notifications (sender/channel and preview, never media), a Keychain-backed
  identity, background BLE wake-ups where iOS allows them, and a TestFlight/device install path —
  not a public App Store listing before the owner/legal decision.
- **Pages:** explicit flow-C fetch, on-device verified cache, Public Mesh catalog hints marked
  **UNVERIFIED HINT**, and mirror provenance from the signed manifest.
- **Media and voice:** the shared tiers and Codec2 voice through the FFI, with the same
  actual-bytes/airtime/duty confirmation before sending.
- **Map:** nodes and positions on a map (MapLibre Native iOS, or a leaner first cut if the
  integration slips); a list fallback always shows the same data.
- **First release target:** an internal TestFlight build (paid program, only once the owner/legal
  decision permits Apple-channel distribution) and/or a free-Apple-ID device build for the owner
  (the latter via xtool if the licence review permits it); a public App Store release is a
  separate owner decision.

**Scope and explicit non-goals for the first iOS release (v1.2.0).**

- **In scope:** identity/onboarding, Keychain storage, BLE companion transport, direct messages,
  channels, known nodes, local store, local notifications, media/voice, map, QR/invites, OMBK1
  backup/restore if the FFI extraction lands (see dependencies), OMPage reader/cache/catalog/
  mirror provenance, bundled help, settings, accessibility basics, and background BLE + state
  restoration. Bridge-over-LAN is optional and not required for v1 (owner decision).
- **Not in scope for v1:** a public App Store release before the licence/legal decision; USB serial
  / MFi (`ExternalAccessory`) — iOS has no practical general USB-CDC path and BLE is the radio
  link; Android, bridge or firmware feature work; OMP/2 or any wire change; watchOS; an
  iPad-optimised layout; cloud push/APNs, accounts, multi-device identity sync or cloud backup;
  passive page serving, a bridge REST client and the other known Android page gaps; page image
  fetch/render; WASM apps/forms/feeds (v1.3, ADR 0020); and a Linux-side iOS Simulator (it needs
  macOS — CI provides it).

**Architecture.**

| Layer | iOS choice | Status / note |
| --- | --- | --- |
| App | SwiftUI, iPhone-first, shared design language; accessibility basics (Dynamic Type, VoiceOver labels, contrast, 44 pt targets, reduce motion, no colour-only delivery states) | New code; web/Android are the UX reference. No webview, no remote code. |
| Engine | `openmesh-ffi` UniFFI 0.28 Swift bindings; one `OpenMeshNode` owned by a Swift actor; tick loop while active (Android ticks every 250 ms); events polled; outbound frames → BLE | FFI surface exists in the crate; Swift binding generation is a Phase 0 spike. `SecRandomCopyBytes` supplies the 32-byte seed (no seed-generation export today). |
| Rust link | `cargo build -p openmesh-ffi --target aarch64-apple-ios` + an Apple-Silicon simulator slice; `staticlib` or an XCFramework `.binaryTarget` | **Spike.** The crate builds `lib`+`cdylib` today; its dependency tree is the shared core plus pure-Rust `codec2`/`ravif` (ASM off, no `cc`/`ring`/OpenSSL), so no C/NDK-style toolchain is expected — but the link must be proven. |
| BLE transport | CoreBluetooth central on the NUS service (`6E400001-…`), RX write (`6E400002-…`), TX notify (`6E400003-…`); scan filtered on the service UUID; notifications enabled on TX **before** `Hello`; chunking by `maximumWriteValueLength`; SLIP + CRC-16/CCITT-FALSE + CBOR; link phases, 15 s `Ping`+`Stats` keep-alive, STALE after 30 s silence and manual Retry as on Android | Android reference: `BleTransport.kt`, `FramedCompanionClient.kt`, `LinkProgress.kt`. The link is not mutually authenticated in v1 (physical access is the trust boundary, [COMPANION-API](architecture/COMPANION-API.md) §6) and the app must say so. Only the T1000-E and RAK4631 advertise an `OpenMesh …` name today; do not depend on that prefix. |
| Identity | 32-byte seed from `SecRandomCopyBytes`; seed and the opaque engine-state export (contains channel keys) in Keychain/encrypted at rest; `kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly` (readable by background work after first unlock, not migrated to another device); OMBK1 export/restore | Mirrors Android's Keystore-wrapped seed + DataStore state. OMBK1 lives in `crates/openmesh-bridge/src/identity_backup.rs` and is scoped to the bridge identity today — FFI exposure is a dependency; format unchanged. |
| Local store | SwiftData (iOS 17+) or SQLite/GRDB if the minimum iOS version is lower: messages/threads, contacts, channels, nodes, read/queued state, drafts, page-cache metadata; engine state separate | Minimum iOS version is an owner gate; store choice fixed in Phase 0. |
| Notifications | `UNUserNotificationCenter` local notifications only: sender/channel + preview, never media; tap opens the thread; mark-read on open | No APNs, no cloud push, no account. Background delivery is best-effort; store-and-forward is the delivery safety net. |
| Pages | SwiftUI renderer for OMPage v1 (no HTML/CSS/JS, explicit image load, external links blocked, callouts); golden fixtures replay in Swift tests; on-device cache 64 MiB global / 1 MiB per site / 1,024 sites, LRU, private/session-only never persisted; explicit flow-C fetch with Rust-core verification; catalog hints as **UNVERIFIED HINT**; mirror provenance with the mandatory mirrored-copy label | Same schema/parity policy as web/Android ([pages.md](design/pages.md)); Android pipeline is the reference. The FFI verifies manifests/blocks but `FfiManifestInfo` drops the signed `mirror` map, and the block tree/catalog merge are app-side — additive FFI fields or a Swift port validated against the same fixtures (see dependencies). Page image fetch stays deferred. |
| Media/voice | Images: platform downscale → AVIF via FFI `encode_avif`, honest labelled fallback; voice: 8 kHz mono PCM → FFI `openmesh_voice_encode/decode` for Codec2 tiny/medium, platform codec for high (Opus/AAC support to verify); tiers and airtime/duty preview from shared `content/presets/media.json` + engine counters | FFI exports verified; high-tier iOS codec and camera/picker permissions are Phase 2 items. Large files stay impractical and the UI says so. |
| Map | MapLibre Native iOS via SwiftPM if it integrates cleanly (BSD-2-Clause, iOS 15.5+ at research time); otherwise a leaner first cut without offline packs; attribution/licence/NOTICE | Offline tiles/basemap policy is part of the Phase 2 decision; no navigation, traffic or address search. |
| Bridge-over-LAN | Optional and off by default; if the owner wants it: opt-in WS/REST client to a reachable bridge, `NSLocalNetworkUsageDescription` + ATS exception | Not required for v1. The bridge API is loopback-only by default and binding it to a LAN address is documented as unsafe; this adds privacy/App Review surface and is scoped separately. |
| Help/settings | Bundle the 20-topic help corpus offline (single source `content/help/`, read-only in the app); settings for beginner/advanced, region/profile, radio config via `ConfigSet`, notifications, airtime, identity backup, About/licences | The help corpus still says "no iOS app"; it is updated when iOS actually ships (not in this plan), keeping `content/help/index.json` exact. |

**Engine and transport notes.**

- **No callbacks across FFI.** The engine actor polls events and returns outbound frames with each
  call, exactly like Android's `UniFfiEngineBridge`; it serialises engine access and turns outbound
  frames into BLE writes. `tick(nowMs)` runs on an in-app timer while active and on wake-ups, not
  as a background daemon. State export/import plus Android's sequence-floor handling are reused so
  a stale state restore can never reuse a frame sequence. Blocking FFI calls run off the main actor.
- **BLE framing is the companion API, not a new protocol.** `Hello`/`HelloAck` (`proto`,
  `max_frame`, firmware/region/profile), `Tx`/`Rx` (whole OMP frames), `ConfigGet`/`ConfigSet`,
  `Stats`, `Ping`/`Pong`, `Event`; SLIP delimiters `0xC0` with `0xDB` escapes, the `OM` chunk with
  CRC-16/CCITT-FALSE, CBOR payload, max 1024-byte companion payload. Android requests ATT MTU 247
  and lets the Nordic library split writes; iOS cannot request a numeric MTU and must read
  `maximumWriteValueLength(for:)` after connect and chunk/reassemble accordingly. **Preferred:**
  export `openmesh_core::companion`'s codec through UniFFI so iOS does not re-implement SLIP/CBOR;
  a Swift port of Android's `SlipFraming`/`CborCodec` is the fallback only if the export slips.
- **SwiftPM layout.** `apps/ios/` holds one SwiftPM package with thin layers: `OpenMeshFFI`
  (prebuilt Rust artifact + generated Swift bindings — build output, never hand-edited),
  `OpenMeshKit` (engine actor, BLE, store, pages, media helpers), `OpenMeshApp` (thin SwiftUI app
  target) and test targets. `xtool.yml` carries `bundleID`, `infoPath`, `entitlementsPath`,
  `iconPath` and resources; xtool build products and generated bindings are gitignored. The same
  sources must build under xtool on Linux and under Xcode/`xcodebuild` on the macOS runner. xtool
  v1.24 has no iOS Simulator and cannot upload to TestFlight, so simulator tests and the
  archive/upload step use Xcode/`xcodebuild` on the macOS runner; whether CI also uses xtool or a
  thin Xcode project to build the app from the same sources is a Phase 0 decision.

**Toolchain and Mac-less workflow.** The xtool branch depends on the Xcode.xip licence gate
described after the table; the macOS-CI/TestFlight fallback is part of the plan, not an afterthought.

| Loop | What runs there | Status / limits |
| --- | --- | --- |
| Local dev (Linux) | Rust host tests; an iOS FFI build script (mirroring `apps/android/scripts/build-ffi.sh`) builds the `aarch64-apple-ios` slice and Swift bindings; xtool builds the app, signs/installs/launches on a USB iPhone; manual BLE QA — **conditional on the Xcode.xip licence answer below** | **xtool** (MIT; Linux/WSL/macOS): v1.24.0 stable (2026-10-26) and v2.0.0-beta.2 (2026-11-25) at research time. v2 adds hot reload, Xcode-project builds and macOS apps; v2 is beta and simulator/hot-reload is macOS-only, so v1.24 is the baseline. Linux needs Swift 6.4, usbmuxd, and an `Xcode.xip` from Apple's developer downloads (Apple ID + licence acceptance; xtool's current docs name Xcode 27.1). |
| xtool surface | `xtool setup`/`auth`/`sdk` (login, Xcode.xip → Darwin Swift SDK), `xtool new`, `xtool dev build`/`run` (there is no top-level `xtool build`), `xtool devices`/`install`/`uninstall`/`launch`, `xtool ds` list commands (cert/App ID/profile creation is automatic); `xtool.yml` (`version` = 1, `bundleID`/`orgID`, `product`, `infoPath`, `entitlementsPath`, `iconPath`, `resources`, `extensions[]`; v2 beta adds project/scheme); login by API key (paid program, App Store Connect Team Key with App Manager role) or password (any Apple ID; uses private Apple APIs and a third-party Anisette service; xtool advises a throwaway ID) | No TestFlight/App Store upload from xtool. Device installs get an `XTL-<identity>.` bundle-ID prefix today, including paid accounts (xtool's docs say lifting it for paid members is future work). Linux has no asset catalogs, App Intents or storyboards; entitlements/capabilities must be mapped or configured on the Developer Services side. |
| CI (GitHub Actions) | macOS job: build Rust device + simulator slices, run simulator tests (engine bridge, store, companion state machine with a fake transport, golden page fixtures), archive/sign/upload TestFlight with an App Store Connect API key (JWT) using `xcrun altool --upload-app` or Transporter | **No local simulator on Linux.** Standard GitHub-hosted runners are free and unlimited on public repositories; at research time public macOS labels include `macos-15`, `macos-26`, `xcode-27` (defaults to Xcode 27.1) and `macos-latest` — pin an explicit label and Xcode; larger runners are billed. `altool`/Transporter are macOS-only; there is no verified pure-Linux TestFlight upload path. `release.yml` already uses `macos-latest` for the macOS bridge binary; there is no iOS job today. The upload path is confirmed in Phase 0, not assumed. |
| Signing | Free Apple ID personal team first for the owner-only device loop (Apple documents up to 10 App IDs, 3 devices and 3 apps per device; App IDs, devices and profiles expire after 7 days; no TestFlight); paid Apple Developer Program (USD 99 per membership year at research time; required for TestFlight) for TestFlight/App Store; secrets only in GitHub Actions secrets | **Owner gates:** paid-program timing, team ID, bundle ID, app record, testers. TestFlight-first; TestFlight itself requires paid membership and is an Apple distribution channel, so any distribution beyond the owner's own device — TestFlight or App Store — waits for the AGPL/App Store legal decision (ADR 0021). No source settles AGPL + TestFlight; do not treat it as approved. |
| Debugging | Cloud-Mac rental only for bring-up (Simulator, Instruments, signing edge cases) | Paid, budget-dependent, not the standard loop; no Mac purchase assumed. |

> **Xcode.xip licence gate (owner/legal, Phase 0).** Apple's *Xcode and Apple SDKs Agreement*
> (retrieved 2026-12-15) says use of the Apple Software is "authorized only for execution on an
> Apple-branded product running macOS", that "any other download or use of Apple Software is not
> authorized and is in breach of this agreement", and that the grants do not permit installing,
> using or running the Apple Software/SDKs on a non-Apple-branded computer; the Apple Developer
> Program License Agreement has a similar restriction. xtool's Linux setup asks the user to supply
> an `Xcode.xip` downloaded from Apple's developer site, then extracts it to install a Darwin Swift
> SDK on Linux, so the owner/legal review must decide whether that use is permitted. xtool's docs
> do not resolve it (they require the user to accept Apple's licence), and its author declines to
> give a legal conclusion (issue #457, Swift Forums); do not treat the
> Linux loop as settled. **Fallback if it is not permitted:** build and test on the GitHub Actions
> macOS runner (Apple-hosted hardware), distribute device builds through TestFlight internal
> testing or a borrowed/rented Mac, and use a cloud Mac for interactive debugging. In that branch
> the paid Apple Developer Program and the legal decision become prerequisites for Phase 0's
> device/BLE spike rather than Phase 3's, and free-Apple-ID device installs without a Mac are not
> available.

**Verified vs documented vs spike (as of 2026-12-15).**

- **Verified in the tree:** UniFFI 0.28 surface in `crates/openmesh-ffi` (`OpenMeshNode`, voice,
  AVIF, page verifiers; 42 Rust tests in the crate); pure-Rust `codec2`/`ravif` in the FFI dependency
  tree; Android reference — NUS UUIDs, service-UUID scan, notifications-before-`Hello`, MTU 247 +
  library write splitting, SLIP/CBOR, 250 ms tick, Room/DataStore/Keystore, page pipeline, 301 JVM
  test methods; firmware `OM_ENABLE_BLE=1` on all four board envs with NUS on nRF52 (Bluefruit) and
  ESP32-S3 (NimBLE), host NUS session verified 2026-11-27 on T1000-E, BLE advertising/coexistence
  on RAK4631, other two boards not brought up; no iOS code or CI; `release.yml` macOS runner;
  docs/version-checker constraints; ADR 0020 reserved for the WASM sandbox.
- **Documented by upstream, not exercised here:** xtool features/limits/versions and its
  Xcode.xip workflow (`xtool dev build`, `xtool ds` list-only, paid accounts still get the
  `XTL-…` prefix); the Xcode/SDK licence clauses above; Apple's free/paid provisioning; TestFlight
  (paid membership required; up to 100 internal App Store Connect testers and 10,000 external
  testers; up to 100 builds; 90-day build life; the first build added to an external group goes to
  Beta App Review); Core Bluetooth background execution (~10 s wake windows, throttled background
  scanning, termination under memory pressure, state restoration; for SwiftUI/scene-based apps
  persist the restore identifier yourself and pass it to `CBCentralManager` on every launch);
  App Review guideline 2.5.4 (background services must be used for their intended purpose; it
  does not name BLE specifically, so the review note explains the user-visible session); privacy
  manifest for required-reason APIs/listed SDKs; export-compliance questions (whether OMP's custom
  crypto is exempt is an owner/legal determination); Keychain
  `AfterFirstUnlockThisDeviceOnly`; ATS on iOS 17+ (IP addresses need `NSExceptionDomains`
  entries); AGPL/App Store tension (FSF's 2010–2011 analysis says App Store terms conflict with
  GPL/AGPL; no source specifically addresses AGPL + TestFlight — an open legal question, not
  settled here); GitHub-hosted runner billing; Safari has no native Web Bluetooth (caniuse/MDN,
  2026-12-15); UniFFI 0.28.3 (2024-11-08) generates Swift and has `uniffi-bindgen-swift` (0.28.2+)
  with XCFramework-compatible modulemaps, but it predates the 0.29+ Sendable work and has known
  Swift 6 strict-concurrency failures (issues #2279, #2458, #2818); current UniFFI is 0.33.0
  (2026-11-25). Re-verify versions, prices and rules at Phase 0 and before enrollment.
- **Spikes:** Rust `aarch64-apple-ios` cross-compile/link + Swift bindings (staticlib vs
  XCFramework); xtool `dev build` → free-ID install → launch on a physical iPhone **and** the
  Xcode.xip licence answer; CoreBluetooth NUS connect + frame round-trip to a board; background
  BLE wake/state restoration on a physical iPhone; macOS CI simulator tests + TestFlight upload;
  Swift 6 strict concurrency with generated UniFFI bindings; OMBK1 FFI exposure; the
  mirror-metadata FFI field; page block-tree/catalog parsing; minimum-iOS/MapLibre/store fit;
  Xcode.xip licensing; the AGPL/App Store path.

**Planning envelope.** Phase 0: 2–5 focused agent-days; Phases 1–3: 2–4, 3–6 and 1–3 focused
agent-weeks; total roughly 6–14 focused agent-weeks plus 5–9 owner-days, excluding legal-review
and Apple-review elapsed time. Every number is a planning estimate with the assumptions listed
per phase; Phase 0 re-bases them, and a no-go on the selected path stops the milestone.

**Phase 0 — Feasibility spike.** *(Estimate: 2–5 focused agent-days + 1–2 owner-days, high
uncertainty. Assumptions: the owner has a test iPhone, a USB cable and a BLE board; an Apple ID can
log in; the owner/legal answer on Xcode.xip/xtool is available early; no paid-program dependency yet
on the xtool branch. If the xtool/Xcode.xip use is not permitted, add 1–2 days to re-plan and use
the macOS-CI/TestFlight/cloud-Mac fallback, which also makes the paid program and legal decision
Phase 0 prerequisites.)*

- [ ] **A — Rust link:** build `openmesh-ffi` for `aarch64-apple-ios` (add `staticlib` or a
  build-script XCFramework), generate Swift bindings with `uniffi-bindgen`/`uniffi-bindgen-swift`,
  link a minimal SwiftUI app, construct `OpenMeshNode` from a seed and show the real node id on a
  device/simulator. The Rust cross-compile can be proven on Linux; compiling/linking the SwiftUI
  app needs the Apple SDK, so run that step on Linux via xtool only if the licence review permits
  it, otherwise on the macOS runner. Record toolchain versions, link method, artifact sizes and
  any non-Rust build dependency.
- [ ] **B — xtool loop (conditional on the licence answer):** install xtool + Swift 6.4 + usbmuxd
  + the Xcode-derived Swift SDK; build a minimal app with `xtool.yml`, `Info.plist` and
  entitlements; sign/install/launch on a USB iPhone with a free Apple ID; document the exact
  commands, bundle-ID prefix, provisioning expiry and failure modes. If the owner/legal answer is
  no, record the fallback (macOS CI + TestFlight internal build or a borrowed/rented Mac) and the
  changed prerequisites instead.
- [ ] **C — BLE from iPhone:** connect to a real radio over NUS (T1000-E first), enable
  notifications, exchange `Hello`/`HelloAck` and one complete OMP frame (`Tx`/`Rx`) through the
  SLIP/CRC/CBOR path, test reconnect and the negotiated chunk size; record what is measured. If the
  RAK4631 BLE NUS path has not been exercised, include it here or mark it as an open hardware gate.
- [ ] **D — macOS CI:** run the same commit through a GitHub Actions macOS job: build the Rust
  slices, run a minimal simulator test, and prove the simulator/archive path. TestFlight upload
  needs the paid program — plan it, do not fake it.
- [ ] Record results and go/no-go in a dated research note (`docs/research/ios-feasibility.md`,
  new) and answer the open owner decisions in ADR 0021 (minimum iOS, bundle ID/name, bridge mode,
  paid-program timing, distribution path).
- **Exit criteria:**
  - [ ] a physical iPhone shows the Rust engine's real node id and completes a companion
    `Hello`/`HelloAck` + one OMP frame round-trip with a radio over BLE;
  - [ ] the build → signed install → launch loop is reproducible from a clean checkout with
    documented prerequisites — on Linux via xtool if the licence review permits it, otherwise via
    the recorded macOS-CI/TestFlight/cloud-Mac fallback;
  - [ ] the link path (staticlib vs XCFramework) and the SwiftPM/Xcode build path are recorded and
    the macOS CI job is green;
  - [ ] go/no-go is recorded; if the link path or xtool is blocked, the fallback (macOS CI +
    cloud-Mac/TestFlight, or keeping web/PWA as the iOS answer) is written down and the estimates
    are re-based. An Xcode.xip licence "no" selects the fallback branch; a legal "no" on
    Apple-channel distribution selects own-device/outside-store builds or web/PWA; only a no-go on
    those options too means v1.2.0 is not started.

**Phase 1 — MVP: identity, BLE, messaging, store, notifications.** *(Estimate: 2–4 focused
agent-weeks + 1–2 owner QA days, high uncertainty. Assumptions: Phase 0 green; Android is the
reference; the companion-codec FFI export lands early or the Swift framing port is used; no App
Store work yet; excludes owner gate waits.)*

- [ ] App shell, navigation, design tokens, accessibility basics; SwiftPM/xtool/CI wiring;
  minimum iOS and store choice fixed.
- [ ] Engine actor: binding lifecycle, 250 ms tick loop while active, event pump, outbound-frame
  pump, config/state, error mapping, no secrets in logs; sequence-floor persistence.
- [ ] Identity and onboarding: CSPRNG seed, Keychain storage (`AfterFirstUnlockThisDeviceOnly`),
  the three-step onboarding from the shared setup preset, node-id display, backup warning.
- [ ] BLE companion transport: scan/connect/NUS/notifications/MTU-aware chunking/SLIP+CRC+CBOR,
  `Hello`/`HelloAck`, `Tx`/`Rx`, `ConfigGet`/`ConfigSet`, `Stats`, `Ping`/`Pong`, `Event`, link
  states/health/error cards and manual Retry; radio screen.
- [ ] Direct messages and channels: threads, Public Mesh, send/retry/cancel, delivery/read ticks,
  incoming decrypt/persist, contacts and invites (QR scan/generate), known-node list/telemetry;
  control chatter (`OM/page/1 …`) stays out of the chat UI.
- [ ] Local store: message/thread/contact/channel/node/prefs models and migrations; encrypted
  engine state; relaunch recovery; sequence-floor handling as on Android.
- [ ] Local notifications: permission flow, notification on new message while active or woken,
  tap opens the thread, mark-read on open; never media; no cloud.
- **Exit criteria:**
  - [ ] on a physical iPhone + radio, a direct message and a channel message are sent and received
    with visible delivery/read state; queued messages retry after the link returns;
  - [ ] history survives relaunch and airplane mode; the link can be restored with Retry after a
    radio reboot and an app relaunch (automatic reconnect is not assumed — Android exposes manual
    Retry today);
  - [ ] a notification opens the right thread and never contains media; no cloud/APNs dependency;
  - [ ] Swift tests (engine bridge, store, framing state machine with golden/recorded companion
    vectors) are green in the macOS CI job; `cargo test -p openmesh-ffi` and the Rust workspace stay
    green;
  - [ ] no OMP/1 wire change; `protocol/vectors/` byte-identical; no secrets in logs; a short
    manual QA checklist is executed and dated.

**Phase 2 — Pages, media, map, backup/help, background.** *(Estimate: 3–6 focused agent-weeks +
2–3 owner QA days, high uncertainty. Assumptions: Phase 1 green; the additive FFI changes land;
MapLibre or the fallback is chosen early; iOS 17+ if SwiftData; page images and bridge-LAN mode
excluded unless the owner opts in.)*

- [ ] OMPage renderer (SwiftUI) for the v1 block set with safe link handling, callouts and
  explicit image load; unknown blocks skipped with a placeholder and unsupported versions refused;
  golden fixture replay (`text-site`, `image-site`, `mirror-site`, `mirror-html`, `catalog`,
  `delta-site`) in Swift tests; parity review with web/Android.
- [ ] Page pipeline: `om://` address bar, cache quotas/LRU/private-session rules, explicit flow-C
  fetch with timeout/pacing and FFI verification, typed failure states, catalog hints with
  **UNVERIFIED HINT** + explicit Open, mirror provenance from the signed manifest (FFI field),
  clear cache/catalog.
- [ ] Media/voice: image picker/camera → tier → AVIF via FFI + honest fallback; voice record →
  Codec2 tiny/medium via FFI, high tier platform codec (verify), playback; actual-bytes/airtime/
  duty preview; permissions; progress/cancel/retry.
- [ ] Map: MapLibre Native iOS or the leaner first cut; node markers/positions, attribution/
  licence/NOTICE, offline strategy; list fallback.
- [ ] QR/invites, OMBK1 export/restore via FFI (restore recreates the engine; if the extraction is
  not ready, the first release ships without it and says so), bundled help + search, settings,
  About/licences, accessibility pass (VoiceOver, Dynamic Type, contrast, targets, reduce motion).
- [ ] Background BLE + state restoration: `UIBackgroundModes` `bluetooth-central`, Core Bluetooth
  state preservation/restoration (`CBCentralManagerOptionRestoreIdentifierKey`,
  `willRestoreState`; for SwiftUI/scene-based apps persist the restore identifier and pass it to
  `CBCentralManager` on every launch), reconnect on wake, local notification for
  background-received messages; keep wake work within Apple's ~10 s guidance; measure
  lock/background/terminated behaviour on a physical device; no always-on claim.
- [ ] Optional bridge-over-LAN (only if the owner opts in): opt-in WS/REST client,
  `NSLocalNetworkUsageDescription`, scoped ATS exception (iOS 17+ needs IP/CIDR
  `NSExceptionDomains` entries; `NSAllowsLocalNetworking`; never `NSAllowsArbitraryLoads`; exact
  LAN-IP configuration is device-tested), default off; otherwise documented as deferred.
- **Exit criteria:**
  - [ ] a real page is fetched over the radio, verified through the Rust core and rendered; a
    cached page opens offline with zero radio use; a mirrored page shows its provenance label; a
    catalog hint is clearly unverified;
  - [ ] at least one image and one voice note round-trip with a real radio, with honest
    format/size/airtime labels;
  - [ ] nodes/positions render with attribution; backup export/restore round-trips (or the
    deferral is recorded); help is available offline;
  - [ ] background BLE delivery is measured and dated on a physical iPhone, with its limitations
    written down; no promise of continuous background execution;
  - [ ] Swift tests + golden page fixtures are green in macOS CI; Rust workspace/FFI tests are
    green; no wire/vector change;
  - [ ] the accessibility checklist is executed (VoiceOver/Dynamic Type) and recorded.

**Phase 3 — Device QA, TestFlight, compliance, App Store decision.** *(Estimate: 1–3 focused
agent-weeks + 1–2 owner QA days + Apple processing/review and legal-review elapsed time, high
uncertainty. Assumptions: the paid Apple Developer Program is active before TestFlight; the legal
decision permits TestFlight; no major App Review rejection; field-QA hardware is available.)*

- [ ] Device/field QA matrix: minimum iOS + current iOS, foreground/locked/background/terminated,
  BLE range/throughput, radio reboot, firmware/region/profile matrix, media/page/voice round-trips,
  battery/airtime observations; a dated report with measured numbers and limitations (owner +
  boards).
- [ ] TestFlight: App Store Connect app record, bundle ID, team and API-key secrets; CI
  archive/export/upload; internal testers first, external testers only after the first-build
  TestFlight review; triage feedback; 90-day build expiry documented.
- [ ] Privacy and compliance: `PrivacyInfo.xcprivacy` (data types, required-reason APIs and any
  listed third-party SDKs); App Store Connect privacy answers; export-compliance answers
  (whether OMP's custom crypto is exempt is an owner/legal determination); usage strings
  `NSBluetoothAlwaysUsageDescription` (+ camera/mic; local network/ATS only if LAN mode); App
  Review notes explaining the user-visible BLE session, why `bluetooth-central` background work is
  needed (guideline 2.5.4), user-controlled start/stop and the no-account/no-cloud design; the
  AGPL source offer; screenshots from the real app; icon/name.
- [ ] Distribution decision and release: the owner/legal decision on AGPL-3.0-or-later vs
  TestFlight/App Store terms is recorded in ADR 0021/ADR 0008. If TestFlight distribution is
  permitted, continue with internal then external testers, and submit to the App Store only if
  the public-listing part is also positive; if Apple-channel distribution is not permitted, use
  outside-store/own-device builds or web-PWA. Update FEATURES, README, user-guide, the help
  corpus (including "no iOS app" copy), the release runbook and the version surfaces **when the
  app actually ships**; record the tag and notes.
- **Exit criteria:**
  - [ ] a dated device/field QA report with measured numbers and limitations;
  - [ ] an internal-TestFlight build installs and completes the core flow on a tester's iPhone
    (only after the owner/legal decision permits TestFlight); external testing additionally after
    the first-build TestFlight review;
  - [ ] privacy manifest, export compliance and background-mode justification are reviewed and
    filed;
  - [ ] the App Store decision is recorded; release docs flip from "planned" to shipped with
    honest limits; no public App Store listing before the decision;
  - [ ] no OMP/1 wire change; all CI/docs/version checks are green at the cut.

**Risks and mitigations.**

| Risk | Impact | Mitigation |
| --- | --- | --- |
| **Background BLE limits** | iOS suspends apps and may terminate them under memory pressure; Apple's guidance is ~10 s per wake, background scanning is throttled, and there is no Android-style foreground service — "always-on" mesh/bridging is not available | Design for wake windows: `bluetooth-central`, Core Bluetooth state preservation/restoration (persist the restore identifier for SwiftUI/scene-based launches), local notifications, store-and-forward; measure real lock/background/terminated behaviour in Phase 2/3; state the limit in the UI/help; App Review note under 2.5.4; no always-on claim. |
| **Rust linking on Linux** | The engine may not cross-compile/link as assumed | Phase 0 spike; the pure-Rust dependency tree is promising (no `cc`/`ring` in the FFI tree); fallback builds on macOS CI; keep FFI additions additive. |
| **xtool and project-format maturity** | A Linux-only loop depends on a young tool; v2 is beta; Xcode-project support is new | Pin v1.24 (v2 not required); SwiftPM-first layout; keep the app target thin; if xtool breaks, fall back to macOS CI + cloud-Mac/TestFlight; track upstream issues. |
| **Xcode.xip licensing** | Apple's *Xcode and Apple SDKs Agreement* authorizes execution only on an Apple-branded product running macOS; xtool's Linux Xcode.xip/SDK use may therefore not be permitted | Owner/legal review is a Phase 0 gate; never vendor Xcode; fallback is macOS CI + TestFlight internal builds or a borrowed/rented Mac, with the paid program and legal decision moved into Phase 0; record the decision in ADR 0021. |
| **App Store vs AGPL-3.0-or-later** | A public App Store release could conflict with the licence; FSF's 2010–2011 analysis says App Store terms conflict with GPL/AGPL, no source specifically settles AGPL + TestFlight, and this is an owner/legal decision | TestFlight-first; no distribution beyond the owner's device before a written decision; options: TestFlight-only/outside-store, dual-licence (needs a CLA/commercial decision; ADR 0008 has none today), or web/PWA on iOS; record in ADR 0021/0008. |
| **Swift 6 / UniFFI Sendable** | UniFFI 0.28.3 (2024-11-08) predates the 0.29+ Sendable work and has known Swift 6 strict-concurrency failures (issues #2279, #2458, #2818); generated bindings may not compile clean in Swift 6/Xcode 26+ defaults; crashes/races if the engine is shared | Keep the engine in one actor; no callbacks across FFI; Phase 0 spike decides between staying on 0.28.3 with Swift 5 language mode/reviewed wrappers and upgrading to a current UniFFI (0.33.0 at research time, with the MainActor/default-isolation workaround); never share the FFI object across actors. |
| **No local simulator / CI latency** | Slower UI iteration; simulator-only tests run in CI | macOS CI job for simulator/UI tests; local loop is device + unit tests; cloud-Mac rental for interactive bring-up; keep pure-Swift logic testable without Apple frameworks where practical. |
| **No TestFlight upload from xtool** | The Linux loop cannot ship a beta | GitHub Actions macOS job with an App Store Connect API key; owner holds the key; confirm `xcrun altool`/Transporter in Phase 0. |
| **Offline maps / MapLibre** | Map integration, offline tiles and licensing can balloon Phase 2 | Leaner first cut if needed (list + simple map); bounded offline strategy; attribution/NOTICE; no navigation/search; decide early in Phase 2. |
| **Media over BLE** | Slow transfers, MTU/throughput surprises, user confusion | Shared tiers/airtime estimates and confirmations; progress/cancel/retry; test on real radios; keep large-file limits honest; no video/streaming. |
| **Provisioning/TestFlight expiry** | Free-ID App IDs/devices/profiles expire after 7 days; paid profiles are typically valid up to a year; TestFlight builds expire after 90 days | Document expiry/re-sign; paid program for TestFlight; CI signing with API key; never commit credentials. |
| **Hardware/field gaps** | BLE NUS verified from a host only on T1000-E; RAK4631 session untested; Solar P1/Heltec not brought up; iPhone central is new | Phase 0 spike on T1000-E + RAK4631; field QA across the boards that are first-release targets; separate firmware fix if a board fails; dated report. |
| **Scope creep** | iOS parity with every Android feature drags the milestone | v1 scope and non-goals are explicit; page images, passive serving, bridge REST client and bridge-LAN are deferred; FFI additions only as listed. |

**Owner gates and prerequisites.**

- [ ] **Xcode.xip / Apple SDK licence decision:** owner/legal review of Apple's *Xcode and Apple
  SDKs Agreement* (execution on an Apple-branded product running macOS) against xtool's Linux
  Xcode.xip/SDK use; decide before Phase 0's device spike. A "no" switches the plan to the
  macOS-CI/TestFlight/cloud-Mac fallback and changes what the paid program is needed for.
- [ ] **Apple Developer Program:** decide the free-Apple-ID device loop first (10 App IDs, 3
  devices, 7-day expiry, no TestFlight) vs paid enrollment (USD 99 per membership year at research
  time; required for TestFlight); timing: enroll before Phase 3 at the latest (earlier if external
  testers, TestFlight builds or the Xcode.xip fallback require it); App Store Connect Team Key
  with App Manager role for CI; decide who owns the account and 2FA.
- [ ] **Test hardware:** a USB-capable test iPhone (a second iPhone for background/notification QA
  if possible); at least one BLE board (T1000-E is the verified NUS board) with antenna; a second
  node/repeater for message round-trips.
- [ ] **AGPL/App Store legal decision:** owner/legal review of AGPL-3.0-or-later vs
  TestFlight/App Store terms (FSF's 2010–2011 analysis says App Store terms conflict with
  GPL/AGPL; no source specifically settles AGPL + TestFlight; Apple's review guidelines do not
  mention open-source licences; not legal advice); options: TestFlight-first, dual-licence (needs
  a CLA/commercial decision; ADR 0008 currently says no), outside-store/TestFlight-only, or stay
  web/PWA on iOS; record before any distribution beyond the owner's own device.
- [ ] **App identity:** app name, final bundle ID (xtool-installed device builds get an
  `XTL-<identity>.` prefix today, including paid accounts; the CI/Xcode-built App Store/TestFlight
  build uses the literal bundle ID), icon (PNG, ideally 1024×1024), team ID, App Store Connect
  record.
- [ ] **Minimum iOS version:** affects SwiftData (iOS 17+) vs SQLite/GRDB, MapLibre Native iOS
  7.1 (iOS 15.5+), device coverage and the Swift 6 language-mode choice; decide in Phase 0 with
  the test devices.
- [ ] **Bridge-over-LAN mode:** in v1 or deferred (default: deferred); if in, accept
  `NSLocalNetworkUsageDescription`, a scoped ATS exception (IP/CIDR `NSExceptionDomains` on iOS 17+;
  no `NSAllowsArbitraryLoads`), a device test of the LAN-IP configuration and an App Review
  explanation.
- [ ] **OMBK1 in-app backup scope:** include it only if the shared core/FFI extraction and the
  identity-backup contract amendment land in Phase 2 (it is bridge-only today and not externally
  reviewed); otherwise ship v1.2.0 without in-app backup and say so.
- [ ] **TestFlight tester list:** up to 100 internal App Store Connect users and 10,000 external
  testers; the first build added to an external group goes to Beta App Review; external testers
  also need a privacy policy and export-compliance answers; builds expire after 90 days.
- [ ] **App Review background-mode justification** and privacy answers: prepared in Phase 3,
  owner-approved before submission. The review note explains the user-visible BLE session, why
  `bluetooth-central` background work is needed (guideline 2.5.4 does not name BLE specifically),
  user-controlled start/stop and the no-account/no-cloud design.
- [ ] **Export-compliance / encryption classification:** decide (owner/legal or a qualified
  adviser) whether OMP's custom XChaCha20-Poly1305/Ed25519/X25519 stack is exempt; every
  TestFlight/App Store submission asks the export questions, and "open source" is not by itself an
  exemption on Apple's page.
- [ ] **Field QA with real radios:** including RAK4631 BLE NUS and the two boards not yet
  hardware-brought-up (Seeed Solar P1, Heltec Wireless Tracker) if they are first-release targets;
  dated report.
- [ ] **CI secrets:** App Store Connect API key (issuer ID, key ID, `.p8`), Apple Team ID, stored
  as GitHub Actions secrets; no secrets in the repo.
- [ ] **Docs/help flip at ship time:** update the help corpus (it still says "no iOS app"),
  FEATURES/README/user-guide, the release runbook and version surfaces; keep
  `content/help/index.json` exact; rerun `check_docs`/`check_help`/`check_versions`.

**Dependencies on existing work.**

- **FFI (additive; no OMP/1 or API change):** export the companion SLIP/CRC/CBOR codec
  (`openmesh_core::companion`) through UniFFI; add the optional signed mirror provenance to
  `FfiManifestInfo` (the manifest already carries `mirror`, the FFI type does not expose it);
  expose OMBK1 export/restore (currently bridge-only and scoped to the bridge identity) or decide
  to defer in-app backup; add `staticlib`/an iOS build script that generates Swift bindings. The
  FFI verifies pages but returns only a summary — the OMPage block tree and catalog merge are
  app-side on Android, so iOS needs either additive FFI exports or a Swift port validated against
  the same golden fixtures/catalog fixtures. Optional: an RSSI/SNR parameter on `ingest_frame` if
  per-frame signal is wanted (Android discards it today). Keep Android's `OpenMeshNode` API
  compatible — existing Android tests stay green. Swift bindings: stay on UniFFI 0.28.3 with a
  Swift 5 language mode/workarounds, or upgrade (0.29+ Sendable work; 0.33.0 at research time) in
  the Phase 0 spike. Seed generation and pre-send airtime estimates are expected to stay
  platform/shared-JSON unless the spike finds a gap; no new crypto and no wire format.
- **Android parity reference:** BLE UUIDs/scan behaviour/notify-before-Hello/MTU/chunking,
  handshake, link health, store schema, Keystore/identity analogue, page-pipeline constants, help
  embedding, UX copy and the 301 JVM test methods are the checklist. iOS work must not require
  Android changes, but FFI additions must keep Android compiling and tested.
- **Firmware:** BLE NUS is already implemented for all four boards and the companion API is
  unchanged. The verified baseline is the T1000-E (host BLE NUS session; Android↔radio↔bridge
  end-to-end) and RAK4631 (BLE advertising/coexistence); the RAK4631 BLE session and the Seeed
  Solar P1/Heltec first-article checks are open hardware gates. A firmware fix would be a separate
  change, not part of this milestone.
- **Bridge:** no bridge change is required for the BLE-first app. Extracting OMBK1 into a shared
  core/FFI path must keep the bridge's routes, format, contract scope and tests intact; mirror
  provenance already exists in the manifest. The companion contract's NUS UUID/scan/MTU details
  live in Android/firmware code today; pinning them in COMPANION-API is a small follow-up, not a
  prerequisite.
- **Docs/CI:** this roadmap + ADR 0021 (Proposed); Phase 0 adds a dated feasibility note; at ship
  time update FEATURES/README/user-guide/help, the release runbook, version surfaces
  (`check_versions`) and test counts. The current help corpus and "no iOS" statements stay true
  until then.
- **Deliberately deferred:** page image fetch/render, passive page serving, bridge REST client
  (unless LAN mode), the Android page-pipeline gaps, WASM apps/forms/feeds (v1.3 / ADR 0020),
  OMP/2, watchOS, iPad-specific UI, USB/MFi, cloud push/accounts/multi-device sync, a public App
  Store listing before the legal decision, and the existing external-review gates (OMBK1,
  mirroring).

#### v1.3 — Apps & interop

**Planned — not started; after v1.2.** The previous release shipped the OpenWeb completion only;
this arc is carried over from the earlier v1.1 draft with the same scope and exit criteria.

- **Apps & interop:** feeds, forms and declarative actions; optional **signed WASM app bundles**
  with a capability-scoped sandbox (opt-in, high-bandwidth links only); NomadNet/Micron importer;
  direct Matrix/email connectors on top of the gateway framework; richer charts/tables.
- Exit criteria:
  - [ ] an interactive checklist/board app works offline-first from a cached bundle;
  - [ ] WASM apps are signed, sandboxed and clearly labelled;
  - [ ] NomadNet content imports into OMPage without hand editing.
- The WASM sandbox needs the planned **ADR 0020** before any code; the existing external-review
  gates and the no-wire-change rule still apply.

### 4.5 Dependency sketch

```mermaid
flowchart LR
  core["OMP/1 core ✓"] --> bb["v0.2 backbone ✓"]
  bb --> ai["v0.3 AI-native ✓"]
  ai --> andr["v0.4 Android ✓"]
  andr --> reg["v0.5 legal maxima ✓"]
  reg --> media["v0.6 media + Codec2 ✓"]
  media --> ops["v0.7 remote ops ✓"]
  ops --> deps["v0.7.1 deps ✓"]
  deps --> hard["v0.7.2 hardening + Public Mesh ✓"]
  hard --> p8["v0.8 Pages MVP ✓"]
  p8 --> p9["v0.9 Pages at speed ✓"]
  p9 --> f10["v1.0 Field-ready ✓"]
  f10 --> a11["v1.1 OpenWeb complete ✓"]
  a11 --> ios["v1.2 iOS client"]
  ios --> apps["v1.3 Apps & interop"]
  apps --> later["OMP/2 · interop · ecosystem"]
  classDef done fill:#0b1420,stroke:#34d399,color:#e2e8f0
  classDef next fill:#0f1a26,stroke:#38bdf8,color:#e2e8f0
  classDef future fill:#0a121c,stroke:#64748b,color:#cbd5e1
  class core,bb,ai,andr,reg,media,ops,deps,hard,p8,p9,f10,a11 done
  class ios next
  class apps,later future
```

---

## 5. Later horizon

| Horizon | Theme | Notes |
| --- | --- | --- |
| **OMP/2** | Forward secrecy (ratchets), optional directed routing, gated voice calls | Wire version change: vectors + 6-month migration window; after v1.0 field data |
| **Interop** | Reticulum/NomadNet bridge, Meshtastic text gateway | Concrete adapters with licence review; no protocol compromises in OMP/1 |
| **Scale** | Room servers, multi-channel radios, network map API | Depends on stable field mesh and identity registry |
| **Clients** | Desktop polish, F-Droid/Play | Android first; iOS is planned as [v1.2](#v12--ios-client-swiftui--uniffi--ble) ([ADR 0021](adr/0021-ios-client.md)); desktop polish and F-Droid/Play stay later |

---

## 6. Quality gates

Every release must pass the same gates; a release is not cut from a red tree.

| Gate | Command / surface | Current |
| --- | --- | --- |
| Format + lint | `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings` | green |
| Rust tests | `cargo test --workspace --all-targets` | 566 |
| Web | `pnpm --dir apps/web build`, `pnpm test` | 555 tests, 0 TS errors |
| Android | `android.yml`: `lintDebug testDebugUnitTest assembleDebug` + debug/release APKs | 223 test methods (CI-verified) |
| Firmware | `firmware.yml`: host tests under ASan/UBSan replaying protocol vectors | 71 cases / 4,275 assertions (CI-verified) |
| Wire contract | regenerated golden vectors + drift check | byte-identical |
| Docs | `check_docs.py`, `check_help.py`, `check_openapi.py` | green (20 help topics) |
| Release | CI, Android, Firmware, CodeQL, Release workflows + assets + SHA256SUMS | green |
| Human QA | device pass for radio/media/remote-ops changes | recorded per release |

**How work ships:** contract/ADR first → tests → implementation → docs/help → CI gates → human
review/device QA → release notes. Contributions are closed for now (auto-close workflow); the
[AI policy](../AI-POLICY.md) applies to every change, including the owner's agents.

---

## 7. Risks and open decisions

| Risk / decision | Impact | Mitigation / next step |
| --- | --- | --- |
| **No radios on the build host** | Field validation (#4) cannot finish | Hardware-dependent v1.0 gate; simulator + device BLE/USB QA until boards arrive |
| **iOS without a Mac, and Apple gates** | No local Xcode/simulator; Xcode.xip licensing, signing, TestFlight and review are Apple-gated; background BLE is limited; AGPL vs App Store terms are unresolved | [ADR 0021](adr/0021-ios-client.md): xtool Linux loop (conditional on the Xcode.xip licence review) + macOS CI, TestFlight-first gated on the AGPL/App Store legal decision, owner gates and a Phase 0 spike; macOS-CI/cloud-Mac fallback; Safari PWA interim |
| **iOS BLE hardware baseline** | A host BLE NUS session is verified only on the T1000-E; the RAK4631 session and the other two boards are open; iPhone-as-central is new | Phase 0 BLE spike + field QA on the target boards; separate firmware fixes if a board fails ([ADR 0021](adr/0021-ios-client.md)) |
| **Signed APK needs keystore secrets** | Store-ready Android blocked | Owner supplies keystore secrets; CI signing path is already wired |
| **Pages schema ownership** | Renderer drift across web/Android/TUI | One normative schema + golden page fixtures; [ADR-0013](adr/0013-openweb-pages.md) (accepted 2026-12-14) before v0.8 code |
| **Cache quotas on repeaters** | Flash wear / storage exhaustion | Opt-in per-site cache, LRU, hard quotas, size telemetry; never cache private pages silently |
| **Mirrored internet content** | Copyright, privacy, stale content | Opt-in mirroring, provenance labels, sanitization, no silent rehosting |
| **Remote code in pages** | XSS/escape risk | Declarative-only default; WASM apps signed, sandboxed, capability-scoped, clearly labelled |
| **OBB/2 mutual authentication** | Backbone trust model | [ADR 0016](adr/0016-obb-2-trust-model.md): per-peer Ed25519/X25519 authenticated + encrypted sessions (no new deps), opt-in until v1.0, external review gate |
| **Identity seed at rest** | The bridge stored the seed plaintext (Android was already Keystore-wrapped) | [ADR 0014](adr/0014-identity-seed-encryption-at-rest.md) **accepted in v0.7.2**: the bridge seals the seed in a versioned XChaCha20-Poly1305 envelope when `OPENMESH_IDENTITY_KEY_FILE` is configured (identity-preserving migration, fail-closed); the plaintext fallback is legacy and deprecated, and a key is required for new installs by v1.0 |
| **msg_id-only storage and API** | Cross-sender overwrite; ambiguous message commands | [ADR 0015](adr/0015-composite-storage-keys.md): composite `(sender, msg_id)` schema v2 with resumable migration and 409 for ambiguity |
| **Client data safety and durability** | Android cache/logging/atomicity; firmware sequence/RNG/store | [ADR 0017](adr/0017-android-firmware-data-safety.md): sender-scoped keys, log redaction, atomic writes, wear-leveled sequence slots, fail-closed RNG (v0.7.2 already wraps Android channel PSKs at rest) |
| **Deferred Rust majors** | Dependency drift over time | Dependabot groups minor/patch; majors get a dedicated crypto/wire/FFI migration task |
| **Single-maintainer bus factor** | Delivery risk | Contracts, docs, CI gates, release automation, open source |

**Decisions we need to make soon**
0. ~~Accept/reject hardening ADRs [0014](adr/0014-identity-seed-encryption-at-rest.md)–[0017](adr/0017-android-firmware-data-safety.md)
   and the v0.7.2 hardening release.~~ Decided: **ADR 0014 accepted in v0.7.2** (bridge envelope +
   operator key file; plaintext fallback deprecated for v1.0). ADRs [0015](adr/0015-composite-storage-keys.md),
   [0016](adr/0016-obb-2-trust-model.md) and [0017](adr/0017-android-firmware-data-safety.md) stay
   **proposed — deferred**; ADR 0017 is partially implemented (Android PSK wrapping landed, the rest
   of the Android batch and firmware durability/RNG are open).
1. ~~OMPage schema details and renderer parity policy.~~ Decided 2026-12-14: OMPage v1 +
   renderer-parity policy in [ADR-0013](adr/0013-openweb-pages.md) (accepted).
2. ~~Bundle size caps and cache quota defaults per board class.~~ Decided: block caps follow the
   existing profile policy; bridge quota defaults are in ADR-0013. Per-board-class numbers stay
   v0.9.
3. ~~Mirroring policy.~~ Decided: [ADR-0019](adr/0019-openweb-mirroring.md) accepted 2026-12-15 (opt-in, dedicated key, sanitizer `omp-mirror-html/1`, 30-day takedown grace, off until external review).
4. ~~Whether pages are served from bridge, room server, repeater or all.~~ Decided: bridge-only
   durable cache in v0.8; client cache for rendered pages; room-server/repeater opt-in v0.9.
5. WASM app sandbox threat model before the v1.3 apps arc — deferred to ADR-0020.
6. **iOS start gates:** the owner/legal Xcode.xip/Apple SDK licence answer (or a decision to use
   the macOS-CI/TestFlight fallback, which brings the paid program and the AGPL/App Store review
   forward to Phase 0), an owner/legal AGPL/App Store/TestFlight review started (its decision is
   recorded before any distribution beyond the owner's own device), a test iPhone and a BLE board
   are the pre-Phase-0 prerequisites. Minimum iOS version, app name/bundle ID/icon,
   bridge-over-LAN and paid-program timing are decided in Phase 0; OMBK1 scope in Phase 2.
   [ADR 0021](adr/0021-ios-client.md) is proposed, not accepted, and no iOS code exists yet.

---

## 8. Versioning and release train

- **Semantic versions:** patch = fixes/deps/docs, and may also ship completed feature work already
  merged on `main` when there is no wire/API break (as in v0.7.2); minor = a deliberate product arc
  (e.g. Pages) without wire changes; major wire changes require `PROTO_VERSION`, regenerated vectors
  and a migration window.
- **OMP/1 stays stable through v1.x**; OMP/2 is a separate, reviewed transition.
- **Small, frequent releases** with full assets (Linux/macOS/Windows, web bundle, Android APK,
  `install.sh`, `SHA256SUMS.txt`) and honest release notes.
- **AI disclosure:** releases and docs state AI-assisted/human-directed QA; never "100% AI-built".

---

## 9. Links

[Architecture](architecture/ARCHITECTURE.md) · [Protocol](architecture/PROTOCOL.md) ·
[Backbone](architecture/BACKBONE.md) · [AI-native](architecture/AI-NATIVE.md) ·
[Media tiers](design/media-tiers.md) · [Remote operations](design/remote-operations.md) ·
[ADRs](adr/) · [Research](research/) · [Help corpus](../content/help/) ·
[AI policy](../AI-POLICY.md) · [Changelog](../CHANGELOG.md) ·
[Releases](https://github.com/martintondel02/openmesh/releases)

*This roadmap is the intent; the repository's gates and release notes are the truth. If you are
reading this after a later release, check the [CHANGELOG](../CHANGELOG.md).*
