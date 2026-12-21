# Changelog

All notable changes to this project are documented here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/) and the project adheres to
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Protocol changes are called out
explicitly.

## [Unreleased]

No changes yet.

## [1.1.1] - 2026-12-17

Hardware-QA hardening from the 2026-12-16/17 bench sessions (RAK4631, Seeed T1000-E, Android phone;
[report](docs/research/hw-test-2026-12-16.md) §17–§21). **No OMP/1 wire change**; golden vectors are
byte-identical.

### Fixed
- **Firmware — nRF52 boards reset on every BLE disconnect and on a bridge handshake** (RAK4631
  solar, T1000-E, Solar Node P1). The firmware's main loop ran on the FreeRTOS default 4 KiB stack
  while using about 4.9 KiB; the overflow corrupted the scheduler's saved context and ended in a
  HardFault. The loop task now gets 8 KiB. **The v1.1.0 release images carry this bug** — flash a
  build from this revision.
- **Long texts and pages between a bridge and a phone**, both directions. A receiver relayed a
  sender's resource manifest at once, transmitting over the sender's next chunks and losing them, so
  a phone's long text reached the bridge only as a manifest. Fixed on every relayer: the engine
  holds relay copies for 3.5 s after a received manifest (core and firmware), relay copies released
  together go out back-to-back instead of one TX gap apart (bridge and Android app), and the
  Android app now spaces the frames it hands to the radio the way the bridge already did (2.7 s,
  keeping the receiver's ACK windows clear, ACKs first).
- Bridge: TX pacing on the serial radio link; relay copies of frames addressed to the bridge itself
  are no longer echoed back.
- Receivers acknowledge resource chunks per two-chunk batch, with a quiet-time fallback instead of
  fixed 5 s / 10 s delays after the manifest ([PROTOCOL §9.3](docs/architecture/PROTOCOL.md)).
- A bridge restart no longer forgets the identities of peers it has already announced with; a lost
  identity probe is retried on a bounded schedule; the first channel text from a sender whose
  identity is not yet known is kept for up to 30 s and delivered once the identity is learned
  instead of being dropped.
- Android: with a repeater nearby the app attached to whichever radio had the strongest signal; it
  now prefers the radio it last completed a handshake with.

### Added
- Firmware: self-recovery for a radio chip that stops answering — immediate re-initialisation, a
  deeper re-initialisation, and a device reset only after the radio ran healthy for a minute since
  boot and at most once per 10 min; `radio_error` Events are paced to one per fault, and
  `radio_recovered` marks the end.
- Android: a persistent "Radio problem" card on the Radio screen while the radio reports a fault.
- Bridge: `--serial-tx-gap` diagnostic and a log line for every frame written to a serial radio.

### Known limitations (measured on the bench)
- Two long messages started within a fraction of a second of each other can defeat each other's
  retries, which follow the same 12 s cadence; one of them then fails after its retries. Short
  messages are unaffected.
- The radio self-recovery above is built and flashed but has not yet been exercised by a real
  lock-up; on the bench the failure it targets could not be provoked on the fixed firmware.

## [1.1.0] - 2026-12-15

OpenWeb completion + the user-facing documentation overhaul. 1.1.0 delivers the last v0.9 exit
criterion — opt-in, off-by-default OpenWeb mirroring under accepted ADR-0019 — plus the Android
mesh page pipeline (mesh fetch, verified on-device cache, catalog hints), web/CLI-initiated flow-C
pulls, message → `om://` links and the catalog MCP tool. It also records the owner decisions
(ADR-0019/0015 accepted, ADR-0016 design accepted with OBB/2 still default-off, delta metric
restated honestly), and adds a plain-language [FEATURES overview](docs/FEATURES.md), a
task-oriented [user guide](docs/guides/user-guide.md), a real-radio
[field-QA plan](docs/operations/field-qa.md) and an
[external security-review packet](docs/operations/security-review-packet.md). **No OMP/1 wire
change**; golden vectors are byte-identical. The owner-only gates (field QA, signed-APK keystore,
external crypto/security review, hardware QA, mirroring activation) remain outstanding and are
stated as such in the docs.

### Changed
- Owner decisions recorded (2026-12-15, delegated to the agent team with "choose what is best for
  users"): **ADR-0019 OpenWeb mirroring accepted** with all recommended defaults (dedicated mirror
  key, text-only sanitizer, signed provenance, pinned mirrors, 4-page/4 KiB limits, 30-day takedown
  grace, off by default until external review), **ADR-0015 accepted**, **ADR-0016 design accepted**
  with OBB/2 still default-off pending external crypto review, and the delta metric restated
  honestly as **100–800 B of changed content inside a ≈1 KiB signed envelope** (ROADMAP, pages
  contract and fixture notes updated). Adds a user-facing feature overview + getting-started/user
  guide and owner-gate artifacts (field-QA plan, external security-review packet).


### Added
- **OpenWeb mirroring (ADR-0019, accepted 2026-12-15)** — opt-in, **off by default**: a bridge can
  mirror allowlisted HTTPS pages into signed OMPage sites with a dedicated sealed mirror key,
  deterministic `omp-mirror-html/1` text-only sanitisation, per-page signed provenance in the
  manifest `mirror` map (existing manifests stay byte-identical), a mandatory "Mirrored copy"
  callout and "Shortened copy" marker, ETag/Last-Modified refresh with jitter/floors/rate limits,
  a persistent version counter, staged 30-day takedown grace plus immediate purge, and
  metadata-only activity entries. Surfaces: `GET/PUT /api/pages/mirror`,
  `GET /api/pages/mirror/state`, `POST /api/pages/mirror/refresh`,
  `DELETE /api/pages/mirror/entries/{id}`; `openmesh-cli pages mirror status|add|remove|refresh`;
  a web mirrored-provenance bar + mirror status card; MCP `openmesh_pages_mirror` and
  confirm-gated `openmesh_pages_mirror_refresh`. The feature stays off until the external security
  review.
- **Android mesh page pipeline** — Android can now open `om://` sites over the mesh: on-device
  cache (64 MiB / 1 MiB per site / 1024 sites, LRU, session-only private copy, content-addressed
  blocks re-verified with the Rust core on every read), flow-C fetch (`OM/page/1 root|block`
  requests via the new FFI `sendPageRequest` + request helpers, 20 s timeout, 1 req/s and 60/min
  pacing, peer selection among known nodes), verified manifest/page/block rendering, mirror
  provenance from the signed manifest, public-mesh catalog hints with an UNVERIFIED HINT badge and
  explicit Open, cache clear and no-dead-end failure states. New FFI events carry message `kind`,
  resource `mime`/`filename`/`resId` so page resources are routable.
- **Web/CLI flow-C and message links** — web "Fetch over radio" with a peer selector and live
  `page_fetch_progress` stages; `om://` addresses in direct/channel messages become explicit
  open-in-Pages buttons behind the existing confirmation; `openmesh-cli pages fetch <om://...>
  --peer <node-id>` triggers a pull and polls; MCP read-only `openmesh_pages_catalog` marks every
  hint `verified:false` (33 tools total: 17 read, 16 write).
- **Docs** — new [FEATURES overview](docs/FEATURES.md), task-oriented
  [user guide](docs/guides/user-guide.md), [field-QA plan](docs/operations/field-qa.md) and
  [external security-review packet](docs/operations/security-review-packet.md); README and help
  corpus rewritten for an honest "what OpenMesh does / does not do" picture.
- OpenWeb follow-ups (no OMP/1 wire or API change): MCP read tool `openmesh_pages_catalog` reads `GET /api/pages/catalog` with `fresh?`/`limit?` and marks every entry `verified: false` / unverified hint (never authority; catalog table updated, 33 tools total, 17 read-only); the web Pages screen adds "Fetch over radio" for a missing/not-cached site or page with a known-peer selector, live `page_fetch_progress` stages (requesting/fetching/verified/failed) and reload on success; `om://` addresses in direct and channel message text render as explicit buttons that open Pages only after the existing "Open this mesh site?" confirmation; `openmesh-cli pages fetch <om://...> --peer <node-id>` triggers a flow-C pull and polls the bridge until the verified page is cached.


### Security
- Static-analysis hardening from the open CodeQL code-scanning alerts: the AVIF encoder worker no
  longer accepts an absolute WASM URL over `postMessage` (it derives the fixed asset itself and
  ignores messages from an unexpected origin), the image composer only renders blob: object URLs,
  help-heading slugs are produced by an allowlist character class, the WASM smoke test writes into
  a unique `mkdtemp` directory, URL checks in the Pages e2e suite parse the URL instead of matching
  a partial regex, and two useless assignments were removed. Rust values that static analysis could
  not see through inline `format!` captures now use explicit named arguments. Remaining CodeQL
  findings were reviewed and dismissed with per-alert evidence: zero-initialised buffers filled
  from the OS CSPRNG, runtime counter/test nonces, and test-only parsing of our own in-process test
  fixtures. Result: **0 open code-scanning alerts**, 0 open Dependabot alerts.

## [1.0.2] - 2026-12-15

Patch release fixing the v1.0.1 firmware packaging failure so the published flash images actually
match what the browser flasher and Linux CLI expect (`openmesh-<board>.uf2`, the merged
`openmesh-heltec_tracker-full.bin`, nrfutil DFU zips, and `.sha256` sidecars). **Use this release
for flashing.** It also carries the [firmware flashing guide](docs/guides/flashing.md). No
protocol, wire, API or data change; the v1.0 owner-only gates remain outstanding.


### Fixed
- Release/firmware (v1.0.2): the v1.0.1 packaging step could exit before producing any image on
  CI (`find | head` tripped `set -o pipefail` on the runner's large PlatformIO cache, and the
  `[ -f … ] && cp` sidecar lines could abort under `set -e`). `firmware/ci/package_images.sh` now
  uses `find -print -quit` and explicit `if` blocks, verified locally for both the nRF52 UF2 and
  the merged ESP32-S3 image. v1.0.1's source is otherwise unchanged but its published release has
  no firmware images; **use v1.0.2 for flashing**. No protocol, wire or API change.

## [1.0.1] - 2026-12-15

Patch release: the per-board firmware flash images that the browser flasher and Linux CLI expect
are now actually published (UF2 / merged ESP32 image + sha256 sidecars, packaged by
`firmware/ci/package_images.sh`), both clients follow the latest release instead of the stale
`v0.1.0` tag, and the new [firmware flashing guide](docs/guides/flashing.md) documents every path
from box to first mesh packet. No protocol, wire, API or data change; the v1.0 owner-only gates
(field QA, signed-APK keystore, external review, ADR acceptances, hardware QA) remain outstanding.


### Fixed
- Release/firmware: per-board flash images are now actually published. `firmware/ci/package_images.sh`
  converts the nRF52 `firmware.hex` to `openmesh-<board>.uf2` with the Adafruit framework's
  `uf2conv.py` (family `0xADA52840`), merges the ESP32-S3 image with `esptool` into
  `openmesh-heltec_tracker-full.bin` at offset `0x0`, copies the nrfutil DFU zip, and writes a
  `.sha256` sidecar for every file. The Release workflow publishes them and the Firmware workflow
  exercises the same packaging path on every build. The web flasher (`apps/flasher/boards.json` and
  its `file://` fallback) and the Linux CLI now follow the GitHub `latest` release instead of the
  stale `v0.1.0` tag, and the CLI's offline fallback tag is current.

### Added
- Docs: a user-facing **[firmware flashing guide](docs/guides/flashing.md)** covering the four
  boards end to end — browser flasher (WebSerial/UF2), Linux CLI, manual UF2 drag-and-drop, building
  and packaging from source, first-boot light/serial checks and companion pairing, firmware updates,
  unbrick/recovery, checksum trust and a troubleshooting table. Linked from the README quick start,
  hardware reference, install/quick-start guides, flasher/CLI READMEs and the release runbook.

## [1.0.0] - 2026-12-15

OpenMesh 1.0.0 — **engineering-complete, owner QA/review still outstanding**. This release closes
the v1.0 engineering gates on top of the v0.8 Pages MVP and v0.9 "Pages at speed": sender-scoped
composite storage keys end to end (bridge schema v2 migration + engine/FFI step 2), opt-in OBB/2
mutual-auth backbone sessions behind a default-off flag, the Android and firmware ADR-0017
data-safety work with host/JVM tests, passphrase-encrypted identity backup/restore, the Playwright
end-to-end suite in CI, Vite 8, and release automation/version-check tooling. **No OMP/1 wire
change**: golden vectors are byte-identical.

This is not yet a "recommended for real use" field release: real-radio field QA, the signed-APK
keystore, external crypto/security review of OBB/2 and the identity-backup format, ADR-0015/0016
owner acceptance, ADR-0017 device/hardware QA, the delta-envelope metric decision and OpenWeb
mirroring (ADR-0019 sign-off) remain owner-gated. See
[`docs/operations/release.md`](docs/operations/release.md) §2.

### Changed
- Web: Vite 6 → Vite 8.4 (Rolldown). The `manualChunks` chunk groups migrate to
  `build.rolldownOptions.output.codeSplitting.groups` (react/react-dom and maplibre-gl preserved);
  vitest 5, @vitejs/plugin-react 5 and the Tailwind 4 plugin already accept Vite 8, so no other
  dependency churn. Typecheck, production build, unit suite (569) and Playwright (11) pass; the
  Docker web stage was built locally with podman. Tauri desktop bundling remains unverified here.
- Bridge: message storage now uses composite `(sender, msg_id)` keys (schema v2, ADR-0015 step 1)
  with a resumable v1 → v2 migration (pre-migration `.pre-v2.bak`, bounded write transactions,
  inconsistency refusal, version written last) and sender-qualified message commands:
  `src` on `message`/`group_message` payloads, optional `src`/`?src` for mark-read/retry/cancel/
  delete, and `409 ambiguous_msg_id` with candidate senders instead of an arbitrary match. No
  OMP/1 wire or golden-vector change; engine-side `(src, msg_id)` lookups landed separately (below).
- Core/FFI: engine application-message bookkeeping is sender-keyed (ADR-0015 step 2). Pending
  retries, retry/cancel lookups, attachment ownership and delivery ACK lookup now use
  `(src, msg_id)` (outbound entries use the local node id), and read receipts keep the existing
  bounded recipient association while still verifying the authenticated sender, so two senders
  may share a numeric application id without confusing dedup, cancellation or acknowledgement. New
  additive FFI methods `retryMessageFrom`, `cancelMessageFrom` and `markReadFrom` take the sender
  explicitly; the existing `retryMessage`/`cancelMessage` default to the local node and `markRead`
  keeps the unique-match behaviour (ambiguous ids now return an error listing the candidates
  rather than picking one). Bridge cancel passes the resolved sender; no OMP/1 wire,
  golden-vector or schema change.

### Added

- Tooling: release automation for v1.0. `scripts/check_versions.py` derives the intended version
  from `Cargo.toml` and fails on drift across the version surfaces (Cargo.lock, web/Tauri, Android,
  firmware, README/ROADMAP, OpenAPI, SVG, web shell) with an explicit allowlist for historical
  release references; it runs in the CI `docs` job and in `scripts/check.sh`. `scripts/release.py` is
  a dry-run-first version bumper (`--write`, `--date`, `--changelog-section`, explicit measured test
  counts, offline `cargo metadata` lock refresh) that prints the human git/tag commands and never
  runs git writes, tags or pushes. Tests live in `scripts/tests/`; the owner runbook, including the
  field-QA, Android-keystore and external-security-review gates that block a full v1.0, is
  [`docs/operations/release.md`](docs/operations/release.md). No version files were changed by this
  entry.
- Bridge/web: portable passphrase-encrypted identity backups (`OMBK1`, v1.0). Export seals the
  32-byte seed with Argon2id (OWASP defaults m=19456 KiB, t=2, p=1) + XChaCha20-Poly1305 into a
  versioned envelope with a canonical-CBOR header and AAD-bound bytes; restore verifies it, writes
  the seed atomically (0600, preserving the ADR-0014 at-rest envelope) and returns
  `restart_required: true` — the running engine keeps the old identity until restart, so this is
  **not** a live rotation. New authenticated, confirm-gated, body-bounded and rate-limited routes
  `POST /api/identity/backup` / `POST /api/identity/restore` (typed 400/401/409/413/429 errors,
  `no-store`, no seed or passphrase in responses, URLs or the activity log), a Settings identity
  backup card with export download/restore confirmation and warnings, and a beginner help section.
  New direct dependency: `argon2` 0.5 (RustCrypto, MIT/Apache-2.0; NOTICE updated). Contract:
  [`docs/design/identity-backup.md`](docs/design/identity-backup.md); operator note:
  [`docs/operations/identity-restore.md`](docs/operations/identity-restore.md). Not OMP/1 wire
  data; no golden-vector or `PROTO_VERSION` change. Format/crypto remain owner- and
  external-review-gated (see the design doc §10).
- Bridge: opt-in OBB/2 backbone sessions (ADR 0016) are now wired into the live listener and
  link path behind `protocol: "v1" | "v2" | "auto"` (default `v1`, plus
  `openmesh-bridge backbone --protocol`): mutual Ed25519 identity proof over a signed transcript,
  ephemeral X25519/HKDF-SHA256 per-direction keys, XChaCha20-Poly1305 records with strict
  monotonic counters (replay/reorder/truncation/tamper rejected), mandatory server pinning, token
  kept as bootstrap authorization, downgrade refusal and bounded handshakes. The `v2` server
  performs the OBB/2 handshake and runs sealed sessions; the connector dials v2; `auto` applies the
  documented migration policy (listener dispatches once from the first hello; client prefers v2
  and falls back once over OBB/1 only for a peer that does not speak v2). A narrow `BackboneSigner`
  capability shares the bridge identity without exposing the seed. Tests: in-process duplex
  (auth, spoofing, pin/token/allowlist, replay/counters/config) plus live two-bridge TCP tests,
  refusal matrix, auto migration, sealed-session tamper/replay and the REST protocol route. OBB/1
  stays byte-identical and the default. OBB/2 is **unreviewed, experimental and never enabled by
  default**; activation still requires external crypto/protocol review and owner acceptance. No
  OMP/1 frame, vector or `PROTO_VERSION` change. Contract:
  [`docs/architecture/BACKBONE.md` §3b](docs/architecture/BACKBONE.md); status:
  [`docs/adr/0016-obb-2-trust-model.md`](docs/adr/0016-obb-2-trust-model.md).

- Firmware: ADR-0017 data-safety work — two-slot wear-leveled sequence persistence (CRC +
  read-back before a sequence is returned, max-valid-slot boot, fail-closed refusal to transmit when
  both slots are invalid, factory-reset epoch rotation), fail-closed RNG (fault, all-zero/all-one
  and stuck/ramp outputs abort identity/key/nonce/frame generation with a visible error; no
  production fallback), and atomic store records (per-record magic/epoch/len/CRC payloads plus a
  commit trailer in alternating slots; incomplete/corrupt tails ignored, legacy blobs migrated).
  Host suite 75 cases / 4,463 assertions, all four board builds green. Power-loss injection, flash
  wear, real-board boot and RNG fault injection remain hardware-QA gates.
- Android: the remaining ADR-0017 data-safety items — sender-scoped Room/cache/attachment keys
  (schema v2 migration, two senders can reuse an id without overwriting), central log redaction
  (no bodies/PSKs/seeds/tokens; metadata only), channel invite/engine-state PSK material wrapped
  with the Keystore helper (legacy plaintext re-wrapped, unwrap failures visible), atomic
  attachment writes (`.part` + fsync + rename, stale-part cleanup, length/SHA-256 verification on
  read), one serialized lifecycle state machine for start/stop/reset/demo (second reset rejected,
  reset restarts exactly once), and lossless control/error events with drop-oldest only for
  coalescable telemetry. JVM suite 274 tests (+51); lint and debug APK green. Test-only
  `sqlite-jdbc` dependency for the real-SQLite migration fixture (NOTICE updated). AndroidKeyStore,
  upgrade-from-v1, process-kill and on-device logcat checks remain device/hardware QA.

## [0.9.0] - 2026-12-15

Pages at speed: block-level page deltas and version manifests, image tiers inside bundles, the
public-mesh site catalog with bridge/CLI/web discovery, the opt-in repeater page cache, Android
renderer parity with Rust-core-verified provenance, `pages serve`, and the Playwright end-to-end
suite. **No OMP/1 wire change**: golden vectors are byte-identical and pages/catalog/deltas ride
existing resource paths.


### Added
- Core: v0.9 block-level page deltas and version manifests — canonical CBOR delta envelope
  (`application/openmesh-page-delta+cbor`), unchanged blocks reused rather than re-sent, the target
  signed vN+1 manifest embedded (no new signing domain), deterministic hashing, and fail-closed
  base-version/replay/rollback/equivocation rules. Contract:
  [`docs/design/pages-deltas.md`](docs/design/pages-deltas.md); golden `delta-site` fixtures under
  [`content/pages/`](content/pages/). The five-page fixture update is a 1 003 B delta (291 B carried
  payload) versus a 2 338 B full transfer; no OMP/1 wire or vector change.
- Android: OMPage v1 renderer parity — a bounded strict-CBOR/JSON normalizer with the full v1
  limits, text-safety rules, unknown-block placeholders and inert blocked links; a Compose renderer
  for all ten block types; a Pages screen with an `om://` address bar, provenance and a bundled
  example site. The JVM suite replays the golden fixture bytes (214 tests). Bridge REST and
  signature verification remain future work.
- Web: Playwright end-to-end suite (11 specs) covering the demo entry, chat send/delivery, the Pages
  address bar/cache/provenance, the `Pages and sites` help topic and a mobile viewport; runs as an
  independent `web-e2e` CI job.
- Core: v0.9 site catalog/announce contract and module — a bounded canonical-CBOR public-mesh
  catalog document (`application/openmesh-page-catalog+cbor`) with strict limits, freshness,
  stale/duplicate/conflict merge rules and a pure announce rate limiter; entries are hints only and
  never replace the signed site manifest. Contract:
  [`docs/design/pages-catalog.md`](docs/design/pages-catalog.md); checked-in
  [`catalog`](content/pages/fixtures/catalog/) fixture. Bridge store/REST/WS, CLI and web discovery
  follow in the same milestone.
- Android: page provenance is now verified by the Rust core over UniFFI — the app decodes page CBOR,
  checks the Ed25519 manifest signature over the canonical body, the site key, version, and every
  referenced page/asset block hash and size before showing "CHECKED"; tamper, wrong-site,
  unsupported-version and unsafe-text states fail closed (223 JVM tests, host FFI). Bridge/page
  ingestion and image tiers remain future Android slices.
- Pages: v0.9 image tiers inside OMPage bundles — the v0.8 pack rejection is replaced by a checked
  image policy (manifest-listed block, `image/png|jpeg|webp|avif`, profile cap ≤ 24 KiB), a
  deterministic `image-site` fixture, CLI `site.json` asset resolution and verification, a
  token-authenticated `GET /api/pages/sites/:key/block/:id` bridge read, and a profile-aware web
  "Load image" renderer with a bounded LRU byte cache; v0.8 manifests without assets still verify
  and page deltas still refuse asset changes. No OMP/1 wire or vector change.

- Bridge: the public-mesh site catalog — durable hint store with replay dedupe, per-entry
  stale/conflict/newer merge, caps/eviction and per-source + per-site announce limits; only
  Public-Mesh catalogs are ingested. Adds `GET/DELETE /api/pages/catalog`,
  `POST /api/pages/catalog/announce`, the `page_catalog` WS event, and `source:"catalog"` marking
  on cached sites.
- CLI: `pages catalog list|export|import|announce|clear` (canonical-CBOR export rebuilt from fresh
  hints, explicit confirm, no invented signatures), `pages validate --catalog` cross-checking hints
  without treating them as authority, and `pages serve` — a loopback-only authoring preview with
  escaped static HTML and a no-remote-content CSP. `pages serve` closes the v0.8 gap.
- Web: Pages gains a Discover tab driven by `GET /api/pages/catalog` and live `page_catalog`
  events — unverified-hint labelling, explicit-only Open, hide/block persistence, refresh/clear,
  freshness/source, verified values superseding hints, and demo/offline/no-bridge/empty states.
- Bridge: v0.9 page-delta ingest — `application/openmesh-page-delta+cbor` resources are verified
  and applied against the cached base (fail-closed on base version/hash, replay, rollback,
  equivocation, tamper, size and quota), carried blocks are written content-addressed, the target
  manifest and site record are swapped atomically, stale blocks go through the existing grace/GC,
  and a new `POST /api/pages/delta` applies a delta locally (`{"confirm":true,"delta":"<base64>"}`).
- CLI: `pages pack --delta-from <base.ompb>` emits the canonical `.ompd` delta (byte-identical to
  the checked-in fixture: 1 003 B, 291 B carried payload, 57 % saving vs a full transfer),
  `pages validate --base` applies and checks a delta, and `pages publish` auto-detects a delta and
  posts it to `/api/pages/delta`.
- Firmware: opt-in repeater/room-server page cache (default off, public-channel content only) with
  a 2 KiB slot unit, per-board size-policy ceilings (16–64 KiB), LRU + quota, content-addressed
  write-once blocks with CRC-checked index, `om_cfg.bin` v5 (`pages.cache`, `pages.max_bytes`,
  `pages.ttl`; v2–v4 still load), flow-C serving from cache with the existing rate/duty gates, and
  a factory-reset clear hook. Contract: [`docs/design/pages-repeater-cache.md`](docs/design/pages-repeater-cache.md).
  Host suite 71 cases / 4 275 assertions; all four board envs build.
- Web: version/delta-aware page cache — detects newer/rollback/equivocation from bridge metadata
  without reimplementing crypto, reuses unchanged saved pages with zero refetch, refetches only
  changed pages, drops removed pages, persists an "update available" state offline, and reports
  per-site versions/stale counts; the bridge remains the verifier.
- Docs: proposed [ADR-0019](docs/adr/0019-openweb-mirroring.md) and the
  [`pages-mirroring.md`](docs/design/pages-mirroring.md) contract for opt-in backbone URL→OMPage
  mirroring (sanitization profile, dedicated mirror key, provenance, refresh/deltas, takedown,
  abuse limits). Owner sign-off is required before implementation; ADR §9 lists the open decisions.

### Fixed
- API: the OpenAPI `PageSiteDetail` schema no longer conflicts with `PageSiteSummary` (the summary
  `pages` integer vs the detail page array); it is now a standalone object.

## [0.8.0] - 2026-12-14

OpenWeb Pages MVP, hardware status indicators and the four-board firmware build fixes, on top of
the v0.7.2 hardening release. **No OMP/1 wire change**: golden vectors are byte-identical and no
protocol/API route is removed. Pages ride the existing resource path as Attachment MIME content.


### Fixed
- Firmware: the four hardware board builds (`t1000e`, `rak4631_solar`, `seeed_solar`,
  `heltec_tracker`) now compile in CI. nRF52 DFU packaging installs the `adafruit-nrfutil`
  console script, `seeed_solar` pins the same GCC 10.3 toolchain as the other nRF52 environments,
  and `heltec_tracker` gets an in-tree Arduino-ESP32 2.x variant plus platform guards in the HAL
  and a NimBLE 1.4.3 connection-parameter fix.
- CI: the firmware build matrix in `.github/workflows/firmware.yml` is a required gate again
  (no longer `continue-on-error`); the Release workflow keeps board images best-effort so a
  vendor/toolchain flake cannot block a release.

### Added
- Firmware: local hardware status indicators on all four boards — light patterns for boot, ready,
  first received frame, companion connect, direct/channel messages, delivery, refused
  transmission, low/critical battery, charge complete and errors, plus short/long button feedback
  and the `ui.led`, `ui.sound`, `ui.quiet` and `ui.heartbeat` settings (persisted as `om_cfg.bin`
  v4). Sound is opt-in (default off) until the buzzer is bench-verified. **No OMP/1 wire or
  companion-schema change.** The T1000-E drives the red (P0.03) channel of its one physical
  indicator and leaves green (P0.24) off — there is no blue channel and it is not RGB; its charge
  event is charge-complete (`CHARGE_DONE`, battery full), not the start of charging. Contract:
  [`docs/design/indicators.md`](docs/design/indicators.md) and
  [ADR-0018](docs/adr/0018-hardware-status-indicators.md).
- Docs: the OMPage v1 / OpenWeb contract for v0.8 — [ADR-0013](docs/adr/0013-openweb-pages.md)
  (accepted by the owner on 2026-12-14, all ten decisions recorded) and
  [`docs/design/pages.md`](docs/design/pages.md).
- Core: the OMPage v1 document format — ten declarative block types with strict UTF-8/limit/link
  validation, deterministic canonical CBOR, SHA-256 content addressing, signed site manifests
  (`openmesh/v1/page-manifest`), rollback/same-version-equivocation classification, and a checked-in
  five-page golden fixture site in [`content/pages/`](content/pages/). No OMP/1 wire change and no
  new resource kind: pages ride the existing Attachment MIME path.
- Bridge: the OpenWeb page store — signature/hash verification before write, content-addressed
  deduplication, 64 MiB global / 1 MiB per-site / 1 024-site quotas with LRU eviction and a 25 %
  pinned-site exemption, session-only private sites, `GET`/`DELETE /api/pages/cache`, and
  token-authenticated `POST /api/pages/publish`, `GET /api/pages/sites[/:key[/page]]`,
  `GET /api/pages/authoring-key` and `POST /api/pages/sign`; plus `page_site`,
  `page_fetch_progress` and `page_cache` WS events and explicit, rate-limited flow-C pulls
  (`?fetch=1&peer=<node-id>`, 1 req/s and 60/min per sender, 20 s timeout, public sites only).
- CLI: `openmesh-cli pages validate|pack|publish|browse|sites|cache` (and `pages cache clear`),
  deterministic `.ompb` packing with per-profile/region cap checks, and production manifest signing
  through the local bridge's authoring-key/sign endpoints so the identity seed never leaves the
  bridge; the checked-in TEST-ONLY fixture key remains only for offline tests.
- Web: the OMPage renderer and Pages screen — in-app `om://` address bar, site catalog, device
  cache with LRU/offline reads and a session-only private area, provenance/“checked” states,
  cached/offline states with no-dead-end errors, blocked external links, a bundled demo site, and
  no network fetch of page content outside the bridge API.
- MCP: `openmesh_pages_get` and `openmesh_pages_cache` read tools plus confirm-gated
  `openmesh_pages_publish`; page content stays data, and reads are not written to the activity log.
- Docs/help: the “Pages and sites” help topic with matching `content/help/index.json` metadata,
  glossary terms for site key, page manifest, block, page cache, flow C and “checked”, the
  author/operator guide [`docs/guides/pages.md`](docs/guides/pages.md), and the v0.8 status in
  [`docs/ROADMAP.md`](docs/ROADMAP.md) / [`README.md`](README.md).

## [0.7.2] - 2026-12-13

Post-v0.7.1 audit and security hardening, shipped from `main`. Per the versioning rules (§8 of the
roadmap), a patch release may also ship completed feature work merged after v0.7.1 when there is no
wire or API break; the next minor is reserved for the Pages arc (v0.8). **No wire-format change**:
OMP/1 golden vectors are byte-identical and no protocol/API route is removed. Full audit detail:
[`DEBUG_REPORT.md`](DEBUG_REPORT.md).

### Security
- OBB/1: reject open-mode auth downgrades, enforce node pins and undecodable tokens fail closed.
- HTTP: bound concurrent connections, request-read time and pre-auth body sizes.
- Gateway connectors: a disabled connector can no longer inject or be tested.
- Remote MCP over HTTP: process-wide write budget (not resettable per request/session) and capped
  SSE streams.
- Attachments: active content (HTML/SVG/XHTML/unknown) is served with
  `Content-Disposition: attachment`; media stays inline.
- Backbone/MCP/CLI output: consistent token/secret redaction, including nested setup payloads.
- Backbone startup: the setup payload (connection string and step commands, both embedding the
  bearer token) is printed only on the first run or with an explicit `backbone --print-setup`;
  routine restarts print a non-secret summary instead, so the token no longer lands in journald on
  every restart.
- Identity seed: an unreadable seed is preserved and reported instead of being rotated.
- Identity seed at rest: the bridge seals the seed in a versioned XChaCha20-Poly1305 envelope when
  the operator configures a key file (`OPENMESH_IDENTITY_KEY_FILE`, e.g. a systemd credential or a
  Docker secret), with an automatic identity-preserving v1→v2 migration, atomic writes and
  fail-closed handling of a missing/wrong key or tampering ([ADR 0014](docs/adr/0014-identity-seed-encryption-at-rest.md)).
  Without a key the legacy plaintext file still works, but that fallback is deprecated and will be
  required off for new installs by v1.0.
- Android: channel invite URLs (which embed the channel PSK) are wrapped with an Android Keystore
  key and persisted with an `enc:v1:` prefix; legacy plaintext rows are read and re-wrapped. The
  identity seed was already Keystore-wrapped.
- Installer: web-bundle install/uninstall refuses unsafe paths, marks ownership, stages and swaps
  with rollback; uninstall only removes owned bundles. Installed binaries and docs files are staged
  in the destination directory and renamed over the target atomically, so a failed upgrade cannot
  leave new binaries with the old web bundle.
- Backbone TCP fan-out: senders are copied under the peer-map lock and frames are queued outside it,
  so one stalled peer can no longer block delivery to the others; peers are capped at 64, socket
  writes are bounded, and both connection halves stop on shutdown.
- Docker: control API binds loopback by default; image command is explicit.
- Dependencies: `serde_json` 1.0.157 (fixes RUSTSEC-2026-0649, RUSTSEC-2026-0650 and
  RUSTSEC-2026-0659) and `serde` 1.0.230 (clears the yanked 1.0.229). CI `cargo audit` documents
  RUSTSEC-2026-0620 (curve25519-dalek AVX-512 backend) as not applicable to stable builds and
  defers it to the planned ed25519/x25519 3.x migration.
- `dev-env.sh` no longer overwrites the global Cargo config.

### Fixed
- Core: ACKs bound to message and peer; fresh CSPRNG resource ids (bridge and FFI); empty resource
  manifests rejected; duplicate manifest validation covers channel+content; partial incoming
  resources expire and are capped; per-group store frame cap; store offers rotate through all
  envelopes and are no longer suppressed by another sender's seen id; serial SLIP reassembly cap.
- Bridge: attachments validated (MIME, ownership, payload integrity) and oversized sends rejected
  before queueing; atomic config writes with serialized mutations; OBB handshake slots released
  after handshake; OBB sessions cancelled on idle/stalled writer; backbone per-IP limiter bounded.
- CLI: TLS/wss fail closed before credentials are written; URL credentials redacted; delivery
  confirmation no longer reports success early (attachments wait for payload completion).
- Bridge: backbone token rotation accepts an optional `{"kick_peers": true}` body on
  `POST /api/backbone/token/rotate` and WS `backbone_rotate_token`, disconnecting established peers
  after the rotation; MCP `openmesh_rotate_backbone_token` forwards the flag instead of ignoring it.
- Web: live channel-join snapshots handled safely; static help requests never receive the bridge
  token.
- Firmware: CBOR length overflow rejected; StoreOffer/StoreWant id arrays bounded; duty/battery
  gates applied to companion-app TX.
- Docker: the image build now copies `content/presets/` into the web stage and `content/help/` plus
  `docs/api/openapi.json` into the bridge build stage, so the container no longer builds a panel
  without the shared image tiers or a bridge without the embedded Help Center/OpenAPI (the build
  scripts degrade silently instead of failing).
- WASM codecs: encoder output freed with its original allocation layout.
- Docs: channel-text replay exception, 32/6 retry caps and factory-reset behaviour reconciled.

### Added — features merged since v0.7.1

**Public Mesh channel and confirmed factory reset**
- A built-in, deliberately public **"Public Mesh"** channel present on every client with no invite:
  published 32-byte PSK, canonical protocol-derived channel id and a name+PSK join URL, exposed with
  `public: true` in `/api/channels`. It is a normal OMP channel (no wire change) and cannot be left,
  deleted or re-created; sender signatures still verify who wrote a message, but the channel has no
  confidentiality and the UI/API label it as public.
- **Confirmed factory reset** (`POST /api/admin/reset`, body `{"confirm": "WIPE", "new_identity": true}`)
  on web, Android and the bridge: clears messages, contacts, channels, nodes, attachments and
  activity, keeps the API token and radio config, optionally rotates the bridge identity, re-creates
  Public Mesh, announces and returns the counts plus the new node id. The clients require an
  explicit confirmation before wiping.

**AVIF/WebP images and smaller tiers**
- Bundled **AVIF encoder**: a pure-Rust `openmesh-image` crate (no system codec) built for web (WASM,
  lazy-loaded) and Android (UniFFI), because neither platform can encode AVIF natively.
- Size-aware **AVIF/WebP selection** with capability probing and correct MIME fallback; image tiers
  retuned smaller and harder-compressed (tiny 256 px, medium 512 px, high 1024 px; `image/avif`
  preferred, WebP/JPEG fall back), with the preset table still the single source of truth.
- Received images render in web and Android conversations; docs/help updated for the new presets.

**Display names, delivery/read clarity and peer link panel**
- Contact/peer **display names** across web and Android, explicit **delivery/read states** in
  conversations, and a **peer link panel** that is stable while peers move.
- Help topics and README cover the new conversation surfaces.

**Radio links and companion transport**
- The bridge can speak the **companion protocol over `--serial` radio links**, and serial write
  backpressure is treated as transient (reconnect only on read loss).
- **Real radio link state** is exposed in the API as normative link states and surfaced across web
  (settings, shell, banner, composer) and Android (connection phases, persistent errors, health,
  queued messages); help/docs document them.
- Firmware: BLE companion fixes (session name, robust writes, bounded write retries, 247-byte ATT
  MTU ceiling, burst-safe TX ring), BLE/USB coexistence, SoftDevice-for-flash, T1000-E/RAK4631
  bring-up, RX re-arm after live retunes and a radio health watchdog.

### Added — contracts for the remaining gaps
- [ADR 0014](docs/adr/0014-identity-seed-encryption-at-rest.md): identity seed encryption at rest
  (**accepted in v0.7.2**; bridge envelope + operator key file, plaintext fallback deprecated for
  v1.0).
- [ADR 0015](docs/adr/0015-composite-storage-keys.md): composite `(sender, msg_id)` storage keys and
  ambiguous-id API policy (proposed, deferred).
- [ADR 0016](docs/adr/0016-obb-2-trust-model.md): OBB/2 mutual authentication without new deps
  (proposed, deferred).
- [ADR 0017](docs/adr/0017-android-firmware-data-safety.md): Android/firmware data safety, durable
  sequence persistence and fail-closed RNG (proposed, deferred; Android PSK wrapping landed).

### Changed
- **Cancel** an in-flight or queued media send from web and Android (`WS cancel_message` /
  `POST /api/messages/{id}/cancel`), freeing airtime instead of waiting out the retry budget.
- **Media reliability** under duty-cycle limits: duty-aware resource pacing and a wider resource
  window with slower window ACKs, RTO/retry pacing so the final batch lands, persisted message-id
  allocation across restarts, honest outgoing transfer states with stall detection and retry, and
  bounded automatic media retries with backoff and TX guards.
- The bridge **persists the frame sequence counter** (`meta:last_seq`) and resumes above it after a
  restart, so a running phone no longer discards new bridge frames as `(src, seq)` duplicates.
- Firmware relaying: a persisted **`mesh.relay` config key** (on by default; storage blob v3 keeps v2
  readable), relaying deferred while a companion link is attached, companion traffic prioritised
  over relay copies, and silent companion TX-path drops made visible in the gated diagnostics.
- **Help/docs**: topics for display names, delivery/read states, peer links and received media; docs
  for recipient-consented media transfers, radio link states, companion serial transport, the
  BLE/USB end-to-end setup and AVIF/WebP selection.

### CI
- `.github/workflows/ci.yml` gained a `cargo-audit` dependency scan and a Docker image build +
  healthcheck smoke test; `.github/workflows/firmware.yml` runs the firmware host tests under
  ASan/UBSan. The installer-safety regression is wired into `scripts/check.sh`.

## [0.7.1] - 2026-11-26

### Changed — dependency maintenance (no functional or wire changes)

- **Tailwind CSS 4.3.5** migration in the web client: `@tailwindcss/vite` 4.3.5, `@import
  "tailwindcss"` + `@config "../tailwind.config.ts"`, removed `postcss`/`autoprefixer` and the
  PostCSS config, and updated v4 utility renames (`shadow-sm`→`shadow-xs`, `rounded-sm`→`rounded-xs`,
  `backdrop-blur-sm`→`backdrop-blur-xs`). Custom theme (colors, fonts, shadows, animations) kept;
  build/tests/demo verified with no visual drift.
- `@vitejs/plugin-react` 5.2.0 and `@types/node` 26.6.7 adopted (PR #11 merged; #8/#10 superseded).
- Rust lockfile kept on the latest semver-compatible versions (zerocopy 0.8.66); the combined
  major-version Dependabot PR (#14) was closed: ed25519-dalek/x25519-dalek 3, chacha20poly1305/
  sha2/hkdf 0.11/0.13, rand 0.10, base64 0.23, tokio-tungstenite 0.30 and uniffi 0.29 touch the
  crypto/wire/FFI layers and need a dedicated migration.
- Dependabot policy now groups **minor/patch** updates and ignores Rust major versions (majors are
  tracked as a migration task; security updates are unaffected). npm major updates stay individual.

### Fixed
- CI dependency noise from incompatible grouped major upgrades.

## [0.7.0] - 2026-11-26

### Added — remote operations and gateways

**Remote MCP over HTTP (opt-in)**
- `<data-dir>/mcp-http.json` (mode 0600, default disabled) exposes the MCP server on the bridge's
  existing HTTP listener at `/mcp`: JSON-RPC over POST (JSON or single SSE frame), SSE keep-alive
  on GET, `Mcp-Session-Id` sessions, bearer-token auth with the bridge token, **read-only scope by
  default** (`allow_write` opt-in), existing `confirm:true` rules, rate limits, 256 KiB body cap,
  and activity-log audit for every write (source `agent:<name>`/`agent:mcp-http`, no secrets).
- `openmesh-cli agent config --transport http` prints a client config; docs/agents/mcp.md gained a
  Remote MCP section and AI-NATIVE §1.1 documents the transport/scope rules. stdio remains the
  default; MCP stays (no removal).

**Webhook gateways (both directions)**
- `<data-dir>/gateways.json` (mode 0600) connectors with outbound signed webhooks (HMAC-SHA256
  `X-OpenMesh-Signature`, message metadata, channel/direct filters, attachment metadata only,
  bounded retries/backoff, activity audit) and optional inbound `POST
  /api/gateways/{id}/inbound` (constant-time HMAC verification, length/rate limits, injects a
  display-attributed text message into a configured channel).
- REST/CLI: GET/PUT/DELETE `/api/gateways*`, `POST /api/gateways/{id}/test`,
  `openmesh-cli gateways list|show|set|remove|test`; secrets are env-var references only, never
  stored, logged or returned. Adapter recipes for Matrix, SMS, email and satellite in
  `docs/guides/remote-operations.md`; new help topic 18.

**Multiple backbone links**
- `<data-dir>/backbone-links.json`; the bridge can join several backbones concurrently with
  per-link reconnect/backoff and status, deduped by the engine; legacy `join` imports as
  `default`. APIs `GET /api/backbone/links` + PUT/DELETE, `GET /api/backbone` links summary,
  WebSocket status; CLI `openmesh-cli backbone links list|add|remove`; BACKBONE.md multiple-links
  spec.

**Docs/help**
- New help topic "Gateways and remote agents" (18 topics), `docs/guides/remote-operations.md`,
  ADR-0012; README remote-operations section.

### Security
- Loopback defaults, token auth, read-only MCP default, env-only secrets, constant-time HMAC,
  rate limits, audit trail, and explicit docs that gateways break E2E for the bridged leg.
- No wire-format changes; golden vectors byte-identical.

### Changed
- Version 0.7.0 (workspace/web/Tauri/Android `versionCode` 8/firmware `OM_FW_VERSION`).

## [0.6.0] - 2026-11-26

### Added — media tiers and tiny voice (Codec2)

**Air-time-first media tiers**
- One shared tier table (`content/presets/media.json`) used by web, Android and tests:
  images Tiny (320 px) / Medium (640 px) / High (1280 px) WebP / Original;
  voice Tiny (Codec2 1.3 kbps, ≈1.4 KiB per 8 s), Medium (Codec2 3.2 kbps, ≈3.2 KiB per 8 s),
  High (Opus 12 kbps, ≈12 KiB per 8 s; Android may use AAC/MP4 where OGG/Opus is unavailable).
- Pre-send preview shows actual bytes, estimated airtime and % of the hourly duty budget, and
  suggests the largest tier that fits the active profile; Original is confirmation-gated and
  disabled by default on long-range profiles. Effective voice caps follow
  `min(tier max, profile cap / bytes per second)`.

**Codec2 tiny/medium voice, everywhere**
- New `openmesh-voice` Rust crate (pure-Rust `codec2` crate, LGPL-2.1-only AND MIT) implementing
  the 1300/3200 modes with fixed raw frame streams (`audio/c2-1300`: 7 B/40 ms;
  `audio/c2-3200`: 8 B/20 ms; 8 kHz mono s16).
- New `openmesh-voice-wasm` crate + `scripts/build-voice-wasm.sh`: the same code compiled to
  `wasm32-unknown-unknown` for the web client (fetched at runtime, graceful fallback if absent).
- UniFFI functions `openmeshVoiceEncode`/`openmeshVoiceDecode`/`openmeshVoiceTiersJson` for the
  Android engine; Android records PCM with `AudioRecord`, encodes tiny/medium voice via FFI and
  plays it with `AudioTrack`; High stays on the platform recorder.
- Cross-client playback: web/Android/desktop all play Codec2 raw, Opus/OGG and AAC/MP4.

**Docs**
- PROTOCOL §9.4 rewritten: voice tier table, framing, MIME, effective caps and airtime examples;
  media tier helpers and `content/presets/media.json`; new `docs/design/media-tiers.md`; help
  topic "Images and voice notes" rewritten around tiers and costs; NOTICE updated for `codec2`.
- No wire-format change; golden vectors byte-identical.

### Changed
- Version 0.6.0 (workspace/web/Tauri/Android `versionCode` 7/firmware `OM_FW_VERSION`).
  CI/release builds the Codec2 WASM before the web bundle.

## [0.5.1] - 2026-11-26

### Security
- **Web map:** upgrade `maplibre-gl` 5.24.1 → **6.19.0** (GHSA-jrc7-96c5-q579, patched in 6.4.1
  — XSS sanitizer bypass in `DOM.sanitize()`). Migrated to the v6 named exports and to an
  explicit bundled worker URL (`setWorkerUrl`) so the ES-module worker loads in Vite dev and in
  production builds; verified map rendering in both with zero console errors.
- **Web test tooling:** upgrade `vitest` 3.2.7 → **5.1.1** (GHSA-82fw-gwwq-j7x9 path traversal
  through `@vitest/mocker`; brings patched `@vitest/mocker` 5.1.1 and `tinypool` 2.2.0, covering
  GHSA-5gmw-xhrv-c9v3 and GHSA-85c8-ppgw-ccpr prototype-pollution→RCE). Node 22/24 is supported
  (CI uses Node 22); `tsconfig.app.json` now includes Node types for the test files that read
  `content/help`.

### Changed
- Version 0.5.1 (workspace, web/Tauri, Android `versionName`/`versionCode` 6, firmware
  `OM_FW_VERSION`). No protocol, wire-format, API or behaviour changes; golden vectors unchanged.

## [0.5.0] - 2026-11-26

### Added — legal-maximum defaults and a warning-gated regulatory override

**Region profiles at the legal maximum**
- `EU868` (including Norway) now defaults to **27 dBm EIRP / 10 % duty cycle / 250 kHz max
  bandwidth** in the 869.4–869.65 MHz sub-band; previously 14 dBm / 1 %, a conservative hybrid of
  the 868.0–868.6 MHz rules (~10× less airtime, ~13 dB less link budget).
- New `EU433` region (433.05–434.79 MHz, 10 dBm, 10 %, 250 kHz).
- `US915`/`AU915` raised to 30 dBm and 500 kHz max BW; `IN865` 30 dBm; `KR920` 23 dBm; `AS923`
  20 dBm / 10 % (conservative floor across the group).
- Profile/bandwidth validation: profiles wider than the region maximum are rejected (no 500 kHz
  in EU bands); firmware, bridge, web and Android share the same table.
- Defaults now come from the legal maxima; effective TX power is clamped to the board PA cap
  (SX1262 22 dBm, LR1110 15 dBm).

**Regulatory override (emergency use)**
- Advanced-only, off-by-default override for **duty cycle**, **TX power** and **frequency** in
  core, firmware, bridge API/CLI/MCP, web and Android.
- Full warning + "I understand" checkbox + typed `OVERRIDE` in web/Android; CLI requires
  `--i-understand-risk` when exceeding legal limits; MCP requires `confirm: true`; read-only
  agents are refused.
- Persistent red banner while active, activity-log audit entries, one-tap disable; safe
  reductions (lower duty/power, same frequency) need no acknowledgement.
- Hardware PA caps remain absolute; out-of-range frequencies rejected; no protocol/wire change.

**Docs and help**
- New help topic **"Legal limits, power and emergency override"** (17 topics), updated
  `radio-and-region`, new guide `docs/guides/regulatory-and-emergency.md`, ADR 0011 and the
  implementation contract `docs/design/regulatory-and-regions.md`.
- Region source notes (CEPT ERC/REC 70-03 Annex 1, Nkom/EEA, Meshtastic cross-check) and explicit
  "not legal advice / antenna EIRP" caveats on every surface.

### Changed
- Workspace version 0.5.0; Android `versionName` 0.5.0 (`versionCode` 5); firmware `OM_FW_VERSION`.
  No protocol or API breaking changes (all additive); golden vectors unchanged.

## [0.4.0] - 2026-11-25

### Added — Android GA and public-exposure guidance

**Android app (GA)**
- The Compose app now runs the real Rust protocol engine on the phone via **UniFFI**
  (`crates/openmesh-ffi`): `OpenMeshNode` object, typed events/outbound frames, attachment
  send/receive, export/import state, generated Kotlin bindings for `arm64-v8a`, `armeabi-v7a`
  and `x86_64`.
- Foreground `MeshService` keeps the mesh alive over **BLE (Nordic UART) or USB CDC** companion
  links, reconnects with backoff, persists messages in Room, stores the identity seed
  Keystore-wrapped, and posts message notifications that open the right thread.
- Screens: beginner onboarding applying the shared secure preset, chats (text/image/voice,
  delivery ticks, retry, replies), channels with invite QR, nodes, osmdroid map, contacts with
  QR scan/display, radio connect/status, settings with beginner/advanced modes, bundled Help
  corpus, agent/backbone tips.
- Media: in-app camera/gallery images compressed to the profile's airtime budget; voice notes
  recorded as small AAC/MP4 with playback; QR rendering for invites.
- Verified end-to-end on a real Android phone (Pixel-class, Android 17): fresh install,
  notification-permission prompt, onboarding, engine start, channel + invite QR, message send,
  offline Help, all main screens, zero crashes. Missing radio permissions no longer crash the
  foreground service: it starts as `connectedDevice` when a Bluetooth/USB permission is held and
  falls back to the declared `specialUse` type otherwise.
- Device-QA fixes: channel threads show the channel name (not the id), re-running setup reuses the
  existing private channel instead of duplicating it, and Bluetooth permissions are requested
  before scanning.
- Build: `apps/android/scripts/build-ffi.sh` (cargo-ndk + uniffi-bindgen) and CI that installs
  JDK 21 + Android SDK 35 + NDK 27, builds the debug APK (and a signed release APK when keystore
  secrets are configured), tests, and attaches the APK to releases.

**Shared presets and machine-readable setup**
- Beginner secure presets moved to `content/presets/setup.json`, embedded by the bridge and
  shipped as an Android asset; `/api/setup/*` behaviour is unchanged and unit-tested against the
  file (60 country codes, 4 roles).

**Public exposure guidance (Openflare)**
- Backbone setup payload (`GET /api/backbone/setup`) now includes an `exposure` object:
  recommended **Openflare** provider (outbound-only tunnel, no open inbound port), when to use it,
  steps, alternatives (WireGuard, Tailscale, Cloudflare Tunnel, Caddy/nginx), copyable loopback
  bind command and a guide link.
- Web backbone panel and setup wizard render the new "Expose it publicly (optional)" step and an
  Exposure card; new `docs/guides/backbone-exposure.md` covers Openflare, generic tunnels,
  VPN alternatives, a security checklist and troubleshooting.
- BACKBONE.md §8-§9b specify the payload and exposure rules.

### Changed
- Workspace version 0.4.0; Android `versionName` 0.4.0 (`versionCode` 4). No protocol or API
  breaking changes (FFI is new, bridge API additive).

## [0.3.0] - 2026-11-25

### Added — beginner-friendly UX and an AI-native control plane

**Beginner / advanced UX** (`docs/design/ux-help-system.md`)
- First-run 3-screen onboarding that applies a **secure preset** (region from country, radio
  profile, private channel + invite QR, position sharing off, token auth on) via
  `GET /api/setup/state`, `GET /api/setup/recommend`, `POST /api/setup/quick`; resumable
  "Get started" checklist.
- Beginner/Advanced mode switch (persisted, synced with the bridge): beginner shows only the
  choices that matter in plain language; advanced exposes every documented field, airtime math and
  secrets management.
- **Help Center** (`/help/:slug`, search, beginner/advanced filter, deep links, ToC) built from a
  single help corpus (`content/help/`, 16 topics + glossary) that is also embedded in the bridge
  (`GET /api/help*`) and served to AI agents; `HelpTip` on every control, ~35-term glossary
  popovers, guided empty states, actionable error toasts, insecurity/no-radio banners.
- **Agents page**: MCP configuration snippets (Claude/Cursor/DSH/generic), copyable beginner and
  advanced system prompts, read-only explainer, attributed activity log, token-revocation guidance.

**AI-native control plane** (`docs/architecture/AI-NATIVE.md`)
- `openmesh-bridge mcp`: Model Context Protocol server over stdio with **27 typed tools**
  (13 read, 14 write), resources (help topics, status, nodes, config), 5 prompts, read-only mode,
  `confirm: true` for destructive actions, 30 writes/min cap and `X-OpenMesh-Agent` attribution.
- Activity log: bounded 256-entry write log with source attribution (`user`, `web`, `cli`,
  `agent:<name>`), no bodies or secrets; `GET /api/activity`, MCP `openmesh_activity`, web table.
- `openmesh-cli agent prompt --tier beginner|advanced`, `agent config --client …`,
  `agent activity`, `help [topic]`.
- Machine-readable contracts: complete OpenAPI 3.1 (`docs/api/openapi.json`, served at
  `GET /api/openapi.json`, enforced by `scripts/check_openapi.py`), root `AGENTS.md`, `llms.txt`.
- Docs: `docs/QUICKSTART.md`, advanced cookbook, troubleshooting playbook, FAQ, long-form glossary,
  MCP reference + 7-prompt pack, ADR 0010.

### Fixed
- `openmesh-cli` no longer panics on startup from a clap `help` subcommand collision
  (`disable_help_subcommand`); `--help` and `help [topic]` both work.

## [0.2.0] - 2026-11-25

### Added — Backbone mode

OpenMesh bridges can now run as an always-on **backbone**: an authenticated TCP relay with a
live control panel, so a VPS, Raspberry Pi or home server can join distant meshes into one
network without any central service.

- **OBB/1 backbone protocol** (`docs/architecture/BACKBONE.md`): length-prefixed TCP framing,
  `hello → challenge → HMAC-SHA256(token) → welcome` handshake, open/allowlist/token auth modes,
  max peers, handshake rate limits, ping/RTT, per-peer frame/byte accounting, graceful kick.
  OMP payloads stay end-to-end encrypted; the backbone relays ciphertext and routing metadata only.
- **Backbone control API + panel**: `/api/backbone`, peers, live config, token rotation, setup
  payload and QR; web UI "Backbone" screen with stats cards, peer table/kick, live enable/disable,
  port/bind/max-peer/allowlist/store-forward controls and a copy-button setup wizard.
- **Client mode**: `openmesh-bridge join 'openmesh://backbone?…'` connects a gateway/repeater over
  the internet with reconnect/backoff and shows up in the backbone peer table.
- **Installer & deployment**: `scripts/install.sh` release installer (sha256-verified, no root by
  default, optional systemd user service), hardened systemd units, Docker/compose example,
  `docs/INSTALL.md` and a backbone operations guide (sizing, monitoring, TLS termination, WireGuard).
- `openmesh-bridge install-service --backbone` and `openmesh-cli backbone …` commands.

### Changed
- Bumped workspace version to 0.2.0; bridge API gained the backbone surface (backwards compatible:
  v1 API, additive events/commands).
- Release assets now include `install.sh` alongside binaries, web bundle and `SHA256SUMS.txt`.

## [0.1.0] - 2026-11-25

First public scaffold of OpenMesh.

### Added
- **OMP/1 protocol specification** (`docs/architecture/PROTOCOL.md`) with frame format, identity,
  AEAD envelopes, announces, managed flooding, resources/ARQ, store-and-forward, companion API,
  airtime model and security notes.
- `openmesh-core` Rust crate: frame codec, Ed25519/X25519 identities, XChaCha20-Poly1305 sealing,
  channel keys, CBOR message schemas, fragmentation/reassembly, dedup cache, airtime budget,
  store queue, LoRa airtime/region math, golden-vector generation.
- `openmesh-bridge` local daemon with WebSocket + REST API, redb persistence, attachment store,
  simulated/UDP/TCP transports and token auth.
- `openmesh-cli` diagnostics and `openmesh-sim` discrete-event mesh simulator with scenarios
  (relay chain, lossy retransmit, offline store-and-forward, image transfer).
- Web/PWA client (`apps/web`): chats, group channels, MapLibre map, node list, contacts, settings,
  image compression with airtime estimates, Opus voice notes, demo mode; Tauri desktop shell.
- Firmware (`firmware/`) for Seeed T1000-E, RAK4631 solar, Seeed Solar Node P1 and Heltec
  Wireless Tracker: OMP/1 codec, relay, store-and-forward, companion link, GPS, duty-cycle budget.
- Browser flasher (`apps/flasher`) and native Linux/Fedora flasher CLI (`tools/flash`).
- Android Compose scaffold (`apps/android`), UniFFI surface plan (`crates/openmesh-ffi`).
- Architecture docs, ADRs, research notes (Reticulum/LXMF, Meshtastic/MeshCore comparison,
  NomadNet bridge design, LoRa capacity analysis, AI development workflow) and roadmap.

### Security
- Alpha, unaudited. No forward secrecy in v1 (planned for OMP/2). See `SECURITY.md`.
