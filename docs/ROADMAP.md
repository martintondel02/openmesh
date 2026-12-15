# OpenMesh roadmap

**Status:** living document · current release **v1.1.0** · last updated **2026-12-15**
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

**Today:** v1.1.0 is the current tagged release, shipped from `main`. It completes the OpenWeb
arc on top of the **v1.0 engineering-complete** release (composite `(sender, msg_id)` keys end to
end, opt-in OBB/2 behind a default-off flag, Android/firmware ADR-0017 data safety,
passphrase-encrypted identity backup/restore, Vite 8, release automation) and the v0.8–v0.9 Pages
stack. v1.1.0 adds **OpenWeb mirroring** (ADR-0019 accepted 2026-12-15; opt-in, off by default
until external review), the **Android mesh page pipeline** (flow-C fetch, verified on-device
cache, catalog hints), web/CLI-initiated flow-C pulls, message → `om://` links, the catalog MCP
tool (33 tools total), and a user-facing documentation overhaul: [FEATURES](FEATURES.md),
[user guide](guides/user-guide.md), [flashing guide](guides/flashing.md),
[field-QA plan](operations/field-qa.md) and
[security-review packet](operations/security-review-packet.md). The tree carries **691 Rust tests**, **626 web tests**, **301 Android JVM test methods** and **75 firmware host cases (4,463 assertions)**; golden vectors are byte-identical since v0.5 and OMP/1 has no wire change.
**Owner-gated, not claimed complete:** real-radio field QA, signed-APK keystore secrets, external
crypto/security review of OBB/2, the identity-backup format and the mirroring fetch/sanitizer,
ADR-0017 device/hardware QA, and mirroring activation (off by default). Owner decisions recorded
2026-12-15: ADR-0019 and ADR-0015 accepted, ADR-0016 design accepted with OBB/2 still default-off,
delta metric settled as 100–800 B changed content inside a ≈1 KiB signed envelope.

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

## 4. Next: OpenWeb — pages over the mesh (v0.8 → v1.1)

The next product arc is **mesh-native pages and small web apps**: NomadNet-style publishing, but
better looking, faster after first load, and capable of more than text.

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
| Web / Android / TUI | OMPage renderer, local site cache, address bar + catalog; shared design tokens; renderer parity tests |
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
| Renderer parity | web + Android render the same schema (golden page fixtures) |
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
  - [ ] real-radio field report with measured numbers and dated limitations — **owner/hardware**.
  - [ ] reproducible **signed** release APK — **owner keystore/secrets**.
  - [ ] external crypto/security review findings triaged and fixed — **owner/external review**;
    this also gates flipping OBB/2's default and the ADR-0015/0016/0019 acceptances.

#### v1.1 — OpenWeb completion + Apps & interop *(OpenWeb completion shipped in v1.1.0, 2026-12-15; Apps & interop next)*

- **OpenWeb completion (agent-doable):** OpenWeb mirroring is accepted
  ([ADR-0019](adr/0019-openweb-mirroring.md), all recommended defaults confirmed 2026-12-15) and is
  implemented as an opt-in, off-by-default bridge feature: HTTPS fetch with SSRF/allowlist limits,
  the deterministic `omp-mirror-html/1` sanitizer, a dedicated mirror key, signed provenance,
  refresh/versioning/takedown, REST + CLI + web labels, and an MCP read tool. Android gets the real
  page pipeline over the mesh (flow-C client, page-resource ingest, verified on-device cache,
  catalog parity) so pages work beyond the bundled fixture. Shipped in v1.1.0: mirroring
  (off by default), Android mesh fetch/cache/catalog, web/CLI flow-C, message → `om://` links,
  `openmesh_pages_catalog` (33 tools). Still open: image/asset deltas, Android bridge REST client,
  page images on Android, passive page serving, and external review of mirroring.
- **Apps & interop (next):** feeds, forms and declarative actions; optional **signed WASM app bundles**
  with a capability-scoped sandbox (opt-in, high-bandwidth links only); NomadNet/Micron importer;
  direct Matrix/email connectors on top of the gateway framework; richer charts/tables.
- Exit criteria: an interactive checklist/board app works offline-first from a cached bundle; WASM
  apps are signed, sandboxed and clearly labelled; NomadNet content imports into OMPage without
  hand editing.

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
  a11 --> i12["v1.2 Apps & interop"]
  i12 --> later["OMP/2 · interop · ecosystem"]
  classDef done fill:#0b1420,stroke:#34d399,color:#e2e8f0
  classDef next fill:#0f1a26,stroke:#38bdf8,color:#e2e8f0
  classDef future fill:#0a121c,stroke:#64748b,color:#cbd5e1
  class core,bb,ai,andr,reg,media,ops,deps,hard,p8,p9,f10,a11 done
  class i12 next
  class i12,later future
```

---

## 5. Later horizon

| Horizon | Theme | Notes |
| --- | --- | --- |
| **OMP/2** | Forward secrecy (ratchets), optional directed routing, gated voice calls | Wire version change: vectors + 6-month migration window; after v1.0 field data |
| **Interop** | Reticulum/NomadNet bridge, Meshtastic text gateway | Concrete adapters with licence review; no protocol compromises in OMP/1 |
| **Scale** | Room servers, multi-channel radios, network map API | Depends on stable field mesh and identity registry |
| **Clients** | iOS, desktop polish, F-Droid/Play | Android first; iOS reuses the shared engine where practical |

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
5. WASM app sandbox threat model before v1.1 — deferred to ADR-0020.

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
